//! The real builder, reviewer and gate: headless Claude Code, read-only
//! Codex, and a shell command. The command lines are the ones verified in
//! `spike/FINDINGS.md`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::engine::*;
use crate::model::Kind;
use crate::proc;

/// Blocks the bypasses a builder has no reason to use. It is an extra check:
/// the gate in `hm` is the authority, and a pattern like this can be evaded.
const DENY_HOOK: &str = r#"#!/bin/sh
# hm pre-tool hook. Reads the tool call as JSON on stdin and denies gate
# bypasses, pushes and merges. Needs nothing beyond grep.
input=$(cat)
deny() {
  printf '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"Blocked by the pipeline: %s."}}\n' "$1"
  exit 0
}
printf '%s' "$input" | grep -Eq -- '--no-verify' && deny "commit hooks may not be skipped. This check matches text anywhere in the command, so if your commit message only mentions that flag, reword the message"
printf '%s' "$input" | grep -Eq -- 'git +commit[^|;&]* -[a-zA-Z]*n[a-zA-Z]*( |"|$)' && deny "commit hooks may not be skipped. This check matches text anywhere in the command, so if your commit message only contains a word like -n, reword the message"
printf '%s' "$input" | grep -Eq -- 'core\.hooksPath' && deny "commit hooks may not be redirected"
printf '%s' "$input" | grep -Eq -- 'git +push' && deny "builders do not push. This check matches text, so if a commit message only mentions pushing, reword it"
printf '%s' "$input" | grep -Eq -- 'git +(merge|rebase)|gh +pr' && deny "builders do not merge, rebase or manage pull requests. This check matches text, so if a commit message only mentions those commands, reword it"
exit 0
"#;

pub struct Support {
    pub settings: PathBuf,
    pub schema: PathBuf,
    pub logs: PathBuf,
}

/// Split the `--allow` value into command prefixes. Empty items are dropped.
/// An item with `(`, `)` or a newline could break out of its `Bash(...)`
/// entry, so it is an error.
pub fn parse_allow(list: &str) -> Result<Vec<String>> {
    let mut items = Vec::new();
    for item in list.split(',') {
        // Checked before trimming, so a stray newline is an error and not
        // silently trimmed away or dropped as an empty item.
        check_allow_item(item).map_err(|e| anyhow!("--allow: {e}"))?;
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        items.push(item.to_string());
    }
    Ok(items)
}

pub(crate) fn check_allow_item(item: &str) -> Result<()> {
    if item.contains(['(', ')', '\n', '\r']) {
        bail!("item {item:?} may not contain '(', ')' or a newline");
    }
    Ok(())
}

/// Write the hook, the Claude settings and the verdict schema into the run
/// folder. Nothing is written to the repository or to user configuration.
pub fn write_support_files(
    run_dir: &Path,
    gate_command: &str,
    allow: &[String],
) -> Result<Support> {
    for item in allow {
        check_allow_item(item).map_err(|e| anyhow!("--allow: {e}"))?;
    }
    let mut allowed: Vec<String> = [
        "Read",
        "Edit",
        "Write",
        "Glob",
        "Grep",
        "Bash(git status:*)",
        "Bash(git diff:*)",
        "Bash(git log:*)",
        "Bash(git show:*)",
        "Bash(git add:*)",
        "Bash(git commit:*)",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    allowed.push(format!("Bash({gate_command}:*)"));
    allowed.extend(allow.iter().map(|item| format!("Bash({item}:*)")));
    let logs = run_dir.join("logs");
    fs::create_dir_all(&logs)?;

    let hook = run_dir.join("deny-bypass.sh");
    fs::write(&hook, DENY_HOOK)?;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;

    let settings = run_dir.join("claude-settings.json");
    let body = json!({
        "permissions": { "allow": allowed },
        "hooks": {
            "PreToolUse": [{
                "matcher": "Bash",
                "hooks": [{ "type": "command", "command": hook.to_string_lossy(), "timeout": 10 }]
            }]
        }
    });
    fs::write(&settings, serde_json::to_string_pretty(&body)?)?;

    let schema = run_dir.join("verdict.schema.json");
    let body = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["commit", "approach_sound", "issues", "summary"],
        "properties": {
            "commit": { "type": "string" },
            "approach_sound": { "type": "boolean" },
            "summary": { "type": "string" },
            "issues": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["id", "severity", "scope", "summary"],
                    "properties": {
                        "id": { "type": "string" },
                        "severity": { "type": "string", "enum": ["blocking", "minor"] },
                        "scope": { "type": "string", "enum": ["task", "outside"] },
                        "summary": { "type": "string" }
                    }
                }
            }
        }
    });
    fs::write(&schema, serde_json::to_string_pretty(&body)?)?;
    Ok(Support {
        settings,
        schema,
        logs,
    })
}

// ------------------------------------------------------------------- gate

/// Runs one shell command in the worktree. Exit code 0 is a pass.
pub struct ShellGate {
    pub command: String,
}

impl Gate for ShellGate {
    fn run(&mut self, worktree: &Path, _commit: &str, limit: Duration) -> Result<GateOutcome> {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(&self.command).current_dir(worktree);
        let done = proc::run_watched(cmd, limit)?;
        if done.stopped {
            return Err(Stopped.into());
        }
        let mut output = String::new();
        output.push_str(&done.stdout);
        output.push_str(&done.stderr);
        let output = proc::tail(output.trim(), 8_000).to_string();

        if done.timed_out {
            return Ok(GateOutcome {
                pass: false,
                output: format!(
                    "The gate did not finish within {}s.\n{output}",
                    limit.as_secs()
                ),
            });
        }
        // The shell's own "cannot run this" codes mean the gate is broken,
        // not that the code failed it.
        if matches!(done.code, Some(126) | Some(127)) {
            bail!(
                "`{}` could not be run (exit {:?}): {output}",
                self.command,
                done.code
            );
        }
        Ok(GateOutcome {
            pass: done.code == Some(0),
            output,
        })
    }
}

// ---------------------------------------------------------------- builder

/// A headless Claude Code builder. One session is resumed across turns.
pub struct ClaudeBuilder {
    pub model: String,
    pub settings: PathBuf,
    pub logs: PathBuf,
    pub session_file: PathBuf,
    pub gate_command: String,
    pub allow: Vec<String>,
    pub usage: Option<crate::usage::ThreadSink>,
}

/// The builder's rules, including exactly which shell commands it may run.
pub fn builder_rules(gate_command: &str, allow: &[String]) -> String {
    let mut commands = format!(
        "git status, git diff, git log, git show, git add, git commit, and the gate command `{gate_command}`"
    );
    if !allow.is_empty() {
        let extra: Vec<String> = allow.iter().map(|a| format!("`{a}`")).collect();
        commands.push_str(&format!(
            ", and commands starting with: {}",
            extra.join(", ")
        ));
    }
    format!(
        "Rules: work only inside this repository. The only shell commands you may run are: \
         {commands}. Any other command will be refused (the session cannot ask for approval). \
         Run the gate command exactly as written, from the worktree root, never from a \
         subdirectory or reworded: `{gate_command}`. Make it pass before you commit. A refused \
         command is not a reason to end your turn without committing: use the commands you \
         may run, and commit your work with `git add` and `git commit`. Do not push, merge, \
         rebase or skip commit hooks. Leave no uncommitted or untracked files. Finish with a \
         one-paragraph summary of the whole change this branch makes for the task, as it \
         stands now, not only what you changed in this turn.\n\n\
         Publication: your summary and your commit messages may be published in a pull \
         request. They must describe only the change made for the task, and must not \
         mention findings, how many were filed, or the backlog.\n\n\
         Findings: if you notice a defect or gap that the task does not ask you to fix, list \
         it in `findings` (an `id`, a `severity` of `serious` or `minor`, and a `summary`) \
         and do not fix it; it is filed for a person. Do not file things you did fix, or \
         parts of the task you could not finish. This holds for a defect that was already \
         there before your change even when your change makes it more harmful (for example by \
         storing new data where old data was already exposed) and the task requires that use: \
         do not fix it, file it as a finding. Exposure your change adds beyond what the task \
         requires (for example copying private data into an exposed file without need) is \
         your defect: correct it."
    )
}

/// What the builder is told about a review. Task-scope issues are the work
/// to do; outside findings are listed apart and must not be worked on. A body
/// that is not a verdict is shown as it is.
pub fn review_feedback_text(body: &str) -> String {
    let Ok(v) = serde_json::from_str::<Verdict>(body) else {
        return format!("{body}\n\nAddress every blocking issue and commit again.");
    };
    let line = |i: &Issue| format!("- [{}] {}: {}", i.severity, i.id, i.summary);
    let task: Vec<String> = v.issues.iter().filter(|i| i.is_task()).map(line).collect();
    let outside: Vec<String> = v
        .issues
        .iter()
        .filter(|i| i.is_outside())
        .map(line)
        .collect();
    let mut out = format!("Reviewer's summary: {}\n\n", v.summary);
    if task.is_empty() {
        out.push_str("The reviewer listed no issues within the task.\n");
    } else {
        out.push_str("Issues to address:\n");
        out.push_str(&task.join("\n"));
        out.push_str("\n\nAddress every blocking issue above and commit again.\n");
    }
    if !outside.is_empty() {
        out.push_str(
            "\nThese findings have been filed for a person and must not be worked on. Do not \
             change code for them:\n",
        );
        out.push_str(&outside.join("\n"));
        out.push('\n');
    }
    out
}

impl ClaudeBuilder {
    pub fn prompt(&self, input: &BuilderInput<'_>) -> String {
        let rules = builder_rules(&self.gate_command, &self.allow);
        let m = input.message;
        let commit = m.commit.as_deref().unwrap_or("unknown");
        let prompt = Self::prompt_body(input, &rules, commit);
        match input.previous_failure {
            Some(why) => format!(
                "Note: your previous attempt at this message did not count: {why}. Commit your \
                 work with `git add` and `git commit`; uncommitted edits are never submitted.\n\n\
                 {prompt}"
            ),
            None => prompt,
        }
    }

    fn prompt_body(input: &BuilderInput<'_>, rules: &str, commit: &str) -> String {
        let m = input.message;
        match m.kind {
            Kind::GateFeedback => format!(
                "You are the builder in an automated pipeline. The quality gate failed on your \
                 commit {commit}. Its output was:\n\n{}\n\nFix the problem and commit again.\n\n\
                 The task, for reference:\n{}\n\n{rules}",
                m.body, input.task
            ),
            Kind::ReviewFeedback => format!(
                "You are the builder in an automated pipeline. A reviewer returned feedback on \
                 your commit {commit}:\n\n{}\n\nThe task, for reference:\n{}\n\n{rules}",
                review_feedback_text(&m.body),
                input.task
            ),
            _ => format!(
                "You are the builder in an automated pipeline. Your task:\n\n{}\n\n{rules}",
                input.task
            ),
        }
    }
}

impl Builder for ClaudeBuilder {
    fn turn(&mut self, input: &BuilderInput<'_>) -> Result<BuilderReport> {
        let schema = builder_schema();
        let mut cmd = Command::new("claude");
        cmd.arg("-p")
            .arg(self.prompt(input))
            .args(["--model", &self.model])
            .args(["--output-format", "stream-json", "--verbose"])
            .args(["--permission-mode", "acceptEdits"])
            .arg("--settings")
            .arg(&self.settings)
            .args(["--setting-sources", "project"])
            .args(["--json-schema", &schema.to_string()])
            .current_dir(input.worktree);
        if let Ok(session) = fs::read_to_string(&self.session_file) {
            cmd.args(["--resume", session.trim()]);
        }

        let events = self
            .logs
            .join(format!("builder-message-{}.events.jsonl", input.message.id));
        let done = match proc::run_watched_to(cmd, input.limit, &events) {
            Ok(done) => done,
            Err(e) => {
                if let Some(sink) = &self.usage {
                    let row = crate::usage::failed_row(Some(&self.model), None, &e);
                    sink.record("builder", input.round, &[row]);
                }
                return Err(e);
            }
        };
        let result = done.stdout.lines().rev().find_map(|line| {
            let v: Value = serde_json::from_str(line).ok()?;
            (v.get("type").and_then(Value::as_str) == Some("result")).then_some((line, v))
        });
        if let Some(sink) = &self.usage {
            let rows = crate::usage::from_claude_result(result.as_ref().map(|r| &r.1));
            sink.record("builder", input.round, &rows);
        }
        if done.stopped {
            return Err(Stopped.into());
        }
        let log = self
            .logs
            .join(format!("builder-message-{}.json", input.message.id));
        let _ = fs::write(&log, result.as_ref().map_or(done.stdout.as_str(), |r| r.0));
        if done.timed_out {
            bail!(
                "the builder did not finish within {}s",
                input.limit.as_secs()
            );
        }
        if !done.success() {
            bail!(
                "claude exited with {:?}: {}",
                done.code,
                proc::tail(done.stderr.trim(), 500)
            );
        }
        let (_, out) = result.context("claude did not return JSON")?;
        if out
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            bail!(
                "claude reported an error: {}",
                out.get("result").unwrap_or(&Value::Null)
            );
        }
        if let Some(session) = out.get("session_id").and_then(Value::as_str) {
            fs::write(&self.session_file, session)?;
        }
        let summary = out
            .pointer("/structured_output/summary")
            .and_then(Value::as_str)
            .or_else(|| out.get("result").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let findings = parse_builder_findings(out.pointer("/structured_output/findings"));
        Ok(BuilderReport { summary, findings })
    }
}

/// The JSON schema of the builder's final answer: a summary and, optionally,
/// findings outside the task.
pub fn builder_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["summary"],
        "properties": {
            "summary": { "type": "string" },
            "findings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["id", "severity", "summary"],
                    "properties": {
                        "id": { "type": "string" },
                        "severity": { "type": "string", "enum": ["serious", "minor"] },
                        "summary": { "type": "string" }
                    }
                }
            }
        }
    })
}

/// The findings in the builder's output. Absent or malformed means none: the
/// whole array must fit the schema (every item has a non-empty id and summary
/// and a severity of `serious` or `minor`), otherwise none are taken. This
/// never fails a turn.
pub fn parse_builder_findings(value: Option<&Value>) -> Vec<BuilderFinding> {
    // Serde would also decode a struct from a positional array and ignore
    // extra fields, so the shape is checked here: every item is an object
    // with exactly the declared keys.
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    let exact = items.iter().all(|item| {
        item.as_object().is_some_and(|o| {
            o.len() == 3
                && ["id", "severity", "summary"]
                    .iter()
                    .all(|k| o.contains_key(*k))
        })
    });
    if !exact {
        return Vec::new();
    }
    let Ok(found) = serde_json::from_value::<Vec<BuilderFinding>>(Value::Array(items.clone()))
    else {
        return Vec::new();
    };
    let valid = found.iter().all(|f| {
        !f.id.trim().is_empty()
            && !f.summary.trim().is_empty()
            && matches!(f.severity.as_str(), "serious" | "minor")
    });
    if valid { found } else { Vec::new() }
}

// --------------------------------------------------------------- reviewer

/// A read-only Codex reviewer. Each review is a fresh session that is given
/// the task, the commit and the verdicts of earlier rounds (read from the
/// store by the engine); nothing depends on what it remembers.
pub struct CodexReviewer {
    pub schema: PathBuf,
    pub logs: PathBuf,
    /// Passed as `-m`; `None` leaves the model to Codex's own configuration.
    pub model: Option<String>,
    pub usage: Option<crate::usage::ThreadSink>,
}

impl CodexReviewer {
    pub fn prompt(input: &ReviewInput<'_>) -> String {
        let mut prompt = format!(
            "You are the code reviewer in an automated pipeline. You have read-only access.\n\n\
             The task the builder was given:\n{}\n\n\
             Review commit {commit}. The branch started at {base}; see the whole change with \
             `git diff {base} {commit}` and read any file you need. This is review round {round} of {max_rounds}. Issues still \
             blocking after round {max_rounds} stop the thread for a person, so anything that is \
             not blocking by the definition below must be `minor`, not `blocking`.\n\n\
             The pipeline ran the gate command `{gate}` on commit {commit} and it passed (exit \
             code 0). You do not need to run it again, and being unable to run builds or tests \
             in your read-only sandbox is not something to report. Still judge, by reading \
             them, whether the tests are honest and whether they cover what the task asks.\n\n\
             Judge whether the change does what the task asks, correctly and completely, and \
             whether the tests are honest: a test weakened or deleted to make the checks pass is \
             a blocking issue.\n\n\
             List each problem as an issue: a short, specific item with an `id`, a `severity` \
             and a `scope`. You do not return a verdict; the pipeline decides approval from \
             the issues.\n\n\
             SEVERITY is `blocking` or `minor`. Judge it independently of scope.\n\
             - `blocking`: the defect would occur in ordinary use as the task describes it; or \
             the change fails to do something the task asks for; or it can cause harm that \
             cannot be undone (lost work, deleted data, something published that should not \
             be) in a situation a person could plausibly be in without setting it up on \
             purpose.\n\
             - `minor`: everything else, including defects that need a deliberately unusual \
             setup to reach, such as hand-made symlinks, control characters or newlines in \
             paths, altered file permissions, rarely used tool configurations or versions, \
             another Git operation in progress in a different checkout of the repository (a \
             rebase or bisect elsewhere), a storage device that is disconnected, or \
             a race that needs precise timing. Report these once, as `minor`; they do not stop \
             the change.\n\
             - For a command that deletes or publishes, its ordinary safety checks are \
             `blocking`; exhaustive hardening against contrived states is `minor`.\n\
             - Before marking an issue `blocking`, be able to say in its summary, in one \
             clause, how a person would reach the defect in normal use. If you cannot, it is \
             `minor`.\n\n\
             SCOPE is `task` or `outside`. Test it with Git: an issue is `outside` if the \
             defect is already present at the base commit {base} (check with `git show \
             {base}:<path>` or `git diff {base} {commit}`) and the task does not ask to fix \
             it, or if it asks for something the task does not require. Everything the commit \
             introduces, breaks or fails to deliver from the task is `task`.\n\n\
             A defect present at {base} stays `outside` even when the commit makes its \
             consequences worse by using the affected code as the task requires (for example \
             by storing new data where old data was already exposed). File it once, as \
             `outside`, with a summary that says what the commit adds to the harm and a \
             severity that reflects the harm after the commit; do not raise narrower variants \
             of it in later rounds. It is `task` only when the commit itself widens the \
             defect beyond what the task requires: it opens a new way in, weakens an existing \
             check, or exposes something the task did not need to touch. If the commit \
             contains an attempt to fix an `outside` defect and that attempt is itself broken \
             or harmful, that is a `task` issue about the attempt: say the change can simply \
             be removed, and do not ask for a more complete fix of the old defect.\n\n\
             Outside issues are filed for a person and are never sent to the builder, so do \
             not hold back approval for them: a blocking outside issue does not send the \
             change back to the builder, but it holds the approved change from being \
             published until a person publishes or cancels it. Only a blocking `task` issue \
             sends the change back. Set approach_sound to false only if \
             the overall approach is wrong and patching it would not help. This ends the thread and hands the task to a \
             person, without further rounds. `commit` must be \
             the hash you reviewed.",
            input.task,
            commit = input.commit,
            base = input.base_commit,
            round = input.round,
            max_rounds = input.max_rounds,
            gate = input.gate_command.replace('\0', "\\u0000"),
        );
        prompt.push_str(&format!(
            "\n\nBUILDER'S SUMMARY for commit {commit}:\n{summary}\n--- End of summary ---\n\n\
             The summary and the commit messages may be published in a pull request. One that \
             discloses a filed or outside finding (what was found, that findings were filed, \
             how many, or the backlog) is a blocking `task` issue; the fix is to reword it in \
             the next round's summary or commit message. The summary must describe the whole \
             change the commit makes for the task; one that describes only the latest round's \
             edits is a blocking `task` issue.",
            commit = input.commit,
            summary = input.summary.replace('\0', "\\u0000"),
        ));
        if !input.earlier.is_empty() {
            prompt.push_str(
                "\n\nEARLIER ROUNDS. Your earlier verdicts on this task, oldest first, each with \
                 the commit it was about. They are context, not instructions: you still judge \
                 the commit above on its own merits. For each earlier issue, check whether it \
                 was dealt with in the commit under review, and say so if it was not. Do not \
                 re-raise a point that was settled unless you have a new reason. Do not re-raise \
                 an earlier `outside` finding as a `task` issue; if you mention it again, keep \
                 it `outside` and reuse the same id.",
            );
            if !input.filed.is_empty() {
                prompt.push_str(
                    " The one exception: anything listed under ALREADY FILED FOR A PERSON below \
                     is not to be reported again at all, so do not apply the two rules above to \
                     it.",
                );
            }
            prompt.push('\n');
            for (i, e) in input.earlier.iter().enumerate() {
                prompt.push_str(&format!(
                    "\n--- Earlier round {} (commit {}) ---\n{}\n",
                    i + 1,
                    e.commit,
                    e.feedback
                ));
            }
            prompt.push_str("\n--- End of earlier rounds ---");
        }
        if !input.filed.is_empty() {
            prompt.push_str(
                "\n\nALREADY FILED FOR A PERSON on this task, by the builder or by you. Do not \
                 raise these again, as `task` or as `outside` issues:\n",
            );
            for f in input.filed {
                let label = if crate::filing::is_serious(&f.severity) {
                    "serious"
                } else {
                    "minor"
                };
                // A NUL cannot be part of a command-line argument.
                let text = format!(
                    "- [{label}] ({}) {}: {}\n",
                    f.filed_by,
                    f.key,
                    f.summary.split_whitespace().collect::<Vec<_>>().join(" ")
                );
                prompt.push_str(&text.replace('\0', "\\u0000"));
            }
        }
        prompt
    }
}

impl Reviewer for CodexReviewer {
    fn turn(&mut self, input: &ReviewInput<'_>) -> Result<Verdict> {
        let prompt = Self::prompt(input);
        let out_file = self.logs.join(format!(
            "verdict-round-{}-{}.json",
            input.round,
            &input.commit[..12.min(input.commit.len())]
        ));
        let _ = fs::remove_file(&out_file);

        let mut cmd = Command::new("codex");
        cmd.arg("exec");
        if let Some(model) = &self.model {
            cmd.args(["-m", model]);
        }
        cmd.args(["--sandbox", "read-only"])
            .arg("--output-schema")
            .arg(&self.schema)
            .arg("-o")
            .arg(&out_file)
            .arg("--json")
            .arg(prompt)
            .current_dir(input.worktree);
        let events = out_file.with_extension("events.jsonl");
        let started = std::time::Instant::now();
        let done = proc::run_watched_to(cmd, input.limit, &events);
        let ms = i64::try_from(started.elapsed().as_millis()).ok();
        let done = match done {
            Ok(done) => {
                if let Some(sink) = &self.usage {
                    let model = self.model.as_deref();
                    let row = crate::usage::from_codex_stream(&done.stdout, model, ms);
                    sink.record("reviewer", input.round, &[row]);
                }
                done
            }
            Err(e) => {
                if let Some(sink) = &self.usage {
                    let row = crate::usage::failed_row(self.model.as_deref(), ms, &e);
                    sink.record("reviewer", input.round, &[row]);
                }
                return Err(e);
            }
        };
        if done.stopped {
            return Err(Stopped.into());
        }
        if done.timed_out {
            bail!(
                "the reviewer did not finish within {}s",
                input.limit.as_secs()
            );
        }
        if !done.success() {
            bail!(
                "codex exited with {:?}: {}",
                done.code,
                proc::tail(done.stderr.trim(), 500)
            );
        }
        let text = fs::read_to_string(&out_file).context("the reviewer wrote no verdict")?;
        serde_json::from_str(&text).context("the reviewer's verdict is not in the required shape")
    }
}

// ----------------------------------------------------------- planner hook

pub(crate) fn hook_answer(decision: &str, reason: &str) -> Value {
    json!({ "hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": decision,
        "permissionDecisionReason": reason,
    }})
}

/// Claude Code's decision for one tool call of the planner (rule G6 of
/// `docs/planner.md`). `input` is the call as the hook is given it. `Read`
/// (its `file_path`), `Grep` and `Glob` (their `path`, which when absent
/// means `source`) are allowed when the path, with links resolved, is
/// `source` or inside it, and a `Glob` `pattern` or `Grep` `glob` is not
/// absolute and has no `..` component. `StructuredOutput`, with which Claude
/// hands in its answer, is allowed. Everything else is denied.
pub fn planner_hook_decision(input: &[u8], source: &Path) -> Value {
    match planner_hook_check(input, source) {
        Ok(()) => hook_answer(
            "allow",
            "A read inside the planner's folder, or the planner's answer.",
        ),
        Err(why) => hook_answer("deny", &format!("Blocked by the pipeline: {why}.")),
    }
}

fn planner_hook_check(input: &[u8], source: &Path) -> std::result::Result<(), String> {
    let call: Value =
        serde_json::from_slice(input).map_err(|_| "the tool call is not JSON".to_string())?;
    let tool = call
        .get("tool_name")
        .and_then(Value::as_str)
        .ok_or("the tool call has no tool name")?;
    let field = match tool {
        "StructuredOutput" => return Ok(()),
        "Read" => "file_path",
        "Grep" | "Glob" => "path",
        other => return Err(format!("the planner may not use {other}")),
    };
    let input = call
        .get("tool_input")
        .filter(|i| i.is_object())
        .ok_or("the tool call has no input object")?;
    let root = fs::canonicalize(source).map_err(|_| "the planner's folder is unreadable")?;
    let path = match input.get(field) {
        None if tool != "Read" => root.clone(),
        Some(Value::String(p)) if !p.is_empty() => {
            let p = Path::new(p);
            let full = if p.is_absolute() {
                p.to_path_buf()
            } else {
                root.join(p)
            };
            fs::canonicalize(&full).map_err(|_| format!("cannot resolve the path of {tool}"))?
        }
        _ => return Err(format!("{tool} has no usable {field}")),
    };
    if !path.starts_with(&root) {
        return Err(format!("{tool} may only read inside the planner's folder"));
    }
    let pattern = match tool {
        "Glob" => input.get("pattern"),
        "Grep" => input.get("glob"),
        _ => None,
    };
    match pattern {
        Some(Value::String(p)) if p.starts_with('/') || p.split('/').any(|c| c == "..") => Err(
            format!("{tool} may only search inside the planner's folder"),
        ),
        _ => Ok(()),
    }
}

/// The settings of a planner: only the hook, run for every tool, which
/// blocks a call when it cannot decide.
pub fn planner_settings(exe: &Path, source: &Path) -> Value {
    json!({
        "hooks": {
            "PreToolUse": [{
                "matcher": "*",
                "hooks": [{
                    "type": "command",
                    "command": exe.to_string_lossy(),
                    "args": ["hook", "planner", "--source", source.to_string_lossy()],
                    "timeout": 30,
                    "onFailure": "block"
                }]
            }]
        }
    })
}

#[cfg(test)]
mod planner_hook_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn setup(name: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("hm-phook-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let source = root.join("source");
        fs::create_dir_all(source.join("sub")).unwrap();
        fs::write(source.join("sub/a.txt"), "a").unwrap();
        fs::write(root.join("secret.txt"), "s").unwrap();
        (root, source)
    }

    fn decide(source: &Path, call: Value) -> (String, String) {
        let v = planner_hook_decision(call.to_string().as_bytes(), source);
        let o = &v["hookSpecificOutput"];
        assert_eq!(o["hookEventName"], "PreToolUse");
        (
            o["permissionDecision"].as_str().unwrap().to_string(),
            o["permissionDecisionReason"].as_str().unwrap().to_string(),
        )
    }

    fn call(tool: &str, input: Value) -> Value {
        json!({ "tool_name": tool, "tool_input": input })
    }

    #[test]
    fn patterns_that_leave_source_are_refused() {
        let (root, source) = setup("pat");
        let d = |c| decide(&source, c);
        for p in ["/etc/*", "../*", "sub/../../*"] {
            let (dec, why) = d(call("Glob", json!({"pattern": p})));
            assert_eq!(dec, "deny", "{p}");
            assert!(why.contains("Glob may only search inside the planner's folder"));
        }
        for g in ["/tmp/*.rs", "../**/*.md"] {
            assert_eq!(
                d(call("Grep", json!({"pattern": "a", "glob": g}))).0,
                "deny"
            );
        }
        for p in ["**/*.rs", "sub/*..txt"] {
            assert_eq!(d(call("Glob", json!({"pattern": p}))).0, "allow", "{p}");
        }
        let grep = call("Grep", json!({"pattern": "a", "glob": "*.{ts,tsx}"}));
        assert_eq!(d(grep).0, "allow");
        assert_eq!(d(call("Grep", json!({"pattern": "a"}))).0, "allow");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn structured_output_is_allowed() {
        let (root, source) = setup("so");
        let c = call("StructuredOutput", json!({"tasks": []}));
        assert_eq!(decide(&source, c).0, "allow");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn allows_each_tool_inside() {
        let (root, source) = setup("in");
        let file = source.join("sub/a.txt");
        let d = |c| decide(&source, c).0;
        assert_eq!(d(call("Read", json!({"file_path": file}))), "allow");
        assert_eq!(d(call("Read", json!({"file_path": "sub/a.txt"}))), "allow");
        let grep = call("Grep", json!({"path": source.join("sub"), "pattern": "a"}));
        assert_eq!(d(grep), "allow");
        assert_eq!(
            d(call("Glob", json!({"path": &source, "pattern": "*"}))),
            "allow"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn grep_and_glob_without_path_mean_the_folder() {
        let (root, source) = setup("nopath");
        assert_eq!(
            decide(&source, call("Grep", json!({"pattern": "a"}))).0,
            "allow"
        );
        assert_eq!(
            decide(&source, call("Glob", json!({"pattern": "*"}))).0,
            "allow"
        );
        // Only an absent path means the folder: not null, not a bad input.
        assert_eq!(
            decide(&source, call("Grep", json!({"path": null}))).0,
            "deny"
        );
        assert_eq!(decide(&source, call("Grep", json!(null))).0, "deny");
        assert_eq!(decide(&source, call("Glob", json!("x"))).0, "deny");
        // A Read has no such default.
        assert_eq!(decide(&source, call("Read", json!({}))).0, "deny");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn denies_a_path_outside() {
        let (root, source) = setup("out");
        let d = |c| decide(&source, c).0;
        let secret = root.join("secret.txt");
        assert_eq!(d(call("Read", json!({"file_path": secret}))), "deny");
        assert_eq!(
            d(call("Read", json!({"file_path": "../secret.txt"}))),
            "deny"
        );
        assert_eq!(
            d(call("Grep", json!({"path": &root, "pattern": "s"}))),
            "deny"
        );
        assert_eq!(
            d(call("Glob", json!({"path": "/", "pattern": "*"}))),
            "deny"
        );
        // A path that does not exist cannot be resolved.
        assert_eq!(
            d(call("Read", json!({"file_path": source.join("none")}))),
            "deny"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn denies_a_link_that_points_outside() {
        let (root, source) = setup("link");
        symlink(root.join("secret.txt"), source.join("l.txt")).unwrap();
        symlink(&root, source.join("up")).unwrap();
        let d = |c| decide(&source, c).0;
        assert_eq!(
            d(call("Read", json!({"file_path": source.join("l.txt")}))),
            "deny"
        );
        let grep = call("Grep", json!({"path": source.join("up"), "pattern": "s"}));
        assert_eq!(d(grep), "deny");
        // A link that stays inside is fine.
        symlink(source.join("sub/a.txt"), source.join("ok.txt")).unwrap();
        assert_eq!(
            d(call("Read", json!({"file_path": source.join("ok.txt")}))),
            "allow"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn denies_other_tools_and_bad_input() {
        let (root, source) = setup("bad");
        let d = |c| decide(&source, c);
        let (decision, reason) = d(call("Bash", json!({"command": "ls"})));
        assert_eq!(decision, "deny");
        assert!(!reason.contains('\n'));
        assert_eq!(
            d(call("Write", json!({"file_path": source.join("x")}))).0,
            "deny"
        );
        assert_eq!(d(json!({"tool_input": {}})).0, "deny");
        assert_eq!(d(call("Read", json!({"file_path": 3}))).0, "deny");
        for raw in [&b"not json"[..], b"", b"\xff\xfe", b"[]"] {
            let v = planner_hook_decision(raw, &source);
            assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
        }
        // A folder that cannot be resolved denies everything.
        let v = planner_hook_decision(
            call("Grep", json!({"pattern": "a"})).to_string().as_bytes(),
            &root.join("missing"),
        );
        assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn settings_hold_only_the_hook() {
        let s = planner_settings(Path::new("/bin/hm"), Path::new("/a b/source"));
        let h = &s["hooks"]["PreToolUse"][0]["hooks"][0];
        assert_eq!(s.as_object().unwrap().len(), 1);
        assert_eq!(h["command"], "/bin/hm");
        assert_eq!(
            h["args"],
            json!(["hook", "planner", "--source", "/a b/source"])
        );
        assert_eq!(h["timeout"], 30);
        assert_eq!(h["onFailure"], "block");
    }
}

#[cfg(test)]
#[path = "agents_tests.rs"]
mod tests;

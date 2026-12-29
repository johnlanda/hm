//! The session's pre-tool hook (rule G20 of `docs/planner.md`): which tool
//! calls of the person's Claude Code session are allowed.
//!
//! This is not a shell parser. The characters refused in step 1 are the
//! whole rule, and a command they refuse is refused even if a shell would run
//! it harmlessly. It is written for Bash and zsh.

use std::path::Path;

use serde_json::Value;

use crate::agents::hook_answer;
use crate::git;

/// Words a shell treats as syntax when unquoted (Bash and zsh), and `-`,
/// which zsh takes as a modifier of the next word.
const RESERVED: &[&str] = &[
    "time",
    "if",
    "then",
    "else",
    "elif",
    "fi",
    "for",
    "while",
    "until",
    "do",
    "done",
    "case",
    "esac",
    "select",
    "function",
    "coproc",
    "in",
    "repeat",
    "foreach",
    "end",
    "nocorrect",
    "noglob",
    "-",
];

/// Characters that deny a command outside quotes.
const REFUSED: &str = ";&|<>()$`\\*?[]{}~#!=^\n\r";

#[derive(Clone, Copy)]
enum P {
    Repo,
    Run,
    PlanId,
    N,
    Any,
}

/// One part of a form: a fixed word or a placeholder.
enum T {
    L(&'static str),
    V(P),
}

use P::*;
use T::*;

struct Form {
    parts: &'static [T],
    flag: Option<&'static str>,
    /// Allowed in the window's chat, which only reads.
    read_only: bool,
}

/// The 15 rows of G20's table, without the executable.
const FORMS: &[Form] = &[
    Form {
        parts: &[L("plan"), L("--goal-text"), V(Any), L("--repo"), V(Repo)],
        flag: None,
        read_only: false,
    },
    Form {
        parts: &[L("plan"), L("check"), V(Any), L("--repo"), V(Repo)],
        flag: None,
        read_only: true,
    },
    Form {
        parts: &[L("plan"), L("import"), V(Any), L("--repo"), V(Repo)],
        flag: None,
        read_only: false,
    },
    Form {
        parts: &[
            L("plan"),
            L("render"),
            V(PlanId),
            V(Any),
            L("--repo"),
            V(Repo),
        ],
        flag: None,
        read_only: true,
    },
    Form {
        parts: &[L("plan"), L("preview"), V(PlanId), L("--repo"), V(Repo)],
        flag: None,
        read_only: true,
    },
    Form {
        parts: &[L("plan"), L("review"), V(PlanId), L("--repo"), V(Repo)],
        flag: None,
        read_only: false,
    },
    Form {
        parts: &[L("queue"), L("--repo"), V(Repo)],
        flag: Some("--json"),
        read_only: true,
    },
    Form {
        parts: &[L("work"), L("--repo"), V(Repo)],
        flag: Some("--watch"),
        read_only: false,
    },
    Form {
        parts: &[L("status"), L("--run-dir"), V(Run)],
        flag: None,
        read_only: true,
    },
    Form {
        parts: &[L("peek"), L("--run-dir"), V(Run)],
        flag: None,
        read_only: true,
    },
    Form {
        parts: &[L("notice"), L("--run-dir"), V(Run)],
        flag: None,
        read_only: false,
    },
    Form {
        parts: &[L("pr"), L("--run-dir"), V(Run), L("--dry-run")],
        flag: Some("--json"),
        read_only: false,
    },
    Form {
        parts: &[L("backlog"), L("list"), L("--repo"), V(Repo)],
        flag: None,
        read_only: true,
    },
    Form {
        parts: &[
            L("backlog"),
            L("show"),
            L("--repo"),
            V(Repo),
            L("--id"),
            V(N),
        ],
        flag: None,
        read_only: true,
    },
    Form {
        parts: &[
            L("backlog"),
            L("add"),
            L("--repo"),
            V(Repo),
            L("--severity"),
            V(Any),
            L("--title"),
            V(Any),
            L("--detail"),
            V(Any),
        ],
        flag: None,
        read_only: false,
    },
];

/// Claude Code's decision for one tool call of the session (rule G20).
pub fn pre_tool_decision(
    input: &[u8],
    dir: &Path,
    exe: &Path,
    run_root: Option<&Path>,
    allow: &[Vec<String>],
) -> Value {
    answer(check(input, dir, exe, run_root, allow, false))
}

/// The decision for the window's chat: only the read-only forms, no `session.allow`.
pub fn chat_pre_tool_decision(
    input: &[u8],
    dir: &Path,
    exe: &Path,
    run_root: Option<&Path>,
) -> Value {
    answer(check(input, dir, exe, run_root, &[], true))
}

fn answer(result: Result<(), String>) -> Value {
    match result {
        Ok(()) => hook_answer("allow", "A read, or a command on the session's list."),
        Err(why) => hook_answer("deny", &format!("Blocked by the pipeline: {why}.")),
    }
}

fn check(
    input: &[u8],
    dir: &Path,
    exe: &Path,
    run_root: Option<&Path>,
    allow: &[Vec<String>],
    chat: bool,
) -> Result<(), String> {
    let call: Value =
        serde_json::from_slice(input).map_err(|_| "the tool call is not JSON".to_string())?;
    let tool = call
        .get("tool_name")
        .and_then(Value::as_str)
        .ok_or("the tool call has no tool name")?;
    if !matches!(tool, "Read" | "Grep" | "Glob" | "Bash") {
        return Err("the session may not use this tool".into());
    }
    let input = call
        .get("tool_input")
        .filter(|i| i.is_object())
        .ok_or("the tool call has no input object")?;
    if tool != "Bash" {
        return Ok(());
    }
    let command = input
        .get("command")
        .and_then(Value::as_str)
        .ok_or("the Bash call has no command")?;
    let words = split_words(command)?;
    command_check(&words, dir, exe, run_root, allow, chat)
}

/// Step 1: one simple command's words, or why it is refused.
fn split_words(command: &str) -> Result<Vec<String>, String> {
    #[derive(PartialEq)]
    enum S {
        Plain,
        Single,
        Double,
    }
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut state = S::Plain;
    for c in command.chars() {
        match state {
            S::Plain => match c {
                ' ' | '\t' => {
                    if in_word {
                        words.push(std::mem::take(&mut cur));
                        in_word = false;
                    }
                }
                '\'' => {
                    state = S::Single;
                    in_word = true;
                }
                '"' => {
                    state = S::Double;
                    in_word = true;
                }
                c if REFUSED.contains(c) => {
                    return Err(format!("the command has the character {c:?}"));
                }
                c => {
                    cur.push(c);
                    in_word = true;
                }
            },
            S::Single => {
                if c == '\'' {
                    state = S::Plain;
                } else {
                    cur.push(c);
                }
            }
            S::Double => match c {
                '"' => state = S::Plain,
                '$' | '`' | '\\' | '!' => {
                    return Err(format!("the command has {c:?} inside double quotes"));
                }
                c => cur.push(c),
            },
        }
    }
    if state != S::Plain {
        return Err("the command ends inside quotes".into());
    }
    if in_word {
        words.push(cur);
    }
    if words.is_empty() {
        return Err("the command has no words".into());
    }
    Ok(words)
}

fn command_check(
    words: &[String],
    dir: &Path,
    exe: &Path,
    run_root: Option<&Path>,
    allow: &[Vec<String>],
    chat: bool,
) -> Result<(), String> {
    let first = words[0].as_str();
    if RESERVED.contains(&first) {
        return Err(format!("{first} is shell syntax"));
    }
    if FORMS
        .iter()
        .any(|f| (f.read_only || !chat) && form_matches(f, words, dir, exe, run_root))
    {
        return Ok(());
    }
    let is_hm = Path::new(first).file_name().is_some_and(|n| n == "hm");
    if exe.to_str() == Some(first) || is_hm {
        return Err("this is a command for a person, or is not in the session's list".into());
    }
    if allow.iter().any(|a| a.as_slice() == words) {
        Ok(())
    } else {
        Err("the command is not on the session's list".into())
    }
}

fn form_matches(
    form: &Form,
    words: &[String],
    dir: &Path,
    exe: &Path,
    run_root: Option<&Path>,
) -> bool {
    if exe.to_str().is_none() || exe.to_str() != words.first().map(String::as_str) {
        return false;
    }
    let mut rest = &words[1..];
    if let (Some(flag), Some(last)) = (form.flag, rest.last())
        && last == flag
        && rest.len() == form.parts.len() + 1
    {
        rest = &rest[..rest.len() - 1];
    }
    if rest.len() != form.parts.len() {
        return false;
    }
    form.parts.iter().zip(rest).all(|(part, word)| match part {
        L(s) => word == s,
        V(p) => !word.starts_with('-') && valid(*p, word, dir, run_root),
    })
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn valid(p: P, word: &str, dir: &Path, run_root: Option<&Path>) -> bool {
    match p {
        Any => true,
        N => digits(word),
        PlanId => word.strip_prefix('p').is_some_and(digits),
        Repo => {
            let path = Path::new(word);
            path.is_absolute()
                && match (git::common_dir(path), git::common_dir(dir)) {
                    (Ok(a), Ok(b)) => a == b,
                    _ => false,
                }
        }
        Run => {
            let path = Path::new(word);
            let (Some(root), true) = (run_root, path.is_absolute()) else {
                return false;
            };
            match (std::fs::canonicalize(path), std::fs::canonicalize(root)) {
                (Ok(run), Ok(root)) => run != root && run.starts_with(root),
                _ => false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use std::process::Command;

    struct Env {
        base: PathBuf,
        repo: PathBuf,
        other: PathBuf,
        root: PathBuf,
        run: PathBuf,
        exe: PathBuf,
    }

    fn git_in(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    fn env(name: &str) -> Env {
        let raw = std::env::temp_dir().join(format!("hm-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&raw);
        std::fs::create_dir_all(&raw).unwrap();
        let base = std::fs::canonicalize(raw).unwrap();
        let repo = base.join("repo");
        let other = base.join("other");
        let root = base.join("runs");
        let run = root.join("t1");
        for d in [&repo, &other, &run] {
            std::fs::create_dir_all(d).unwrap();
        }
        git_in(&repo, &["init", "-q"]);
        git_in(&other, &["init", "-q"]);
        let exe = base.join("hm");
        Env {
            base,
            repo,
            other,
            root,
            run,
            exe,
        }
    }

    fn bash(command: &str) -> Vec<u8> {
        json!({"tool_name": "Bash", "tool_input": {"command": command}})
            .to_string()
            .into_bytes()
    }

    fn allowed(e: &Env, input: &[u8], allow: &[Vec<String>]) -> bool {
        let v = pre_tool_decision(input, &e.repo, &e.exe, Some(&e.root), allow);
        v["hookSpecificOutput"]["permissionDecision"] == "allow"
    }

    fn ok(e: &Env, command: &str) -> bool {
        allowed(e, &bash(command), &[])
    }

    fn chat_allowed(e: &Env, input: &[u8]) -> bool {
        let v = chat_pre_tool_decision(input, &e.repo, &e.exe, Some(&e.root));
        v["hookSpecificOutput"]["permissionDecision"] == "allow"
    }

    #[test]
    fn chat_mode_allows_only_the_read_only_forms() {
        let e = env("chat");
        let (x, r, u) = (e.exe.display(), e.repo.display(), e.run.display());
        for c in [
            format!("{x} plan check f.yaml --repo {r}"),
            format!("{x} plan render p3 key --repo {r}"),
            format!("{x} plan preview p3 --repo {r}"),
            format!("{x} queue --repo {r}"),
            format!("{x} queue --repo {r} --json"),
            format!("{x} status --run-dir {u}"),
            format!("{x} peek --run-dir {u}"),
            format!("{x} backlog list --repo {r}"),
            format!("{x} backlog show --repo {r} --id 12"),
        ] {
            assert!(chat_allowed(&e, &bash(&c)), "{c}");
        }
        for c in [
            format!("{x} work --repo {r}"),
            format!("{x} plan --goal-text 'a goal' --repo {r}"),
            format!("{x} plan import f.yaml --repo {r}"),
            format!("{x} plan review p3 --repo {r}"),
            format!("{x} notice --run-dir {u}"),
            format!("{x} pr --run-dir {u} --dry-run"),
            format!("{x} backlog add --repo {r} --severity minor --title 't' --detail ''"),
            "cargo test".to_string(),
        ] {
            assert!(!chat_allowed(&e, &bash(&c)), "{c}");
        }
        let allow = vec![vec!["cargo".to_string(), "test".to_string()]];
        assert!(allowed(&e, &bash("cargo test"), &allow));
        for tool in ["Read", "Grep", "Glob"] {
            let i = json!({"tool_name": tool, "tool_input": {}}).to_string();
            assert!(chat_allowed(&e, i.as_bytes()), "{tool}");
        }
        let w = json!({"tool_name": "Write", "tool_input": {}}).to_string();
        assert!(!chat_allowed(&e, w.as_bytes()));
    }

    #[test]
    fn every_table_form_is_allowed() {
        let e = env("forms");
        let (x, r, u) = (e.exe.display(), e.repo.display(), e.run.display());
        let cmds = [
            format!("{x} plan --goal-text 'a goal' --repo {r}"),
            format!("{x} plan check f.yaml --repo {r}"),
            format!("{x} plan import f.yaml --repo {r}"),
            format!("{x} plan render p3 key --repo {r}"),
            format!("{x} plan preview p3 --repo {r}"),
            format!("{x} plan review p3 --repo {r}"),
            format!("{x} queue --repo {r}"),
            format!("{x} queue --repo {r} --json"),
            format!("{x} work --repo {r}"),
            format!("{x} work --repo {r} --watch"),
            format!("{x} status --run-dir {u}"),
            format!("{x} peek --run-dir {u}"),
            format!("{x} notice --run-dir {u}"),
            format!("{x} pr --run-dir {u} --dry-run"),
            format!("{x} pr --run-dir {u} --dry-run --json"),
            format!("{x} backlog list --repo {r}"),
            format!("{x} backlog show --repo {r} --id 12"),
            format!("{x} backlog add --repo {r} --severity minor --title 't t' --detail ''"),
        ];
        for c in &cmds {
            assert!(ok(&e, c), "{c}");
        }
        for tool in ["Read", "Grep", "Glob"] {
            let i = json!({"tool_name": tool, "tool_input": {}}).to_string();
            assert!(allowed(&e, i.as_bytes(), &[]), "{tool}");
        }
        for tool in ["Write", "Edit", "Mystery"] {
            let i = json!({"tool_name": tool, "tool_input": {}}).to_string();
            assert!(!allowed(&e, i.as_bytes(), &[]), "{tool}");
        }
        for bad in [
            "",
            "nope",
            "{}",
            r#"{"tool_name":"Bash"}"#,
            r#"{"tool_name":"Bash","tool_input":{"command":1}}"#,
        ] {
            assert!(!allowed(&e, bad.as_bytes(), &[]), "{bad}");
        }
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn person_only_commands_and_bad_forms_are_denied() {
        let e = env("deny");
        let (x, r, u) = (e.exe.display(), e.repo.display(), e.run.display());
        let o = e.other.display();
        let cmds = [
            format!("hm queue --repo {r}"),
            format!("{x} plan approve p1"),
            format!("{x} plan dismiss p1 --repo {r}"),
            format!("{x} plan amend p1 a --approve"),
            format!("{x} cancel p1 a"),
            format!("{x} stop p1 a"),
            format!("{x} continue p1 a"),
            format!("{x} hold"),
            format!("{x} release"),
            format!("{x} clean --run-dir {u}"),
            format!("{x} pr --run-dir {u}"),
            format!("{x} pr --run-dir {u} --json"),
            format!("{x} queue --repo {o}"),
            format!("{x} queue --repo ."),
            format!("{x} queue --repo {r} extra"),
            format!("{x} queue --json --repo {r}"),
            format!("{x} plan preview x3 --repo {r}"),
            format!("{x} plan review p3 --repo {r} --extra"),
            format!("{x} backlog show --repo {r} --id 1a"),
            format!("{x} plan check -f --repo {r}"),
        ];
        for c in &cmds {
            assert!(!ok(&e, c), "{c}");
        }
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn shell_syntax_is_denied_outside_single_quotes() {
        let e = env("syntax");
        let (x, r) = (e.exe.display(), e.repo.display());
        // The text sits in an otherwise valid --goal-text, so only the
        // scanner can deny it.
        assert!(ok(&e, &format!("{x} plan --goal-text plain --repo {r}")));
        for text in [
            "a;b", "a&&b", "a|b", "$(id)", "`id`", "$HOME", "a>out", "a<in", "*", "'open",
            "\"$x\"", "\"a\\b\"", "\"!\"", "a\nb",
        ] {
            let c = format!("{x} plan --goal-text {text} --repo {r}");
            assert!(!ok(&e, &c), "{text:?}");
        }
        assert!(!ok(&e, &format!("{x} queue --repo {r}; rm x")));
        // A tool call without an input object is denied, whatever the tool.
        for i in [
            r#"{"tool_name":"Read"}"#,
            r#"{"tool_name":"Grep","tool_input":"x"}"#,
            r#"{"tool_name":"Glob","tool_input":null}"#,
        ] {
            assert!(!allowed(&e, i.as_bytes(), &[]), "{i}");
        }
        let v = pre_tool_decision(
            br#"{"tool_name":"A\nB","tool_input":{}}"#,
            &e.repo,
            &e.exe,
            None,
            &[],
        );
        let reason = v["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap();
        assert!(!reason.contains('\n'));
        let goal = format!("{x} plan --goal-text 'a; $x\nb' --repo {r}");
        assert!(ok(&e, &goal));
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn run_must_be_strictly_inside_the_run_root() {
        let e = env("run");
        let x = e.exe.display();
        let beside = e.base.join("beside");
        std::fs::create_dir_all(&beside).unwrap();
        let link = e.root.join("escape");
        std::os::unix::fs::symlink(&beside, &link).unwrap();
        for p in [e.root.clone(), beside, link, e.root.join("missing")] {
            assert!(!ok(&e, &format!("{x} status --run-dir {}", p.display())));
        }
        assert!(!ok(&e, &format!("{x} status --run-dir t1")));
        let i = bash(&format!("{x} status --run-dir {}", e.run.display()));
        let v = pre_tool_decision(&i, &e.repo, &e.exe, None, &[]);
        assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn peek_is_allowed_only_without_follow_and_inside_the_run_root() {
        let e = env("peek");
        let (x, u) = (e.exe.display(), e.run.display());
        assert!(ok(&e, &format!("{x} peek --run-dir {u}")));
        assert!(!ok(&e, &format!("{x} peek --run-dir {u} --follow")));
        assert!(!ok(&e, &format!("{x} peek --run-dir t1")));
        let outside = e.base.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        assert!(!ok(
            &e,
            &format!("{x} peek --run-dir {}", outside.display())
        ));
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn the_allow_list_applies_to_other_programs_only() {
        let e = env("allow");
        let w = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let x = e.exe.display().to_string();
        let allow = vec![
            w(&["cargo", "test"]),
            w(&[&x, "plan", "approve", "p1"]),
            w(&["hm", "plan", "approve", "p1"]),
            w(&["time", "cargo", "test"]),
            w(&["-", "ls"]),
        ];
        assert!(allowed(&e, &bash("cargo test"), &allow));
        assert!(!allowed(&e, &bash("cargo test -q"), &allow));
        assert!(!allowed(&e, &bash(&format!("{x} plan approve p1")), &allow));
        assert!(!allowed(&e, &bash("hm plan approve p1"), &allow));
        assert!(!allowed(&e, &bash("/usr/bin/hm plan approve p1"), &allow));
        assert!(!allowed(&e, &bash("time cargo test"), &allow));
        assert!(!allowed(&e, &bash("- ls"), &allow));
        let _ = std::fs::remove_dir_all(&e.base);
    }
}

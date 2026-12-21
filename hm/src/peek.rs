//! `hm peek`: a thread's builder and reviewer turns as a plain transcript.
//!
//! Read-only: the run database is opened as `hm queue` opens it, never with
//! `Store::open`, which writes the schema. The rows of one reading come from
//! one read transaction. The `-shm` and `-wal` files SQLite keeps beside a
//! database in WAL mode may be created by a reader; nothing else is written.

use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, params};
use serde_json::Value;

use crate::engine::Verdict;
use crate::steps::steps;
use crate::{git, proc};

const NOT_RECORDED: &str = "  (not recorded)\n";
const POLL: Duration = Duration::from_secs(1);
const GIT_LIMIT: Duration = Duration::from_secs(60);

/// What the `threads` row says, as far as the last line needs.
struct ThreadRow {
    phase: String,
    round: i64,
    holder: String,
    builder: String,
    reviewer: String,
    approved_commit: Option<String>,
    outstanding: Option<i64>,
    commit: Option<String>,
}

struct Event {
    at: i64,
    kind: String,
    data: Value,
}

struct Finding {
    key: String,
    summary: String,
    severity: String,
    commit: String,
}

/// The thread's transcript, ending with a newline.
pub fn transcript(run_dir: &Path) -> Result<String> {
    let t = read_parts(run_dir)?;
    let steps: String = t.steps.iter().flatten().map(|s| format!("{s}\n")).collect();
    Ok(format!(
        "{}{}{}{steps}",
        t.heading,
        t.blocks.concat(),
        t.state
    ))
}

/// The transcript in pieces: each block is the text `hm peek` prints for one
/// turn or gate result, and `state` is the last line.
pub(crate) struct Parts {
    pub(crate) heading: String,
    pub(crate) blocks: Vec<String>,
    pub(crate) state: String,
    pub(crate) steps: Option<Vec<String>>,
    pub(crate) steps_file: Option<PathBuf>,
}

/// The parts of whatever kind of folder `run_dir` is: a plan review, a
/// planner run or a thread.
fn read_parts(run_dir: &Path) -> Result<Parts> {
    if crate::peek_plan::is_acceptance(run_dir) {
        crate::peek_plan::acceptance(run_dir)
    } else if crate::peek_plan::is_review(run_dir) {
        crate::peek_plan::review(run_dir)
    } else if crate::peek_plan::is_planner_run(run_dir) {
        crate::peek_plan::planner_run(run_dir)
    } else {
        parts(run_dir)
    }
}

fn events_file(t: &ThreadRow, state: &str) -> Option<String> {
    let id = t.outstanding?;
    if state.starts_with("now: builder working") {
        Some(format!("logs/builder-message-{id}.events.jsonl"))
    } else if state.starts_with("now: reviewer working") {
        let sha = short(t.commit.as_deref()?);
        Some(format!("logs/verdict-round-{}-{sha}.events.jsonl", t.round))
    } else {
        None
    }
}

fn parts(run_dir: &Path) -> Result<Parts> {
    let text = std::fs::read_to_string(run_dir.join("run.json"))
        .with_context(|| format!("{} is not a run folder", run_dir.display()))?;
    let run: Value = serde_json::from_str(&text).context("run.json")?;
    let field = |name: &str| -> Result<&str> {
        run.get(name)
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("run.json has no {name}"))
    };
    let (id, task, repo) = (field("id")?, field("task")?, field("repo")?);
    let first_prev = match run.get("from_commit").and_then(Value::as_str) {
        Some(c) => c,
        None => field("base_commit")?,
    };

    let db = run_dir.join("run.db");
    let conn =
        crate::queue::open_run_db(&db).with_context(|| format!("cannot open {}", db.display()))?;
    let (thread, events, findings) = read(&conn, id)?;

    let first_line = task.lines().next().unwrap_or("");
    let title = first_line.strip_prefix("# ").unwrap_or(first_line);
    let heading = format!("thread {}: {}\n\n", esc(id), esc(title));
    let mut blocks = Vec::new();

    let mut passed = 0i64;
    let mut prev = first_prev.to_string();
    for e in &events {
        let mut out = String::new();
        let commit = e.data.get("commit").and_then(Value::as_str).unwrap_or("");
        let kind = e.data.get("kind").and_then(Value::as_str).unwrap_or("");
        let body = e.data.get("body").and_then(Value::as_str).unwrap_or("");
        let when = format_time(e.at);
        match (e.kind.as_str(), kind) {
            ("gate_passed" | "gate_failed", _) => {
                let word = if e.kind == "gate_passed" {
                    "passed"
                } else {
                    "failed"
                };
                let _ = write!(
                    out,
                    "[{when}] gate, round {}: {word} on {}\n\n",
                    passed + 1,
                    short(commit)
                );
                if e.kind == "gate_passed" {
                    passed += 1;
                }
            }
            ("reply_accepted", "review.request") => {
                let _ = writeln!(out, "[{when}] builder, round {}:", passed + 1);
                let summary = if body.is_empty() {
                    e.data
                        .get("in_reply_to")
                        .and_then(Value::as_i64)
                        .and_then(|m| logged_summary(run_dir, m))
                } else {
                    Some(body.to_string())
                };
                match summary.filter(|s| !s.trim().is_empty()) {
                    Some(s) => indent(&mut out, &s),
                    None => out.push_str(NOT_RECORDED),
                }
                let _ = writeln!(out, "  files: {}", files(repo, &prev, commit));
                for f in findings.iter().filter(|f| f.commit == commit) {
                    let _ = writeln!(
                        out,
                        "  noted: [{}] {}: {}",
                        esc(&f.severity),
                        esc(&f.key),
                        one_line(&f.summary)
                    );
                }
                out.push('\n');
                prev = commit.to_string();
            }
            ("reply_accepted", "review.feedback" | "review.approved" | "review.unsound") => {
                let word = kind.strip_prefix("review.").unwrap_or(kind);
                let _ = writeln!(out, "[{when}] reviewer, round {passed}: {word}");
                match verdict(run_dir, body, passed, commit) {
                    Some(v) => {
                        indent(&mut out, &v.summary);
                        let sound = if v.approach_sound { "yes" } else { "no" };
                        let _ = writeln!(out, "  approach sound: {sound}");
                        for i in &v.issues {
                            let _ = writeln!(
                                out,
                                "  - [{}, {}] {}: {}",
                                esc(&i.severity),
                                esc(&i.scope),
                                esc(&i.id),
                                one_line(&i.summary)
                            );
                        }
                    }
                    None => out.push_str(NOT_RECORDED),
                }
                out.push('\n');
            }
            _ => {}
        }
        if !out.is_empty() {
            blocks.push(out);
        }
    }

    let state = format!("{}\n", state_line(&thread, &events));
    let worktree = run.get("worktree").and_then(Value::as_str).unwrap_or("");
    let steps_file = events_file(&thread, &state).map(|f| run_dir.join(f));
    let steps = steps_file
        .as_ref()
        .and_then(|f| std::fs::read(f).ok())
        .map(|bytes| steps(&bytes, Some(Path::new(worktree))));
    Ok(Parts {
        heading,
        blocks,
        state,
        steps,
        steps_file,
    })
}

/// Print the transcript, then each new block, changed state line and step line, polling
/// once a second, until a state line that starts with `ended:` is printed.
/// The first read failing is an error; a later one is retried at the next poll.
pub fn follow(run_dir: &Path, out: &mut impl Write) -> Result<()> {
    follow_with(|| read_parts(run_dir), out)
}

fn follow_with(read: impl Fn() -> Result<Parts>, out: &mut impl Write) -> Result<()> {
    let mut now = read()?;
    out.write_all(now.heading.as_bytes())?;
    let mut printed = 0;
    let mut last = String::new();
    let (mut shown, mut file) = (0, None);
    loop {
        let mut wrote = false;
        for block in &now.blocks[printed..] {
            out.write_all(block.as_bytes())?;
            wrote = true;
        }
        printed = now.blocks.len();
        if now.state != last {
            out.write_all(now.state.as_bytes())?;
            wrote = true;
            last = now.state.clone();
        }
        if now.steps_file != file {
            shown = 0;
            file = now.steps_file.clone();
        }
        if let Some(list) = &now.steps {
            for line in &list[if list.len() < shown { 0 } else { shown }..] {
                writeln!(out, "{line}")?;
                wrote = true;
            }
            shown = list.len();
        }
        if wrote {
            out.flush()?;
        }
        if last.starts_with("ended:") {
            return Ok(());
        }
        now = loop {
            std::thread::sleep(POLL);
            if let Ok(p) = read() {
                break p;
            }
        };
    }
}

/// The thread row, its events and the builder's findings, in one read
/// transaction so they are one snapshot.
fn read(conn: &Connection, id: &str) -> Result<(ThreadRow, Vec<Event>, Vec<Finding>)> {
    let tx = conn.unchecked_transaction()?;
    let thread = tx
        .query_row(
            "SELECT t.phase, t.round, t.holder, t.builder, t.reviewer, t.approved_commit, \
             t.outstanding, m.commit_sha \
             FROM threads t LEFT JOIN messages m ON m.id = t.outstanding WHERE t.id = ?1",
            params![id],
            |r| {
                Ok(ThreadRow {
                    phase: r.get(0)?,
                    round: r.get(1)?,
                    holder: r.get(2)?,
                    builder: r.get(3)?,
                    reviewer: r.get(4)?,
                    approved_commit: r.get(5)?,
                    outstanding: r.get(6)?,
                    commit: r.get(7)?,
                })
            },
        )
        .with_context(|| format!("no thread {id} in run.db"))?;
    let events = tx
        .prepare("SELECT at, kind, data FROM events WHERE thread_id = ?1 ORDER BY id")?
        .query_map(params![id], |r| {
            let data: String = r.get(2)?;
            Ok(Event {
                at: r.get(0)?,
                kind: r.get(1)?,
                data: serde_json::from_str(&data).unwrap_or(Value::Null),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let findings = tx
        .prepare(
            "SELECT key, summary, severity, commit_sha FROM findings \
             WHERE thread_id = ?1 AND filed_by = 'builder' ORDER BY id",
        )?
        .query_map(params![id], |r| {
            Ok(Finding {
                key: r.get(0)?,
                summary: r.get(1)?,
                severity: r.get(2)?,
                commit: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    tx.commit()?;
    Ok((thread, events, findings))
}

fn state_line(t: &ThreadRow, events: &[Event]) -> String {
    match t.phase.as_str() {
        "gating" => format!("now: gate running on round {}", t.round + 1),
        "approved" => format!(
            "ended: approved at {}",
            short(t.approved_commit.as_deref().unwrap_or(""))
        ),
        "stalled" => {
            let reason = events
                .iter()
                .rev()
                .find(|e| e.kind == "thread_finished")
                .and_then(|e| e.data.get("reason").and_then(Value::as_str))
                .unwrap_or("unknown");
            format!("ended: stalled ({reason})")
        }
        _ if t.holder == t.reviewer && t.holder != t.builder => {
            format!("now: reviewer working on round {}", t.round)
        }
        _ => format!("now: builder working on round {}", t.round + 1),
    }
}

/// The builder's summary from the log of the turn that answered `message`.
fn logged_summary(run_dir: &Path, message: i64) -> Option<String> {
    let text =
        std::fs::read_to_string(run_dir.join(format!("logs/builder-message-{message}.json")))
            .ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v.pointer("/structured_output/summary")?
        .as_str()
        .map(str::to_string)
}

/// The verdict in the reply's body, else the one the reviewer's log holds.
fn verdict(run_dir: &Path, body: &str, round: i64, commit: &str) -> Option<Verdict> {
    serde_json::from_str(body).ok().or_else(|| {
        let file = format!("logs/verdict-round-{round}-{}.json", short(commit));
        let text = std::fs::read_to_string(run_dir.join(file)).ok()?;
        serde_json::from_str(&text).ok()
    })
}

/// The files that changed between two commits, as the `files:` line shows.
fn files(repo: &str, prev: &str, commit: &str) -> String {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(["diff", "--name-only", "-z", prev, commit, "--"]);
    git::clear_repo_env(&mut cmd);
    match proc::run(cmd, GIT_LIMIT) {
        Ok(done) if done.success() => {
            let names: Vec<&str> = done.stdout.split('\0').filter(|n| !n.is_empty()).collect();
            if names.is_empty() {
                "none".to_string()
            } else {
                names.iter().map(|n| esc(n)).collect::<Vec<_>>().join(", ")
            }
        }
        _ => "(not recorded)".to_string(),
    }
}

/// The first 12 characters of a commit name.
fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// Control characters (escape sequences, tabs, stray carriage returns) shown
/// as `\u{..}`, so that recorded text cannot reach the terminal as commands.
pub(crate) fn esc(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_unicode().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// The text on one line: each line break (`\r\n`, `\n` or `\r`) becomes one
/// space, and everything else, adjacent spaces included, is kept.
pub(crate) fn one_line(text: &str) -> String {
    esc(&text.replace("\r\n", " ").replace(['\n', '\r'], " "))
}

fn indent(out: &mut String, text: &str) {
    for line in text.trim_end().lines() {
        let _ = writeln!(out, "  {}", esc(line));
    }
}

/// `YYYY-MM-DD HH:MM:SSZ` for seconds since the Unix epoch, in UTC.
pub(crate) fn format_time(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Days since 1970-01-01 to a civil date (proleptic Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::{esc, format_time, one_line};

    #[test]
    fn line_breaks_become_spaces_and_controls_are_escaped() {
        assert_eq!(one_line("a  b\nc\r\nd\re"), "a  b c d e");
        assert_eq!(one_line("x\u{1b}[31my"), "x\\u{1b}[31my");
        assert_eq!(esc("a\tb"), "a\\u{9}b");
    }

    #[test]
    fn civil_dates() {
        assert_eq!(format_time(0), "1970-01-01 00:00:00Z");
        assert_eq!(format_time(951_782_400 + 86_399), "2000-02-29 23:59:59Z");
        assert_eq!(format_time(1_782_000_000), "2026-06-21 00:00:00Z");
        assert_eq!(format_time(-1), "1969-12-31 23:59:59Z");
    }
}

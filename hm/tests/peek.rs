//! `hm peek` through the binary: the transcript of a thread, read only.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::{Harness, TID, TempDir, approval, feedback, request};
use hm::model::{NewFinding, Reply};
use serde_json::json;

/// 1970-01-01 01:00:00Z; the harness's deadline is at second 10 000.
const T: i64 = 3_600;

fn write_run_json(dir: &Path, repo: &str, base: &str) {
    let run = json!({
        "id": TID,
        "task": "# Implement the thing.\n\nMore detail.",
        "repo": repo,
        "base_commit": base,
    });
    std::fs::write(dir.join("run.json"), run.to_string()).unwrap();
}

fn peek(dir: &Path) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["peek", "--run-dir"])
        .arg(dir)
        .output()
        .unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn transcript(h: &Harness) -> String {
    write_run_json(h.dir(), "/nonexistent/repo", "base0");
    let (code, out, err) = peek(h.dir());
    assert_eq!(code, 0, "{err}");
    assert_eq!(err, "");
    out
}

fn with_body(mut r: Reply, body: &str) -> Reply {
    r.body = body.to_string();
    r
}

fn verdict(commit: &str, sound: bool, issues: serde_json::Value, summary: &str) -> String {
    json!({
        "verdict": "feedback",
        "commit": commit,
        "approach_sound": sound,
        "issues": issues,
        "summary": summary,
    })
    .to_string()
}

/// Builder asks for review of `c1`, the gate passes, the reviewer says
/// `feedback`; the builder answers with `c2` and the gate passes.
fn two_rounds(h: &mut Harness) -> i64 {
    h.now = T;
    let g = h.claim(h.task);
    h.accept(with_body(request("b1", h.task, g, "c1"), "first try"));
    h.now = T + 10;
    assert_eq!(h.gate(1, true), Ok(()));
    h.now = T + 20;
    let rr = h.outstanding().id;
    let g = h.claim(rr);
    let body = verdict(
        "c1",
        true,
        json!([{"id": "i1", "severity": "blocking", "summary": "Fix\nit now", "scope": "task"}]),
        "Needs work.",
    );
    h.accept(with_body(feedback("rev1", rr, g, "c1"), &body));
    h.now = T + 30;
    let fb = h.outstanding().id;
    let g = h.claim(fb);
    h.accept(with_body(request("b1", fb, g, "c2"), "second\ntry"));
    h.now = T + 40;
    assert_eq!(h.gate(2, true), Ok(()));
    h.now = T + 50;
    h.outstanding().id
}

const ROUND_ONE: &str = "\
thread t1: Implement the thing.

[1970-01-01 01:00:00Z] builder, round 1:
  first try
  files: (not recorded)

[1970-01-01 01:00:10Z] gate, round 1: passed on c1

[1970-01-01 01:00:20Z] reviewer, round 1: feedback
  Needs work.
  approach sound: yes
  - [blocking, task] i1: Fix it now

[1970-01-01 01:00:30Z] builder, round 2:
  second
  try
  files: (not recorded)

[1970-01-01 01:00:40Z] gate, round 2: passed on c2

";

#[test]
fn approved_after_two_rounds() {
    let mut h = Harness::new();
    let rr = two_rounds(&mut h);
    let g = h.claim(rr);
    let body = verdict(
        "c2",
        true,
        json!([{"id": "n1", "severity": "minor", "summary": "Rename.", "scope": "outside"}]),
        "Good.",
    );
    h.accept(with_body(approval("rev1", rr, g, "c2"), &body));
    let want = format!(
        "{ROUND_ONE}[1970-01-01 01:00:50Z] reviewer, round 2: approved
  Good.
  approach sound: yes
  - [minor, outside] n1: Rename.

ended: approved at c2
"
    );
    assert_eq!(transcript(&h), want);
}

#[test]
fn stalled_with_review_issues_after_max_rounds() {
    let mut h = Harness::new();
    let rr = two_rounds(&mut h);
    let g = h.claim(rr);
    let body = verdict(
        "c2",
        false,
        json!([{"id": "i2", "severity": "blocking", "summary": "Still wrong.", "scope": "task"}]),
        "Unsound.",
    );
    h.accept(with_body(feedback("rev1", rr, g, "c2"), &body));
    let want = format!(
        "{ROUND_ONE}[1970-01-01 01:00:50Z] reviewer, round 2: feedback
  Unsound.
  approach sound: no
  - [blocking, task] i2: Still wrong.

ended: stalled (review_issues)
"
    );
    assert_eq!(transcript(&h), want);
}

#[test]
fn one_gate_failure_then_a_pass() {
    let mut h = Harness::new();
    h.now = T;
    let g = h.claim(h.task);
    h.accept(with_body(request("b1", h.task, g, "c1"), "one"));
    h.now = T + 5;
    assert_eq!(h.gate(1, false), Ok(()));
    h.now = T + 10;
    let fb = h.outstanding().id;
    let g = h.claim(fb);
    h.accept(with_body(request("b1", fb, g, "c2"), "two"));
    h.now = T + 15;
    assert_eq!(h.gate(2, true), Ok(()));
    let want = "\
thread t1: Implement the thing.

[1970-01-01 01:00:00Z] builder, round 1:
  one
  files: (not recorded)

[1970-01-01 01:00:05Z] gate, round 1: failed on c1

[1970-01-01 01:00:10Z] builder, round 1:
  two
  files: (not recorded)

[1970-01-01 01:00:15Z] gate, round 1: passed on c2

now: reviewer working on round 1
";
    assert_eq!(transcript(&h), want);
}

#[test]
fn a_thread_that_has_not_ended() {
    // Open, held by the builder (round 1 is answered).
    let mut h = Harness::new();
    h.now = T;
    h.first_feedback();
    let out = transcript(&h);
    assert!(
        out.ends_with("\n\nnow: builder working on round 2\n"),
        "{out}"
    );
    assert!(out.contains("reviewer, round 1: feedback\n  (not recorded)\n\n"));

    // Gating, held by the gate.
    let mut h = Harness::new();
    h.now = T;
    h.gating();
    let want = "\
thread t1: Implement the thing.

[1970-01-01 01:00:00Z] builder, round 1:
  review.request for c1
  files: (not recorded)

now: gate running on round 1
";
    assert_eq!(transcript(&h), want);

    // Open, held by the reviewer.
    let mut h = Harness::new();
    h.now = T;
    h.first_request();
    let want = "\
thread t1: Implement the thing.

[1970-01-01 01:00:00Z] builder, round 1:
  review.request for c1
  files: (not recorded)

[1970-01-01 01:00:00Z] gate, round 1: passed on c1

now: reviewer working on round 1
";
    assert_eq!(transcript(&h), want);
}

fn write_events(h: &Harness, name: &str) {
    let item = json!({"type": "agent_message", "text": "Looking."});
    let line = json!({"type": "item.completed", "item": item});
    std::fs::create_dir_all(h.dir().join("logs")).unwrap();
    std::fs::write(h.dir().join("logs").join(name), format!("{line}\n")).unwrap();
}

#[test]
fn step_lines_follow_the_state_line_of_the_turn_in_progress() {
    let mut h = Harness::new();
    h.now = T;
    let (_, fb) = h.first_feedback();
    let before = transcript(&h);
    write_events(&h, &format!("builder-message-{fb}.events.jsonl"));
    assert_eq!(transcript(&h), format!("{before}  said: Looking.\n"));

    let g = h.claim(fb);
    h.accept(request("b1", fb, g, "c2"));
    assert_eq!(h.gate(2, true), Ok(()));
    let out = transcript(&h);
    assert!(out.ends_with("now: reviewer working on round 2\n"), "{out}");

    let mut h = Harness::new();
    h.now = T;
    h.first_request();
    let before = transcript(&h);
    write_events(&h, "verdict-round-1-c1.events.jsonl");
    assert_eq!(transcript(&h), format!("{before}  said: Looking.\n"));
}

#[test]
fn a_reviewer_body_that_is_not_json_is_not_recorded() {
    let mut h = Harness::new();
    h.now = T;
    h.first_feedback();
    let want = "\
thread t1: Implement the thing.

[1970-01-01 01:00:00Z] builder, round 1:
  review.request for c1
  files: (not recorded)

[1970-01-01 01:00:00Z] gate, round 1: passed on c1

[1970-01-01 01:00:00Z] reviewer, round 1: feedback
  (not recorded)

now: builder working on round 2
";
    assert_eq!(transcript(&h), want);
}

#[test]
fn an_empty_builder_body_is_read_from_the_log() {
    let mut h = Harness::new();
    h.now = T;
    let task = h.task;
    let g = h.claim(task);
    let finding = NewFinding {
        key: "f1".into(),
        summary: "Left\nalone: a  b.".into(),
        severity: "minor".into(),
        filed_by: "builder".into(),
    };
    let r = with_body(request("b1", task, g, "c1"), "");
    assert_eq!(
        h.store
            .submit_with_findings(TID, &r, h.now, true, &[finding])
            .unwrap(),
        Ok(())
    );
    h.now = T + 1;
    assert_eq!(h.gate(1, true), Ok(()));
    let rr = h.outstanding().id;
    let g = h.claim(rr);
    h.accept(feedback("rev1", rr, g, "c1"));
    let logs = h.dir().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let log = json!({"structured_output": {"summary": "From the log.\nSecond line."}});
    std::fs::write(
        logs.join(format!("builder-message-{task}.json")),
        log.to_string(),
    )
    .unwrap();
    // The reviewer's body is not JSON; its log holds the verdict.
    std::fs::write(
        logs.join("verdict-round-1-c1.json"),
        verdict("c1", true, json!([]), "From the reviewer log."),
    )
    .unwrap();
    let want = "\
thread t1: Implement the thing.

[1970-01-01 01:00:00Z] builder, round 1:
  From the log.
  Second line.
  files: (not recorded)
  noted: [minor] f1: Left alone: a  b.

[1970-01-01 01:00:01Z] gate, round 1: passed on c1

[1970-01-01 01:00:01Z] reviewer, round 1: feedback
  From the reviewer log.
  approach sound: yes

now: builder working on round 2
";
    assert_eq!(transcript(&h), want);
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// Every file under `dir` with its contents, without SQLite's own side files.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_string();
            if path.is_dir() {
                walk(root, &path, out);
            } else if name != "run.db-shm" && name != "run.db-wal" {
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

#[test]
fn files_come_from_git_and_the_run_folder_is_unchanged() {
    let mut h = Harness::new();
    let scratch = TempDir::new("peek-repo");
    let (repo, worktree, base) = common::thread_repo(&scratch.0);
    std::fs::create_dir_all(worktree.join("sub")).unwrap();
    std::fs::write(worktree.join("a.txt"), "a").unwrap();
    std::fs::write(worktree.join("sub/b.txt"), "b").unwrap();
    git(&worktree, &["add", "."]);
    git(&worktree, &["commit", "-q", "-m", "one"]);
    let c1 = hm::git::head(&worktree).unwrap();
    git(&worktree, &["commit", "-q", "--allow-empty", "-m", "two"]);
    let c2 = hm::git::head(&worktree).unwrap();

    let reply = |h: &mut Harness, commit: &str| {
        let m = if h.thread().outstanding.is_some() {
            h.outstanding().id
        } else {
            h.task
        };
        let g = h.claim(m);
        h.accept(with_body(request("b1", m, g, commit), "turn"));
        h.now += 1;
        let gate = h.thread().gate_id;
        assert_eq!(h.gate(gate, true), Ok(()));
        let rr = h.outstanding().id;
        let g = h.claim(rr);
        h.accept(feedback("rev1", rr, g, commit));
    };
    h.now = T;
    reply(&mut h, &c1);
    reply(&mut h, &c2);
    // `from_commit` is not set, so the first turn compares with the base.
    write_run_json(h.dir(), repo.to_str().unwrap(), &base);
    let before = snapshot(h.dir());
    let (code, out, err) = peek(h.dir());
    assert_eq!(code, 0, "{err}");
    assert_eq!(snapshot(h.dir()), before);
    let files: Vec<&str> = out.lines().filter(|l| l.starts_with("  files:")).collect();
    assert_eq!(
        files,
        ["  files: a.txt, sub/b.txt", "  files: none"],
        "{out}"
    );
}

#[test]
fn follow_on_an_approved_thread_prints_the_transcript_and_exits() {
    let mut h = Harness::new();
    let rr = two_rounds(&mut h);
    let g = h.claim(rr);
    let body = verdict("c2", true, json!([]), "Good.");
    h.accept(with_body(approval("rev1", rr, g, "c2"), &body));
    let want = transcript(&h);
    let start = std::time::Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["peek", "--follow", "--run-dir"])
        .arg(h.dir())
        .output()
        .unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8(out.stdout).unwrap(), want);
}

#[test]
fn follow_prints_turns_recorded_after_it_started() {
    use std::io::{BufRead, BufReader, Read};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let mut h = Harness::new();
    h.now = T;
    write_run_json(h.dir(), "/nonexistent/repo", "base0");
    let mut child = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["peek", "--follow", "--run-dir"])
        .arg(h.dir())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut seen = String::new();
    loop {
        let mut line = String::new();
        if stdout.read_line(&mut line).unwrap() == 0 {
            let _ = child.kill();
            panic!("the child ended before its first state line: {seen}");
        }
        seen.push_str(&line);
        if line.starts_with("now:") {
            break;
        }
    }

    let task = h.task;
    let g = h.claim(task);
    h.accept(with_body(request("b1", task, g, "c1"), "first try"));
    h.now = T + 10;
    assert_eq!(h.gate(1, true), Ok(()));
    h.now = T + 20;
    let rr = h.outstanding().id;
    let g = h.claim(rr);
    let body = verdict("c1", true, json!([]), "Good.");
    h.accept(with_body(approval("rev1", rr, g, "c1"), &body));

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the child did not exit within 10 s");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0));
    stdout.read_to_string(&mut seen).unwrap();
    let want = "\
[1970-01-01 01:00:00Z] builder, round 1:
  first try
  files: (not recorded)

[1970-01-01 01:00:10Z] gate, round 1: passed on c1

[1970-01-01 01:00:20Z] reviewer, round 1: approved
  Good.
  approach sound: yes

";
    assert!(
        seen.starts_with("thread t1: Implement the thing.\n\nnow: builder working on round 1\n"),
        "{seen}"
    );
    assert_eq!(seen.matches("builder, round").count(), 1, "{seen}");
    assert_eq!(seen.matches("gate, round").count(), 1, "{seen}");
    assert_eq!(seen.matches("reviewer, round").count(), 1, "{seen}");
    assert!(seen.contains(want), "{seen}");
    assert!(seen.ends_with("ended: approved at c1\n"), "{seen}");
}

fn said(text: &str) -> String {
    let item = json!({"type": "agent_message", "text": text});
    format!("{}\n", json!({"type": "item.completed", "item": item}))
}

type Out = std::io::BufReader<std::process::ChildStdout>;

/// `hm peek --follow` with the builder working, and the turn's events file.
fn spawn_follow(h: &Harness) -> (std::process::Child, Out, PathBuf) {
    write_run_json(h.dir(), "/nonexistent/repo", "base0");
    std::fs::create_dir_all(h.dir().join("logs")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["peek", "--follow", "--run-dir"])
        .arg(h.dir())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let out = Out::new(child.stdout.take().unwrap());
    let file = format!("logs/builder-message-{}.events.jsonl", h.task);
    (child, out, h.dir().join(file))
}

/// Lines from `out` into `seen` until one equals `until`.
fn read_until(out: &mut Out, seen: &mut Vec<String>, until: &str) {
    use std::io::BufRead;
    while !seen.iter().any(|l| l == until) {
        let mut l = String::new();
        assert_ne!(
            out.read_line(&mut l).unwrap(),
            0,
            "no {until:?} in {seen:?}"
        );
        seen.push(l.trim_end().to_string());
    }
}

fn said_lines(seen: &[String]) -> Vec<&str> {
    let all = seen.iter().map(|l| l.as_str());
    all.filter(|l| l.starts_with("  said:")).collect()
}

#[test]
fn follow_prints_each_step_line_once_in_order() {
    use std::io::Write;
    let mut h = Harness::new();
    h.now = T;
    let task = h.task;
    let (mut child, mut rx, path) = spawn_follow(&h);
    let mut seen = Vec::new();
    read_until(&mut rx, &mut seen, "now: builder working on round 1");
    let mut file = std::fs::File::create(&path).unwrap();
    let (third, pause) = (said("three"), std::time::Duration::from_millis(2500));
    write!(file, "{}{}", said("one"), said("two")).unwrap();
    std::thread::sleep(pause);
    write!(file, "{}", &third[..10]).unwrap();
    std::thread::sleep(pause);
    write!(file, "{}", &third[10..]).unwrap();
    read_until(&mut rx, &mut seen, "  said: three");

    let g = h.claim(task);
    h.accept(with_body(request("b1", task, g, "c1"), "first try"));
    assert_eq!(h.gate(1, true), Ok(()));
    let rr = h.outstanding().id;
    let g = h.claim(rr);
    let body = verdict("c1", true, json!([]), "Good.");
    h.accept(with_body(approval("rev1", rr, g, "c1"), &body));
    read_until(&mut rx, &mut seen, "ended: approved at c1");
    assert!(child.wait().unwrap().success());
    let want = ["  said: one", "  said: two", "  said: three"];
    assert_eq!(seen[2], "now: builder working on round 1");
    assert_eq!(said_lines(&seen[3..]), want, "{seen:?}");
}

#[test]
fn follow_prints_the_lines_of_a_shorter_replacement_file() {
    let h = Harness::new();
    let (mut child, mut rx, path) = spawn_follow(&h);
    std::fs::write(&path, format!("{}{}", said("old one"), said("old two"))).unwrap();
    let mut seen = Vec::new();
    read_until(&mut rx, &mut seen, "  said: old two");
    std::fs::write(&path, said("new one")).unwrap();
    read_until(&mut rx, &mut seen, "  said: new one");
    let _ = child.kill();
    let want = ["  said: old one", "  said: old two", "  said: new one"];
    assert_eq!(said_lines(&seen), want, "{seen:?}");
}

#[test]
fn follow_is_refused_by_other_commands() {
    let out = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["log", "--run-dir", "x", "--follow"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        err.contains("--follow is only an option of `hm peek`"),
        "{err}"
    );
}

#[test]
fn a_folder_without_run_json_exits_1() {
    let dir = TempDir::new("peek-empty");
    let (code, out, err) = peek(&dir.0);
    assert_eq!(code, 1);
    assert_eq!(out, "");
    assert!(
        err.contains("run.json") || err.contains("run folder"),
        "{err}"
    );
}

#[test]
fn other_options_are_refused() {
    let h = Harness::new();
    write_run_json(h.dir(), "/nonexistent/repo", "base0");
    let out = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["peek", "--run-dir"])
        .arg(h.dir())
        .args(["--repo", "x"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--repo"));
}

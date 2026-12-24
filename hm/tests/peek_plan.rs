//! `hm peek` of a planner run folder and of a stored plan folder, read only.

mod common;

use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::TempDir;
use hm::plan::{self, GoalState};
use hm::plan_review::{self, Finding, Outcome, Record, ReviewLock, Severity};
use hm::plan_run::{self, Ended};
use serde_json::json;

fn peek(dir: &Path, follow: bool) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hm"));
    cmd.arg("peek");
    if follow {
        cmd.arg("--follow");
    }
    let out = cmd.arg("--run-dir").arg(dir).output().unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

/// Peek until the output ends with `tail`: a lock released a moment ago can
/// still look held while a forked child keeps a copy of its descriptor.
fn peek_ending(dir: &Path, tail: &str) -> String {
    let start = Instant::now();
    loop {
        let (code, out, err) = peek(dir, false);
        assert_eq!(code, 0, "{err}");
        if out.contains(tail) || start.elapsed() > Duration::from_secs(10) {
            return out;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn said(text: &str) -> String {
    let item = json!({"type": "agent_message", "text": text});
    format!("{}\n", json!({"type": "item.completed", "item": item}))
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        out.insert(p.clone(), std::fs::read(&p).unwrap_or_default());
    }
    out
}

/// A planner run folder with the goal and `begin` done; the lock is held.
fn started(root: &TempDir, goal: &str) -> (plan_run::PlanRun, PathBuf) {
    let id = plan_run::create(&root.0, goal.as_bytes()).unwrap();
    let run = plan_run::begin(&root.0, &id).unwrap();
    let dir = root.0.join("plan-runs").join(&id);
    (run, dir)
}

fn heading(dir: &Path) -> String {
    dir.file_name().unwrap().to_str().unwrap().to_string()
}

#[test]
fn a_held_planner_run_shows_the_working_state_and_steps() {
    let root = TempDir::new("peek-plan-held");
    let (run, dir) = started(&root, "Plan the thing.\nMore.");
    std::fs::write(run.events_path(), format!("{}{}", said("one"), said("two"))).unwrap();
    let before = snapshot(&dir);
    let (code, out, err) = peek(&dir, false);
    assert_eq!(code, 0, "{err}");
    let id = heading(&dir);
    let (head, rest) = out.split_once("\n\n").unwrap();
    let (first, started_line) = head.split_once('\n').unwrap();
    assert_eq!(first, format!("planner run {id}: Plan the thing."));
    assert!(started_line.starts_with("started 20"), "{out}");
    assert!(started_line.ends_with('Z'), "{out}");
    assert_eq!(
        rest, "now: planner working\n  said: one\n  said: two\n",
        "{out}"
    );
    assert_eq!(snapshot(&dir), before);
    drop(run);
}

#[test]
fn an_ended_planner_run_shows_how_it_ended() {
    for (ended, line) in [
        (
            Ended::Stored { plan: "p3".into() },
            "ended: plan stored as p3",
        ),
        (
            Ended::Questions(vec!["a?".into(), "b?".into()]),
            "ended: questions (2)",
        ),
        (
            Ended::Failed {
                reason: "no\nway".into(),
            },
            "ended: failed: no way",
        ),
    ] {
        let root = TempDir::new("peek-plan-ended");
        let (run, dir) = started(&root, "Goal");
        std::fs::write(run.events_path(), said("done")).unwrap();
        run.finish(&ended).unwrap();
        drop(run);
        let out = peek_ending(&dir, line);
        let before = snapshot(&dir);
        assert!(
            out.ends_with(&format!("\n\n{line}\n  said: done\n")),
            "{out}"
        );
        let (code, again, _) = peek(&dir, false);
        assert_eq!((code, again.as_str()), (0, out.as_str()));
        assert_eq!(snapshot(&dir), before);
    }
}

#[test]
fn a_planner_run_without_run_json_is_an_error() {
    let root = TempDir::new("peek-plan-nojson");
    let id = plan_run::create(&root.0, b"Goal").unwrap();
    let (code, out, err) = peek(&root.0.join("plan-runs").join(id), false);
    assert_eq!(code, 1);
    assert_eq!(out, "");
    assert!(err.contains("run.json"), "{err}");
}

#[test]
fn follow_on_an_ended_planner_run_prints_the_transcript() {
    let root = TempDir::new("peek-plan-follow-ended");
    let (run, dir) = started(&root, "Goal");
    std::fs::write(run.events_path(), said("hi")).unwrap();
    run.finish(&Ended::Stored { plan: "p1".into() }).unwrap();
    drop(run);
    let want = peek_ending(&dir, "ended: plan stored as p1");
    let (code, out, err) = peek(&dir, true);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, want);
}

#[test]
fn follow_on_a_running_planner_run_prints_later_steps_then_the_end() {
    let root = TempDir::new("peek-plan-follow-running");
    let (run, dir) = started(&root, "Goal");
    let mut child = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["peek", "--follow", "--run-dir"])
        .arg(&dir)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut rx = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while !line.starts_with("now: planner working") {
        line.clear();
        assert!(rx.read_line(&mut line).unwrap() > 0);
    }
    std::fs::write(run.events_path(), said("later")).unwrap();
    line.clear();
    while !line.starts_with("  said: later") {
        line.clear();
        assert!(rx.read_line(&mut line).unwrap() > 0);
    }
    run.finish(&Ended::Questions(vec!["q".into()])).unwrap();
    drop(run);
    let rest = std::io::read_to_string(rx).unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(rest, "ended: questions (1)\n");
}

const PLAN: &str = "version: 1\ntasks:\n  - key: a\n    title: T a\n    why: w\n    change: [c]\n    \
                    limits: [l]\n    done_when: [d]\n    paths: [p]\n";

/// A stored plan folder and the key of its review.
fn stored(root: &TempDir) -> (PathBuf, String) {
    let dir = root.0.join("p7");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plan.yaml"), PLAN).unwrap();
    let parsed = plan::parse(PLAN.as_bytes(), "plan.yaml", i64::MAX).unwrap();
    assert!(matches!(plan::goal_state(&parsed, &dir), GoalState::NoGoal));
    let key = plan_review::key(PLAN.as_bytes(), &GoalState::NoGoal).unwrap();
    (dir, key)
}

fn finding(severity: Severity) -> Finding {
    Finding {
        task: None,
        severity,
        text: "t".into(),
    }
}

#[test]
fn a_done_review_shows_its_findings_and_steps() {
    let root = TempDir::new("peek-plan-done");
    let (dir, key) = stored(&root);
    std::fs::write(
        dir.join(format!("review-{key}.events.jsonl")),
        format!(
            "{}\n{}",
            r#"{"type":"hm.review","started_at":3600}"#,
            said("look")
        ),
    )
    .unwrap();
    let record = Record {
        version: 1,
        key: key.clone(),
        commit: None,
        reviewed_at: 4000,
        outcome: Outcome::Done {
            findings: vec![
                finding(Severity::Blocking),
                finding(Severity::Minor),
                finding(Severity::Minor),
            ],
        },
    };
    plan_review::write_record(&dir, &record).unwrap();
    let before = snapshot(&dir);
    let (code, out, err) = peek(&dir, false);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        "plan review p7\nstarted 1970-01-01 01:00:00Z\n\n\
         ended: 3 findings, 1 blocking\n  said: look\n"
    );
    assert_eq!(snapshot(&dir), before);
    let (code, followed, _) = peek(&dir, true);
    assert_eq!((code, followed.as_str()), (0, out.as_str()));
}

#[test]
fn a_held_review_lock_shows_the_reviewer_working() {
    let root = TempDir::new("peek-plan-held-review");
    let (dir, key) = stored(&root);
    let lock = ReviewLock::take(&dir, &key).unwrap();
    let before = snapshot(&dir);
    let (code, out, err) = peek(&dir, false);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        "plan review p7\nstarted unknown\n\nnow: reviewer working\n"
    );
    assert_eq!(snapshot(&dir), before);
    drop(lock);
}

#[test]
fn no_record_and_no_lock_is_not_reviewed() {
    let root = TempDir::new("peek-plan-none");
    let (dir, key) = stored(&root);
    let before = snapshot(&dir);
    let (code, out, err) = peek(&dir, false);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        "plan review p7\nstarted unknown\n\nended: not reviewed\n"
    );
    assert_eq!(snapshot(&dir), before);
    assert!(!dir.join(format!("review-{key}.lock")).exists());
}

#[test]
fn a_review_that_did_not_run_shows_the_reason() {
    let root = TempDir::new("peek-plan-didnot");
    let (dir, key) = stored(&root);
    let record = Record {
        version: 1,
        key,
        commit: None,
        reviewed_at: 1,
        outcome: Outcome::DidNotRun {
            reason: "codex\nfailed".into(),
        },
    };
    plan_review::write_record(&dir, &record).unwrap();
    let (code, out, _) = peek(&dir, false);
    assert_eq!(code, 0);
    assert!(
        out.ends_with("\n\nended: did not run: codex failed\n"),
        "{out}"
    );
}

#[test]
fn a_plan_that_does_not_parse_is_an_error_naming_it() {
    let root = TempDir::new("peek-plan-bad");
    let dir = root.0.join("p1");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plan.yaml"), "version: [").unwrap();
    let (code, out, err) = peek(&dir, false);
    assert_eq!(code, 1);
    assert_eq!(out, "");
    assert!(err.contains("plan.yaml"), "{err}");
}

fn peek_from(cwd: &Path, arg: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["peek", "--run-dir", arg])
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_relative_dot_names_the_folder() {
    let root = TempDir::new("peek-plan-dot");
    let (run, dir) = started(&root, "Goal");
    let id = heading(&dir);
    let want = format!("planner run {id}: Goal\n");
    assert!(peek_from(&dir, ".").starts_with(&want));
    let sub = dir.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    assert!(peek_from(&sub, "..").starts_with(&want));
    drop(run);
    let (plan_dir, _) = stored(&root);
    let out = peek_from(&plan_dir, ".");
    assert!(out.starts_with("plan review p7\n"), "{out}");
}

fn write_acceptance(dir: &Path, review: serde_json::Value, gate: serde_json::Value) {
    let rec = json!({"version": 1, "plan": "p7", "commit": "abc", "branch": "main",
                     "started_at": 3600, "finished_at": 3700, "gate": gate, "review": review});
    std::fs::write(dir.join("acceptance.json"), rec.to_string()).unwrap();
}

#[test]
fn an_acceptance_record_is_shown_as_the_acceptance_not_the_plan_review() {
    let root = TempDir::new("peek-plan-acceptance");
    let (dir, _) = stored(&root);
    std::fs::write(
        dir.join("acceptance.events.jsonl"),
        "{\"type\":\"hm.acceptance\",\"started_at\":3600}\n",
    )
    .unwrap();
    let review = json!({"state": "done", "summary": "s", "parts": [
        {"part": "a", "verdict": "met", "evidence": "e"},
        {"part": "b", "verdict": "missing", "evidence": "e"}]});
    write_acceptance(
        &dir,
        review,
        json!({"state": "failed", "duration_ms": 1, "tail": "t"}),
    );
    let before = snapshot(&dir);
    let (code, out, err) = peek(&dir, false);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        "acceptance review p7\nstarted 1970-01-01 01:00:00Z\n\n\
         ended: 1 met, 0 partly, 1 missing; gate failed\n"
    );
    assert_eq!(snapshot(&dir), before);
    // The review did not run.
    let review = json!({"state": "did not run", "reason": "no\ncodex"});
    write_acceptance(&dir, review, json!({"state": "passed", "duration_ms": 1}));
    let (_, out, _) = peek(&dir, false);
    assert!(
        out.ends_with("\n\nended: review did not run: no codex; gate passed\n"),
        "{out}"
    );
    // --follow ends at once on an ended acceptance.
    let (code, followed, _) = peek(&dir, true);
    assert_eq!(code, 0);
    assert_eq!(followed, out);
}

#[test]
fn a_held_lock_is_running_and_an_unheld_one_without_a_record_did_not_run() {
    let root = TempDir::new("peek-plan-acceptance-lock");
    let (dir, _) = stored(&root);
    let lock = std::fs::File::create(dir.join("acceptance.lock")).unwrap();
    lock.lock().unwrap();
    let (_, out, _) = peek(&dir, false);
    assert!(
        out.starts_with("acceptance review p7\nstarted unknown\n\n"),
        "{out}"
    );
    assert!(out.ends_with("now: acceptance running\n"), "{out}");
    drop(lock);
    let out = peek_ending(&dir, "ended:");
    assert!(
        out.ends_with("ended: did not run: the acceptance ended without a record\n"),
        "{out}"
    );
}

#[test]
fn a_later_run_that_left_no_result_is_named_beside_the_earlier_record() {
    let root = TempDir::new("peek-plan-acceptance-later");
    let (dir, _) = stored(&root);
    let review = json!({"state": "done", "summary": "s", "parts": [
        {"part": "a", "verdict": "partly", "evidence": "e"}]});
    write_acceptance(&dir, review, json!({"state": "passed", "duration_ms": 1}));
    std::fs::write(dir.join("acceptance.lock"), "").unwrap();
    std::fs::write(
        dir.join("acceptance.events.jsonl"),
        "{\"type\":\"hm.acceptance\",\"started_at\":7200}\n",
    )
    .unwrap();
    let (_, out, _) = peek(&dir, false);
    assert_eq!(
        out,
        "acceptance review p7\nstarted 1970-01-01 01:00:00Z\n\n\
         ended: 0 met, 1 partly, 0 missing; gate passed\n\
         a later run started 1970-01-01 02:00:00Z and ended without a result\n"
    );
}

const GATE_LINE: &str = "{\"type\":\"hm.acceptance.gate\",\"commit\":\"abc123\",\"gate\":{\"state\":\"failed\",\"duration_ms\":1,\"tail\":\"t\"}}\n";

#[test]
fn a_later_run_names_the_gate_it_stored() {
    let root = TempDir::new("peek-plan-acceptance-gate");
    let (dir, _) = stored(&root);
    let review = json!({"state": "done", "summary": "s", "parts": [
        {"part": "a", "verdict": "partly", "evidence": "e"}]});
    write_acceptance(&dir, review, json!({"state": "passed", "duration_ms": 1}));
    std::fs::write(dir.join("acceptance.lock"), "").unwrap();
    let start = "{\"type\":\"hm.acceptance\",\"started_at\":7200}\n";
    std::fs::write(
        dir.join("acceptance.events.jsonl"),
        format!("{start}{GATE_LINE}"),
    )
    .unwrap();
    let (_, out, _) = peek(&dir, false);
    assert_eq!(
        out,
        "acceptance review p7\nstarted 1970-01-01 01:00:00Z\n\n\
         ended: 0 met, 1 partly, 0 missing; gate passed\n\
         a later run started 1970-01-01 02:00:00Z and ended without a result\n\
         its gate: failed at abc123\n"
    );
    // A gate line with no commit, or another state, is skipped.
    let no_commit = "{\"type\":\"hm.acceptance.gate\",\"gate\":{\"state\":\"failed\"}}\n";
    let odd = "{\"type\":\"hm.acceptance.gate\",\"commit\":\"c\",\"gate\":{\"state\":\"weird\"}}\n";
    std::fs::write(
        dir.join("acceptance.events.jsonl"),
        format!("{start}{no_commit}{odd}"),
    )
    .unwrap();
    let (_, out, _) = peek(&dir, false);
    assert!(!out.contains("its gate:"), "{out}");
    assert!(out.ends_with("ended without a result\n"), "{out}");
}

#[test]
fn an_interrupted_first_run_names_the_gate_it_stored() {
    let root = TempDir::new("peek-plan-acceptance-first-gate");
    let (dir, _) = stored(&root);
    std::fs::write(dir.join("acceptance.lock"), "").unwrap();
    std::fs::write(
        dir.join("acceptance.events.jsonl"),
        format!("{{\"type\":\"hm.acceptance\",\"started_at\":7200}}\n{GATE_LINE}"),
    )
    .unwrap();
    let out = peek_ending(&dir, "ended:");
    assert!(
        out.ends_with(
            "ended: did not run: the acceptance ended without a record\nits gate: failed at abc123\n"
        ),
        "{out}"
    );
}

#[test]
fn a_first_line_of_another_type_gives_started_unknown() {
    let root = TempDir::new("peek-plan-type");
    let (dir, key) = stored(&root);
    std::fs::write(
        dir.join(format!("review-{key}.events.jsonl")),
        "{\"type\":\"other\",\"started_at\":3600}\n",
    )
    .unwrap();
    let (_, out, _) = peek(&dir, false);
    assert!(
        out.starts_with("plan review p7\nstarted unknown\n"),
        "{out}"
    );
}

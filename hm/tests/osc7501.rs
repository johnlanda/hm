//! OSC 7501 reporting, through the binary: `hm resume` on stored threads, and
//! `hm run` with scripted `claude` and `codex` agents on a real repository.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use common::*;
use hm::osc7501::report;

const INTRO: &[u8] = b"\x1b]7501;";

fn hm() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hm"));
    cmd.env_remove("HERDR_ENV")
        .env_remove("HERDR_PANE_ID")
        .env_remove("HM_OSC7501");
    cmd
}

/// A thread that is approved, or not started yet (it stalls at its deadline).
fn resume(approved: bool, env: Option<&str>) -> Output {
    resume_with(approved, env, true)
}

/// As `resume`; `with_branch: false` leaves `branch` out of run.json, so the
/// summary after the thread finishes cannot be printed.
fn resume_with(approved: bool, env: Option<&str>, with_branch: bool) -> Output {
    let mut h = Harness::new();
    if approved {
        let rr = h.first_request();
        let g = h.claim(rr);
        h.accept(approval("rev1", rr, g, "c1"));
    }
    let dir = h.dir().to_path_buf();
    let (repo, worktree, base) = thread_repo(&dir);
    let mut cfg = serde_json::json!({
        "id": TID, "repo": repo, "worktree": worktree,
        "branch": "hm/t1", "base_commit": base, "task": "Implement the thing.",
        "gate": "true", "allow": [], "model": "sonnet",
        "builder": "b1", "reviewer": "rev1", "lease_secs": 100, "deadline": DEADLINE,
    });
    if !with_branch {
        cfg.as_object_mut().unwrap().remove("branch");
    }
    std::fs::write(dir.join("run.json"), cfg.to_string()).unwrap();
    let mut cmd = hm();
    cmd.args(["resume", "--run-dir"]).arg(&dir);
    if let Some(v) = env {
        cmd.env("HM_OSC7501", v);
    }
    cmd.output().unwrap()
}

/// The reports in the output, each without its introducer and terminator.
fn reports(out: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(out);
    text.split("\x1b]7501;")
        .skip(1)
        .map(|r| r.split("\x1b\\").next().unwrap().to_string())
        .collect()
}

/// Everything from the last report's introducer to the end of the output.
fn tail(out: &[u8]) -> &[u8] {
    let at = out
        .windows(INTRO.len())
        .rposition(|w| w == INTRO)
        .expect("a report");
    &out[at..]
}

#[test]
fn approved_thread_reports_working_then_done() {
    let out = resume(true, Some("1"));
    assert_eq!(out.status.code(), Some(0));
    let r = reports(&out.stdout);
    assert!(r.len() > 2, "{r:?}");
    let (last, rest) = r.split_last().unwrap();
    assert!(
        rest.iter()
            .all(|x| x.starts_with("state=working:app=hm:title=aG0gdDE=:msg="))
    );
    // "approved c1"
    assert_eq!(
        last,
        "state=done:app=hm:title=aG0gdDE=:msg=YXBwcm92ZWQgYzE="
    );
    // The raw output ends with that report, after the summary.
    assert_eq!(
        tail(&out.stdout),
        report("done", Some("hm t1"), "approved c1")
    );
}

#[test]
fn stalled_thread_reports_blocked_question() {
    let out = resume(false, Some("1"));
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        tail(&out.stdout),
        report("blocked", Some("hm t1"), "stalled: deadline_passed")
    );
    assert!(
        reports(&out.stdout)
            .last()
            .unwrap()
            .starts_with("state=blocked:kind=question:app=hm:")
    );
}

#[test]
fn off_and_unset_write_no_escape_byte() {
    for env in [Some("0"), None] {
        for approved in [true, false] {
            let out = resume(approved, env);
            assert!(!out.stdout.contains(&0x1b), "{env:?}");
            assert!(!out.stderr.contains(&0x1b), "{env:?}");
        }
    }
}

#[test]
fn an_early_option_error_is_titled_with_the_given_id() {
    let out = hm()
        .env("HM_OSC7501", "1")
        .args(["run", "--id", "t1", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, report("error", Some("hm t1"), "hm stopped"));
}

#[test]
fn the_id_is_kept_when_a_later_option_fails_to_parse() {
    let out = hm()
        .env("HM_OSC7501", "1")
        .args(["run", "--id", "t1", "--repo"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, report("error", Some("hm t1"), "hm stopped"));
}

#[test]
fn an_id_that_is_not_utf8_gives_no_title() {
    use std::os::unix::ffi::OsStrExt;
    let out = hm()
        .env("HM_OSC7501", "1")
        .args(["run", "--id"])
        .arg(std::ffi::OsStr::from_bytes(b"t\xff"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, report("error", None, "hm stopped"));
}

#[test]
fn a_summary_error_after_the_thread_finished_still_reports_the_outcome() {
    let out = resume_with(true, Some("1"), false);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        tail(&out.stdout),
        report("done", Some("hm t1"), "approved c1")
    );
    assert!(!String::from_utf8_lossy(&out.stdout).contains("state=error"));
}

#[test]
fn a_closed_stdout_does_not_end_hm_by_signal() {
    // The read end is closed before `hm` starts, so its first write fails.
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let mut child = hm()
        .env("HM_OSC7501", "1")
        .args(["run", "--id", "t1", "--dry-run"])
        .stdout(Stdio::from(writer))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1));
}

// ------------------------------------------------- live, with scripted agents

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// `hm run` with a scripted `claude` (commits a change) and `codex` (writes a
/// verdict with `issues`), on a new repository.
fn run_live(issues: &str, rounds: &str) -> Output {
    let root = TempDir::new("osc-live");
    let repo = root.0.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    let bin = root.0.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    script(
        &bin.join("claude"),
        "echo work >> work.txt\ngit add work.txt\ngit commit -q -m work\n\
         printf '{\"type\":\"result\",\"session_id\":\"s1\",\"structured_output\":{\"summary\":\"done\"}}'\n",
    );
    script(
        &bin.join("codex"),
        "while [ $# -gt 0 ]; do\n  [ \"$1\" = -o ] && out=\"$2\"\n  shift\ndone\n\
         c=$(git rev-parse HEAD)\n\
         printf '{\"commit\":\"%s\",\"approach_sound\":true,\"summary\":\"s\",\"issues\":[%s]}' \
         \"$c\" \"$ISSUES\" > \"$out\"\n",
    );
    let task = root.0.join("task.md");
    std::fs::write(&task, "Do the thing.").unwrap();

    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut cmd = hm();
    cmd.env("HM_OSC7501", "1")
        .env("PATH", path)
        .env("ISSUES", issues)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .args(["run", "--id", "t1", "--gate", "true", "--rounds", rounds])
        .arg("--repo")
        .arg(&repo)
        .arg("--task")
        .arg(&task)
        .arg("--run-dir")
        .arg(root.0.join("run"));
    cmd.output().unwrap()
}

fn contains(out: &[u8], needle: &[u8]) -> bool {
    out.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn a_live_approved_thread_reports_every_step_and_ends_with_done() {
    let out = run_live("", "3");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    // The first reports are the two start-up lines.
    assert!(out.stdout.starts_with(&report(
        "working",
        Some("hm t1"),
        "thread t1 on branch hm/t1"
    )));
    let r = reports(&out.stdout);
    assert!(r.len() > 4, "{r:?}");
    // Every report is for a step line printed on stderr.
    let err = String::from_utf8_lossy(&out.stderr);
    let steps = err.lines().filter(|l| l.starts_with("hm: ")).count();
    assert_eq!(r.len() - 1, steps, "{r:?}\n{err}");
    // The raw output ends with the done report, after the summary.
    let end = tail(&out.stdout);
    assert!(end.starts_with(b"\x1b]7501;state=done:app=hm:title=aG0gdDE=:msg="));
    assert!(end.ends_with(b"\x1b\\"));
    assert!(contains(&out.stdout, b"outcome:  approved"));
}

#[test]
fn a_live_stalled_thread_ends_with_blocked_question() {
    let issue = r#"{"id":"i1","severity":"blocking","scope":"task","summary":"bad"}"#;
    let out = run_live(issue, "1");
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let end = tail(&out.stdout);
    assert!(end.starts_with(b"\x1b]7501;state=blocked:kind=question:app=hm:title=aG0gdDE=:msg="));
    assert!(end.ends_with(b"\x1b\\"));
    assert!(
        reports(&out.stdout)
            .iter()
            .any(|x| x.starts_with("state=working"))
    );
}

//! `hm clean` against a local bare remote and a fake `gh`.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::*;
use hm::store::{PullRequest, Store};

const URL: &str = "https://github.com/acme/pull/pull/1";

fn sh(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

struct Fixture {
    tmp: TempDir,
    repo: PathBuf,
    remote: PathBuf,
    run_dir: PathBuf,
    worktree: PathBuf,
    gh: PathBuf,
    commit: String,
}

impl Fixture {
    fn calls(&self) -> String {
        std::fs::read_to_string(self.tmp.0.join("calls")).unwrap_or_default()
    }

    fn hm(&self, extra: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_hm"))
            .args(["clean", "--run-dir"])
            .arg(&self.run_dir)
            .args(extra)
            .env("HM_GH", &self.gh)
            // Some tests assert on Git's English refusal text.
            .env("LC_ALL", "C")
            .output()
            .unwrap()
    }

    fn remote_branches(&self) -> String {
        sh(
            &self.remote,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        )
    }

    fn local_branches(&self) -> String {
        sh(&self.repo, &["branch", "--list", "hm/t1"])
    }

    fn store(&self) -> Store {
        Store::open(self.run_dir.join("run.db")).unwrap()
    }

    fn set_state(&self, state: &str) {
        std::fs::write(self.tmp.0.join("state"), state).unwrap();
    }
}

fn fixture(record_pr: bool) -> Fixture {
    let tmp = TempDir::new("clean");
    let repo = tmp.0.join("repo");
    let remote = tmp.0.join("remote.git");
    let run_dir = tmp.0.join("run");
    let worktree = run_dir.join("worktree");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&run_dir).unwrap();
    sh(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "1").unwrap();
    sh(&repo, &["add", "."]);
    sh(&repo, &["commit", "-q", "-m", "base"]);
    sh(&tmp.0, &["init", "-q", "--bare", remote.to_str().unwrap()]);
    sh(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    sh(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "hm/t1",
            worktree.to_str().unwrap(),
        ],
    );
    std::fs::write(worktree.join("b.txt"), "2").unwrap();
    sh(&worktree, &["add", "."]);
    sh(&worktree, &["commit", "-q", "-m", "work"]);
    let commit = sh(&worktree, &["rev-parse", "HEAD"]);
    sh(&repo, &["push", "-q", "origin", "hm/t1"]);

    let cfg = serde_json::json!({
        "id": "t1", "repo": repo, "worktree": worktree,
        "branch": "hm/t1", "base_commit": commit, "task": "# Task",
        "gate": "true",
    });
    std::fs::write(run_dir.join("run.json"), cfg.to_string()).unwrap();
    let mut store = Store::open(run_dir.join("run.db")).unwrap();
    store.create_thread(&config(), 0).unwrap();
    if record_pr {
        store
            .record_pull_request(&PullRequest {
                thread_id: "t1".into(),
                remote: "origin".into(),
                branch: "hm/t1".into(),
                commit: commit.clone(),
                url: URL.into(),
                at: 1,
            })
            .unwrap();
    }
    drop(store);

    let gh = tmp.0.join("gh");
    let script = r#"#!/bin/sh
d=$(dirname "$0")
{ printf '%s\n' "$@"; echo ---; } >> "$d/calls"
if [ "$1 $2" = "pr list" ]; then
  if [ -f "$d/listfail" ]; then echo "list broke" >&2; exit 1; fi
  if [ -f "$d/list" ]; then cat "$d/list"; else echo '[]'; fi
  exit 0
fi
if [ -f "$d/head" ]; then
  printf '{"state":"%s","headRefOid":"%s"}\n' "$(cat "$d/state")" "$(cat "$d/head")"
elif [ -f "$d/nohead" ]; then
  printf '{"state":"%s"}\n' "$(cat "$d/state")"
else
  printf '{"state":"%s","headRefOid":"%s"}\n' "$(cat "$d/state")" "$(cat "$d/approved")"
fi
"#;
    std::fs::write(&gh, script).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let f = Fixture {
        tmp,
        repo,
        remote,
        run_dir,
        worktree,
        gh,
        commit,
    };
    f.set_state("MERGED");
    std::fs::write(f.tmp.0.join("approved"), &f.commit).unwrap();
    f
}

fn assert_kept(f: &Fixture) {
    assert!(f.worktree.exists());
    assert_ne!(f.local_branches(), "");
    assert_eq!(
        f.remote_branches(),
        format!("refs/heads/hm/t1 {}", f.commit)
    );
    assert!(f.store().cleaned("t1").unwrap().is_none());
}

#[test]
fn a_merge_of_another_head_is_refused_and_nothing_is_removed() {
    let f = fixture(true);
    let other = "0123456789abcdef0123456789abcdef01234567";
    std::fs::write(f.tmp.0.join("head"), other).unwrap();
    let out = f.hm(&[]);
    assert!(!out.status.success(), "{out:?}");
    let err = stderr(&out);
    assert!(err.contains(other) && err.contains(&f.commit), "{err}");
    assert!(err.contains("kept"), "{err}");
    assert_kept(&f);
}

#[test]
fn a_merge_with_no_head_reported_is_refused_and_nothing_is_removed() {
    let f = fixture(true);
    std::fs::write(f.tmp.0.join("nohead"), "").unwrap();
    let out = f.hm(&[]);
    assert!(!out.status.success(), "{out:?}");
    let err = stderr(&out);
    assert!(err.contains(&f.commit) && err.contains("kept"), "{err}");
    assert_kept(&f);
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

#[test]
fn merged_thread_is_cleaned_and_a_second_run_does_not_call_gh() {
    let f = fixture(true);
    let out = f.hm(&[]);
    assert!(out.status.success(), "{out:?}");
    assert!(!f.worktree.exists());
    assert_eq!(f.local_branches(), "");
    assert_eq!(f.remote_branches(), "");
    assert!(f.run_dir.join("run.json").exists() && f.run_dir.join("run.db").exists());
    assert!(f.store().cleaned("t1").unwrap().is_some());
    assert!(
        f.calls()
            .contains(&format!("pr\nview\n{URL}\n--json\nstate,headRefOid"))
    );

    let calls = f.calls();
    let again = f.hm(&[]);
    assert!(again.status.success(), "{again:?}");
    assert!(stdout(&again).contains("already cleaned"));
    assert_eq!(f.calls(), calls);

    let status = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["status", "--run-dir"])
        .arg(&f.run_dir)
        .output()
        .unwrap();
    assert!(stdout(&status).contains("cleaned"), "{status:?}");
}

#[test]
fn an_open_pull_request_is_refused_and_nothing_is_removed() {
    let f = fixture(true);
    f.set_state("OPEN");
    let out = f.hm(&[]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("OPEN"), "{}", stderr(&out));
    assert!(f.worktree.exists());
    assert_ne!(f.local_branches(), "");
    assert_ne!(f.remote_branches(), "");
    assert!(f.store().cleaned("t1").unwrap().is_none());
}

#[test]
fn no_recorded_pull_request_is_refused() {
    let f = fixture(false);
    let out = f.hm(&[]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("no recorded pull request"));
    assert!(f.worktree.exists());
    assert_eq!(f.calls(), "");
}

#[test]
fn keep_remote_leaves_the_remote_branch() {
    let f = fixture(true);
    let out = f.hm(&["--keep-remote"]);
    assert!(out.status.success(), "{out:?}");
    assert!(!f.worktree.exists());
    assert_eq!(f.local_branches(), "");
    assert_eq!(
        f.remote_branches(),
        format!("refs/heads/hm/t1 {}", f.commit)
    );
    assert!(f.store().cleaned("t1").unwrap().is_some());
}

#[test]
fn an_open_pull_request_on_the_branch_is_refused_and_nothing_is_removed() {
    let f = fixture(true);
    let other = "https://example.test/pull/7";
    std::fs::write(f.tmp.0.join("list"), format!(r#"[{{"url":"{other}"}}]"#)).unwrap();
    let out = f.hm(&[]);
    assert!(!out.status.success(), "{out:?}");
    assert!(stderr(&out).contains(other), "{}", stderr(&out));
    assert!(
        f.calls()
            .contains("pr\nlist\n--repo\ngithub.com/acme/pull\n--base\nhm/t1\n"),
        "{}",
        f.calls()
    );
    assert!(
        f.calls()
            .contains("--base\nhm/t1\n--state\nopen\n--json\nurl")
    );
    assert_kept(&f);
}

#[test]
fn a_failing_pr_list_is_refused_and_nothing_is_removed() {
    let f = fixture(true);
    std::fs::write(f.tmp.0.join("listfail"), "").unwrap();
    let out = f.hm(&[]);
    assert!(!out.status.success(), "{out:?}");
    assert!(stderr(&out).contains("list broke"), "{}", stderr(&out));
    assert_kept(&f);
}

#[test]
fn an_unusable_pr_list_answer_is_refused_and_nothing_is_removed() {
    for body in [
        r#"[{"url":null}]"#,
        r#"{"url":"x"}"#,
        "[{}]",
        "null",
        "nonsense",
    ] {
        let f = fixture(true);
        std::fs::write(f.tmp.0.join("list"), body).unwrap();
        let out = f.hm(&[]);
        assert!(!out.status.success(), "{body}: {out:?}");
        assert_kept(&f);
    }
}

#[test]
fn keep_remote_does_not_list_pull_requests() {
    let f = fixture(true);
    std::fs::write(f.tmp.0.join("listfail"), "").unwrap();
    let out = f.hm(&["--keep-remote"]);
    assert!(out.status.success(), "{out:?}");
    assert!(!f.calls().contains("pr\nlist"), "{}", f.calls());
}

#[test]
fn an_uncommitted_file_stops_the_clean_with_gits_message() {
    let f = fixture(true);
    std::fs::write(f.worktree.join("wip.txt"), "x").unwrap();
    let out = f.hm(&[]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("contains modified or untracked files"),
        "{}",
        stderr(&out)
    );
    assert!(f.worktree.exists());
    assert_ne!(f.local_branches(), "");
    assert_ne!(f.remote_branches(), "");
    assert!(f.store().cleaned("t1").unwrap().is_none());
}

#[test]
fn a_moved_remote_branch_is_an_error_and_the_thread_is_not_cleaned() {
    let f = fixture(true);
    // Another commit lands on the remote branch after the pull request.
    let other = f.tmp.0.join("other");
    sh(
        &f.tmp.0,
        &[
            "clone",
            "-q",
            f.remote.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    sh(&other, &["checkout", "-q", "hm/t1"]);
    std::fs::write(other.join("c.txt"), "3").unwrap();
    sh(&other, &["add", "."]);
    sh(&other, &["commit", "-q", "-m", "moved"]);
    sh(&other, &["push", "-q", "origin", "hm/t1"]);
    let moved = sh(&other, &["rev-parse", "HEAD"]);

    let out = f.hm(&[]);
    assert!(!out.status.success(), "{out:?}");
    assert!(stderr(&out).contains("Git said"), "{}", stderr(&out));
    assert_eq!(f.remote_branches(), format!("refs/heads/hm/t1 {moved}"));
    assert!(!f.worktree.exists());
    assert_eq!(f.local_branches(), "");
    assert!(f.store().cleaned("t1").unwrap().is_none());

    let again = f.hm(&["--keep-remote"]);
    assert!(again.status.success(), "{again:?}");
    assert!(f.store().cleaned("t1").unwrap().is_some());
}

#[test]
fn a_local_branch_past_the_recorded_commit_is_refused_and_nothing_is_removed() {
    let f = fixture(true);
    std::fs::write(f.worktree.join("c.txt"), "3").unwrap();
    sh(&f.worktree, &["add", "."]);
    sh(&f.worktree, &["commit", "-q", "-m", "more"]);
    let moved = sh(&f.worktree, &["rev-parse", "HEAD"]);
    let out = f.hm(&[]);
    assert!(!out.status.success(), "{out:?}");
    let err = stderr(&out);
    assert!(err.contains(&moved) && err.contains(&f.commit), "{err}");
    assert!(f.worktree.exists());
    assert_eq!(sh(&f.repo, &["rev-parse", "hm/t1"]), moved);
    assert_eq!(
        f.remote_branches(),
        format!("refs/heads/hm/t1 {}", f.commit)
    );
    assert!(f.store().cleaned("t1").unwrap().is_none());
}

#[test]
fn a_branch_git_refuses_to_delete_is_reported_and_the_thread_is_not_cleaned() {
    let f = fixture(true);
    sh(
        &f.repo,
        &["worktree", "remove", f.worktree.to_str().unwrap()],
    );
    sh(&f.repo, &["checkout", "-q", "hm/t1"]);
    let out = f.hm(&[]);
    assert!(!out.status.success(), "{out:?}");
    let err = stderr(&out);
    assert!(err.contains("Git said"), "{err}");
    // Git's own diagnostic names where the branch is checked out.
    let place = f.repo.file_name().unwrap().to_string_lossy().into_owned();
    assert!(err.contains(&place), "{err}");
    assert_ne!(f.local_branches(), "");
    assert_ne!(f.remote_branches(), "");
    assert!(f.store().cleaned("t1").unwrap().is_none());
}

#[test]
fn a_remote_branch_already_gone_is_not_an_error() {
    let f = fixture(true);
    sh(&f.remote, &["update-ref", "-d", "refs/heads/hm/t1"]);
    let out = f.hm(&[]);
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).contains("already gone"), "{}", stdout(&out));
    assert!(!f.worktree.exists());
    assert_eq!(f.local_branches(), "");
    assert!(f.store().cleaned("t1").unwrap().is_some());
}

#[test]
fn a_failing_remote_leaves_the_thread_not_cleaned_until_keep_remote() {
    let f = fixture(true);
    let missing = f.tmp.0.join("no-such-remote.git");
    sh(
        &f.repo,
        &["remote", "set-url", "origin", missing.to_str().unwrap()],
    );
    let out = f.hm(&[]);
    assert!(!out.status.success(), "{out:?}");
    assert!(stderr(&out).contains("Git said"), "{}", stderr(&out));
    assert!(f.store().cleaned("t1").unwrap().is_none());
    // The worktree and local branch went before the remote was asked.
    assert!(!f.worktree.exists());
    assert_eq!(f.local_branches(), "");

    let again = f.hm(&["--keep-remote"]);
    assert!(again.status.success(), "{again:?}");
    assert!(f.store().cleaned("t1").unwrap().is_some());
}

#[test]
fn a_worktree_and_branch_already_removed_by_hand_is_fine() {
    let f = fixture(true);
    sh(
        &f.repo,
        &["worktree", "remove", f.worktree.to_str().unwrap()],
    );
    sh(&f.repo, &["branch", "-D", "hm/t1"]);
    let out = f.hm(&[]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(f.remote_branches(), "");
    assert!(f.store().cleaned("t1").unwrap().is_some());
}

#[test]
fn abandon_removes_the_worktree_and_branch_of_a_stalled_thread_with_no_pull_request() {
    let f = fixture(false);
    let conn = rusqlite::Connection::open(f.run_dir.join("run.db")).unwrap();
    let changed = conn
        .execute("UPDATE threads SET phase = 'stalled' WHERE id = 't1'", [])
        .unwrap();
    assert_eq!(changed, 1);
    drop(conn);
    let out = f.hm(&["--abandon"]);
    assert!(out.status.success(), "{out:?}");
    assert!(!f.worktree.exists());
    assert_eq!(f.local_branches(), "");
    assert_eq!(
        f.remote_branches(),
        format!("refs/heads/hm/t1 {}", f.commit)
    );
    assert!(f.store().cleaned("t1").unwrap().is_some());
    assert_eq!(f.calls(), "");
    let again = f.hm(&["--abandon"]);
    assert!(again.status.success(), "{again:?}");
    assert!(stdout(&again).contains("already cleaned"));
}

#[test]
fn abandon_with_a_recorded_pull_request_is_refused_and_nothing_is_removed() {
    let f = fixture(true);
    let out = f.hm(&["--abandon"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains(&format!(
            "thread t1 has a recorded pull request {URL}; run hm clean without --abandon once it is merged"
        )),
        "{}",
        stderr(&out)
    );
    assert_kept(&f);
    assert_eq!(f.calls(), "");
}

#[test]
fn abandon_with_an_untracked_file_stops_with_gits_message() {
    let f = fixture(false);
    std::fs::write(f.worktree.join("wip.txt"), "x").unwrap();
    let out = f.hm(&["--abandon"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("contains modified or untracked files"),
        "{}",
        stderr(&out)
    );
    assert!(f.worktree.exists());
    assert_ne!(f.local_branches(), "");
    assert!(f.store().cleaned("t1").unwrap().is_none());
}

#[test]
fn no_recorded_pull_request_without_abandon_gets_a_hint() {
    let f = fixture(false);
    let out = f.hm(&[]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains(
            "thread t1 has no recorded pull request; nothing to clean (--abandon removes its worktree and local branch)"
        ),
        "{}",
        stderr(&out)
    );
    assert!(f.worktree.exists());
}

/// A work database in the repository's `.git/hm` that records `t1` as the
/// attempt of a task in `state`.
fn record_task(f: &Fixture, state: &str) {
    let dir = f.repo.join(".git").join("hm");
    std::fs::create_dir_all(&dir).unwrap();
    let conn = rusqlite::Connection::open(dir.join("work.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE tasks (plan_id TEXT NOT NULL, key TEXT NOT NULL, state TEXT NOT NULL,
            reason TEXT, pr_url TEXT, merge_commit TEXT, PRIMARY KEY (plan_id, key));
         CREATE TABLE attempts (id INTEGER PRIMARY KEY AUTOINCREMENT, plan_id TEXT NOT NULL,
            key TEXT NOT NULL, number INTEGER NOT NULL, thread_id TEXT NOT NULL UNIQUE);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO tasks (plan_id, key, state, pr_url) VALUES ('p', 'a', ?1, ?2)",
        rusqlite::params![state, URL],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO attempts (plan_id, key, number, thread_id) VALUES ('p', 'a', 1, 't1')",
        [],
    )
    .unwrap();
}

#[test]
fn a_closed_pull_request_of_a_cancelled_task_is_cleaned() {
    let f = fixture(true);
    record_task(&f, "cancelled");
    f.set_state("CLOSED");
    let out = f.hm(&[]);
    assert!(out.status.success(), "{out:?}");
    assert!(!f.worktree.exists());
    assert_eq!(f.local_branches(), "");
    assert_eq!(f.remote_branches(), "");
    assert!(f.store().cleaned("t1").unwrap().is_some());
}

#[test]
fn an_open_pull_request_of_a_cancelled_task_is_refused_and_nothing_is_changed() {
    let f = fixture(true);
    record_task(&f, "cancelled");
    f.set_state("OPEN");
    let out = f.hm(&[]);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        stderr(&out).contains(&format!(
            "the pull request {URL} is OPEN; close it on GitHub, then run hm clean again; nothing was changed"
        )),
        "{}",
        stderr(&out)
    );
    assert_kept(&f);
}

#[test]
fn a_closed_pull_request_of_a_task_that_is_not_cancelled_is_refused() {
    let f = fixture(true);
    record_task(&f, "pr_open");
    f.set_state("CLOSED");
    let out = f.hm(&[]);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        stderr(&out).contains("is CLOSED, not MERGED"),
        "{}",
        stderr(&out)
    );
    assert_kept(&f);
}

#[test]
fn a_closed_pull_request_with_no_work_database_is_refused() {
    let f = fixture(true);
    f.set_state("CLOSED");
    let out = f.hm(&[]);
    assert!(!out.status.success(), "{out:?}");
    assert_kept(&f);
}

#[test]
fn a_merged_head_is_checked_against_the_branch_run_json_records() {
    let f = fixture(true);
    let remote = f.remote.to_str().unwrap();
    // A commit with the approved tree that only `poc` contains; `main` stays
    // at the base.
    let base = sh(&f.repo, &["rev-parse", &format!("{}^", f.commit)]);
    let head = sh(
        &f.repo,
        &[
            "commit-tree",
            &format!("{}^{{tree}}", f.commit),
            "-p",
            &base,
            "-m",
            "squash",
        ],
    );
    sh(
        &f.repo,
        &["push", "-q", "origin", &format!("{base}:refs/heads/main")],
    );
    sh(
        &f.repo,
        &["push", "-q", "origin", &format!("{head}:refs/heads/poc")],
    );
    std::fs::write(f.tmp.0.join("head"), &head).unwrap();
    let publish = |branch: &str| {
        let path = f.run_dir.join("run.json");
        let mut cfg: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        cfg["publish"] = serde_json::json!({"remote": "origin", "push_url": remote,
                                            "repo": "acme/pull", "branch": branch});
        std::fs::write(&path, cfg.to_string()).unwrap();
    };
    publish("main");
    let out = f.hm(&["--keep-remote"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(f.store().cleaned("t1").unwrap().is_none());
    publish("poc");
    let out = f.hm(&["--keep-remote"]);
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).contains("is in poc"), "{}", stdout(&out));
    assert!(f.store().cleaned("t1").unwrap().is_some());
}

#[test]
fn abandon_with_keep_remote_is_refused() {
    let f = fixture(false);
    let out = f.hm(&["--abandon", "--keep-remote"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("--abandon never touches the remote; drop --keep-remote"),
        "{}",
        stderr(&out)
    );
    assert!(f.worktree.exists());
    assert_ne!(f.local_branches(), "");
    assert!(f.store().cleaned("t1").unwrap().is_none());
}

//! `hm pr` against a local bare remote and a fake `gh`.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::*;
use hm::engine::FILED_BY_BUILDER;
use hm::model::*;
use hm::store::Store;

const ID: &str = "t1";
const URL: &str = "https://example.test/pull/1";
const VIEWED: &str = "https://example.test/pull/7";
const SECRET_OUTSIDE: &str = "OUTSIDE-SECRET-VULN";
const SECRET_BUILDER: &str = "BUILDER-SECRET-VULN";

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
    gh: PathBuf,
    approved: String,
    later: String,
}

impl Fixture {
    fn path(&self, name: &str) -> PathBuf {
        self.tmp.0.join(name)
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.path("calls")).unwrap_or_default()
    }

    /// `hm pr` with `--repo org/repo`: the bare remote is a local path.
    fn hm(&self, extra: &[&str]) -> Output {
        let mut args = vec!["--repo", "org/repo"];
        args.extend(extra);
        self.hm_no_repo(&args)
    }

    fn hm_no_repo(&self, extra: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_hm"))
            .arg("pr")
            .arg("--run-dir")
            .arg(&self.run_dir)
            .args(extra)
            .env("HM_GH", &self.gh)
            .output()
            .unwrap()
    }

    fn remote_branches(&self) -> String {
        sh(
            &self.remote,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        )
    }
}

/// A repository with an approved commit and a later one, a bare remote, and
/// a thread in `run.db` that finished in `phase`.
fn fixture(approve: bool) -> Fixture {
    fixture_with(approve, "The summary of the change.")
}

fn fixture_with(approve: bool, summary: &str) -> Fixture {
    fixture_full(approve, summary, false)
}

/// With `protected`, the approved commit adds `.hm/x` to a base commit.
fn fixture_full(approve: bool, summary: &str, protected: bool) -> Fixture {
    let tmp = TempDir::new("pr");
    let repo = tmp.0.join("repo");
    let remote = tmp.0.join("remote.git");
    let run_dir = tmp.0.join("run");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&run_dir).unwrap();
    sh(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "1").unwrap();
    sh(&repo, &["add", "."]);
    sh(&repo, &["commit", "-q", "-m", "approved"]);
    let mut base = sh(&repo, &["rev-parse", "HEAD"]);
    if protected {
        std::fs::create_dir_all(repo.join(".hm")).unwrap();
        std::fs::write(repo.join(".hm/x"), "x").unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-q", "-m", "protected"]);
    }
    let approved = sh(&repo, &["rev-parse", "HEAD"]);
    if !protected {
        base = approved.clone();
    }
    std::fs::write(repo.join("a.txt"), "2").unwrap();
    sh(&repo, &["commit", "-q", "-am", "later"]);
    let later = sh(&repo, &["rev-parse", "HEAD"]);
    sh(&tmp.0, &["init", "-q", "--bare", remote.to_str().unwrap()]);
    sh(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );

    // The worktree never exists: the push must not need it.
    let cfg = serde_json::json!({
        "id": ID, "repo": repo, "worktree": run_dir.join("worktree"),
        "branch": "hm/t1", "base_commit": base, "task": "# Add the thing\n\nDo it.",
        "gate": "sh /Users/alice/gate.sh",
    });
    std::fs::write(run_dir.join("run.json"), cfg.to_string()).unwrap();

    let mut store = Store::open(run_dir.join("run.db")).unwrap();
    let task = store.create_thread(&config(), 0).unwrap();
    let g = store.claim(TID, task, "w", 1, LEASE).unwrap().unwrap();
    let mut req = request("b1", task, g, &approved);
    req.body = summary.to_string();
    let new_findings = vec![NewFinding {
        key: "bf".into(),
        summary: SECRET_BUILDER.into(),
        severity: "serious".into(),
        filed_by: FILED_BY_BUILDER.to_string(),
    }];
    store
        .submit_with_findings(TID, &req, 2, true, &new_findings)
        .unwrap()
        .unwrap();
    store.gate_result(TID, 1, true, "ok", 3).unwrap().unwrap();
    if approve {
        let rr = store.outstanding(TID).unwrap().unwrap().id;
        let g = store.claim(TID, rr, "r", 4, LEASE).unwrap().unwrap();
        let mut ok = approval("rev1", rr, g, &approved);
        ok.body = serde_json::json!({
            "verdict": "approved", "commit": approved, "approach_sound": true,
            "summary": "fine",
            "issues": [
                { "id": "n1", "severity": "minor", "scope": "task", "summary": "rename x" },
                { "id": "o1", "severity": "blocking", "scope": "outside",
                  "summary": SECRET_OUTSIDE },
            ],
        })
        .to_string();
        let outside = vec![NewFinding {
            key: "o1".into(),
            summary: SECRET_OUTSIDE.into(),
            severity: "blocking".into(),
            filed_by: "reviewer".into(),
        }];
        store
            .submit_with_findings(TID, &ok, 5, true, &outside)
            .unwrap()
            .unwrap();
        assert_eq!(store.thread(TID).unwrap().phase, Phase::Approved);
    }
    drop(store);

    // The fake gh: logs each call's arguments, keeps the title and body, and
    // pretends a pull request exists when the file `exists` is present.
    let gh = tmp.0.join("gh");
    let script = r#"#!/bin/sh
d=$(dirname "$0")
{ printf 'cwd=%s\n' "$(pwd)"; printf '%s\n' "$@"; echo ---; } >> "$d/calls"
if [ "$1 $2" = "pr create" ]; then
  while [ $# -gt 0 ]; do
    case "$1" in --body-file) cp "$2" "$d/body";; --title) printf '%s' "$2" > "$d/title";; esac
    shift
  done
  if [ -f "$d/exists" ]; then
    echo 'a pull request for branch "hm/t1" into branch "main" already exists:' >&2
    if [ -s "$d/exists" ]; then cat "$d/exists" >&2; fi
    exit 1
  fi
  echo "https://example.test/pull/1"
elif [ "$1 $2" = "pr view" ]; then
  echo '{"url":"https://example.test/pull/7"}'
elif [ "$1 $2" = "stack link" ]; then
  if [ -f "$d/linkhang" ]; then
    ( sleep 3; echo late > "$d/marker" ) &
    sleep 30
  fi
  if [ -f "$d/linkfail" ]; then
    echo "stack link failed" >&2
    echo "no extension" >&2
    echo >&2
    exit 1
  fi
else
  exit 9
fi
"#;
    std::fs::write(&gh, script).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();

    Fixture {
        tmp,
        repo,
        remote,
        run_dir,
        gh,
        approved,
        later,
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

#[test]
fn a_commit_that_changes_dot_hm_is_refused_before_any_push() {
    let f = fixture_full(true, "The summary of the change.", true);
    for extra in [&[][..], &["--dry-run"][..]] {
        let o = f.hm(extra);
        assert!(!o.status.success(), "{o:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(
            err.contains("the approved commit changes protected paths: .hm/x; nothing was pushed"),
            "{err}"
        );
    }
    assert_eq!(f.remote_branches(), "");
    assert_eq!(f.calls(), "");
}

#[test]
fn pushes_the_approved_commit_records_and_prints_the_url() {
    let f = fixture(true);
    let out = f.hm(&["--base", "main", "--draft"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out), URL);

    // Exactly the approved commit, not the later one, and nothing else.
    assert_eq!(
        f.remote_branches(),
        format!("refs/heads/hm/t1 {}", f.approved)
    );
    assert_ne!(f.approved, f.later);

    let calls = f.calls();
    assert!(
        calls.starts_with(&format!(
            "cwd={}",
            std::fs::canonicalize(&f.repo).unwrap().display()
        )),
        "{calls}"
    );
    for want in [
        "pr\ncreate",
        "--head\nhm/t1",
        "--title\nAdd the thing",
        "--base\nmain",
        "--draft",
    ] {
        assert!(calls.contains(want), "{want} not in {calls}");
    }

    let store = Store::open(f.run_dir.join("run.db")).unwrap();
    let pr = store.pull_request(ID).unwrap().unwrap();
    assert_eq!(
        (
            pr.url.as_str(),
            pr.remote.as_str(),
            pr.branch.as_str(),
            pr.commit.as_str()
        ),
        (URL, "origin", "hm/t1", f.approved.as_str())
    );

    // The body carries the task, the change, the checks and the task notes,
    // and nothing filed outside the task.
    let body = std::fs::read_to_string(f.path("body")).unwrap();
    assert!(body.contains("## Task") && body.contains("Do it."));
    assert!(body.contains("The summary of the change."));
    assert!(body.contains("approved in round 1 of 2"));
    assert!(body.contains("- [minor] rename x"));
    for secret in [SECRET_OUTSIDE, SECRET_BUILDER] {
        assert!(!body.contains(secret), "{body}");
    }
    assert!(!body.to_lowercase().contains("backlog"), "{body}");

    let status = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["status", "--run-dir"])
        .arg(&f.run_dir)
        .output()
        .unwrap();
    assert!(stdout(&status).contains(URL), "{status:?}");
}

#[test]
fn without_base_or_draft_gh_gets_neither() {
    let f = fixture(true);
    assert!(f.hm(&[]).status.success());
    let calls = f.calls();
    assert!(
        !calls.contains("--base") && !calls.contains("--draft"),
        "{calls}"
    );
}

#[test]
fn a_second_run_prints_the_url_without_pushing_or_calling_gh() {
    let f = fixture(true);
    assert!(f.hm(&[]).status.success());
    let calls = f.calls();
    // Make a push impossible: a second push would now fail.
    sh(&f.repo, &["remote", "set-url", "origin", "/nonexistent"]);
    let again = f.hm(&[]);
    assert!(again.status.success(), "{again:?}");
    assert_eq!(stdout(&again), URL);
    assert_eq!(f.calls(), calls);
}

#[test]
fn an_unapproved_thread_is_refused_and_pushes_nothing() {
    let f = fixture(false);
    let out = f.hm(&[]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("not approved"), "{err}");
    assert_eq!(f.remote_branches(), "");
    assert_eq!(f.calls(), "");
    let store = Store::open(f.run_dir.join("run.db")).unwrap();
    assert!(store.pull_request(ID).unwrap().is_none());
}

#[test]
fn an_existing_pull_request_is_found_with_gh_pr_view() {
    let f = fixture(true);
    std::fs::write(f.path("exists"), "").unwrap();
    let out = f.hm(&[]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out), VIEWED);
    assert!(
        f.calls().contains("pr\nview\nhm/t1\n--json\nurl"),
        "{}",
        f.calls()
    );
    let store = Store::open(f.run_dir.join("run.db")).unwrap();
    assert_eq!(store.pull_request(ID).unwrap().unwrap().url, VIEWED);
}

fn want_for() -> String {
    "--repo\norg/repo\n".to_string()
}

#[test]
fn no_tag_rides_along_even_with_follow_tags_configured() {
    let f = fixture(true);
    sh(&f.repo, &["config", "tag.gpgSign", "false"]);
    sh(&f.repo, &["tag", "-a", "-m", "release", "v1", &f.approved]);
    sh(&f.repo, &["config", "push.followTags", "true"]);
    assert!(f.hm(&[]).status.success());
    assert_eq!(
        f.remote_branches(),
        format!("refs/heads/hm/t1 {}", f.approved)
    );
}

#[test]
fn gh_gets_the_repo_given_unchanged_for_create_and_view() {
    let f = fixture(true);
    assert!(f.hm(&[]).status.success());
    assert_eq!(f.calls().matches(&want_for()).count(), 1, "{}", f.calls());

    let g = fixture(true);
    std::fs::write(g.path("exists"), "").unwrap();
    assert!(g.hm(&[]).status.success());
    assert_eq!(g.calls().matches(&want_for()).count(), 2, "{}", g.calls());
}

#[test]
fn an_alias_another_host_or_a_local_path_needs_repo() {
    for url in [
        "git@github-work:org/repo.git",
        "https://tok-SECRET@ghe.example/org/repo.git",
        "https://example.org?tok-SECRET@github.com/org/repo",
        "SET-LATER-LOCAL-PATH",
    ] {
        let f = fixture(true);
        let url = if url.starts_with("SET") {
            f.remote.to_str().unwrap()
        } else {
            url
        };
        sh(&f.repo, &["remote", "set-url", "origin", url]);
        let out = f.hm_no_repo(&[]);
        assert!(!out.status.success(), "{url}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("--repo") && !err.contains("tok-SECRET"),
            "{err}"
        );
        assert_eq!(f.remote_branches(), "", "{url}");
        assert_eq!(f.calls(), "", "{url}");
        let store = Store::open(f.run_dir.join("run.db")).unwrap();
        assert!(store.pull_request(ID).unwrap().is_none());
    }
}

#[test]
fn a_plain_github_ssh_remote_gives_gh_the_derived_repo() {
    let f = fixture(true);
    let transport = f.path("transport");
    std::fs::write(
        &transport,
        format!(
            "#!/bin/sh\nexec git receive-pack '{}'\n",
            f.remote.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&transport, std::fs::Permissions::from_mode(0o755)).unwrap();
    sh(
        &f.repo,
        &[
            "remote",
            "set-url",
            "origin",
            "ssh://git@github.com/org/repo",
        ],
    );
    sh(
        &f.repo,
        &["config", "core.sshCommand", transport.to_str().unwrap()],
    );
    let out = f.hm_no_repo(&[]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        f.remote_branches(),
        format!("refs/heads/hm/t1 {}", f.approved)
    );
    assert_eq!(f.calls().matches(&want_for()).count(), 1, "{}", f.calls());
}

#[test]
fn dry_run_is_only_for_pr() {
    let f = fixture(true);
    let out = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["status", "--dry-run", "--run-dir"])
        .arg(&f.run_dir)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("only for `hm pr`"));
    let out = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["backlog", "close", "--id", "1", "--dry-run"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("only for `hm pr`"));
}

#[test]
fn dry_run_prints_the_text_and_does_nothing_else() {
    let f = fixture_with(true, "Described the change.");
    let out = f.hm_no_repo(&["--dry-run"]);
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    assert_eq!(text.lines().next(), Some("Title: Add the thing"), "{text}");
    assert!(text.contains("## Task") && text.contains("Described the change."));
    assert!(!text.contains("sh /Users/alice/gate.sh") && !text.contains("/Users/alice"));
    assert!(text.contains(&format!("The gate passed on `{}`.", f.approved)));
    assert_eq!(f.remote_branches(), "");
    assert_eq!(f.calls(), "");
    let store = Store::open(f.run_dir.join("run.db")).unwrap();
    assert!(store.pull_request(ID).unwrap().is_none());

    let g = fixture(false);
    let out = g.hm_no_repo(&["--dry-run"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not approved"));
}

#[test]
fn inherited_git_environment_cannot_redirect_the_push() {
    let f = fixture(true);
    let other = f.path("other");
    sh(
        &f.tmp.0,
        &[
            "clone",
            "-q",
            f.repo.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    let out = Command::new(env!("CARGO_BIN_EXE_hm"))
        .arg("pr")
        .arg("--run-dir")
        .arg(&f.run_dir)
        .args(["--repo", "org/repo"])
        .env("HM_GH", &f.gh)
        .env("GIT_DIR", other.join(".git"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        f.remote_branches(),
        format!("refs/heads/hm/t1 {}", f.approved)
    );
    // The clone's own origin is the repository; nothing arrived there.
    assert_eq!(sh(&f.repo, &["branch", "--list", "hm/t1"]), "");
}

#[test]
fn recovery_requires_the_viewed_pull_request_to_be_the_one_gh_named() {
    // The diagnostic names the pull request that blocks this one.
    let f = fixture(true);
    std::fs::write(f.path("exists"), format!("{VIEWED}\n")).unwrap();
    let out = f.hm(&[]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out), VIEWED);

    // The view finds a different pull request (another base): not recorded.
    let g = fixture(true);
    std::fs::write(g.path("exists"), "https://example.test/pull/99\n").unwrap();
    let out = g.hm(&[]);
    assert!(!out.status.success());
    let store = Store::open(g.run_dir.join("run.db")).unwrap();
    assert!(store.pull_request(ID).unwrap().is_none());
}

#[test]
fn the_body_file_is_removed_and_existing_files_are_left_alone() {
    let f = fixture(true);
    std::fs::write(f.run_dir.join("pr-body.md"), "mine").unwrap();
    assert!(f.hm(&[]).status.success());
    assert_eq!(
        std::fs::read_to_string(f.run_dir.join("pr-body.md")).unwrap(),
        "mine"
    );
    let left = std::fs::read_dir(&f.run_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("pr-body-"))
        .count();
    assert_eq!(left, 0);
}

#[test]
fn an_unconfigured_remote_is_refused_before_anything_is_pushed() {
    let f = fixture(true);
    // A path that git push would accept as a destination.
    let out = f.hm(&["--remote", f.remote.to_str().unwrap()]);
    assert!(!out.status.success());
    assert_eq!(f.remote_branches(), "");
    assert_eq!(f.calls(), "");
}

#[test]
fn a_remote_with_two_push_urls_is_refused_and_nothing_is_pushed() {
    for extra in [&[][..], &["--repo", "org/repo"][..]] {
        let f = fixture(true);
        let second = f.path("second.git");
        sh(
            &f.tmp.0,
            &["init", "-q", "--bare", second.to_str().unwrap()],
        );
        sh(
            &f.repo,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                f.remote.to_str().unwrap(),
            ],
        );
        sh(
            &f.repo,
            &[
                "remote",
                "set-url",
                "--add",
                "--push",
                "origin",
                second.to_str().unwrap(),
            ],
        );
        let out = f.hm_no_repo(extra);
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("origin") && err.contains("single push URL"),
            "{err}"
        );
        assert_eq!(f.remote_branches(), "");
        assert_eq!(sh(&second, &["for-each-ref"]), "");
        assert_eq!(f.calls(), "");
        let store = Store::open(f.run_dir.join("run.db")).unwrap();
        assert!(store.pull_request(ID).unwrap().is_none());
    }
}

#[test]
fn a_failing_push_records_nothing_and_does_not_call_gh() {
    let f = fixture(true);
    sh(&f.repo, &["remote", "set-url", "origin", "/nonexistent"]);
    let out = f.hm(&[]);
    assert!(!out.status.success());
    assert_eq!(f.calls(), "");
    let store = Store::open(f.run_dir.join("run.db")).unwrap();
    assert!(store.pull_request(ID).unwrap().is_none());
}

#[test]
fn a_thread_without_a_work_database_creates_none() {
    let f = fixture(true);
    let out = f.hm(&["--base", "main"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out), URL);
    assert!(out.stderr.is_empty(), "{out:?}");
    assert!(!f.repo.join(".git/hm/work.db").exists());
}

#[test]
fn the_run_of_a_cancelled_task_is_refused_before_any_push() {
    let f = fixture(true);
    let conn = hm::approval::open(&f.repo).unwrap();
    conn.execute(
        "INSERT INTO tasks (plan_id, key, state) VALUES ('p1', 'k', 'cancelled')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO attempts (plan_id, key, number, thread_id, run_dir, start_commit,
             task_text, config_text, publish_json, approval_id, outcome, approved_commit,
             created_at)
         VALUES ('p1', 'k', 1, 'p1-k-1', ?1, 'abc', 't', '{}', '{}', 1, 'approved', ?2, 0)",
        rusqlite::params![f.run_dir.to_str().unwrap().as_bytes(), f.approved],
    )
    .unwrap();
    for extra in [&[][..], &["--dry-run"][..]] {
        let o = f.hm(extra);
        assert!(!o.status.success(), "{o:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(
            err.contains("task k of p1 is cancelled; nothing was pushed"),
            "{err}"
        );
    }
    assert_eq!(f.remote_branches(), "");
    assert_eq!(f.calls(), "");
    conn.execute("UPDATE tasks SET state = 'cancelling'", [])
        .unwrap();
    for extra in [&[][..], &["--dry-run"][..]] {
        let o = f.hm(extra);
        assert!(!o.status.success(), "{o:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(
            err.contains("task k of p1 is being cancelled; nothing was pushed"),
            "{err}"
        );
    }
    assert_eq!(f.remote_branches(), "");
    assert_eq!(f.calls(), "");
    conn.execute("UPDATE tasks SET state = 'approved'", [])
        .unwrap();
    let o = f.hm(&["--dry-run"]);
    assert!(o.status.success(), "{o:?}");
}

/// A stacked task `k` (run folder `f.run_dir`, started at `start`) on parent `a`
/// in `parent_state`, with the recorded destination `main` on the bare remote.
/// `outcome` is the outcome of k's attempt.
fn stacked(f: &Fixture, parent_state: &str, start: &str, state: &str, outcome: Option<&str>) {
    let conn = hm::approval::open(&f.repo).unwrap();
    for (key, st) in [("a", parent_state), ("k", state)] {
        conn.execute(
            "INSERT INTO tasks (plan_id, key, state) VALUES ('p1', ?1, ?2)",
            rusqlite::params![key, st],
        )
        .unwrap();
    }
    let attempt =
        |key: &str, dir: &Path, start: &str, outcome: Option<&str>, parent: Option<&str>| {
            conn.execute(
                "INSERT INTO attempts (plan_id, key, number, thread_id, run_dir, start_commit,
                 task_text, config_text, publish_json, approval_id, outcome, approved_commit,
                 created_at, parent_key)
             VALUES ('p1', ?1, 1, ?2, ?3, ?4, 't', '{}', '{}', 1, ?5, ?6, 0, ?7)",
                rusqlite::params![
                    key,
                    format!("p1-{key}-1"),
                    dir.to_str().unwrap().as_bytes(),
                    start,
                    outcome,
                    outcome.map(|_| f.approved.clone()),
                    parent
                ],
            )
            .unwrap();
        };
    attempt(
        "a",
        &f.path("parent-run"),
        &f.approved,
        Some("approved"),
        None,
    );
    attempt("k", &f.run_dir, start, outcome, Some("a"));
    set_publish(f, f.remote.to_str().unwrap());
}

fn set_publish(f: &Fixture, push_url: &str) {
    let path = f.run_dir.join("run.json");
    let mut cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    cfg["publish"] = serde_json::json!({
        "remote": "origin", "push_url": push_url, "repo": "org/repo", "branch": "main",
    });
    std::fs::write(&path, cfg.to_string()).unwrap();
}

fn task_state(f: &Fixture, key: &str) -> String {
    hm::approval::open(&f.repo)
        .unwrap()
        .query_row(
            "SELECT state FROM tasks WHERE plan_id = 'p1' AND key = ?1",
            [key],
            |r| r.get(0),
        )
        .unwrap()
}

fn set_parent(f: &Fixture, state: &str) {
    hm::approval::open(&f.repo)
        .unwrap()
        .execute("UPDATE tasks SET state = ?1 WHERE key = 'a'", [state])
        .unwrap();
}

/// A commit on the remote's `main` that holds `later`'s tree but not `later`.
fn squash_into_main(f: &Fixture) {
    let squash = sh(
        &f.repo,
        &[
            "commit-tree",
            &format!("{}^{{tree}}", f.later),
            "-p",
            &f.approved,
            "-m",
            "squash",
        ],
    );
    sh(
        &f.repo,
        &[
            "push",
            "-q",
            "--force",
            "origin",
            &format!("{squash}:refs/heads/main"),
        ],
    );
}

fn fetched(f: &Fixture) -> String {
    sh(&f.repo, &["for-each-ref", "refs/hm"])
}

#[test]
fn a_stacked_run_with_an_open_parent_gets_the_parents_branch_as_base() {
    let f = fixture(true);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    let o = f.hm_no_repo(&["--dry-run"]);
    assert!(o.status.success(), "{o:?}");
    assert!(stdout(&o).contains("Base: hm/p1-a-1"), "{o:?}");
    let o = f.hm_no_repo(&[]);
    assert!(o.status.success(), "{o:?}");
    assert!(f.calls().contains("--base\nhm/p1-a-1"), "{}", f.calls());
    assert_eq!(task_state(&f, "k"), "pr_open");
    assert_eq!(fetched(&f), "");
}

#[test]
fn a_stacked_run_whose_attempt_has_no_outcome_still_gets_the_parents_branch() {
    let f = fixture(true);
    stacked(&f, "pr_open", &f.later, "approved", None);
    let o = f.hm_no_repo(&[]);
    assert!(o.status.success(), "{o:?}");
    assert!(f.calls().contains("--base\nhm/p1-a-1"), "{}", f.calls());
}

#[test]
fn a_parent_in_the_destination_with_the_start_commit_gives_its_branch() {
    let f = fixture(true);
    sh(&f.repo, &["push", "-q", "origin", "main"]);
    stacked(&f, "merged", &f.later, "approved", Some("approved"));
    let o = f.hm_no_repo(&[]);
    assert!(o.status.success(), "{o:?}");
    assert!(f.calls().contains("--base\nmain"), "{}", f.calls());
}

#[test]
fn a_parent_squashed_into_the_destination_refuses_and_pushes_nothing() {
    let f = fixture(true);
    sh(&f.repo, &["push", "-q", "origin", "main"]);
    squash_into_main(&f);
    stacked(&f, "merged", &f.later, "approved", Some("approved"));
    let before = f.remote_branches();
    let o = f.hm_no_repo(&[]);
    assert!(!o.status.success(), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    let want = format!(
        "k was started on a at {}, which is not in main (squash or rebase?); \
         cancel it and plan it again",
        f.later
    );
    assert!(err.contains(&want), "{err}");
    assert_eq!(f.remote_branches(), before);
    assert_eq!(f.calls(), "");
    assert_eq!(task_state(&f, "k"), "approved");
}

#[test]
fn a_recorded_url_is_printed_after_the_parent_was_squashed() {
    let f = fixture(true);
    sh(&f.repo, &["push", "-q", "origin", "main"]);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    assert!(f.hm_no_repo(&[]).status.success());
    let calls = f.calls();
    squash_into_main(&f);
    set_parent(&f, "merged");
    for extra in [&[][..], &["--dry-run"][..]] {
        let o = f.hm_no_repo(extra);
        assert!(o.status.success(), "{o:?}");
        assert_eq!(stdout(&o), URL);
    }
    assert_eq!(f.calls(), calls);
}

#[test]
fn a_cancelled_stacked_run_is_refused_as_cancelled_without_a_fetch() {
    let f = fixture(true);
    stacked(&f, "merged", &f.later, "cancelled", Some("approved"));
    for extra in [&[][..], &["--dry-run"][..]] {
        let o = f.hm_no_repo(extra);
        assert!(!o.status.success(), "{o:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.contains("task k of p1 is cancelled"), "{err}");
    }
    assert_eq!(fetched(&f), "");
    assert_eq!(f.calls(), "");
}

/// Leave k `pushing`: the push is made and `gh pr create` fails.
fn left_pushing(f: &Fixture) {
    std::fs::write(&f.gh, "#!/bin/sh\nexit 1\n").unwrap();
    let o = f.hm_no_repo(&[]);
    assert!(!o.status.success(), "{o:?}");
    assert_eq!(task_state(f, "k"), "pushing");
}

#[test]
fn a_pushing_task_whose_parent_was_squashed_goes_back_to_approved_and_cancels() {
    let f = fixture(true);
    sh(&f.repo, &["push", "-q", "origin", "main"]);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    // Every push to the remote is logged by a hook.
    let log = f.path("pushes");
    let hook = f.remote.join("hooks/pre-receive");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\necho push >> '{}'\ncat >/dev/null\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let pushes = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .count()
    };
    left_pushing(&f);
    assert!(f.remote_branches().contains("refs/heads/hm/t1"));
    assert_eq!(pushes(), 1);
    squash_into_main(&f);
    set_parent(&f, "merged");
    let before = f.remote_branches();
    let count = pushes();
    let o = f.hm_no_repo(&[]);
    assert_eq!(pushes(), count);
    assert!(!o.status.success(), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("(squash or rebase?)"),
        "{o:?}"
    );
    assert_eq!(task_state(&f, "k"), "approved");
    let mut conn = hm::approval::open(&f.repo).unwrap();
    assert!(hm::work::cancel(&mut conn, "p1", "k").is_ok());
    assert_eq!(task_state(&f, "k"), "cancelled");
    assert_eq!(f.remote_branches(), before);
}

#[test]
fn a_failed_fetch_leaves_a_pushing_task_pushing() {
    let f = fixture(true);
    sh(&f.repo, &["push", "-q", "origin", "main"]);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    left_pushing(&f);
    set_parent(&f, "merged");
    set_publish(&f, "/nonexistent");
    let o = f.hm_no_repo(&[]);
    assert!(!o.status.success(), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("cannot fetch"),
        "{o:?}"
    );
    assert_eq!(task_state(&f, "k"), "pushing");
}

const MARKER: &str = "SCAN-MARKER-FOUND-A-SECRET";

/// Record `body` as the scan script of the run and give it a worktree at the
/// approved commit.
fn with_scan(f: &Fixture, body: &str) -> PathBuf {
    let script = f.path("scan.sh");
    std::fs::write(&script, body).unwrap();
    let worktree = f.run_dir.join("worktree");
    sh(
        &f.repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            worktree.to_str().unwrap(),
            &f.approved,
        ],
    );
    let path = f.run_dir.join("run.json");
    let mut cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    cfg["scan"] = serde_json::json!(format!("sh {}", script.display()));
    std::fs::write(&path, cfg.to_string()).unwrap();
    worktree
}

fn both(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn a_scan_that_exits_0_lets_the_push_happen_and_its_output_stays_in_the_log() {
    let f = fixture(true);
    with_scan(&f, &format!("echo {MARKER}\necho oops >&2\n"));
    let o = f.hm(&[]);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(stdout(&o), URL);
    assert!(!both(&o).contains(MARKER));
    assert!(f.remote_branches().contains("refs/heads/hm/t1"));
    assert!(f.calls().contains("pr\ncreate"));
    let log = std::fs::read_to_string(f.run_dir.join("scan.log")).unwrap();
    assert!(log.contains(MARKER) && log.contains("oops"), "{log}");
}

#[test]
fn a_failing_scan_pushes_nothing_and_keeps_its_output_out_of_hm() {
    let f = fixture(true);
    sh(&f.repo, &["push", "-q", "origin", "main"]);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    with_scan(&f, &format!("echo {MARKER}\necho {MARKER} >&2\nexit 3\n"));
    let before = f.remote_branches();
    let o = f.hm_no_repo(&[]);
    assert!(!o.status.success(), "{o:?}");
    let log = std::fs::canonicalize(&f.run_dir).unwrap().join("scan.log");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains(&format!(
            "the scan refused the change (exit 3); nothing was pushed; see {}",
            log.display()
        )),
        "{err}"
    );
    assert!(!both(&o).contains(MARKER));
    assert!(std::fs::read_to_string(&log).unwrap().contains(MARKER));
    assert_eq!(f.remote_branches(), before);
    assert_eq!(f.calls(), "");
    assert_eq!(task_state(&f, "k"), "approved");
    let store = Store::open(f.run_dir.join("run.db")).unwrap();
    assert!(store.pull_request(ID).unwrap().is_none());
}

#[test]
fn the_scan_sees_its_environment_in_the_worktree_and_the_log_is_private() {
    let f = fixture(true);
    let worktree = with_scan(
        &f,
        "pwd -P\necho \"$HM_SCAN_BASE $HM_SCAN_HEAD $HM_SCAN_LOG\"\n",
    );
    // A log left by an earlier run is replaced.
    std::fs::write(f.run_dir.join("scan.log"), "OLD").unwrap();
    let o = f.hm(&[]);
    assert!(o.status.success(), "{o:?}");
    let path = f.run_dir.join("scan.log");
    let log = std::fs::read_to_string(&path).unwrap();
    let want = format!(
        "{}\n{} {} {}\n",
        std::fs::canonicalize(&worktree).unwrap().display(),
        f.approved,
        f.approved,
        std::fs::canonicalize(&path).unwrap().display()
    );
    assert_eq!(log, want);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn an_uncommitted_change_to_a_tracked_file_is_refused_before_the_scan_runs() {
    let f = fixture(true);
    let worktree = with_scan(&f, &format!("touch {}\n", f.path("ran").display()));
    std::fs::write(worktree.join("a.txt"), "edited").unwrap();
    let o = f.hm(&[]);
    assert!(!o.status.success(), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stderr).contains("uncommitted"));
    assert!(!f.path("ran").exists());
    assert!(!f.run_dir.join("scan.log").exists());
    assert_eq!(f.remote_branches(), "");
}

#[test]
fn dry_run_names_the_scan_without_running_it_and_a_recorded_url_skips_it() {
    let f = fixture(true);
    with_scan(&f, &format!("touch {}\n", f.path("ran").display()));
    let o = f.hm(&["--dry-run"]);
    assert!(o.status.success(), "{o:?}");
    assert!(stdout(&o).contains(&format!(
        "Scan: sh {} (not run)",
        f.path("scan.sh").display()
    )));
    assert!(!f.path("ran").exists());
    assert!(f.hm(&[]).status.success());
    assert!(f.path("ran").exists());
    std::fs::remove_file(f.path("ran")).unwrap();
    let again = f.hm(&[]);
    assert!(again.status.success(), "{again:?}");
    assert_eq!(stdout(&again), URL);
    assert!(!f.path("ran").exists());
}

#[test]
fn a_task_left_pushing_stays_pushing_when_the_retry_meets_a_failing_scan() {
    let f = fixture(true);
    sh(&f.repo, &["push", "-q", "origin", "main"]);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    left_pushing(&f);
    with_scan(&f, "exit 1\n");
    let o = f.hm_no_repo(&[]);
    assert!(!o.status.success(), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stderr).contains("the scan refused the change (exit 1)"));
    assert_eq!(task_state(&f, "k"), "pushing");
}

#[test]
fn the_scan_gets_the_recorded_base_and_the_approved_head() {
    let f = fixture(true);
    with_scan(&f, "echo \"$HM_SCAN_BASE $HM_SCAN_HEAD\"\n");
    let path = f.run_dir.join("run.json");
    let mut cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    cfg["base_commit"] = serde_json::json!(f.later);
    std::fs::write(&path, cfg.to_string()).unwrap();
    assert_ne!(f.later, f.approved);
    let o = f.hm(&[]);
    assert!(o.status.success(), "{o:?}");
    let log = std::fs::read_to_string(f.run_dir.join("scan.log")).unwrap();
    assert_eq!(log, format!("{} {}\n", f.later, f.approved));
}

#[test]
fn a_failing_scan_comes_before_the_fetch_of_a_merged_parents_destination() {
    let f = fixture(true);
    sh(&f.repo, &["push", "-q", "origin", "main"]);
    stacked(&f, "merged", &f.later, "approved", Some("approved"));
    set_publish(&f, "/nonexistent");
    with_scan(&f, "exit 1\n");
    let o = f.hm_no_repo(&[]);
    assert!(!o.status.success(), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("the scan refused the change (exit 1)"),
        "{err}"
    );
    assert!(!err.contains("cannot fetch"), "{err}");
}

#[test]
fn a_dry_run_of_a_recorded_plan_task_prints_the_url_and_the_scan_line() {
    let f = fixture(true);
    sh(&f.repo, &["push", "-q", "origin", "main"]);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    with_scan(&f, "exit 0\n");
    assert!(f.hm_no_repo(&[]).status.success());
    let o = f.hm_no_repo(&["--dry-run"]);
    assert!(o.status.success(), "{o:?}");
    let out = stdout(&o);
    assert!(out.starts_with(URL), "{out}");
    assert!(
        out.contains(&format!(
            "Scan: sh {} (not run)",
            f.path("scan.sh").display()
        )),
        "{out}"
    );
}

fn preview_json(f: &Fixture) -> serde_json::Value {
    let o = f.hm_no_repo(&["--dry-run", "--json"]);
    assert!(o.status.success(), "{o:?}");
    serde_json::from_slice(&o.stdout).unwrap()
}

#[test]
fn a_stale_confirmation_leaves_an_approved_plan_task_approved() {
    let f = fixture(true);
    sh(&f.repo, &["push", "-q", "origin", "main"]);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    let worktree = with_scan(&f, "touch \"$HM_SCAN_LOG.ran\"\n");
    let v = preview_json(&f);
    assert_eq!(v["base"], "hm/p1-a-1");
    let other = f.path("other-repo");
    std::fs::create_dir_all(&other).unwrap();
    sh(&other, &["init", "-q", "-b", "main"]);
    let wrong = "0".repeat(40);
    let before = f.remote_branches();
    for (opt, value) in [
        ("--expect-commit", wrong.clone()),
        ("--expect-destination", wrong.clone()),
        ("--expect-text", wrong.clone()),
        ("--expect-repo", other.to_str().unwrap().to_string()),
    ] {
        let o = f.hm_no_repo(&[opt, &value]);
        assert_eq!(o.status.code(), Some(1), "{opt}: {o:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(
            err.contains("the confirmation no longer matches: ")
                && err.contains("; nothing was changed"),
            "{opt}: {err}"
        );
        assert_eq!(task_state(&f, "k"), "approved", "{opt}");
        assert_eq!(f.remote_branches(), before, "{opt}");
        assert_eq!(f.calls(), "", "{opt}");
        assert!(!f.run_dir.join("scan.log").exists(), "{opt}");
        assert_eq!(fetched(&f), "", "{opt}");
    }
    drop(worktree);
}

#[test]
fn the_json_preview_of_a_recorded_stacked_task_keeps_its_base() {
    let f = fixture(true);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    let before = preview_json(&f);
    assert_eq!(before["base"], "hm/p1-a-1");
    assert_eq!(before["url"], serde_json::Value::Null);
    assert!(f.hm_no_repo(&[]).status.success());
    let after = preview_json(&f);
    assert_eq!(after["base"], "hm/p1-a-1");
    assert_eq!(after["url"], URL);
    assert_eq!(after["text_hash"], before["text_hash"]);
}

const PARENT_URL: &str = "https://example.test/pull/10";
const MIDDLE_URL: &str = "https://example.test/pull/11";

fn stack_links(f: &Fixture) -> usize {
    f.calls().matches("stack\nlink\n").count()
}

/// Give task `a` a pull request URL, as `hm work` records for a `pr_open` task.
fn parent_has_url(f: &Fixture) {
    hm::approval::open(&f.repo)
        .unwrap()
        .execute("UPDATE tasks SET pr_url = ?1 WHERE key = 'a'", [PARENT_URL])
        .unwrap();
}

/// Put a `pr_open` task `m` with a URL between `a` and `k`.
fn insert_middle(f: &Fixture) {
    let conn = hm::approval::open(&f.repo).unwrap();
    conn.execute(
        "INSERT INTO tasks (plan_id, key, state, pr_url) VALUES ('p1', 'm', 'pr_open', ?1)",
        [MIDDLE_URL],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO attempts (plan_id, key, number, thread_id, run_dir, start_commit,
         task_text, config_text, publish_json, approval_id, outcome, approved_commit,
         created_at, parent_key)
         VALUES ('p1', 'm', 1, 'p1-m-1', ?1, ?2, 't', '{}', '{}', 1, 'approved', ?2, 0, 'a')",
        rusqlite::params![
            f.path("middle-run").to_str().unwrap().as_bytes(),
            f.approved
        ],
    )
    .unwrap();
    conn.execute("UPDATE attempts SET parent_key = 'm' WHERE key = 'k'", [])
        .unwrap();
}

#[test]
fn the_second_of_two_stacked_tasks_links_both_after_pr_create() {
    let f = fixture(true);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    parent_has_url(&f);
    let o = f.hm_no_repo(&[]);
    assert!(o.status.success(), "{o:?}");
    assert!(
        stdout(&o).contains("Linked into a stack: 2 pull requests"),
        "{o:?}"
    );
    let calls = f.calls();
    let create = calls.find("pr\ncreate").unwrap();
    let link = calls
        .find(&format!(
            "stack\nlink\n--base\nmain\n{PARENT_URL}\n{URL}\n---"
        ))
        .unwrap_or_else(|| panic!("{calls}"));
    assert!(create < link, "{calls}");
    assert_eq!(task_state(&f, "k"), "pr_open");
}

#[test]
fn a_stack_link_passes_a_destination_other_than_main_as_base() {
    let f = fixture(true);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    parent_has_url(&f);
    let path = f.run_dir.join("run.json");
    let mut cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    cfg["publish"]["branch"] = serde_json::json!("poc");
    std::fs::write(&path, cfg.to_string()).unwrap();
    let o = f.hm_no_repo(&[]);
    assert!(o.status.success(), "{o:?}");
    let calls = f.calls();
    assert!(
        calls.contains(&format!(
            "stack\nlink\n--base\npoc\n{PARENT_URL}\n{URL}\n---"
        )),
        "{calls}"
    );
    assert!(!calls.contains("stack\nlink\n--base\nmain"), "{calls}");
}

#[test]
fn a_third_stacked_task_links_all_three_in_order() {
    let f = fixture(true);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    parent_has_url(&f);
    insert_middle(&f);
    let o = f.hm_no_repo(&[]);
    assert!(o.status.success(), "{o:?}");
    assert!(
        stdout(&o).contains("Linked into a stack: 3 pull requests"),
        "{o:?}"
    );
    assert!(
        f.calls().contains(&format!(
            "stack\nlink\n--base\nmain\n{PARENT_URL}\n{MIDDLE_URL}\n{URL}\n---"
        )),
        "{}",
        f.calls()
    );
}

#[test]
fn a_hung_stack_link_is_killed_with_what_it_started() {
    let f = fixture(true);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    parent_has_url(&f);
    std::fs::write(f.path("linkhang"), "").unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_hm"))
        .arg("pr")
        .arg("--run-dir")
        .arg(&f.run_dir)
        .env("HM_GH", &f.gh)
        .env("HM_TEST_LINK_LIMIT_MS", "500")
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("the pull request was opened but not linked into a stack"),
        "{err}"
    );
    std::thread::sleep(std::time::Duration::from_secs(4));
    assert!(!f.path("marker").exists());
}

#[test]
fn a_failing_stack_link_leaves_the_pull_request_open_and_exit_0() {
    let f = fixture(true);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    parent_has_url(&f);
    std::fs::write(f.path("linkfail"), "").unwrap();
    let o = f.hm_no_repo(&[]);
    assert!(o.status.success(), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("the pull request was opened but not linked into a stack: no extension"),
        "{err}"
    );
    assert!(!stdout(&o).contains("Linked into a stack"), "{o:?}");
    assert_eq!(task_state(&f, "k"), "pr_open");
    assert_eq!(stack_links(&f), 1);
}

#[test]
fn an_unstacked_run_a_merged_parent_and_a_second_run_make_no_stack_link_call() {
    let f = fixture(true);
    assert!(f.hm(&[]).status.success());
    assert_eq!(stack_links(&f), 0, "{}", f.calls());

    let f = fixture(true);
    sh(&f.repo, &["push", "-q", "origin", "main"]);
    stacked(&f, "merged", &f.later, "approved", Some("approved"));
    parent_has_url(&f);
    let o = f.hm_no_repo(&[]);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(stack_links(&f), 0, "{}", f.calls());

    let f = fixture(true);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    parent_has_url(&f);
    assert!(f.hm_no_repo(&[]).status.success());
    assert_eq!(stack_links(&f), 1);
    let again = f.hm_no_repo(&[]);
    assert!(again.status.success(), "{again:?}");
    assert_eq!(stack_links(&f), 1, "{}", f.calls());
}

#[test]
fn dry_run_prints_the_stack_line_and_calls_nothing() {
    let f = fixture(true);
    stacked(&f, "pr_open", &f.later, "approved", Some("approved"));
    parent_has_url(&f);
    insert_middle(&f);
    let o = f.hm_no_repo(&["--dry-run"]);
    assert!(o.status.success(), "{o:?}");
    assert!(
        stdout(&o).contains(&format!("Stack: {PARENT_URL} {MIDDLE_URL} hm/t1")),
        "{o:?}"
    );
    assert_eq!(f.calls(), "");
}

#[test]
fn a_work_db_that_cannot_be_looked_at_stops_pr_before_any_push() {
    let f = fixture(true);
    sh(&f.repo, &["push", "-q", "origin", "main"]);
    stacked(&f, "merged", &f.later, "cancelled", Some("approved"));
    let db = hm::approval::db_path(&f.repo).unwrap();
    let hm_dir = db.parent().unwrap().to_path_buf();
    let before = f.remote_branches();
    std::fs::set_permissions(&hm_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    // A permission bit does not stop root: skip when the database is still visible.
    let visible = db.try_exists().unwrap_or(false);
    let o = (!visible).then(|| f.hm_no_repo(&[]));
    std::fs::set_permissions(&hm_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let Some(o) = o else { return };
    assert!(!o.status.success(), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains(db.to_str().unwrap()), "{err}");
    assert!(err.contains("nothing was pushed"), "{err}");
    assert_eq!(f.remote_branches(), before);
    assert!(!f.remote_branches().contains("hm/t1"));
    assert_eq!(f.calls(), "");
}

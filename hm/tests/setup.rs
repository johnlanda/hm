//! Repeatable setup in `hm run` and `hm resume`, through the binary with
//! scripted agents and a local repository.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::TempDir;
use hm::model::ThreadConfig;
use hm::store::Store;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A repository, a scripted builder that commits a file, and a scripted
/// reviewer that approves whatever it is shown.
struct Setup {
    root: TempDir,
    repo: PathBuf,
    path: String,
}

impl Setup {
    fn new() -> Setup {
        let root = TempDir::new("setup");
        let repo = root.0.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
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
             printf '{\"commit\":\"%s\",\"approach_sound\":true,\"summary\":\"s\",\"issues\":[]}' \
             \"$c\" > \"$out\"\n",
        );
        std::fs::write(root.0.join("task.md"), "Do the thing.").unwrap();
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Setup { root, repo, path }
    }

    fn run_dir(&self) -> PathBuf {
        self.root.0.join("run")
    }

    fn worktree(&self) -> PathBuf {
        self.run_dir().join("worktree")
    }

    fn hm(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hm"));
        cmd.env_remove("HERDR_ENV")
            .env_remove("HERDR_PANE_ID")
            .env_remove("HM_OSC7501")
            .env("PATH", &self.path)
            .env("LC_ALL", "C")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .args(args);
        cmd
    }

    fn run(&self, extra: &[&str]) -> Output {
        self.hm(&["run", "--id", "t1", "--gate", "true", "--repo"])
            .arg(&self.repo)
            .arg("--task")
            .arg(self.root.0.join("task.md"))
            .arg("--run-dir")
            .arg(self.run_dir())
            .args(extra)
            .output()
            .unwrap()
    }

    fn resume(&self) -> Output {
        self.hm(&["resume", "--run-dir"])
            .arg(self.run_dir())
            .output()
            .unwrap()
    }

    /// What `hm run` leaves when it stops after step 3 (or 4, with
    /// `with_row`): `run.json`, the branch and the worktree, and no engine
    /// having run. The thread is not approved.
    fn unfinished(&self, with_row: bool) {
        let run_dir = self.run_dir();
        std::fs::create_dir_all(&run_dir).unwrap();
        let worktree = self.worktree();
        let base = hm::git::create_worktree(&self.repo, &worktree, "hm/t1", "HEAD").unwrap();
        let now = hm::engine::system_clock();
        let cfg = serde_json::json!({
            "id": "t1", "repo": self.repo, "worktree": worktree, "branch": "hm/t1",
            "base_commit": base, "task": "Do the thing.", "gate": "true", "allow": [],
            "model": "sonnet", "builder": "builder", "reviewer": "reviewer",
            "lease_secs": 900, "deadline": now + 3600,
            "rounds": 3, "gate_failures": 5, "claims": 3,
        });
        std::fs::write(run_dir.join("run.json"), cfg.to_string()).unwrap();
        if with_row {
            let mut store = Store::open(run_dir.join("run.db")).unwrap();
            store
                .create_thread(
                    &ThreadConfig {
                        id: "t1".into(),
                        builder: "builder".into(),
                        reviewer: "reviewer".into(),
                        task: "Do the thing.".into(),
                        deadline: now + 3600,
                        max_rounds: 3,
                        max_gate_fails: 5,
                        max_claims: 3,
                    },
                    now,
                )
                .unwrap();
        }
    }

    /// Remove the database; the main file must go, its sidecars may be absent.
    fn remove_db(&self) {
        std::fs::remove_file(self.run_dir().join("run.db")).unwrap();
        for name in ["run.db-wal", "run.db-shm"] {
            match std::fs::remove_file(self.run_dir().join(name)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => panic!("{name}: {e}"),
            }
        }
    }

    fn branches(&self) -> String {
        git(&self.repo, &["branch", "--list", "hm/t1"])
    }

    fn base_commit(&self) -> String {
        let text = std::fs::read_to_string(self.run_dir().join("run.json")).unwrap();
        let cfg: serde_json::Value = serde_json::from_str(&text).unwrap();
        cfg["base_commit"].as_str().unwrap().to_string()
    }

    fn assert_approved(&self, out: &Output) {
        assert!(out.status.success(), "{}", stderr(out));
        let status = self
            .hm(&["status", "--run-dir"])
            .arg(self.run_dir())
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&status.stdout).contains("approved"),
            "{status:?}"
        );
    }

    /// The worktree is a checkout of hm/t1.
    fn assert_set_up(&self) {
        assert!(self.worktree().exists());
        assert_eq!(
            git(&self.worktree(), &["symbolic-ref", "--short", "HEAD"]),
            "hm/t1"
        );
        assert_ne!(self.branches(), "");
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn a_bad_option_creates_nothing_and_the_corrected_command_works() {
    let s = Setup::new();
    let out = s.run(&["--rounds", "two"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--rounds"), "{}", stderr(&out));
    assert_eq!(s.branches(), "");
    assert!(!s.worktree().exists());
    assert!(!s.run_dir().join("run.json").exists());

    let out = s.run(&["--rounds", "2"]);
    s.assert_approved(&out);
    let text = std::fs::read_to_string(s.run_dir().join("run.json")).unwrap();
    let cfg: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(cfg["rounds"], 2);
    assert_eq!(cfg["gate_failures"], 5);
    assert_eq!(cfg["claims"], 3);
    assert!(!s.run_dir().join("run.json.tmp").exists());
}

#[test]
fn a_bad_base_creates_nothing() {
    let s = Setup::new();
    let out = s.run(&["--base", "no-such-ref"]);
    assert!(!out.status.success());
    assert_eq!(s.branches(), "");
    assert!(!s.run_dir().join("run.json").exists());
}

#[test]
fn run_on_an_existing_run_folder_says_to_resume() {
    let s = Setup::new();
    s.assert_approved(&s.run(&[]));
    let again = s.run(&[]);
    assert!(!again.status.success());
    assert!(stderr(&again).contains("hm resume"), "{}", stderr(&again));
}

#[test]
fn resume_recreates_a_missing_database() {
    let s = Setup::new();
    s.unfinished(true);
    s.remove_db();
    assert!(!s.run_dir().join("run.db").exists());
    let out = s.resume();
    s.assert_approved(&out);
    s.assert_set_up();
    assert!(s.worktree().join("work.txt").exists());
}

#[test]
fn resume_recreates_a_missing_worktree_directory() {
    let s = Setup::new();
    s.unfinished(false);
    std::fs::remove_dir_all(s.worktree()).unwrap();
    let out = s.resume();
    s.assert_approved(&out);
    s.assert_set_up();
    assert!(s.worktree().join("work.txt").exists());
    // Signing is off in the new worktree too; ask Git with no override.
    let asked = Command::new("git")
        .arg("-C")
        .arg(s.worktree())
        .args(["config", "--worktree", "--get", "commit.gpgsign"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&asked.stdout).trim(), "false");
}

#[test]
fn resume_recreates_a_missing_worktree_and_branch() {
    let s = Setup::new();
    s.unfinished(false);
    git(
        &s.repo,
        &[
            "worktree",
            "remove",
            "--force",
            s.worktree().to_str().unwrap(),
        ],
    );
    git(&s.repo, &["branch", "-D", "hm/t1"]);
    let out = s.resume();
    s.assert_approved(&out);
    s.assert_set_up();
    assert!(s.worktree().join("work.txt").exists());
    git(
        &s.repo,
        &["merge-base", "--is-ancestor", &s.base_commit(), "hm/t1"],
    );
}

#[test]
fn an_empty_model_creates_nothing() {
    let s = Setup::new();
    let out = s.run(&["--model", " "]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--model"), "{}", stderr(&out));
    assert_eq!(s.branches(), "");
    assert!(!s.run_dir().join("run.json").exists());
}

#[test]
fn an_invalid_thread_id_creates_nothing_and_a_corrected_run_works() {
    let s = Setup::new();
    let out = s.run(&["--id", "fix login"]);
    assert!(!out.status.success());
    assert!(!s.run_dir().join("run.json").exists());
    assert!(!s.worktree().exists());
    // `run` passes --id t1 first; the later --id wins.
    s.assert_approved(&s.run(&["--id", "t1"]));
}

#[test]
fn an_unknown_option_creates_nothing() {
    let s = Setup::new();
    let out = s.run(&["--round", "2"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--round"), "{}", stderr(&out));
    assert_eq!(s.branches(), "");
    assert!(!s.run_dir().join("run.json").exists());
}

#[test]
fn invalid_limits_and_an_empty_gate_create_nothing() {
    let s = Setup::new();
    for extra in [
        &["--claims", "0"][..],
        &["--rounds", "-1"],
        &["--gate-failures", "0"],
        &["--deadline-mins", "0"],
        &["--turn-mins", "9223372036854775807"],
        // Fits in seconds, but the lease expiry would overflow.
        &["--turn-mins", "153722867280912930"],
        &["--gate", ""],
        &["--gate", "  "],
    ] {
        let out = s.run(extra);
        assert!(!out.status.success(), "{extra:?}");
        assert_eq!(s.branches(), "", "{extra:?}");
        assert!(!s.run_dir().join("run.json").exists(), "{extra:?}");
    }
}

#[test]
fn resume_with_its_row_does_not_check_a_worktree_on_another_branch() {
    let s = Setup::new();
    s.unfinished(true);
    git(&s.worktree(), &["checkout", "-q", "-b", "other"]);
    let out = s.resume();
    // Setup is not looked at; the engine drives the thread as it always did.
    s.assert_approved(&out);
    assert_eq!(
        git(&s.worktree(), &["symbolic-ref", "--short", "HEAD"]),
        "other"
    );
}

#[test]
fn resume_refuses_a_worktree_on_another_branch() {
    let s = Setup::new();
    s.unfinished(false);
    git(&s.worktree(), &["checkout", "-q", "-b", "other"]);
    let out = s.resume();
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(err.contains("other") && err.contains("hm/t1"), "{err}");
    assert_eq!(
        git(&s.worktree(), &["symbolic-ref", "--short", "HEAD"]),
        "other"
    );
}

#[test]
fn resume_refuses_a_branch_that_does_not_descend_from_the_base() {
    let s = Setup::new();
    s.unfinished(false);
    git(
        &s.repo,
        &[
            "worktree",
            "remove",
            "--force",
            s.worktree().to_str().unwrap(),
        ],
    );
    let empty = git(&s.repo, &["hash-object", "-t", "tree", "/dev/null"]);
    let unrelated = git(&s.repo, &["commit-tree", "-m", "unrelated", &empty]);
    git(&s.repo, &["update-ref", "refs/heads/hm/t1", &unrelated]);
    let out = s.resume();
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains(&unrelated) && err.contains(&s.base_commit()),
        "{err}"
    );
    assert!(!s.worktree().exists());
    assert_eq!(git(&s.repo, &["rev-parse", "hm/t1"]), unrelated);
}

#[test]
fn a_run_json_from_before_repeatable_setup_resumes_only_with_its_row() {
    let s = Setup::new();
    s.assert_approved(&s.run(&[]));
    let path = s.run_dir().join("run.json");
    let mut cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for name in ["rounds", "gate_failures", "claims"] {
        cfg.as_object_mut().unwrap().remove(name);
    }
    std::fs::write(&path, cfg.to_string()).unwrap();

    // With its row, it resumes as before.
    s.assert_approved(&s.resume());

    s.remove_db();
    let out = s.resume();
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("predates repeatable setup"),
        "{}",
        stderr(&out)
    );
}

/// A second commit on `main`, built on the first.
fn second_commit(s: &Setup) -> String {
    std::fs::write(s.repo.join("b.txt"), "b\n").unwrap();
    git(&s.repo, &["add", "b.txt"]);
    git(&s.repo, &["commit", "-q", "-m", "second"]);
    git(&s.repo, &["rev-parse", "HEAD"])
}

fn run_json(s: &Setup) -> serde_json::Value {
    let text = std::fs::read_to_string(s.run_dir().join("run.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn from_starts_the_worktree_at_that_commit_and_keeps_the_base() {
    let s = Setup::new();
    let base = git(&s.repo, &["rev-parse", "HEAD"]);
    let from = second_commit(&s);
    let seen = s.root.0.join("seen");
    let seen_review = s.root.0.join("seen-review");
    let bin = s.root.0.join("bin");
    script(
        &bin.join("claude"),
        &format!(
            "git rev-parse HEAD > {}\necho work >> work.txt\ngit add work.txt\n\
             git commit -q -m work\n\
             printf '{{\"type\":\"result\",\"session_id\":\"s1\",\"structured_output\":{{\"summary\":\"done\"}}}}'\n",
            seen.display()
        ),
    );
    script(
        &bin.join("codex"),
        &format!(
            "printf '%s\\n' \"$@\" > {}\n\
             while [ $# -gt 0 ]; do\n  [ \"$1\" = -o ] && out=\"$2\"\n  shift\ndone\n\
             c=$(git rev-parse HEAD)\n\
             printf '{{\"commit\":\"%s\",\"approach_sound\":true,\"summary\":\"s\",\"issues\":[]}}' \
             \"$c\" > \"$out\"\n",
            seen_review.display()
        ),
    );
    let out = s.run(&["--base", &base, "--from", &from]);
    s.assert_approved(&out);
    assert_eq!(std::fs::read_to_string(&seen).unwrap().trim(), from);
    let cfg = run_json(&s);
    assert_eq!(cfg["base_commit"], base.as_str());
    assert_eq!(cfg["from_commit"], from.as_str());
    let review = std::fs::read_to_string(&seen_review).unwrap();
    assert!(review.contains(&base), "{review}");
    assert!(!review.contains(&from), "{review}");
}

#[test]
fn from_not_built_on_the_base_is_refused_and_creates_nothing() {
    let s = Setup::new();
    let first = git(&s.repo, &["rev-parse", "HEAD"]);
    let second = second_commit(&s);
    git(&s.repo, &["checkout", "-q", "--orphan", "other"]);
    std::fs::write(s.repo.join("c.txt"), "c\n").unwrap();
    git(&s.repo, &["add", "c.txt"]);
    git(&s.repo, &["commit", "-q", "-m", "other"]);
    let other = git(&s.repo, &["rev-parse", "HEAD"]);
    for (base, from) in [
        (second.as_str(), first.as_str()),
        (first.as_str(), other.as_str()),
        (first.as_str(), "no-such-ref"),
        (first.as_str(), "--first"),
    ] {
        let out = s.run(&["--base", base, "--from", from]);
        assert!(!out.status.success());
        let want = format!("--from {from} is not built on the base {base}");
        assert!(stderr(&out).contains(&want), "{}", stderr(&out));
        assert_eq!(s.branches(), "");
        assert!(!s.worktree().exists());
        assert!(!s.run_dir().exists());
    }
}

#[test]
fn a_run_without_from_has_no_from_commit() {
    let s = Setup::new();
    s.assert_approved(&s.run(&[]));
    assert!(run_json(&s).get("from_commit").is_none());
}

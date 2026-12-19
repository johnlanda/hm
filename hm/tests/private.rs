//! Stored data of `hm` is closed to other local users (mode 0700).

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::TempDir;

fn hm(args: &[&str], dir: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hm"));
    cmd.args(args)
        .current_dir(dir)
        .env_remove("HERDR_ENV")
        .env_remove("HERDR_PANE_ID")
        .env_remove("HM_OSC7501");
    cmd.output().unwrap()
}

fn git(dir: &Path, args: &[&str]) {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(o.status.success(), "git {args:?}: {o:?}");
}

fn repo(dir: &TempDir) -> PathBuf {
    let repo = dir.0.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README"), "base").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    repo
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn backlog_add_closes_the_hm_directory() {
    let dir = TempDir::new("private-backlog");
    let repo = repo(&dir);
    let o = hm(&["backlog", "add", "--title", "t"], &repo);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(mode(&repo.join(".git/hm")), 0o700);
}

#[test]
fn plan_import_closes_the_hm_directory() {
    let dir = TempDir::new("private-plan");
    let repo = repo(&dir);
    let plan = "version: 1\ntasks:\n  - key: a\n    title: A\n    why: w\n    change: [c]\n    \
                limits: [l]\n    done_when: [d]\n    paths: [a/b]\n";
    std::fs::write(dir.0.join("plan.yaml"), plan).unwrap();
    let o = hm(&["plan", "import", "../plan.yaml"], &repo);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(mode(&repo.join(".git/hm")), 0o700);
}

/// Runs a thread with scripted agents to an outcome in `run_dir`.
fn run(dir: &TempDir, repo: &Path, run_dir: &Path) -> Output {
    let bin = dir.0.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = |name: &str, body: &str| {
        let path = bin.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    script(
        "claude",
        "echo work >> work.txt\ngit add work.txt\ngit commit -q -m work\n\
         printf '{\"type\":\"result\",\"session_id\":\"s1\",\"structured_output\":{\"summary\":\"done\"}}'\n",
    );
    script("codex", "exit 1\n");
    std::fs::write(dir.0.join("task.md"), "Do the thing.").unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    Command::new(env!("CARGO_BIN_EXE_hm"))
        .env("PATH", path)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("HERDR_ENV")
        .env_remove("HERDR_PANE_ID")
        .env_remove("HM_OSC7501")
        .args(["run", "--id", "t1", "--repo"])
        .arg(repo)
        .arg("--task")
        .arg(dir.0.join("task.md"))
        .arg("--run-dir")
        .arg(run_dir)
        .output()
        .unwrap()
}

#[test]
fn run_creates_its_folder_closed() {
    let dir = TempDir::new("private-run");
    let repo = repo(&dir);
    let run_dir = dir.0.join("run");
    run(&dir, &repo, &run_dir);
    assert_eq!(mode(&run_dir), 0o700);
}

fn run_with_id(dir: &TempDir, repo: &Path, home: &Path, id: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hm"))
        .env("HOME", home)
        .env_remove("HERDR_ENV")
        .env_remove("HERDR_PANE_ID")
        .env_remove("HM_OSC7501")
        .args(["run", "--id", id, "--repo"])
        .arg(repo)
        .arg("--task")
        .arg(dir.0.join("task.md"))
        .output()
        .unwrap()
}

fn assert_refused(out: &Output, id: &str) {
    assert!(!out.status.success(), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    let want = format!(
        "hm: --id {id} cannot name a run folder; use an id without \"/\" or pass --run-dir"
    );
    assert!(err.contains(&want), "{err}");
}

#[test]
fn run_refuses_an_absolute_id_without_touching_it() {
    let dir = TempDir::new("private-id-abs");
    let repo = repo(&dir);
    let home = dir.0.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let target = dir.0.join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    let id = target.to_str().unwrap();
    let out = run_with_id(&dir, &repo, &home, id);
    assert_refused(&out, id);
    assert_eq!(mode(&target), 0o755);
    assert!(!target.join("run.lock").exists());
}

#[test]
fn run_refuses_a_parent_relative_id() {
    let dir = TempDir::new("private-id-parent");
    let repo = repo(&dir);
    let home = dir.0.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let out = run_with_id(&dir, &repo, &home, "../x");
    assert_refused(&out, "../x");
    assert!(!home.join("x").exists());
}

#[test]
fn run_refuses_ids_that_are_not_one_folder_name() {
    let dir = TempDir::new("private-id-other");
    let repo = repo(&dir);
    let home = dir.0.join("home");
    std::fs::create_dir_all(&home).unwrap();
    for id in ["a/b", ".", ".."] {
        let out = run_with_id(&dir, &repo, &home, id);
        assert_refused(&out, id);
    }
}

#[test]
fn run_closes_an_existing_open_folder() {
    let dir = TempDir::new("private-existing");
    let repo = repo(&dir);
    let run_dir = dir.0.join("run");
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::set_permissions(&run_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    run(&dir, &repo, &run_dir);
    assert_eq!(mode(&run_dir), 0o700);
}

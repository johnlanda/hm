//! `.hm/config.yaml` through the binary: `hm run` reading it, and `hm init`.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::TempDir;

fn hm() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hm"));
    cmd.env_remove("HERDR_ENV")
        .env_remove("HERDR_PANE_ID")
        .env_remove("HM_OSC7501");
    cmd
}

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A repository, scripted `claude` and `codex` (the reviewer always raises a
/// blocking task issue, so a thread stalls at its round cap), and a task.
struct Setup {
    root: TempDir,
    repo: PathBuf,
    path: String,
}

impl Setup {
    fn new() -> Setup {
        let root = TempDir::new("config");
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
             printf '{\"commit\":\"%s\",\"approach_sound\":true,\"summary\":\"s\",\"issues\":[\
             {\"id\":\"i1\",\"severity\":\"blocking\",\"scope\":\"task\",\"summary\":\"bad\"}]}' \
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

    fn config(&self, text: &str) {
        std::fs::create_dir_all(self.repo.join(".hm")).unwrap();
        std::fs::write(self.repo.join(".hm/config.yaml"), text).unwrap();
    }

    fn run_dir(&self) -> PathBuf {
        self.root.0.join("run")
    }

    fn run(&self, extra: &[&str]) -> Output {
        hm().env("PATH", &self.path)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .args(["run", "--id", "t1", "--repo"])
            .arg(&self.repo)
            .arg("--task")
            .arg(self.root.0.join("task.md"))
            .arg("--run-dir")
            .arg(self.run_dir())
            .args(extra)
            .output()
            .unwrap()
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn run_uses_the_gate_and_rounds_from_the_file() {
    let s = Setup::new();
    s.config("version: 1\ngate: 'echo from-file'\nthread:\n  rounds: 1\n");
    let out = s.run(&[]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("rounds:   1 of 1"),
        "{}",
        stdout(&out)
    );
    assert!(stderr(&out).contains("gate 1 passed"), "{}", stderr(&out));
    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(s.run_dir().join("run.json")).unwrap())
            .unwrap();
    assert_eq!(run["gate"], "echo from-file");
    assert_eq!(run["lease_secs"], 25 * 60);
}

#[test]
fn command_line_options_win_over_the_file() {
    let s = Setup::new();
    s.config("version: 1\ngate: 'echo from-file'\nallow: [cargo]\nthread:\n  rounds: 1\n");
    let out = s.run(&["--rounds", "2", "--gate", "true", "--allow", "make"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("rounds:   2 of 2"),
        "{}",
        stdout(&out)
    );
    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(s.run_dir().join("run.json")).unwrap())
            .unwrap();
    assert_eq!(run["gate"], "true");
    assert_eq!(run["allow"], serde_json::json!(["make"]));
}

#[test]
fn the_file_allow_list_is_stored() {
    let s = Setup::new();
    s.config("version: 1\ngate: 'true'\nallow: [cargo, make]\nthread:\n  rounds: 1\n");
    let out = s.run(&[]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(s.run_dir().join("run.json")).unwrap())
            .unwrap();
    assert_eq!(run["allow"], serde_json::json!(["cargo", "make"]));
}

#[test]
fn without_a_file_the_gate_is_still_required() {
    let s = Setup::new();
    let out = s.run(&[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("--gate is required"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn an_invalid_file_fails_before_anything_is_created() {
    let s = Setup::new();
    s.config("version: 1\ngate: g\nthread:\n  rounds: 0\n");
    let out = s.run(&["--gate", "true"]);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(
        err.contains("config.yaml") && err.contains("thread.rounds"),
        "{err}"
    );
    assert!(!s.run_dir().exists(), "run folder was created");
    assert_eq!(git(&s.repo, &["branch", "--list", "hm/*"]).trim(), "");
}

#[test]
fn init_writes_a_file_that_loads_and_refuses_a_second_time() {
    let s = Setup::new();
    let init = |extra: &[&str]| {
        hm().args(["init", "--gate", "sh hm/gate.sh", "--repo"])
            .arg(&s.repo)
            .args(extra)
            .output()
            .unwrap()
    };
    let out = init(&[
        "--allow",
        "cargo build,cargo test",
        "--publish-repo",
        "o/n",
        "--branch",
        "dev",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let path = std::fs::canonicalize(&s.repo)
        .unwrap()
        .join(".hm/config.yaml");
    assert_eq!(stdout(&out).trim(), path.display().to_string());
    let cfg = hm::config::load(&s.repo).unwrap().unwrap();
    assert_eq!(cfg.gate, "sh hm/gate.sh");
    assert_eq!(cfg.allow, ["cargo build", "cargo test"]);
    let publish = cfg.publish.unwrap();
    assert_eq!(
        (
            publish.repo.as_str(),
            publish.remote.as_str(),
            publish.branch.as_str()
        ),
        ("o/n", "origin", "dev")
    );
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("max_tasks: 8"), "{text}");

    let again = init(&["--allow", "other"]);
    assert_eq!(again.status.code(), Some(1));
    assert!(
        stderr(&again).contains("already exists"),
        "{}",
        stderr(&again)
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    // Git was not run: nothing is staged or committed.
    assert_eq!(git(&s.repo, &["log", "--oneline"]).lines().count(), 1);
}

#[test]
fn init_needs_a_gate_and_rejects_a_bad_allow_item() {
    let s = Setup::new();
    let out = hm()
        .arg("init")
        .arg("--repo")
        .arg(&s.repo)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let out = hm()
        .args(["init", "--gate", "g", "--allow", "a(b", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(!s.repo.join(".hm").exists());
}

#[test]
fn a_boolean_gate_or_a_null_value_fails_before_anything_is_created() {
    for text in [
        "version: 1\ngate: true\n",
        "version: 1\ngate: g\nthread:\n  rounds:\n",
        "version: 1\ngate: g\nallow:\n  - false\n",
    ] {
        let s = Setup::new();
        s.config(text);
        let out = s.run(&["--gate", "true"]);
        assert_eq!(out.status.code(), Some(1), "{text}");
        assert!(stderr(&out).contains("config.yaml"), "{}", stderr(&out));
        assert!(!s.run_dir().exists(), "{text}");
        assert_eq!(git(&s.repo, &["branch", "--list", "hm/*"]).trim(), "");
    }
}

#[test]
fn init_and_run_use_the_working_tree_root_from_a_subdirectory() {
    let s = Setup::new();
    let sub = s.repo.join("deep/er");
    std::fs::create_dir_all(&sub).unwrap();
    let out = hm()
        .args(["init", "--gate", "true", "--repo"])
        .arg(&sub)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(s.repo.join(".hm/config.yaml").exists());
    assert!(!sub.join(".hm").exists());
    // A second init from another place in the tree refuses, writing nothing.
    let again = hm()
        .args(["init", "--gate", "true", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(1));
    // A run named from the subdirectory finds the root's file: no --gate.
    let out = hm()
        .env("PATH", &s.path)
        .args(["run", "--id", "t1", "--repo"])
        .arg(&sub)
        .arg("--task")
        .arg(s.root.0.join("task.md"))
        .arg("--run-dir")
        .arg(s.run_dir())
        .args(["--rounds", "1"])
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
}

#[test]
fn init_rejects_bad_publish_names_and_writes_nothing() {
    let s = Setup::new();
    for extra in [["--branch", "release candidate"], ["--remote", "a:b"]] {
        let out = hm()
            .args(["init", "--gate", "g", "--publish-repo", "o/n", "--repo"])
            .arg(&s.repo)
            .args(extra)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{extra:?}");
        assert!(!s.repo.join(".hm").exists());
    }
    let out = hm()
        .args(["init", "--gate", "g", "--publish-repo", "o/n?", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(!s.repo.join(".hm").exists());
}

#[test]
fn init_refuses_a_repo_path_that_is_not_a_directory() {
    let s = Setup::new();
    let file = s.repo.join("a.txt");
    for path in [s.repo.join("missing-checkout"), file] {
        let out = hm()
            .args(["init", "--gate", "g", "--repo"])
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{path:?}");
        assert!(!s.repo.join(".hm").exists());
        assert!(!path.join(".hm").exists());
    }
}

#[test]
fn a_plain_file_named_dot_hm_is_no_configuration() {
    let s = Setup::new();
    std::fs::write(s.repo.join(".hm"), "not a folder").unwrap();
    let out = s.run(&["--gate", "true", "--rounds", "1"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
}

#[test]
fn a_dangling_config_link_is_an_error_for_both_commands() {
    let s = Setup::new();
    std::fs::create_dir_all(s.repo.join(".hm")).unwrap();
    std::os::unix::fs::symlink("nowhere.yaml", s.repo.join(".hm/config.yaml")).unwrap();
    let out = s.run(&["--gate", "true"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("config.yaml"), "{}", stderr(&out));
    assert!(!s.run_dir().exists());
    let out = hm()
        .args(["init", "--gate", "g", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
}

/// Replace the scripted `codex` with one that records its arguments, one per
/// line, then approves. Returns the record's path.
fn record_codex_args(s: &Setup) -> PathBuf {
    let record = s.root.0.join("codex-args.txt");
    script(
        &s.root.0.join("bin/codex"),
        &format!(
            "printf '%s\\n' \"$@\" > '{}'\n\
             while [ $# -gt 0 ]; do\n  [ \"$1\" = -o ] && out=\"$2\"\n  shift\ndone\n\
             c=$(git rev-parse HEAD)\n\
             printf '{{\"commit\":\"%s\",\"approach_sound\":true,\"summary\":\"s\",\"issues\":[]}}' \
             \"$c\" > \"$out\"\n",
            record.display()
        ),
    );
    record
}

fn recorded(record: &Path) -> Vec<String> {
    std::fs::read_to_string(record)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

fn model_after_m(args: &[String]) -> Option<&str> {
    let i = args.iter().position(|a| a == "-m")?;
    args.get(i + 1).map(String::as_str)
}

fn run_json(s: &Setup) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(s.run_dir().join("run.json")).unwrap()).unwrap()
}

#[test]
fn the_reviewer_model_comes_from_the_file() {
    let s = Setup::new();
    s.config("version: 1\ngate: 'true'\nthread:\n  reviewer_model: file-model\n");
    let record = record_codex_args(&s);
    let out = s.run(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let args = recorded(&record);
    assert_eq!(args[0], "exec");
    assert_eq!(model_after_m(&args), Some("file-model"), "{args:?}");
    assert_eq!(run_json(&s)["reviewer_model"], "file-model");
}

#[test]
fn the_reviewer_model_option_overrides_the_file() {
    let s = Setup::new();
    s.config("version: 1\ngate: 'true'\nthread:\n  reviewer_model: file-model\n");
    let record = record_codex_args(&s);
    let out = s.run(&["--reviewer-model", "cli-model"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let args = recorded(&record);
    assert_eq!(model_after_m(&args), Some("cli-model"), "{args:?}");
    assert!(!args.iter().any(|a| a == "file-model"), "{args:?}");
}

#[test]
fn without_a_reviewer_model_the_command_has_no_m() {
    let s = Setup::new();
    s.config("version: 1\ngate: 'true'\n");
    let record = record_codex_args(&s);
    let out = s.run(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let args = recorded(&record);
    assert!(!args.iter().any(|a| a == "-m"), "{args:?}");
    assert!(run_json(&s).get("reviewer_model").is_none());
}

#[test]
fn an_empty_reviewer_model_option_is_refused_before_anything_is_created() {
    let s = Setup::new();
    s.config("version: 1\ngate: 'true'\n");
    let out = s.run(&["--reviewer-model", " "]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("--reviewer-model"),
        "{}",
        stderr(&out)
    );
    assert!(!s.run_dir().exists());
}

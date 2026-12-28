//! `hm plan review` with a scripted `codex`: no test calls the real one.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use common::TempDir;
use serde_json::Value;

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
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

const ANSWER_ONE: &str =
    r#"{"findings":[{"task":"a","severity":"blocking","text":"a cannot work"}]}"#;

struct Env {
    root: TempDir,
    repo: PathBuf,
    /// The commit both the checkout and the bare repository had first.
    first: String,
    /// The tip of the bare repository, which the checkout has moved past.
    tip: String,
}

impl Env {
    /// A repository whose `origin` is a bare repository, a scripted `codex`
    /// that records its call and writes `answer` to the `-o` file, and a
    /// configuration with `config_extra` appended to it.
    fn new(label: &str, thread_model: Option<&str>, plan_model: Option<&str>) -> Env {
        let root = TempDir::new(label);
        let repo = root.0.join("repo");
        let bare = root.0.join("remote.git");
        std::fs::create_dir_all(repo.join("hm/docs")).unwrap();
        git(&root.0, &["init", "-q", "--bare", bare.to_str().unwrap()]);
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("hm/docs/writing-tasks.md"), "Write well.\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let first = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        git(&repo, &["push", "-q", "origin", "main"]);
        std::fs::write(repo.join("b.txt"), "b\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "second"]);
        let tip = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["push", "-q", "origin", "main"]);
        // The checkout moves on past what the bare repository holds.
        std::fs::write(repo.join("c.txt"), "c\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "third"]);
        let bin = root.0.join("bin");
        let state = root.0.join("state");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("answer"), ANSWER_ONE).unwrap();
        let env = Env {
            root,
            repo,
            first,
            tip,
        };
        env.codex(
            "while [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=$2; shift; done\n\
             cat \"$d/answer\" > \"$out\"\n",
        );
        let init = env.hm(&["init", "--gate", "true", "--publish-repo", "org/repo"]);
        assert!(init.status.success(), "{init:?}");
        let mut config = std::fs::read_to_string(env.repo.join(".hm/config.yaml")).unwrap();
        if let Some(m) = thread_model {
            config = config.replacen("thread:\n", &format!("thread:\n  reviewer_model: {m}\n"), 1);
        }
        if let Some(m) = plan_model {
            config.push_str(&format!("plan:\n  reviewer_model: {m}\n"));
        }
        std::fs::write(env.repo.join(".hm/config.yaml"), config).unwrap();
        env
    }

    /// Replace the scripted `codex`; `body` runs after it has recorded its
    /// call, with the state folder in `$d` and the arguments in `$@`.
    fn codex(&self, body: &str) {
        let state = self.root.0.join("state");
        let path = self.root.0.join("bin/codex");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nd='{}'\nn=$(cat \"$d/n\" 2>/dev/null || echo 0)\nn=$((n+1))\n\
                 echo $n > \"$d/n\"\nprintf '%s\\n' \"$@\" > \"$d/args$n\"\npwd > \"$d/cwd$n\"\n{body}",
                state.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn path(&self) -> String {
        format!(
            "{}:{}",
            self.root.0.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        )
    }

    fn hm(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_hm"))
            .args(args)
            .arg("--repo")
            .arg(&self.repo)
            .env("PATH", self.path())
            .env("HOME", self.root.0.join("home"))
            .output()
            .unwrap()
    }

    /// Store a plan with one task `a`; returns its id.
    fn import(&self, planned_at: Option<&str>, goal: Option<&str>) -> String {
        let mut yaml = "version: 1\n".to_string();
        if let Some(g) = goal {
            yaml.push_str("goal: goal.md\n");
            std::fs::write(self.root.0.join("goal.md"), g).unwrap();
        }
        if let Some(c) = planned_at {
            yaml.push_str(&format!("planned_at: {c}\n"));
        }
        yaml.push_str(
            "tasks:\n  - key: a\n    title: T a\n    why: w\n    change: [c]\n    \
             limits: [l]\n    done_when: [d]\n    paths: [p]\n",
        );
        let file = self.root.0.join("plan.yaml");
        std::fs::write(&file, yaml).unwrap();
        let o = self.hm(&["plan", "import", file.to_str().unwrap()]);
        assert!(o.status.success(), "{o:?}");
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    fn review(&self, id: &str) -> Output {
        self.hm(&["plan", "review", id])
    }

    fn plan_dir(&self, id: &str) -> PathBuf {
        self.repo.join(".git/hm/plans").join(id)
    }

    fn records(&self, id: &str) -> Vec<Value> {
        let mut names: Vec<_> = std::fs::read_dir(self.plan_dir(id))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("review-") && n.ends_with(".json"))
            .collect();
        names.sort();
        names
            .iter()
            .map(|n| {
                serde_json::from_slice(&std::fs::read(self.plan_dir(id).join(n)).unwrap()).unwrap()
            })
            .collect()
    }

    fn calls(&self) -> usize {
        std::fs::read_to_string(self.root.0.join("state/n"))
            .map(|s| s.trim().parse().unwrap())
            .unwrap_or(0)
    }

    fn state(&self, name: &str) -> String {
        std::fs::read_to_string(self.root.0.join("state").join(name)).unwrap()
    }

    fn left_in_planning(&self) -> Vec<String> {
        let mut left = Vec::new();
        for run in std::fs::read_dir(self.root.0.join("home/.hm-runs"))
            .into_iter()
            .flatten()
        {
            let planning = run.unwrap().path().join("planning");
            for e in std::fs::read_dir(planning).into_iter().flatten() {
                let name = e.unwrap().file_name().to_string_lossy().into_owned();
                if name != "setup.lock" {
                    left.push(name);
                }
            }
        }
        left
    }
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn reason(r: &Value) -> &str {
    assert_eq!(r["state"], "did not run", "{r}");
    assert!(r["commit"].is_null() || r["commit"].is_string());
    r["reason"].as_str().unwrap()
}

#[test]
fn a_done_review_is_stored_with_the_planned_commit() {
    let env = Env::new("rev-done", Some("thread-model"), Some("plan-model"));
    let id = env.import(Some(&env.first), Some("The goal text.\n"));
    let o = env.review(&id);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        out(&o),
        "review: done, 1 findings, 1 blocking\nblocking a: a cannot work\n"
    );
    let records = env.records(&id);
    assert_eq!(records.len(), 1);
    let r = &records[0];
    assert_eq!(r["state"], "done");
    assert_eq!(r["commit"], env.first.as_str());
    assert_eq!(r["findings"][0]["task"], "a");
    assert_eq!(r["findings"][0]["severity"], "blocking");
    let key = r["key"].as_str().unwrap();
    assert!(
        env.plan_dir(&id)
            .join(format!("review-{key}.json"))
            .is_file()
    );

    let args: Vec<String> = env.state("args1").lines().map(String::from).collect();
    let has = |a: &[&str]| args.windows(a.len()).any(|w| w == a);
    assert_eq!(args[0], "exec");
    assert!(has(&["--sandbox", "read-only"]), "{args:?}");
    assert!(args.iter().any(|a| a == "--skip-git-repo-check"));
    assert!(has(&["-m", "plan-model"]), "{args:?}");
    assert!(args.iter().any(|a| a == "--json"));
    assert!(args.iter().any(|a| a == "--output-schema"));
    assert!(env.state("cwd1").trim().ends_with("/source"));
    let prompt = env.state("args1");
    for needle in [
        "## The plan",
        "key: a",
        "## The goal",
        "The goal text.",
        "## How to write tasks",
        "Write well.",
    ] {
        assert!(prompt.contains(needle), "{needle}");
    }
    assert!(env.left_in_planning().is_empty());
}

#[test]
fn a_review_records_one_summed_row() {
    let env = Env::new("rev-usage", None, Some("plan-model"));
    env.codex(
        "while [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=$2; shift; done\n\
         cat \"$d/answer\" > \"$out\"\n\
         echo '{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}'\n\
         echo '{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":20,\"output_tokens\":2}}'\n",
    );
    let id = env.import(Some(&env.first), None);
    assert!(env.review(&id).status.success());
    let conn = rusqlite::Connection::open(env.repo.join(".git/hm/work.db")).unwrap();
    let rows: Vec<(String, String, String, i64, i64, i64)> = conn
        .prepare("SELECT role, plan_id, model, input_tokens, output_tokens, turns FROM usage")
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        rows,
        [(
            "plan_reviewer".to_string(),
            id,
            "plan-model".to_string(),
            30,
            3,
            2
        )]
    );
}

const CODEX_EVENTS: &str = "while [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=$2; shift; done\n\
     cat \"$d/answer\" > \"$out\"\n\
     echo '{\"type\":\"one\"}'\necho '{\"type\":\"two\"}'\n";

impl Env {
    fn events(&self, id: &str) -> (PathBuf, Vec<String>) {
        let key = self.records(id)[0]["key"].as_str().unwrap().to_string();
        let path = self.plan_dir(id).join(format!("review-{key}.events.jsonl"));
        let lines = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        (path, lines)
    }
}

#[test]
fn a_review_streams_its_codex_events_to_a_file() {
    let env = Env::new("rev-events", None, None);
    env.codex(CODEX_EVENTS);
    let id = env.import(Some(&env.first), None);
    assert!(env.review(&id).status.success());
    let (_, lines) = env.events(&id);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_header(&lines[0]);
    assert_eq!(lines[1], r#"{"type":"one"}"#);
    assert_eq!(lines[2], r#"{"type":"two"}"#);
    assert!(env.left_in_planning().is_empty());
}

#[test]
fn a_second_review_replaces_the_events_file() {
    let env = Env::new("rev-events2", None, None);
    env.codex(CODEX_EVENTS);
    let id = env.import(Some(&env.first), None);
    assert!(env.review(&id).status.success());
    env.codex(
        &CODEX_EVENTS
            .replace(r#""one""#, r#""uno""#)
            .replace(r#""two""#, r#""dos""#),
    );
    assert!(env.review(&id).status.success());
    let (_, lines) = env.events(&id);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_header(&lines[0]);
    assert_eq!(lines[1], r#"{"type":"uno"}"#);
    assert_eq!(lines[2], r#"{"type":"dos"}"#);
}

#[test]
fn a_review_that_ends_early_leaves_only_the_first_line() {
    let env = Env::new("rev-events3", None, None);
    let id = env.import(Some("0000000000000000000000000000000000000001"), None);
    assert_eq!(env.review(&id).status.code(), Some(1));
    let (_, lines) = env.events(&id);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_header(&lines[0]);
}

/// The first line exactly: `{"type":"hm.review","started_at":<number>}`.
fn assert_header(line: &str) {
    let n = line
        .strip_prefix(r#"{"type":"hm.review","started_at":"#)
        .and_then(|r| r.strip_suffix('}'))
        .unwrap_or_else(|| panic!("{line}"));
    assert!(n.parse::<u64>().is_ok(), "{line}");
}

#[test]
fn an_events_path_that_cannot_be_written_does_not_change_the_outcome() {
    let env = Env::new("rev-events4", None, None);
    let id = env.import(Some(&env.first), None);
    assert!(env.review(&id).status.success());
    let (path, _) = env.events(&id);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(env.review(&id).status.success());
    assert_eq!(env.records(&id)[0]["state"], "done");
}

#[test]
fn the_thread_reviewer_model_is_the_fallback() {
    let env = Env::new("rev-thread", Some("thread-model"), None);
    let id = env.import(Some(&env.first), None);
    let o = env.review(&id);
    assert!(o.status.success(), "{o:?}");
    let args: Vec<String> = env.state("args1").lines().map(String::from).collect();
    assert!(args.windows(2).any(|w| w == ["-m", "thread-model"]));
    assert!(env.state("args1").contains("The plan declares no goal."));
}

#[test]
fn no_model_means_no_m() {
    let env = Env::new("rev-nomodel", None, None);
    let id = env.import(Some(&env.first), None);
    assert!(env.review(&id).status.success());
    assert!(!env.state("args1").lines().any(|a| a == "-m"));
}

#[test]
fn an_unknown_task_gives_a_did_not_run_record() {
    let env = Env::new("rev-unknown", None, None);
    std::fs::write(
        env.root.0.join("state/answer"),
        r#"{"findings":[{"task":"zz","severity":"minor","text":"x"}]}"#,
    )
    .unwrap();
    let id = env.import(Some(&env.first), None);
    let o = env.review(&id);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let records = env.records(&id);
    let why = reason(&records[0]);
    assert!(why.starts_with("the answer is invalid: "), "{why}");
    assert!(why.contains("unknown task"), "{why}");
    assert_eq!(records[0]["commit"], env.first.as_str());
    assert!(out(&o).starts_with("review: did not run: "));
    assert!(env.left_in_planning().is_empty());
}

#[test]
fn a_codex_that_fails_gives_a_did_not_run_record() {
    let env = Env::new("rev-fail", None, None);
    env.codex("echo 'it broke' >&2\nexit 1\n");
    let id = env.import(Some(&env.first), None);
    let o = env.review(&id);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    assert_eq!(
        reason(&env.records(&id)[0]),
        "codex exited with 1: it broke"
    );
}

#[test]
fn no_answer_file_is_an_invalid_answer() {
    let env = Env::new("rev-noanswer", None, None);
    env.codex("exit 0\n");
    let id = env.import(Some(&env.first), None);
    let o = env.review(&id);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    assert!(reason(&env.records(&id)[0]).starts_with("the answer is invalid: "));
}

#[test]
fn a_planned_at_that_names_no_commit_does_not_call_codex() {
    let env = Env::new("rev-nocommit", None, None);
    let bad = "0000000000000000000000000000000000000001";
    let id = env.import(Some(bad), None);
    let o = env.review(&id);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let records = env.records(&id);
    assert_eq!(
        reason(&records[0]),
        format!("planned_at {bad} names no commit of the repository")
    );
    assert!(records[0]["commit"].is_null());
    assert_eq!(env.calls(), 0);
}

#[test]
fn a_missing_goal_file_does_not_call_codex() {
    let env = Env::new("rev-nogoal", None, None);
    let id = env.import(Some(&env.first), Some("goal\n"));
    std::fs::remove_file(env.plan_dir(&id).join("goal.md")).unwrap();
    let o = env.review(&id);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let records = env.records(&id);
    assert_eq!(reason(&records[0]), "the declared goal.md is missing");
    assert!(records[0]["commit"].is_null());
    assert_eq!(env.calls(), 0);
}

#[test]
fn a_withdrawn_plan_is_not_reviewed() {
    let env = Env::new("rev-withdrawn", None, None);
    let id = env.import(Some(&env.first), Some("goal\n"));
    let o = env.hm(&["plan", "dismiss", &id]);
    assert!(o.status.success(), "{o:?}");
    let o = env.review(&id);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains(&format!("{id} was withdrawn; it is not reviewed")),
        "{err}"
    );
    assert!(env.records(&id).is_empty());
    assert_eq!(env.calls(), 0);
}

#[test]
fn a_broken_config_stops_the_review_before_codex() {
    let env = Env::new("rev-badconfig", None, None);
    let id = env.import(Some(&env.first), Some("goal\n"));
    std::fs::write(env.repo.join(".hm/config.yaml"), "a: [unclosed\n  - : :\n").unwrap();
    let o = env.review(&id);
    assert!(!o.status.success(), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("config.yaml"),
        "{o:?}"
    );
    assert!(env.records(&id).is_empty());
    assert_eq!(env.calls(), 0);
}

#[test]
fn without_planned_at_the_fetched_tip_is_reviewed() {
    let env = Env::new("rev-tip", None, None);
    let id = env.import(None, None);
    let o = env.review(&id);
    assert!(o.status.success(), "{o:?} {}", out(&o));
    assert_eq!(env.records(&id)[0]["commit"], env.tip.as_str());
}

#[test]
fn each_answered_review_adds_a_history_entry() {
    let env = Env::new("rev-history", None, None);
    let id = env.import(Some(&env.first), Some("one\n"));
    let dir = env.plan_dir(&id);
    assert!(env.review(&id).status.success());
    assert!(env.review(&id).status.success());
    for n in ["1", "2"] {
        let e = dir.join("reviews").join(n);
        assert_eq!(
            std::fs::read(e.join("plan.yaml")).unwrap(),
            std::fs::read(dir.join("plan.yaml")).unwrap()
        );
        assert_eq!(
            std::fs::read(e.join("goal.md")).unwrap(),
            std::fs::read(dir.join("goal.md")).unwrap()
        );
    }
    assert!(!dir.join("reviews/3").exists());
}

#[test]
fn a_review_without_an_answer_adds_no_history_entry() {
    let env = Env::new("rev-nohistory", None, None);
    let id = env.import(Some(&env.first), None);
    env.codex("echo 'it broke' >&2\nexit 1\n");
    assert_eq!(env.review(&id).status.code(), Some(1));
    env.codex("exit 0\n");
    assert_eq!(env.review(&id).status.code(), Some(1));
    // An answer file that is written but invalid.
    env.codex(
        "while [ $# -gt 0 ]; do [ \"$1\" = -o ] && o=\"$2\"; shift; done\necho '{not json' > \"$o\"\n",
    );
    assert_eq!(env.review(&id).status.code(), Some(1));
    assert!(
        reason(&env.records(&id)[0]).starts_with("the answer is invalid: "),
        "{:?}",
        env.records(&id)
    );
    assert!(!env.plan_dir(&id).join("reviews").exists());
}

fn set_limit(env: &Env, n: u32) {
    let path = env.repo.join(".hm/config.yaml");
    let mut c = std::fs::read_to_string(&path).unwrap();
    c.push_str(&format!("plan:\n  review_limit: {n}\n"));
    std::fs::write(path, c).unwrap();
}

#[test]
fn a_review_past_the_limit_is_refused_until_extra() {
    let env = Env::new("rev-limit", None, None);
    let id = env.import(Some(&env.first), None);
    for _ in 0..3 {
        assert!(env.review(&id).status.success());
    }
    let o = env.review(&id);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        format!(
            "hm: {id} has had 3 reviews, the limit; the person now decides (hm plan review {id} --extra runs one more)\n"
        )
    );
    assert_eq!(env.calls(), 3);
    assert!(!env.plan_dir(&id).join("reviews/4").exists());
    let o = env.hm(&["plan", "review", &id, "--extra"]);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(env.calls(), 4);
    assert!(env.plan_dir(&id).join("reviews/4").exists());
}

#[test]
fn the_configured_limit_counts_only_reviews_that_ran() {
    let env = Env::new("rev-limit-one", None, None);
    set_limit(&env, 1);
    let id = env.import(Some(&env.first), None);
    env.codex("exit 1\n");
    assert_eq!(env.review(&id).status.code(), Some(1));
    assert_eq!(env.review(&id).status.code(), Some(1));
    assert_eq!(env.calls(), 2);
    env.codex(
        "while [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=$2; shift; done\n\
         cat \"$d/answer\" > \"$out\"\n",
    );
    assert!(env.review(&id).status.success());
    let o = env.review(&id);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("has had 1 reviews, the limit"));
}

#[test]
fn the_limit_is_per_plan() {
    let env = Env::new("rev-limit-plans", None, None);
    set_limit(&env, 1);
    let a = env.import(Some(&env.first), None);
    let b = env.import(Some(&env.first), Some("other\n"));
    assert_ne!(a, b);
    assert!(env.review(&a).status.success());
    assert_eq!(env.review(&a).status.code(), Some(1));
    let calls = env.calls();
    assert!(env.review(&b).status.success());
    assert_eq!(env.calls(), calls + 1);
    assert!(env.plan_dir(&b).join("reviews/1").exists());
}

#[test]
fn preview_refuses_extra() {
    let env = Env::new("rev-extra-preview", None, None);
    let id = env.import(Some(&env.first), None);
    let o = env.hm(&["plan", "preview", &id, "--extra"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&o.stderr)
            .contains("--extra is not an option of `hm plan preview`"),
        "{o:?}"
    );
}

#[test]
fn one_record_per_plan_and_goal() {
    let env = Env::new("rev-once", None, None);
    let id = env.import(Some(&env.first), Some("one\n"));
    assert!(env.review(&id).status.success());
    assert!(env.review(&id).status.success());
    assert_eq!(env.records(&id).len(), 1);
    assert_eq!(env.calls(), 2);
    std::fs::write(env.plan_dir(&id).join("goal.md"), "two\n").unwrap();
    assert!(env.review(&id).status.success());
    let records = env.records(&id);
    assert_eq!(records.len(), 2);
    assert_ne!(records[0]["key"], records[1]["key"]);
}

#[test]
fn a_review_that_runs_too_long_is_stopped() {
    // The child process is this test run again, with its own HOME.
    if let Ok(repo) = std::env::var("HM_TEST_TIMEOUT_REPO") {
        let id = std::env::var("HM_TEST_TIMEOUT_ID").unwrap();
        let path = std::env::var_os("HM_TEST_TIMEOUT_PATH").unwrap();
        let started = std::time::Instant::now();
        let record = hm::plan_review::review_within(
            Path::new(&repo),
            &id,
            Some(&path),
            Some(Duration::from_secs(1)),
        )
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(20));
        match record.outcome {
            hm::plan_review::Outcome::DidNotRun { reason } => {
                assert_eq!(reason, "the review did not finish within 1s");
            }
            other => panic!("{other:?}"),
        }
        return;
    }
    let env = Env::new("rev-timeout", None, None);
    env.codex("exec sleep 30\n");
    let id = env.import(Some(&env.first), None);
    let o = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_review_that_runs_too_long_is_stopped",
            "--nocapture",
        ])
        .env("HOME", env.root.0.join("home"))
        .env("HM_TEST_TIMEOUT_REPO", &env.repo)
        .env("HM_TEST_TIMEOUT_ID", &id)
        .env("HM_TEST_TIMEOUT_PATH", env.path())
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    assert_eq!(env.records(&id).len(), 1);
    assert!(env.left_in_planning().is_empty());
}

#[test]
fn a_commit_without_the_rules_file_is_reviewed_with_the_built_in_rules() {
    let env = Env::new("rev-builtin", None, None);
    git(&env.repo, &["rm", "-q", "hm/docs/writing-tasks.md"]);
    git(&env.repo, &["commit", "-q", "-m", "no rules"]);
    let bare = git(&env.repo, &["rev-parse", "HEAD"]);
    let id = env.import(Some(&bare), Some("The goal text.\n"));
    let o = env.review(&id);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(env.records(&id)[0]["state"], "done");
    let prompt = env.state("args1");
    assert!(prompt.contains("# Writing a task that converges"));
    assert!(!prompt.contains("is not in this commit"));
}

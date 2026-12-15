//! The planner loop with a scripted `claude`: no test calls the real one.

mod common;

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::TempDir;
use hm::planner::{self, Outcome, Run};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// A planning folder with a scripted `claude` that answers call `n` with the
/// file `answer<n>` and records its arguments and its prompt.
struct Setup {
    root: TempDir,
    dir: PathBuf,
}

impl Setup {
    fn new(label: &str, body: &str) -> Setup {
        let root = TempDir::new(label);
        let dir = root.0.join("planning");
        std::fs::create_dir_all(dir.join("source")).unwrap();
        let bin = root.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let claude = bin.join("claude");
        let state = root.0.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let script = format!(
            "#!/bin/sh\nd='{}'\nn=$(cat \"$d/n\" 2>/dev/null || echo 0)\nn=$((n+1))\n\
             echo $n > \"$d/n\"\nprintf '%s\\n' \"$@\" > \"$d/args$n\"\n\
             printf '%s' \"$2\" > \"$d/prompt$n\"\npwd > \"$d/cwd$n\"\n{body}",
            state.display()
        );
        std::fs::write(&claude, script).unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        Setup { root, dir }
    }

    /// A claude that gives each answer in turn: `answers[n-1]` is the whole
    /// JSON a call prints.
    fn answering(label: &str, answers: &[&str]) -> Setup {
        let s = Setup::new(label, "cat \"$d/answer$n\"\n");
        for (i, a) in answers.iter().enumerate() {
            std::fs::write(s.state().join(format!("answer{}", i + 1)), a).unwrap();
        }
        s
    }

    fn state(&self) -> PathBuf {
        self.root.0.join("state")
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.state().join(name)).unwrap()
    }

    fn calls(&self) -> usize {
        std::fs::read_to_string(self.state().join("n"))
            .map(|s| s.trim().parse().unwrap())
            .unwrap_or(0)
    }

    fn run(&self, limit: Duration) -> anyhow::Result<Outcome> {
        // The scripted `claude` is found on an isolated `PATH`, as the real
        // one is.
        let path = format!("{}:/usr/bin:/bin", self.root.0.join("bin").display());
        planner::run(&Run {
            path: Some(OsStr::new(&path)),
            dir: &self.dir,
            model: Some("m1"),
            prompt: "FIRST PROMPT",
            backlog: &[1, 2],
            commit: COMMIT,
            max_tasks: 8,
            limit,
        })
    }
}

fn task(key: &str, backlog: &str) -> String {
    format!(
        r#"{{"key":"{key}","title":"T {key}","why":"w","change":["c"],"limits":["l"],"done_when":["d"],"paths":["a/b.rs"],"backlog":[{backlog}]}}"#
    )
}

/// What `claude -p --output-format json` prints for a structured answer.
fn reply(session: &str, structured: &str) -> String {
    format!(r#"{{"session_id":"{session}","result":"","structured_output":{structured}}}"#)
}

#[test]
fn a_valid_answer_the_first_time() {
    let ok = format!(r#"{{"tasks":[{}]}}"#, task("a", "1"));
    let s = Setup::answering("first", &[&reply("s1", &ok)]);
    let out = s.run(Duration::from_secs(30)).unwrap();
    let Outcome::Plan(bytes) = out else {
        panic!("{out:?}");
    };
    assert!(String::from_utf8(bytes).unwrap().contains(COMMIT));
    assert_eq!(s.calls(), 1);
    assert_eq!(s.read("prompt1"), "FIRST PROMPT");
    // Started in source/, with the profile of G6.
    assert!(
        std::fs::canonicalize(s.read("cwd1").trim())
            .unwrap()
            .ends_with("planning/source")
    );
    let args = s.read("args1");
    let args: Vec<&str> = args.lines().collect();
    let has = |flag: &str, value: &str| {
        let i = args.iter().position(|a| *a == flag).unwrap();
        assert_eq!(args[i + 1], value, "{flag}");
    };
    has("--tools", "Read,Grep,Glob");
    has("--model", "m1");
    has("--output-format", "json");
    assert!(args.contains(&"--strict-mcp-config"));
    assert!(!args.contains(&"--permission-mode"));
    assert!(!args.contains(&"--resume"));
    let i = args.iter().position(|a| *a == "--json-schema").unwrap();
    assert!(args[i + 1].contains("\"questions\""));
    // The settings are beside source/ and hold the hook.
    let i = args.iter().position(|a| *a == "--settings").unwrap();
    let settings = PathBuf::from(args[i + 1]);
    let dir = std::fs::canonicalize(&s.dir).unwrap();
    assert_eq!(settings.parent().unwrap(), dir);
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(settings).unwrap()).unwrap();
    let h = &v["hooks"]["PreToolUse"][0]["hooks"][0];
    assert_eq!(h["onFailure"], "block");
    assert_eq!(h["timeout"], 30);
    assert_eq!(
        h["command"],
        std::env::current_exe().unwrap().to_str().unwrap()
    );
    assert_eq!(h["args"][3], dir.join("source").to_str().unwrap());
    // No settings source, so a tracked project file adds nothing.
    let i = args.iter().position(|a| *a == "--setting-sources").unwrap();
    assert_eq!(args[i + 1], "");
}

#[test]
fn questions_end_the_run() {
    let q = r#"{"questions":["Which file?"]}"#;
    let s = Setup::answering("questions", &[&reply("s1", q)]);
    assert_eq!(
        s.run(Duration::from_secs(30)).unwrap(),
        Outcome::Questions(vec!["Which file?".to_string()])
    );
    assert_eq!(s.calls(), 1);
}

#[test]
fn a_rejection_then_a_valid_answer() {
    let bad = format!(r#"{{"tasks":[{}]}}"#, task("a", "9"));
    let ok = format!(r#"{{"tasks":[{}]}}"#, task("a", "1"));
    let s = Setup::answering("retry", &[&reply("s7", &bad), &reply("s7", &ok)]);
    let out = s.run(Duration::from_secs(30)).unwrap();
    assert!(matches!(out, Outcome::Plan(_)), "{out:?}");
    assert_eq!(s.calls(), 2);
    let second = s.read("prompt2");
    assert!(
        second.contains("backlog 9 is not named by the goal"),
        "{second}"
    );
    // Asked again in the same session.
    let args = s.read("args2");
    let args: Vec<&str> = args.lines().collect();
    let i = args.iter().position(|a| *a == "--resume").unwrap();
    assert_eq!(args[i + 1], "s7");
    assert!(args.contains(&"--tools"));
}

#[test]
fn three_rejections_end_the_run() {
    let bad = reply("s1", r#"{"tasks":[]}"#);
    let s = Setup::answering("three", &[&bad, &bad, &bad, &bad]);
    let Outcome::Rejected(reasons) = s.run(Duration::from_secs(30)).unwrap() else {
        panic!("expected a rejection");
    };
    assert!(reasons[0].contains("must not be empty"), "{reasons:?}");
    assert_eq!(s.calls(), 3);
}

#[test]
fn a_planner_that_fails_ends_it_at_once() {
    let s = Setup::new("fails", "echo broken >&2\nexit 1\n");
    let err = s.run(Duration::from_secs(30)).unwrap_err().to_string();
    assert!(err.contains("broken"), "{err}");
    assert_eq!(s.calls(), 1);
}

#[test]
fn a_planner_that_outlives_the_limit() {
    let s = Setup::new("slow", "exec sleep 30\n");
    let started = Instant::now();
    let err = s.run(Duration::from_secs(1)).unwrap_err().to_string();
    assert!(err.contains("did not finish"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(s.calls(), 1);
}

#[test]
fn the_limit_is_shared_by_the_retries() {
    // Each call takes 1s and is rejected; the limit is 1.5s, so the second
    // call is cut short, not given a fresh limit.
    let body = "sleep 1\ncat \"$d/answer$n\"\n";
    let s = Setup::new("shared", body);
    let bad = reply("s1", r#"{"tasks":[]}"#);
    for n in 1..=3 {
        std::fs::write(s.state().join(format!("answer{n}")), &bad).unwrap();
    }
    let started = Instant::now();
    let err = s.run(Duration::from_millis(1500)).unwrap_err().to_string();
    assert!(err.contains("did not finish"), "{err}");
    assert!(started.elapsed() < Duration::from_millis(2900));
    assert_eq!(s.calls(), 2);
}

#[test]
fn the_prompt_holds_what_g7_lists() {
    let items = [planner::BacklogItem {
        number: 21,
        title: "Fix the thing".into(),
        detail: "It is broken in b.".into(),
    }];
    let p = planner::prompt("GOAL TEXT", &items, "WRITING TASKS TEXT", 5);
    for needle in [
        "GOAL TEXT",
        "21",
        "Fix the thing",
        "It is broken in b.",
        "WRITING TASKS TEXT",
        "At most 5 tasks",
        "72 bytes",
        "6144 bytes",
    ] {
        assert!(p.contains(needle), "{needle}");
    }
}

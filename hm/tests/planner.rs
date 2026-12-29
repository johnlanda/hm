//! The planner loop with a scripted `claude`: no test calls the real one.

mod common;

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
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
            requirements: None,
            base: None,
            limit,
            events: None,
            usage: None,
        })
    }

    /// `run`, recording each try in `db` as a planner of run `r1`.
    fn run_recording(&self, db: &Path) -> anyhow::Result<Outcome> {
        let path = format!("{}:/usr/bin:/bin", self.root.0.join("bin").display());
        planner::run(&Run {
            path: Some(OsStr::new(&path)),
            dir: &self.dir,
            model: Some("m1"),
            prompt: "FIRST PROMPT",
            backlog: &[1, 2],
            commit: COMMIT,
            max_tasks: 8,
            requirements: None,
            base: None,
            limit: Duration::from_secs(30),
            events: None,
            usage: Some(planner::PlannerUsage {
                db,
                owner: hm::usage::Owner {
                    role: "planner",
                    planner_run: Some("r1"),
                    ..Default::default()
                },
            }),
        })
    }

    fn run_events(&self, events: &Path) -> anyhow::Result<Outcome> {
        let path = format!("{}:/usr/bin:/bin", self.root.0.join("bin").display());
        planner::run(&Run {
            path: Some(OsStr::new(&path)),
            dir: &self.dir,
            model: Some("m1"),
            prompt: "FIRST PROMPT",
            backlog: &[1, 2],
            commit: COMMIT,
            max_tasks: 8,
            requirements: None,
            base: None,
            limit: Duration::from_secs(30),
            events: Some(events),
            usage: None,
        })
    }
}

const CRIT: &str = r#"[{"id":"C1","text":"Done","already":"true now"}]"#;

fn task(key: &str, backlog: &str) -> String {
    format!(
        r#"{{"key":"{key}","title":"T {key}","why":"w","change":["c"],"limits":["l"],"done_when":["d"],"paths":["a/b.rs"],"backlog":[{backlog}]}}"#
    )
}

/// What `claude -p --output-format json` prints for a structured answer.
fn reply(session: &str, structured: &str) -> String {
    format!(
        r#"{{"type":"result","session_id":"{session}","result":"","duration_ms":7,"num_turns":1,"modelUsage":{{"m1":{{"inputTokens":10,"outputTokens":5,"costUSD":0.5}}}},"structured_output":{structured}}}"#
    )
}

#[test]
fn a_locked_usage_database_does_not_stop_the_tries() {
    let bad = format!(r#"{{"tasks":[{}],"criteria":{CRIT}}}"#, task("a", "9"));
    let ok = format!(r#"{{"tasks":[{}],"criteria":{CRIT}}}"#, task("a", "1"));
    let s = Setup::answering("locked", &[&reply("s7", &bad), &reply("s7", &ok)]);
    let db = s.root.0.join("work.db");
    let lock = rusqlite::Connection::open(&db).unwrap();
    lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let out = s.run_recording(&db).unwrap();
    assert!(matches!(out, Outcome::Plan(_)), "{out:?}");
    assert_eq!(s.calls(), 2);
}

#[test]
fn each_try_is_recorded_as_its_own_row() {
    let bad = format!(r#"{{"tasks":[{}],"criteria":{CRIT}}}"#, task("a", "9"));
    let ok = format!(r#"{{"tasks":[{}],"criteria":{CRIT}}}"#, task("a", "1"));
    let s = Setup::answering("rows", &[&reply("s7", &bad), &reply("s7", &ok)]);
    let db = s.root.0.join("work.db");
    s.run_recording(&db).unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    let rows: Vec<(String, String, i64)> = conn
        .prepare("SELECT role, planner_run, input_tokens FROM usage")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rows, vec![("planner".to_string(), "r1".to_string(), 10); 2]);
}

#[test]
fn a_valid_answer_the_first_time() {
    let ok = format!(r#"{{"tasks":[{}],"criteria":{CRIT}}}"#, task("a", "1"));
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

/// What a streaming claude prints: an assistant line, then the result line.
fn streamed(session: &str, structured: &str) -> String {
    format!(
        "{}\n{}\n",
        r#"{"type":"assistant","message":"thinking"}"#,
        reply(session, structured)
    )
}

#[test]
fn events_are_streamed_to_the_file_and_the_result_line_decides() {
    let ok = format!(r#"{{"tasks":[{}],"criteria":{CRIT}}}"#, task("a", "1"));
    let s = Setup::answering("events", &[&streamed("s1", &ok)]);
    let file = s.root.0.join("events.jsonl");
    let out = s.run_events(&file).unwrap();
    assert!(matches!(out, Outcome::Plan(_)), "{out:?}");
    let args = s.read("args1");
    let args: Vec<&str> = args.lines().collect();
    let i = args.iter().position(|a| *a == "--output-format").unwrap();
    assert_eq!(args[i + 1], "stream-json");
    assert!(args.contains(&"--verbose"));
    assert!(!args.contains(&"json"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), s.read("answer1"));
}

#[test]
fn events_of_every_call_are_appended_in_order() {
    let bad = format!(r#"{{"tasks":[{}],"criteria":{CRIT}}}"#, task("a", "9"));
    let ok = format!(r#"{{"tasks":[{}],"criteria":{CRIT}}}"#, task("a", "1"));
    let s = Setup::answering("events-two", &[&streamed("s7", &bad), &streamed("s7", &ok)]);
    let file = s.root.0.join("events.jsonl");
    let out = s.run_events(&file).unwrap();
    assert!(matches!(out, Outcome::Plan(_)), "{out:?}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        format!("{}{}", s.read("answer1"), s.read("answer2"))
    );
}

#[test]
fn an_events_file_that_cannot_be_opened_does_not_fail_the_run() {
    let ok = format!(r#"{{"tasks":[{}],"criteria":{CRIT}}}"#, task("a", "1"));
    let s = Setup::answering("events-bad", &[&streamed("s1", &ok)]);
    let file = s.root.0.join("no-such-folder/events.jsonl");
    let out = s.run_events(&file).unwrap();
    assert!(matches!(out, Outcome::Plan(_)), "{out:?}");
    assert!(!file.exists());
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
    let bad = format!(r#"{{"tasks":[{}],"criteria":{CRIT}}}"#, task("a", "9"));
    let ok = format!(r#"{{"tasks":[{}],"criteria":{CRIT}}}"#, task("a", "1"));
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
    let bad = reply("s1", &format!(r#"{{"tasks":[],"criteria":{CRIT}}}"#));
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
    // Each call takes 2s and is rejected; the limit is 3s, so the second
    // call is cut short, not given a fresh limit. The margins are wide so a
    // loaded machine does not cut the first call short.
    let body = "sleep 2\ncat \"$d/answer$n\"\n";
    let s = Setup::new("shared", body);
    let bad = reply("s1", r#"{"tasks":[]}"#);
    for n in 1..=3 {
        std::fs::write(s.state().join(format!("answer{n}")), &bad).unwrap();
    }
    let started = Instant::now();
    let err = s.run(Duration::from_millis(3000)).unwrap_err().to_string();
    assert!(err.contains("did not finish"), "{err}");
    assert!(started.elapsed() < Duration::from_millis(4900));
    assert_eq!(s.calls(), 2);
}

#[test]
fn the_prompt_holds_what_g7_lists() {
    let items = [planner::BacklogItem {
        number: 21,
        title: "Fix the thing".into(),
        detail: "It is broken in b.".into(),
    }];
    let p = planner::prompt("GOAL TEXT", &items, "WRITING TASKS TEXT", 5, None);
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

#[test]
fn converse_sends_a_rejection_back_and_returns_the_accepted_answer() {
    let s = Setup::answering(
        "converse",
        &[&reply("s3", r#"{"n":1}"#), &reply("s3", r#"{"n":2}"#)],
    );
    let path = format!("{}:/usr/bin:/bin", s.root.0.join("bin").display());
    let session = planner::Session {
        path: Some(OsStr::new(&path)),
        dir: &s.dir,
        model: None,
        prompt: "FIRST PROMPT",
        limit: Duration::from_secs(30),
        events: None,
        usage: None,
    };
    let schema = serde_json::json!({"type": "object", "title": "my-own-schema"});
    let mut seen = 0;
    let out = planner::converse(&session, &schema, |text| {
        seen += 1;
        Ok(if seen == 1 {
            planner::Turn::Rejected(vec!["n must be 2".to_string()])
        } else {
            planner::Turn::Done(text.to_string())
        })
    })
    .unwrap();
    assert!(matches!(out, planner::Turn::Done(ref t) if t == r#"{"n":2}"#));
    assert_eq!(s.calls(), 2);
    let args = s.read("args1");
    let args: Vec<&str> = args.lines().collect();
    let i = args.iter().position(|a| *a == "--json-schema").unwrap();
    assert_eq!(args[i + 1], schema.to_string());
    assert!(s.read("prompt2").contains("n must be 2"));
}

/// `hm plan --goal` through the binary, with a scripted `claude` and a local
/// bare repository as the destination.
mod command {
    use super::{reply, task};
    use crate::common::TempDir;
    use hm::backlog::{Backlog, Closing, Filer, NewEntry, Severity};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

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

    const CODEX_BODY: &str = "while [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=$2; shift; done\n\
         printf '%s' '{\"findings\":[]}' > \"$out\"\n";

    struct Env {
        root: TempDir,
        repo: PathBuf,
        tip: String,
    }

    impl Env {
        /// A repository whose `origin` is a bare repository holding `main`,
        /// with `hm/docs/writing-tasks.md`, and a scripted `claude` that
        /// prints `answer<n>` for call `n`.
        fn new(label: &str, publish: bool, answers: &[String]) -> Env {
            Env::build(label, publish, answers, true)
        }

        /// As `new`, with the rules file in the repository only if `rules`.
        fn build(label: &str, publish: bool, answers: &[String], rules: bool) -> Env {
            let root = TempDir::new(label);
            let repo = root.0.join("repo");
            let bare = root.0.join("remote.git");
            std::fs::create_dir_all(repo.join("hm/docs")).unwrap();
            git(&root.0, &["init", "-q", "--bare", bare.to_str().unwrap()]);
            git(&repo, &["init", "-q", "-b", "main"]);
            if rules {
                std::fs::write(repo.join("hm/docs/writing-tasks.md"), "Write well.\n").unwrap();
            }
            std::fs::write(repo.join("a.txt"), "a\n").unwrap();
            git(&repo, &["add", "-A"]);
            git(&repo, &["commit", "-q", "-m", "first"]);
            git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
            git(&repo, &["push", "-q", "origin", "main"]);
            // The checkout moves on, so the fetched commit is the bare one.
            let tip = git(&repo, &["rev-parse", "HEAD"]);
            std::fs::write(repo.join("b.txt"), "b\n").unwrap();
            git(&repo, &["add", "-A"]);
            git(&repo, &["commit", "-q", "-m", "second"]);
            let bin = root.0.join("bin");
            let state = root.0.join("state");
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::create_dir_all(&state).unwrap();
            for (i, a) in answers.iter().enumerate() {
                std::fs::write(state.join(format!("answer{}", i + 1)), a).unwrap();
            }
            let claude = bin.join("claude");
            std::fs::write(
                &claude,
                format!(
                    "#!/bin/sh\nd='{}'\nn=$(cat \"$d/n\" 2>/dev/null || echo 0)\nn=$((n+1))\n\
                     echo $n > \"$d/n\"\nprintf '%s\\n' \"$@\" > \"$d/args$n\"\ncat \"$d/answer$n\"\n",
                    state.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
            let codex = bin.join("codex");
            std::fs::write(
                &codex,
                format!(
                    "#!/bin/sh\necho x >> '{}/codex-calls'\n{CODEX_BODY}",
                    state.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
            let env = Env { root, repo, tip };
            let mut init = vec!["init", "--gate", "true"];
            if publish {
                init.extend(["--publish-repo", "org/repo"]);
            }
            let o = env.hm(&init, &[]);
            assert!(o.status.success(), "{o:?}");
            env
        }

        fn hm(&self, args: &[&str], extra: &[&str]) -> Output {
            let path = format!(
                "{}:{}",
                self.root.0.join("bin").display(),
                std::env::var("PATH").unwrap_or_default()
            );
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_hm"));
            cmd.args(args)
                .args(extra)
                .arg("--repo")
                .arg(&self.repo)
                .env("PATH", path)
                .env("HOME", self.root.0.join("home"));
            cmd.output().unwrap()
        }

        /// `hm plan` with `--wait` added to every goal call.
        fn plan(&self, extra: &[&str]) -> Output {
            if extra.is_empty() {
                return self.hm(&["plan"], extra);
            }
            let mut all = vec!["--wait"];
            all.extend_from_slice(extra);
            self.hm(&["plan"], &all)
        }

        /// `hm plan` as it is without `--wait`.
        fn plan_detached(&self, extra: &[&str]) -> Output {
            self.hm(&["plan"], extra)
        }

        fn calls(&self) -> usize {
            std::fs::read_to_string(self.root.0.join("state/n"))
                .map(|s| s.trim().parse().unwrap())
                .unwrap_or(0)
        }

        fn plans(&self) -> PathBuf {
            self.repo.join(".git/hm/plans")
        }

        fn stored(&self) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(self.plans())
                .map(|d| {
                    d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            v.sort();
            v
        }

        /// What is left under `planning/` of the run root, other than the
        /// lock that serialises making folders.
        fn left_in_planning(&self) -> Vec<String> {
            let mut left = Vec::new();
            let runs = self.root.0.join("home/.hm-runs");
            for run in std::fs::read_dir(&runs).into_iter().flatten() {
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

        fn file_backlog(&self, closed: bool) -> u32 {
            let mut b = Backlog::open(&self.repo).unwrap();
            let id = b
                .file(&NewEntry {
                    title: "An entry".into(),
                    detail: "Its detail.".into(),
                    severity: Severity::Minor,
                    filed_by: Filer::Reviewer,
                    source_run: None,
                    source_key: None,
                    commit: None,
                    created: 1,
                })
                .unwrap();
            if closed {
                b.close(id, Closing::Done, None, 2).unwrap();
            }
            id as u32
        }
    }

    fn out(o: &Output) -> String {
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    fn err(o: &Output) -> String {
        String::from_utf8_lossy(&o.stderr).into_owned()
    }

    fn tasks(ts: &[String]) -> String {
        let text = format!(
            r#"{{"tasks":[{}],"criteria":{}}}"#,
            ts.join(","),
            crate::CRIT
        );
        reply("s1", &text)
    }

    #[test]
    fn a_plan_is_stored_as_the_next_id() {
        let env = Env::new("cmd-plan", true, &[tasks(&[task("a", "1")])]);
        assert_eq!(env.file_backlog(false), 1);
        assert_eq!(env.file_backlog(false), 2);
        // An earlier plan: the new one is the next number.
        std::fs::create_dir_all(env.plans().join("p1")).unwrap();
        let goal = "Do the thing.\nBacklog: 1, 2\n";
        let o = env.plan(&["--goal-text", goal]);
        assert!(o.status.success(), "{o:?}");
        assert_eq!(
            out(&o),
            "p2\na  T a\ncriteria:\nC1  Done  already: true now\nbacklog entries no task names: 2\nreview: done, 0 findings, 0 blocking\n",
            "{}",
            err(&o)
        );
        assert_eq!(
            std::fs::read(env.plans().join("p2/goal.md")).unwrap(),
            goal.as_bytes()
        );
        let yaml = std::fs::read_to_string(env.plans().join("p2/plan.yaml")).unwrap();
        assert!(yaml.contains(&format!("planned_at: {}", env.tip)), "{yaml}");
        assert!(
            yaml.contains("criteria:\n- id: C1\n  text: Done\n  already: true now\n"),
            "{yaml}"
        );
        assert_eq!(env.stored(), ["p1", "p2"]);
        assert!(env.left_in_planning().is_empty());
    }

    fn prompt_of(env: &Env) -> String {
        std::fs::read_to_string(env.root.0.join("state/args1")).unwrap()
    }

    #[test]
    fn a_goal_with_requirements_stores_criteria_from_the_items() {
        let criteria = r#"[{"id":"C1","tasks":["a"]},{"id":"C2","already":"true now"}]"#;
        let text = format!(r#"{{"tasks":[{}],"criteria":{criteria}}}"#, task("a", ""));
        let env = Env::new("cmd-reqs", true, &[reply("s1", &text)]);
        let goal = "Do it.\n\nRequirements\n1. First thing\n2. Second thing\n";
        let o = env.plan(&["--goal-text", goal]);
        assert!(o.status.success(), "{o:?} {}", err(&o));
        let yaml = std::fs::read_to_string(env.plans().join("p1/plan.yaml")).unwrap();
        assert!(yaml.contains("criteria_from: goal\n"), "{yaml}");
        assert!(yaml.contains("text: First thing\n"), "{yaml}");
        assert!(yaml.contains("text: Second thing\n"), "{yaml}");
    }

    #[test]
    fn without_the_rules_file_the_built_in_rules_are_used() {
        let env = Env::build("cmd-builtin", true, &[tasks(&[task("a", "")])], false);
        let o = env.plan(&["--goal-text", "Do it.\n"]);
        assert!(o.status.success(), "{o:?} {}", err(&o));
        assert_eq!(env.stored(), ["p1"]);
        assert!(prompt_of(&env).contains("# Writing a task that converges"));
    }

    #[test]
    fn the_rules_file_of_the_commit_replaces_the_built_in_rules() {
        let env = Env::new("cmd-own-rules", true, &[tasks(&[task("a", "")])]);
        let o = env.plan(&["--goal-text", "Do it.\n"]);
        assert!(o.status.success(), "{o:?} {}", err(&o));
        let prompt = prompt_of(&env);
        assert!(prompt.contains("Write well."));
        assert!(!prompt.contains("# Writing a task that converges"));
    }

    #[test]
    fn a_goal_file_is_read_as_given() {
        let env = Env::new("cmd-file", true, &[tasks(&[task("a", "")])]);
        let file = env.root.0.join("goal.md");
        std::fs::write(&file, "Plain goal\r\nno newline at the end").unwrap();
        let o = env.plan(&["--goal", file.to_str().unwrap()]);
        assert!(o.status.success(), "{o:?}");
        assert_eq!(
            out(&o),
            "p1\na  T a\ncriteria:\nC1  Done  already: true now\nreview: done, 0 findings, 0 blocking\n"
        );
        assert_eq!(
            std::fs::read(env.plans().join("p1/goal.md")).unwrap(),
            b"Plain goal\r\nno newline at the end"
        );
        assert!(env.left_in_planning().is_empty());
    }

    #[test]
    fn questions_exit_2_and_store_nothing() {
        let q = reply("s1", r#"{"questions":["Which file?","Why now?"]}"#);
        let env = Env::new("cmd-questions", true, &[q]);
        let o = env.plan(&["--goal-text", "Vague."]);
        assert_eq!(o.status.code(), Some(2), "{o:?}");
        assert_eq!(out(&o), "Which file?\nWhy now?\n");
        assert!(!env.root.0.join("state/codex-calls").exists());
        assert!(env.stored().is_empty());
        assert!(env.left_in_planning().is_empty());
    }

    /// The `(planner_run, plan_id)` of every planner row, oldest first.
    fn planner_rows(env: &Env) -> Vec<(Option<String>, Option<String>)> {
        let conn = rusqlite::Connection::open(env.repo.join(".git/hm/work.db")).unwrap();
        conn.prepare("SELECT planner_run, plan_id FROM usage WHERE role = 'planner' ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn the_tries_of_a_stored_plan_get_its_id() {
        let bad = reply("s1", r#"{"questions":[]}"#);
        let env = Env::new("cmd-usage", true, &[bad, tasks(&[task("a", "")])]);
        let other = hm::usage::Owner {
            role: "planner",
            planner_run: Some("other"),
            ..Default::default()
        };
        let db = env.repo.join(".git/hm/work.db");
        let one = [hm::usage::Figures::default()];
        hm::usage::insert(&db, &other, &one, std::time::Duration::from_secs(5)).unwrap();
        let o = env.plan(&["--goal-text", "Goal."]);
        assert!(o.status.success(), "{o:?} {}", err(&o));
        let rows = planner_rows(&env);
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!(rows[0], (Some("other".to_string()), None));
        let runs = recorded(&env);
        assert_eq!(runs.len(), 1);
        let run = runs[0].0.id.clone();
        assert_eq!(rows[1], (Some(run.clone()), Some("p1".to_string())));
        assert_eq!(rows[2], (Some(run), Some("p1".to_string())));
    }

    #[test]
    fn a_plan_is_stored_while_the_work_database_is_locked() {
        let bad = reply("s1", r#"{"questions":[]}"#);
        let env = Env::new("cmd-usage-locked", true, &[bad, tasks(&[task("a", "")])]);
        let db = env.repo.join(".git/hm/work.db");
        // The database exists; the lock is held through both tries and the
        // attribution of the plan.
        hm::usage::insert(
            &db,
            &hm::usage::Owner {
                role: "planner",
                planner_run: Some("other"),
                ..Default::default()
            },
            &[hm::usage::Figures::default()],
            std::time::Duration::from_secs(5),
        )
        .unwrap();
        let lock = rusqlite::Connection::open(&db).unwrap();
        lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let o = env.plan(&["--goal-text", "Goal."]);
        assert!(o.status.success(), "{o:?} {}", err(&o));
        assert_eq!(env.calls(), 2);
        assert_eq!(env.stored(), ["p1"]);
        assert!(env.plans().join("p1/plan.yaml").is_file());
        assert!(err(&o).contains("usage not"), "{}", err(&o));
        lock.execute_batch("ROLLBACK").unwrap();
        // Nothing of this run was recorded or attributed.
        assert_eq!(planner_rows(&env), [(Some("other".to_string()), None)]);
    }

    #[test]
    fn the_tries_of_a_run_with_questions_have_no_plan() {
        let q = reply("s1", r#"{"questions":["Which file?"]}"#);
        let env = Env::new("cmd-usage-q", true, &[q]);
        let o = env.plan(&["--goal-text", "Vague."]);
        assert_eq!(o.status.code(), Some(2), "{o:?}");
        let rows = planner_rows(&env);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].0.is_some() && rows[0].1.is_none(), "{rows:?}");
    }

    #[test]
    fn three_rejections_exit_1_and_store_nothing() {
        let bad = reply("s1", r#"{"questions":[]}"#);
        let env = Env::new("cmd-rejected", true, &[bad.clone(), bad.clone(), bad]);
        let o = env.plan(&["--goal-text", "Goal."]);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        assert!(out(&o).is_empty());
        assert!(
            err(&o).contains("questions must not be empty"),
            "{}",
            err(&o)
        );
        assert_eq!(env.calls(), 3);
        assert!(env.stored().is_empty());
        assert!(env.left_in_planning().is_empty());
    }

    #[test]
    fn a_failing_planner_exits_1_and_leaves_no_folder() {
        let env = Env::new("cmd-fail", true, &[]);
        let o = env.plan(&["--goal-text", "Goal."]);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        assert!(env.stored().is_empty());
        assert!(env.left_in_planning().is_empty());
    }

    /// The recorded runs under the run roots of HOME, with their log text.
    fn recorded(env: &Env) -> Vec<(hm::plan_run::Listed, String)> {
        let mut all = Vec::new();
        let roots = env.root.0.join("home/.hm-runs");
        for root in std::fs::read_dir(&roots).into_iter().flatten() {
            let root = root.unwrap().path();
            for run in hm::plan_run::list(&root).unwrap() {
                let log = root.join("plan-runs").join(&run.id).join("log");
                all.push((run, std::fs::read_to_string(log).unwrap()));
            }
        }
        all
    }

    fn ended(run: &hm::plan_run::Listed) -> &hm::plan_run::Ended {
        match &run.state {
            hm::plan_run::State::Ended(e) => e,
            s => panic!("{s:?}"),
        }
    }

    #[test]
    fn a_stored_plan_is_recorded() {
        let env = Env::new("cmd-rec-stored", true, &[tasks(&[task("a", "")])]);
        let o = env.plan(&["--goal-text", "Goal."]);
        assert!(o.status.success(), "{o:?}");
        let runs = recorded(&env);
        assert_eq!(runs.len(), 1);
        let (run, log) = &runs[0];
        assert_eq!(run.goal, "Goal.");
        assert_eq!(
            ended(run),
            &hm::plan_run::Ended::Stored { plan: "p1".into() }
        );
        assert!(log.contains("p1"), "{log}");
        assert!(log.contains("a  T a"), "{log}");
        assert!(log.contains("review:"), "{log}");
        assert_eq!(log, &out(&o));
    }

    #[test]
    fn questions_are_recorded() {
        let q = reply("s1", r#"{"questions":["Which file?","Why now?"]}"#);
        let env = Env::new("cmd-rec-questions", true, &[q]);
        env.plan(&["--goal-text", "Vague."]);
        let runs = recorded(&env);
        assert_eq!(
            ended(&runs[0].0),
            &hm::plan_run::Ended::Questions(vec!["Which file?".into(), "Why now?".into()])
        );
    }

    #[test]
    fn rejections_and_failures_are_recorded() {
        let bad = reply("s1", r#"{"questions":[]}"#);
        let env = Env::new("cmd-rec-rejected", true, &[bad.clone(), bad.clone(), bad]);
        env.plan(&["--goal-text", "Goal."]);
        let runs = recorded(&env);
        match ended(&runs[0].0) {
            hm::plan_run::Ended::Failed { reason } => {
                assert!(reason.contains("questions must not be empty"), "{reason}")
            }
            e => panic!("{e:?}"),
        }
        assert!(runs[0].1.contains("questions must not be empty"));

        let env = Env::new("cmd-rec-fail", true, &[]);
        env.plan(&["--goal-text", "Goal."]);
        let runs = recorded(&env);
        assert!(matches!(
            ended(&runs[0].0),
            hm::plan_run::Ended::Failed { .. }
        ));
    }

    #[test]
    fn a_refused_goal_makes_no_folder() {
        let env = Env::new("cmd-rec-long", true, &[tasks(&[task("a", "")])]);
        let o = env.plan(&["--goal-text", &"x".repeat(8193)]);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        let any = std::fs::read_dir(env.root.0.join("home/.hm-runs"))
            .into_iter()
            .flatten()
            .any(|r| r.unwrap().path().join("plan-runs").exists());
        assert!(!any);
    }

    /// Wait up to 30 s for the one recorded run to end.
    fn wait_for_end(env: &Env) -> hm::plan_run::Listed {
        let start = std::time::Instant::now();
        loop {
            let runs = recorded(env);
            if let Some((run, _)) = runs
                .into_iter()
                .find(|(r, _)| matches!(r.state, hm::plan_run::State::Ended(_)))
            {
                return run;
            }
            assert!(start.elapsed().as_secs() < 30, "the run did not end");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[test]
    fn a_detached_run_prints_its_id_and_ends_stored() {
        let env = Env::new("cmd-detach-stored", true, &[tasks(&[task("a", "")])]);
        let o = env.plan_detached(&["--goal-text", "Goal."]);
        assert_eq!(o.status.code(), Some(0), "{o:?}");
        let text = out(&o);
        let id = text.strip_suffix('\n').expect("one newline");
        assert!(hm::plan_run::is_run_id(id), "{text:?}");
        assert!(!id.contains('\n'), "{text:?}");
        let run = wait_for_end(&env);
        assert_eq!(run.id, id);
        assert_eq!(
            ended(&run),
            &hm::plan_run::Ended::Stored { plan: "p1".into() }
        );
        assert_eq!(env.stored(), ["p1"]);
    }

    #[test]
    fn a_detached_run_with_questions_exits_0_and_ends_questions() {
        let q = reply("s1", r#"{"questions":["Which file?"]}"#);
        let env = Env::new("cmd-detach-questions", true, &[q]);
        let o = env.plan_detached(&["--goal-text", "Vague."]);
        assert_eq!(o.status.code(), Some(0), "{o:?}");
        let run = wait_for_end(&env);
        assert_eq!(
            ended(&run),
            &hm::plan_run::Ended::Questions(vec!["Which file?".into()])
        );
        assert!(env.stored().is_empty());
    }

    #[test]
    fn a_detached_refused_goal_makes_no_folder() {
        let env = Env::new("cmd-detach-long", true, &[tasks(&[task("a", "")])]);
        let o = env.plan_detached(&["--goal-text", &"x".repeat(8193)]);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        let any = std::fs::read_dir(env.root.0.join("home/.hm-runs"))
            .into_iter()
            .flatten()
            .any(|r| r.unwrap().path().join("plan-runs").exists());
        assert!(!any);
    }

    #[test]
    fn a_closed_entry_is_refused_before_claude_runs() {
        let env = Env::new("cmd-closed", true, &[tasks(&[task("a", "")])]);
        assert_eq!(env.file_backlog(true), 1);
        let o = env.plan(&["--goal-text", "Goal.\nBacklog: 1"]);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        assert!(err(&o).contains("closed"), "{}", err(&o));
        assert_eq!(env.calls(), 0);
        assert!(env.stored().is_empty());
    }

    #[test]
    fn a_configuration_without_publish_is_refused() {
        let env = Env::new("cmd-nopublish", false, &[tasks(&[task("a", "")])]);
        let o = env.plan(&["--goal-text", "Goal."]);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        assert!(err(&o).contains("publish"), "{}", err(&o));
        assert_eq!(env.calls(), 0);
        assert!(env.stored().is_empty());
    }

    #[test]
    fn the_review_is_stored_for_the_fetched_tip() {
        let env = Env::new("cmd-review", true, &[tasks(&[task("a", "")])]);
        let o = env.plan(&["--goal-text", "Goal."]);
        assert!(o.status.success(), "{o:?}");
        let reviews: Vec<PathBuf> = std::fs::read_dir(env.plans().join("p1"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy().into_owned();
                n.starts_with("review-") && n.ends_with(".json")
            })
            .collect();
        assert_eq!(reviews.len(), 1, "{reviews:?}");
        let text = std::fs::read_to_string(&reviews[0]).unwrap();
        assert!(text.contains(&env.tip), "{text}");
    }

    #[test]
    fn a_codex_that_fails_does_not_change_the_exit() {
        let env = Env::new("cmd-codex-fail", true, &[tasks(&[task("a", "")])]);
        std::fs::write(
            env.root.0.join("bin/codex"),
            "#!/bin/sh\necho 'it broke' >&2\nexit 1\n",
        )
        .unwrap();
        let o = env.plan(&["--goal-text", "Goal."]);
        assert_eq!(o.status.code(), Some(0), "{o:?}");
        let stdout = out(&o);
        assert!(stdout.starts_with("p1\na  T a\n"), "{stdout}");
        let last = stdout.lines().last().unwrap();
        assert!(
            last.starts_with("review: did not run: codex exited with"),
            "{stdout}"
        );
    }

    #[test]
    fn exactly_one_goal_option() {
        let env = Env::new("cmd-both", true, &[tasks(&[task("a", "")])]);
        let file = env.root.0.join("goal.md");
        std::fs::write(&file, "Goal.").unwrap();
        let o = env.plan(&["--goal", file.to_str().unwrap(), "--goal-text", "Goal."]);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        assert!(err(&o).contains("usage"), "{}", err(&o));
        let o = env.plan(&[]);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        assert!(err(&o).contains("usage"), "{}", err(&o));
        assert_eq!(env.calls(), 0);
        assert!(env.stored().is_empty());
    }

    /// The run root `hm` picks for the repository under this env's HOME.
    fn run_root(env: &Env) -> PathBuf {
        let common = hm::git::common_dir(&env.repo).unwrap();
        let hash = hm::git::hash_bytes(&env.repo, common.as_os_str().as_encoded_bytes()).unwrap();
        env.root.0.join("home/.hm-runs").join(&hash[..12])
    }

    fn queued_ids(env: &Env) -> Vec<String> {
        let o = env.hm(&["queue", "--json"], &[]);
        assert!(o.status.success(), "{o:?}");
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        let ids = v["planning"].as_array().unwrap().iter();
        ids.map(|r| r["id"].as_str().unwrap().to_string()).collect()
    }

    /// Push the checkout's HEAD (not main's tip) to the remote as `poc`.
    fn push_poc(env: &Env) -> String {
        git(&env.repo, &["push", "-q", "origin", "HEAD:refs/heads/poc"]);
        git(&env.repo, &["rev-parse", "HEAD"])
    }

    fn any_plan_runs(env: &Env) -> bool {
        std::fs::read_dir(env.root.0.join("home/.hm-runs"))
            .into_iter()
            .flatten()
            .any(|r| r.unwrap().path().join("plan-runs").exists())
    }

    #[test]
    fn base_plans_at_that_branchs_tip_and_records_it() {
        let env = Env::new("cmd-base", true, &[tasks(&[task("a", "")])]);
        let poc = push_poc(&env);
        assert_ne!(poc, env.tip);
        let o = env.plan(&["--goal-text", "Goal.", "--base", "poc"]);
        assert!(o.status.success(), "{o:?} {}", err(&o));
        let yaml = std::fs::read_to_string(env.plans().join("p1/plan.yaml")).unwrap();
        assert!(yaml.contains(&format!("planned_at: {poc}\n")), "{yaml}");
        assert!(yaml.contains("base_branch: poc\n"), "{yaml}");
    }

    #[test]
    fn without_base_the_plan_has_no_base_branch() {
        let env = Env::new("cmd-nobase", true, &[tasks(&[task("a", "")])]);
        let o = env.plan(&["--goal-text", "Goal."]);
        assert!(o.status.success(), "{o:?} {}", err(&o));
        let yaml = std::fs::read_to_string(env.plans().join("p1/plan.yaml")).unwrap();
        assert!(!yaml.contains("base_branch"), "{yaml}");
        assert!(!any_base_file(&env));
    }

    fn any_base_file(env: &Env) -> bool {
        let root = run_root(env).join("plan-runs");
        std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .any(|r| r.unwrap().path().join("base").exists())
    }

    #[test]
    fn a_base_absent_on_the_remote_is_refused_before_anything_runs() {
        let env = Env::new("cmd-base-nope", true, &[tasks(&[task("a", "")])]);
        let o = env.plan(&["--goal-text", "Goal.", "--base", "nope"]);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        assert!(err(&o).contains("nope"), "{}", err(&o));
        assert_eq!(env.calls(), 0);
        assert!(!any_plan_runs(&env));
        assert!(env.stored().is_empty());
    }

    #[test]
    fn a_base_of_head_is_refused() {
        let env = Env::new("cmd-base-head", true, &[tasks(&[task("a", "")])]);
        let o = env.plan(&["--goal-text", "Goal.", "--base", "HEAD"]);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        assert!(err(&o).contains("--base"), "{}", err(&o));
        assert!(err(&o).contains("HEAD"), "{}", err(&o));
        assert_eq!(env.calls(), 0);
        assert!(!any_plan_runs(&env));
    }

    #[test]
    fn a_detached_run_keeps_its_base_in_the_run_folder() {
        let env = Env::new("cmd-base-detach", true, &[tasks(&[task("a", "")])]);
        let poc = push_poc(&env);
        let o = env.plan_detached(&["--goal-text", "Goal.", "--base", "poc"]);
        assert_eq!(o.status.code(), Some(0), "{o:?} {}", err(&o));
        let id = out(&o).trim().to_string();
        let base = std::fs::read_to_string(run_root(&env).join("plan-runs").join(&id).join("base"));
        assert_eq!(base.unwrap(), "poc");
        wait_for_end(&env);
        let yaml = std::fs::read_to_string(env.plans().join("p1/plan.yaml")).unwrap();
        assert!(yaml.contains(&format!("planned_at: {poc}\n")), "{yaml}");
        assert!(yaml.contains("base_branch: poc\n"), "{yaml}");
    }

    #[test]
    fn dismiss_removes_an_ended_run_from_the_queue() {
        let env = Env::new("cmd-dismiss", true, &[]);
        let root = run_root(&env);
        let id = hm::plan_run::create(&root, b"Goal.").unwrap();
        let run = hm::plan_run::begin(&root, &id).unwrap();
        run.finish(&hm::plan_run::Ended::Failed {
            reason: "no".into(),
        })
        .unwrap();
        drop(run);
        assert_eq!(queued_ids(&env), std::slice::from_ref(&id));
        for _ in 0..2 {
            let o = env.hm(&["plan", "dismiss", &id], &[]);
            assert_eq!(o.status.code(), Some(0), "{o:?}");
            assert_eq!(out(&o), format!("dismissed {id}\n"));
            assert!(queued_ids(&env).is_empty());
        }
    }

    #[test]
    fn dismiss_refuses_a_run_in_progress_and_a_bad_id() {
        let env = Env::new("cmd-dismiss-refuse", true, &[]);
        let root = run_root(&env);
        let id = hm::plan_run::create(&root, b"Goal.").unwrap();
        let _held = hm::plan_run::begin(&root, &id).unwrap();
        let o = env.hm(&["plan", "dismiss", &id], &[]);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        assert!(err(&o).contains("still running"), "{}", err(&o));
        assert_eq!(queued_ids(&env), [id]);
        let o = env.hm(&["plan", "dismiss", "nonsense"], &[]);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
    }
}

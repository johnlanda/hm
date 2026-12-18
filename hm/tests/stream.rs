//! The builder's `claude` run with stream-json: its events reach the log
//! while it runs, and the result object is the last `result` line.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use common::TempDir;
use hm::agents::ClaudeBuilder;
use hm::engine::{Builder, BuilderInput};
use hm::model::{Kind, Message, MsgStatus, Reason};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/claude-stream-events.jsonl"
);

/// `claude` is found through PATH, which is shared by every test here.
static PATH_LOCK: Mutex<()> = Mutex::new(());

struct Env {
    root: TempDir,
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl Env {
    /// A scripted `claude` running `body`, first as the only thing on PATH.
    fn new(body: &str) -> Env {
        let guard = PATH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = TempDir::new("stream");
        let bin = root.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(root.0.join("logs")).unwrap();
        let claude = bin.join("claude");
        std::fs::write(&claude, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        // Safe: every test here holds PATH_LOCK while it runs claude.
        unsafe { std::env::set_var("PATH", path) };
        Env {
            root,
            _guard: guard,
        }
    }

    fn logs(&self) -> PathBuf {
        self.root.0.join("logs")
    }

    fn builder(&self) -> ClaudeBuilder {
        ClaudeBuilder {
            model: "m".into(),
            settings: PathBuf::from("settings.json"),
            logs: self.logs(),
            session_file: self.root.0.join("session"),
            gate_command: "sh gate.sh".into(),
            allow: vec![],
        }
    }
}

fn message(id: i64) -> Message {
    Message {
        id,
        thread_id: "t".into(),
        kind: Kind::TaskAssign,
        to: "builder".into(),
        commit: None,
        reason: Reason::None,
        body: String::new(),
        status: MsgStatus::Pending,
        claim_gen: 0,
        lease_until: None,
        in_reply_to: None,
    }
}

fn turn(
    b: &mut ClaudeBuilder,
    dir: &Path,
    m: &Message,
) -> anyhow::Result<hm::engine::BuilderReport> {
    b.turn(&BuilderInput {
        worktree: dir,
        message: m,
        task: "Do it.",
        previous_failure: None,
        limit: Duration::from_secs(30),
    })
}

fn fixture_lines() -> Vec<String> {
    std::fs::read_to_string(FIXTURE)
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn events_reach_the_log_while_claude_runs_and_the_result_is_the_last_result_line() {
    let env = Env::new(&format!(
        "head -n 6 '{FIXTURE}'\nsleep 2\ntail -n +7 '{FIXTURE}'\n"
    ));
    let lines = fixture_lines();
    let events = env.logs().join("builder-message-7.events.jsonl");
    let mut b = env.builder();
    let dir = env.root.0.clone();
    let m = message(7);
    let started = Instant::now();
    let report = std::thread::scope(|s| {
        let h = s.spawn(|| turn(&mut b, &dir, &m));
        let want = lines[..6].join("\n") + "\n";
        let mut seen = false;
        while !h.is_finished() && started.elapsed() < Duration::from_secs(10) {
            if std::fs::read_to_string(&events).is_ok_and(|t| t == want) {
                seen = !h.is_finished();
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(seen, "the first six lines were not in the file mid-run");
        h.join().unwrap().unwrap()
    });
    assert_eq!(report.summary, "Did it.");
    let log = std::fs::read_to_string(env.logs().join("builder-message-7.json")).unwrap();
    assert_eq!(log.trim_end(), lines[7]);
    assert_eq!(
        std::fs::read_to_string(env.root.0.join("session")).unwrap(),
        "s1"
    );
    assert_eq!(
        std::fs::read_to_string(&events).unwrap(),
        lines.join("\n") + "\n"
    );
}

#[test]
fn no_result_line_fails_and_the_log_holds_all_of_stdout() {
    let env = Env::new(&format!("head -n 7 '{FIXTURE}'\n"));
    let mut b = env.builder();
    let err = turn(&mut b, &env.root.0, &message(3)).unwrap_err();
    assert!(
        err.to_string().contains("claude did not return JSON"),
        "{err}"
    );
    let log = std::fs::read_to_string(env.logs().join("builder-message-3.json")).unwrap();
    assert_eq!(log, fixture_lines()[..7].join("\n") + "\n");
}

#[test]
fn claude_is_run_with_stream_json_and_verbose() {
    let env = Env::new(&format!(
        "for a in \"$@\"; do echo \"$a\"; done > \"$(dirname \"$0\")/../args\"\ntail -n 1 '{FIXTURE}'\n"
    ));
    let mut b = env.builder();
    turn(&mut b, &env.root.0, &message(1)).unwrap();
    let args: Vec<String> = std::fs::read_to_string(env.root.0.join("args"))
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    let i = args.iter().position(|a| a == "--output-format").unwrap();
    assert_eq!(args[i + 1], "stream-json");
    assert!(args.iter().any(|a| a == "--verbose"));
    assert!(!args.iter().any(|a| a == "json"));
}

#[test]
fn a_result_with_is_error_fails_the_turn() {
    let env = Env::new(
        "printf '%s\\n' '{\"type\":\"result\",\"is_error\":true,\"result\":\"boom\",\"session_id\":\"s1\"}'\n",
    );
    let mut b = env.builder();
    let err = turn(&mut b, &env.root.0, &message(2)).unwrap_err();
    assert!(
        err.to_string()
            .contains("claude reported an error: \"boom\""),
        "{err}"
    );
}

#[test]
fn a_second_turn_resumes_the_session_of_the_first_result() {
    let env = Env::new(&format!(
        "f=\"$(dirname \"$0\")/../calls\"\necho call >> \"$f\"\n\
         while [ $# -gt 0 ]; do\n  [ \"$1\" = --resume ] && echo \"resume $2\" >> \"$f\"\n  shift\ndone\n\
         tail -n 1 '{FIXTURE}'\n"
    ));
    let mut b = env.builder();
    turn(&mut b, &env.root.0, &message(1)).unwrap();
    turn(&mut b, &env.root.0, &message(2)).unwrap();
    let calls = std::fs::read_to_string(env.root.0.join("calls")).unwrap();
    assert_eq!(calls, "call\ncall\nresume s1\n");
}

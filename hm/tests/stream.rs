//! The builder's `claude` run with stream-json: the result object is the
//! last `result` line. (The live events file is checked in work_observe.rs.)

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use common::TempDir;
use hm::agents::ClaudeBuilder;
use hm::engine::{Builder, BuilderInput};
use hm::model::{Kind, Message, MsgStatus, Reason};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/claude-stream-events.jsonl"
);

/// `claude` is found through PATH, which every test here changes.
static PATH_LOCK: Mutex<()> = Mutex::new(());

/// Runs `turn` for message `id` against a scripted `claude` running `body`,
/// which finds the test folder at `$(dirname "$0")/..`.
fn run(body: &str, ids: &[i64]) -> (TempDir, Vec<anyhow::Result<hm::engine::BuilderReport>>) {
    let _guard = PATH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TempDir::new("stream");
    let bin = root.0.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(root.0.join("logs")).unwrap();
    let claude = bin.join("claude");
    std::fs::write(
        &claude,
        format!("#!/bin/sh\nR=\"$(dirname \"$0\")/..\"\n{body}"),
    )
    .unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    // Safe: PATH_LOCK is held while claude runs.
    unsafe { std::env::set_var("PATH", path) };
    let mut b = ClaudeBuilder {
        model: "m".into(),
        settings: PathBuf::from("settings.json"),
        logs: root.0.join("logs"),
        session_file: root.0.join("session"),
        gate_command: "sh gate.sh".into(),
        allow: vec![],
    };
    let reports = ids
        .iter()
        .map(|&id| {
            let message = Message {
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
            };
            b.turn(&BuilderInput {
                worktree: &root.0,
                message: &message,
                task: "Do it.",
                previous_failure: None,
                limit: Duration::from_secs(30),
            })
        })
        .collect();
    (root, reports)
}

fn read(root: &TempDir, name: &str) -> String {
    std::fs::read_to_string(root.0.join(name)).unwrap()
}

#[test]
fn a_turn_without_a_result_line_fails_and_logs_all_of_stdout() {
    let (root, r) = run(&format!("head -n 7 '{FIXTURE}'\n"), &[3]);
    let err = r[0].as_ref().unwrap_err().to_string();
    assert!(err.contains("claude did not return JSON"), "{err}");
    let seven: String = std::fs::read_to_string(FIXTURE)
        .unwrap()
        .split_inclusive('\n')
        .take(7)
        .collect();
    assert_eq!(read(&root, "logs/builder-message-3.json"), seven);
}

#[test]
fn claude_is_run_with_stream_json_and_verbose() {
    let body =
        format!("for a in \"$@\"; do echo \"$a\"; done > \"$R/args\"\ntail -n 1 '{FIXTURE}'\n");
    let (root, r) = run(&body, &[1]);
    r[0].as_ref().unwrap();
    let args = read(&root, "args");
    let args: Vec<&str> = args.lines().collect();
    let i = args.iter().position(|a| *a == "--output-format").unwrap();
    assert_eq!(args[i + 1], "stream-json");
    assert!(args.contains(&"--verbose") && !args.contains(&"json"));
}

#[test]
fn a_result_with_is_error_fails_the_turn() {
    let body = "echo '{\"type\":\"result\",\"is_error\":true,\"result\":\"boom\"}'\n";
    let (_, r) = run(body, &[2]);
    let err = r[0].as_ref().unwrap_err().to_string();
    assert!(err.contains("claude reported an error: \"boom\""), "{err}");
}

#[test]
fn a_second_turn_resumes_the_session_of_the_first_result() {
    let body = format!(
        "echo call >> \"$R/calls\"\nwhile [ $# -gt 0 ]; do\n  \
         [ \"$1\" = --resume ] && echo \"resume $2\" >> \"$R/calls\"\n  shift\ndone\n\
         tail -n 1 '{FIXTURE}'\n"
    );
    let (root, _) = run(&body, &[1, 2]);
    assert_eq!(read(&root, "calls"), "call\ncall\nresume s1\n");
}

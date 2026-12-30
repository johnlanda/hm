//! One turn of the chat: `claude -p` with the session hook, read as it runs.
//!
//! Each turn is its own process that resumes the session of the turn before.
//! The hook is `hm hook pre-tool --chat`, passed on the command line, and
//! no settings files or MCP servers are loaded, so the chat can read the
//! repository and the queue and can change nothing: approving, publishing and
//! merging stay keys of the window. The message goes in on stdin, so a
//! leading `-` is never read as an option.

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::notes::one_line;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEvent {
    /// The id to resume with on the next turn.
    Session(String),
    Text(String),
    /// A tool call, as one line.
    Tool(String),
    /// A tool call that was refused, with the reason.
    Refused(String),
    Error(String),
    /// The turn ended. Always the last event of a turn.
    Done,
}

/// A turn in progress. Dropping it stops the process.
pub struct Turn {
    child: Child,
}

impl Turn {
    pub fn interrupt(&mut self) {
        crate::proc::kill_group(self.child.id());
        let _ = self.child.kill();
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        crate::proc::kill_group(self.child.id());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What Claude is told on every turn: what the hook lets through, written
/// out exactly, so that it does not find the limits by being refused; and
/// the entry the person has selected. Known limit: the hm and repository
/// paths are written unquoted, so a path with a space or a character that
/// session's `split_words` refuses is still rejected by the hook.
pub fn system_prompt(repo: &Path, exe: &Path, context: &str, belay: bool) -> String {
    let (hm, repo) = (exe.display(), repo.display());
    let keys = if belay {
        ": `A` approves a plan, `a` lists the actions (publish, clean up, cancel, stop, continue, \
approve a rewording, hold, release, dismiss, start a supervisor) and `o` opens a pull request"
    } else {
        ""
    };
    format!(
        "You are the chat pane of hm's terminal window, working in the repository {repo}. \
A hook checks every tool call and refuses what is not listed here, so do not try variants.\n\
Read, Grep and Glob are allowed on any file.\n\
Bash is allowed only for these command lines. Write the program exactly as shown, one \
command per call, with no pipe, redirection, `&&`, `;` or subshell:\n\
  {hm} queue --repo {repo}\n\
  {hm} queue --repo {repo} --json\n\
  {hm} plan preview <plan id> --repo {repo}\n\
  {hm} plan render <plan id> <task key> --repo {repo}\n\
  {hm} plan check <plan file> --repo {repo}\n\
  {hm} status --run-dir <run folder>\n\
  {hm} peek --run-dir <run folder>\n\
  {hm} backlog list --repo {repo}\n\
  {hm} backlog show --repo {repo} --id <number>\n\
Approving, publishing, cleaning up, cancelling and merging are the person's, done with keys \
in this window{keys}. When one is needed, say which; do not attempt it.\n\
Answer in plain text without Markdown markup: the pane shows your text as written. Be brief.\n\n\
The person has this entry selected in the queue:\n{context}"
    )
}

/// The command for one turn. `exe` is the `hm` that the hook runs.
pub fn command(
    repo: &Path,
    session: Option<&str>,
    exe: &Path,
    context: &str,
    belay: bool,
) -> Command {
    let settings = json!({"hooks": {"PreToolUse": [{"matcher": "*", "hooks": [{
        "type": "command", "command": exe,
        "args": ["hook", "pre-tool", "--repo", repo, "--chat"],
        "timeout": 30, "onFailure": "block"}]}]}});
    let mut cmd = Command::new("claude");
    cmd.arg("-p")
        .args(["--output-format", "stream-json", "--verbose"])
        .args(["--strict-mcp-config", "--setting-sources", ""])
        .args(["--settings", &settings.to_string()])
        .args([
            "--append-system-prompt",
            &system_prompt(repo, exe, context, belay),
        ])
        .current_dir(repo);
    if let Some(id) = session {
        cmd.args(["--resume", id]);
    }
    cmd
}

/// The events in one line of `claude --output-format stream-json`.
pub fn parse_line(line: &str) -> Vec<ChatEvent> {
    let Ok(ev) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let items = || ev["message"]["content"].as_array().into_iter().flatten();
    match ev["type"].as_str() {
        Some("system") if ev["subtype"] == "init" => session(&ev).into_iter().collect(),
        Some("assistant") => items().filter_map(assistant_item).collect(),
        Some("user") => items()
            .filter(|i| i["type"] == "tool_result" && i["is_error"] == true)
            .map(|i| {
                let text = result_text(&i["content"]);
                if text.contains("Blocked by the pipeline: ") {
                    ChatEvent::Refused(one_line(&text))
                } else {
                    ChatEvent::Error(one_line(&text))
                }
            })
            .collect(),
        Some("result") => {
            let mut out: Vec<ChatEvent> = session(&ev).into_iter().collect();
            if ev["is_error"] == true {
                let why = ev["result"].as_str().unwrap_or("the turn failed");
                out.push(ChatEvent::Error(one_line(why)));
            }
            out
        }
        _ => Vec::new(),
    }
}

fn session(ev: &Value) -> Option<ChatEvent> {
    Some(ChatEvent::Session(ev["session_id"].as_str()?.to_owned()))
}

fn assistant_item(item: &Value) -> Option<ChatEvent> {
    match item["type"].as_str()? {
        "text" => {
            let text = item["text"].as_str()?.trim();
            (!text.is_empty()).then(|| ChatEvent::Text(text.to_owned()))
        }
        "tool_use" => {
            let name = item["name"].as_str()?;
            let input = &item["input"];
            let what = ["command", "file_path", "pattern", "path", "description"]
                .iter()
                .find_map(|k| input[*k].as_str())
                .unwrap_or("");
            Some(ChatEvent::Tool(one_line(&format!("{name} {what}"))))
        }
        _ => None,
    }
}

/// The text of a tool result, which is a string or a list of text items.
fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|i| i["text"].as_str())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// Start a turn. `sink` gets each event from another thread, `Done` last.
/// `path` is the PATH for claude; None leaves it as it is.
pub fn start(
    repo: &Path,
    text: &str,
    session: Option<&str>,
    context: &str,
    path: Option<&OsStr>,
    belay: bool,
    sink: impl Fn(ChatEvent) + Send + 'static,
) -> Result<Turn> {
    let exe = std::fs::canonicalize(std::env::current_exe().context("finding this executable")?)
        .context("resolving this executable")?;
    crate::session_install::check_claude(path, Some(repo))?;
    let mut cmd = command(repo, session, &exe, context, belay);
    if let Some(path) = path {
        cmd.env("PATH", path);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = cmd.spawn().context("starting claude")?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let err_buf = Arc::new(Mutex::new(Vec::new()));
    let (err_done, err_closed) = mpsc::channel();
    let shared = Arc::clone(&err_buf);
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = stderr.read(&mut chunk) {
            if n == 0 {
                break;
            }
            shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend_from_slice(&chunk[..n]);
        }
        let _ = err_done.send(());
    });
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let text = text.to_owned();
    std::thread::spawn(move || {
        let _ = stdin.write_all(text.as_bytes());
    });
    let program = exe.display().to_string();
    std::thread::spawn(move || {
        let mut any = false;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            for ev in parse_line(&line) {
                any = true;
                // The prompt makes Claude write the program in full; show it short.
                let ev = match ev {
                    ChatEvent::Tool(t) => ChatEvent::Tool(t.replace(&program, "hm")),
                    other => other,
                };
                sink(ev);
            }
        }
        let _ = err_closed.recv_timeout(Duration::from_secs(2));
        if !any {
            let bytes = err_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let err = String::from_utf8_lossy(&bytes);
            let err = err.trim();
            if !err.is_empty() {
                sink(ChatEvent::Error(one_line(crate::proc::tail(err, 400))));
            }
        }
        sink(ChatEvent::Done);
    });
    Ok(Turn { child })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_and_a_tool_call_are_read_from_one_assistant_line() {
        let line = json!({"type": "assistant", "message": {"content": [
            {"type": "text", "text": " The gate passed. "},
            {"type": "tool_use", "name": "Bash", "input": {"command": "hm queue"}},
        ]}})
        .to_string();
        assert_eq!(
            parse_line(&line),
            vec![
                ChatEvent::Text("The gate passed.".into()),
                ChatEvent::Tool("Bash hm queue".into()),
            ]
        );
    }

    #[test]
    fn a_refused_tool_call_carries_its_reason() {
        let line = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "is_error": true,
             "content": [{"type": "text", "text": "Blocked by the pipeline: hm plan approve is for a person"}]},
            {"type": "tool_result", "content": "fine"},
        ]}})
        .to_string();
        assert_eq!(
            parse_line(&line),
            vec![ChatEvent::Refused(
                "Blocked by the pipeline: hm plan approve is for a person".into()
            )]
        );
    }

    #[test]
    fn an_ordinary_failing_tool_call_is_an_error_not_a_refusal() {
        let line = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "is_error": true, "content": "exit code 1: no such file"},
        ]}})
        .to_string();
        assert_eq!(
            parse_line(&line),
            vec![ChatEvent::Error("exit code 1: no such file".into())]
        );
    }

    #[test]
    fn the_session_id_is_read_and_other_lines_are_skipped() {
        let init = json!({"type": "system", "subtype": "init", "session_id": "4f2a"}).to_string();
        assert_eq!(parse_line(&init), vec![ChatEvent::Session("4f2a".into())]);
        assert_eq!(parse_line("not json"), Vec::new());
        assert_eq!(parse_line(r#"{"type":"stream_event"}"#), Vec::new());
    }

    #[test]
    fn the_command_carries_the_hook_and_resumes_the_session() {
        let cmd = command(
            Path::new("/r"),
            Some("4f2a"),
            Path::new("/bin/hm"),
            "p42 acceptance gaps",
            false,
        );
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(&args[..2], ["-p", "--output-format"]);
        assert!(args.contains(&"--strict-mcp-config".to_owned()));
        let at = args.iter().position(|a| a == "--setting-sources").unwrap();
        assert_eq!(args[at + 1], "");
        assert!(!args.iter().any(|a| a == "hello"));
        assert_eq!(&args[args.len() - 2..], ["--resume", "4f2a"]);
        let settings = &args[args.iter().position(|a| a == "--settings").unwrap() + 1];
        let settings: Value = serde_json::from_str(settings).unwrap();
        let hook = &settings["hooks"]["PreToolUse"][0]["hooks"][0];
        assert_eq!(hook["command"], "/bin/hm");
        assert_eq!(
            hook["args"],
            json!(["hook", "pre-tool", "--repo", "/r", "--chat"])
        );
        assert_eq!(hook["onFailure"], "block");
        let prompt = &args[args
            .iter()
            .position(|a| a == "--append-system-prompt")
            .unwrap()
            + 1];
        assert!(prompt.contains("\n/bin/hm queue --repo /r\n"), "{prompt}");
        assert!(!prompt.contains("session.allow"), "{prompt}");
        assert!(!prompt.contains("pr --run-dir"), "{prompt}");
        assert!(
            prompt.ends_with("selected in the queue:\np42 acceptance gaps"),
            "{prompt}"
        );
    }

    /// A directory holding a fake `claude` that answers `--version` with
    /// `version` and otherwise runs `turn`.
    fn fake(name: &str, version: &str, turn: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hm-chat-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let body = format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo '{version} (Claude Code)'; exit 0; }}\n{turn}\n"
        );
        let script = dir.join("claude");
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        dir
    }

    fn pids_gone(file: &Path) -> bool {
        let text = std::fs::read_to_string(file).unwrap();
        let pids: Vec<u32> = text
            .split_whitespace()
            .filter_map(|p| p.parse().ok())
            .collect();
        assert_eq!(pids.len(), 2, "{text:?}");
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < end {
            if pids.iter().all(|p| !crate::proc::is_running(*p)) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    // PATH is the fake's directory only, so the utilities are absolute.
    const SPAWNER: &str = "/bin/sleep 300 &\necho $$ $! > \"${0%/*}/pids\"\n\
        echo '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s\"}'\n/bin/sleep 300";

    fn spawner(
        name: &str,
    ) -> (
        std::path::PathBuf,
        std::sync::mpsc::Receiver<ChatEvent>,
        Turn,
    ) {
        let dir = fake(name, "2.1.295", SPAWNER);
        let (tx, rx) = std::sync::mpsc::channel();
        let sink = move |ev| {
            let _ = tx.send(ev);
        };
        let turn = start(&dir, "hi", None, "", Some(dir.as_os_str()), false, sink).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(10)).unwrap(),
            ChatEvent::Session("s".into())
        );
        let text = std::fs::read_to_string(dir.join("pids")).unwrap();
        for pid in text.split_whitespace() {
            assert!(crate::proc::is_running(pid.parse().unwrap()), "{text:?}");
        }
        (dir, rx, turn)
    }

    #[test]
    fn an_old_claude_starts_nothing() {
        let dir = fake("old", "2.1.294", "echo ran > \"${0%/*}/marker\"");
        let err = start(&dir, "hi", None, "", Some(dir.as_os_str()), false, |_| {})
            .err()
            .expect("an old claude is refused");
        assert!(err.to_string().contains("2.1.295"), "{err}");
        assert!(!dir.join("marker").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interrupting_kills_the_whole_group() {
        let (dir, rx, mut turn) = spawner("int");
        turn.interrupt();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(10)).unwrap(),
            ChatEvent::Done
        );
        drop(turn);
        assert!(pids_gone(&dir.join("pids")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropping_a_turn_kills_the_whole_group() {
        let (dir, _rx, turn) = spawner("drop");
        drop(turn);
        assert!(pids_gone(&dir.join("pids")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_full_stderr_pipe_does_not_stall_the_turn() {
        let dir = fake(
            "err",
            "2.1.295",
            "/usr/bin/head -c 262144 /dev/zero | /usr/bin/tr '\\0' x >&2 || exit 4\n\
             /bin/echo written > \"${0%/*}/written\"\n\
             echo '{\"type\":\"result\",\"session_id\":\"s\"}'",
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let sink = move |ev| {
            let _ = tx.send(ev);
        };
        let _turn = start(&dir, "hi", None, "", Some(dir.as_os_str()), false, sink).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut events = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match rx.recv_timeout(left).expect("Done within 10s") {
                ChatEvent::Done => break,
                ev => events.push(ev),
            }
        }
        // The script got past its 256 KiB stderr write and printed its result.
        assert!(dir.join("written").exists());
        assert_eq!(events, vec![ChatEvent::Session("s".into())]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_message_is_delivered_on_stdin() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hm-chat-stdin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("claude");
        // Exits before writing anything if the message is in argv; otherwise
        // keeps all of stdin, byte for byte.
        let body = "#!/bin/sh\n[ \"$1\" = --version ] && { echo '2.1.295 (Claude Code)'; exit 0; }\n\
                    for a in \"$@\"; do [ \"$a\" = '--help me' ] && exit 3; done\n\
                    /bin/cat > \"${0%/*}/in.txt\"\n\
                    echo '{\"type\":\"result\",\"session_id\":\"s1\"}'\n";
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let sink = move |ev| {
            let _ = tx.send(ev);
        };
        let _turn = start(
            &dir,
            "--help me",
            None,
            "",
            Some(dir.as_os_str()),
            false,
            sink,
        )
        .unwrap();
        let events: Vec<_> = rx.iter().take_while(|e| *e != ChatEvent::Done).collect();
        assert_eq!(events, vec![ChatEvent::Session("s1".into())]);
        let got = std::fs::read_to_string(dir.join("in.txt")).unwrap();
        assert_eq!(got, "--help me");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

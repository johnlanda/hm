//! Step lines for a turn in progress: what an agent's events file shows so far.
//!
//! The file holds one JSON event per line, from `claude` (stream-json) or
//! `codex exec --json`. Only edits, commands and short messages are shown.

use std::path::Path;

use serde_json::Value;

const CUT: usize = 120;

/// The steps in the complete lines of `bytes`, each as `  <text>`.
pub fn steps(bytes: &[u8], worktree: &Path) -> Vec<String> {
    let mut parts = bytes.split(|b| *b == b'\n');
    parts.next_back(); // the text after the last newline is not a complete line
    let mut out = Vec::new();
    for line in parts {
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        let Ok(event) = serde_json::from_str::<Value>(text) else {
            continue;
        };
        if !event.is_object() {
            continue;
        }
        let mut found = Vec::new();
        match event.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                let items = event.pointer("/message/content").and_then(Value::as_array);
                for item in items.into_iter().flatten() {
                    found.extend(claude_item(item, worktree));
                }
            }
            Some("item.completed") => {
                if let Some(item) = event.get("item") {
                    found.extend(codex_item(item, worktree));
                }
            }
            _ => {}
        }
        out.extend(found.into_iter().map(|s| format!("  {s}")));
    }
    out
}

fn claude_item(item: &Value, worktree: &Path) -> Option<String> {
    let str_at = |p: &str| item.pointer(p).and_then(Value::as_str);
    match item.get("type").and_then(Value::as_str) {
        Some("tool_use") => match item.get("name").and_then(Value::as_str) {
            Some("Edit" | "MultiEdit") => str_at("/input/file_path").map(|p| edited(p, worktree)),
            Some("Write") => str_at("/input/file_path").map(|p| wrote(p, worktree)),
            Some("Bash") => str_at("/input/command").map(ran),
            _ => None,
        },
        Some("text") => str_at("/text").and_then(said),
        _ => None,
    }
}

fn codex_item(item: &Value, worktree: &Path) -> Vec<String> {
    let text = |key: &str| item.get(key).and_then(Value::as_str);
    match item.get("type").and_then(Value::as_str) {
        Some("command_execution") => text("command").map(ran).into_iter().collect(),
        Some("file_change") => {
            let changes = item.get("changes").and_then(Value::as_array);
            changes
                .into_iter()
                .flatten()
                .filter_map(|c| {
                    let path = c.get("path").and_then(Value::as_str)?;
                    match c.get("kind").and_then(Value::as_str) {
                        Some("add") => Some(wrote(path, worktree)),
                        Some("update") => Some(edited(path, worktree)),
                        _ => None,
                    }
                })
                .collect()
        }
        Some("agent_message") => text("text").and_then(said).into_iter().collect(),
        _ => Vec::new(),
    }
}

fn shown(path: &str, worktree: &Path) -> String {
    let root = format!("{}/", worktree.display());
    esc(path.strip_prefix(&root).unwrap_or(path))
}

fn edited(path: &str, worktree: &Path) -> String {
    format!("edited {}", shown(path, worktree))
}

fn wrote(path: &str, worktree: &Path) -> String {
    format!("wrote {}", shown(path, worktree))
}

/// Everything before the first line break, and whether any text follows it.
fn first_line(text: &str) -> (&str, bool) {
    match text.find(['\n', '\r']) {
        Some(i) => (
            &text[..i],
            !text[i..].trim_start_matches(['\n', '\r']).is_empty(),
        ),
        None => (text, false),
    }
}

fn cut(text: &str) -> String {
    text.chars().take(CUT).collect()
}

fn ran(command: &str) -> String {
    let (first, more) = first_line(command);
    let tail = if more { " …" } else { "" };
    format!("ran {}{tail}", esc(&cut(first)))
}

fn said(text: &str) -> Option<String> {
    let (first, _) = first_line(text);
    let first = first.trim();
    (!first.is_empty()).then(|| format!("said: {}", esc(&cut(first))))
}

/// Control characters (escape sequences, tabs, stray carriage returns) shown
/// as `\u{..}`, so that recorded text cannot reach the terminal as commands.
pub(crate) fn esc(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_unicode().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// The text on one line: each line break (`\r\n`, `\n` or `\r`) becomes one
/// space, and everything else, adjacent spaces included, is kept.
pub(crate) fn one_line(text: &str) -> String {
    esc(&text.replace("\r\n", " ").replace(['\n', '\r'], " "))
}

#[cfg(test)]
mod tests {
    use super::steps;
    use std::path::Path;

    const WT: &str = "/w/tree";

    fn run(text: &str) -> Vec<String> {
        steps(text.as_bytes(), Path::new(WT))
    }

    fn fixture(name: &str) -> String {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(path)
            .unwrap()
            .replace("WORKTREE", WT)
    }

    #[test]
    fn codex_fixture() {
        let want = [
            "  ran bash -lc 'git diff a b'",
            "  edited src/a.rs",
            "  wrote src/b.rs",
            "  said: Checking the tests.",
        ];
        assert_eq!(run(&fixture("codex-exec-events.jsonl")), want);
    }

    #[test]
    fn claude_fixture() {
        let want = [
            "  said: I will fix the parser.",
            "  edited src/a.rs",
            "  wrote src/b.rs",
            "  ran cargo test …",
        ];
        assert_eq!(run(&fixture("claude-stream-events.jsonl")), want);
    }

    fn bash(command: &str) -> String {
        let c = serde_json::json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","name":"Bash","input":{"command":command}}]}});
        format!("{c}\n")
    }

    #[test]
    fn long_commands_are_cut_and_bodies_are_never_shown() {
        let long = "x".repeat(300);
        assert_eq!(run(&bash(&long)), [format!("  ran {}", "x".repeat(120))]);
        let doc = run(&bash("cat > a.txt <<EOF\nsecret body\nEOF"));
        assert_eq!(doc, ["  ran cat > a.txt <<EOF …"]);
    }

    #[test]
    fn bad_lines_are_skipped() {
        let mut bytes = bash("one").into_bytes();
        bytes.extend_from_slice(b"{\"type\":\"assistant\",\"x\":\"\xff\"}\n");
        bytes.extend_from_slice(b"not json\n");
        bytes.extend_from_slice(bash("two").as_bytes());
        bytes.extend_from_slice(bash("three").trim_end().as_bytes());
        assert_eq!(steps(&bytes, Path::new(WT)), ["  ran one", "  ran two"]);
    }

    #[test]
    fn paths_and_escapes() {
        let c = serde_json::json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","name":"Edit","input":{"file_path":"/other/x.rs"}}]}});
        assert_eq!(run(&format!("{c}\n")), ["  edited /other/x.rs"]);
        let said =
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"a\u001b[31mb"}}"#;
        assert_eq!(run(&format!("{said}\n")), ["  said: a\\u{1b}[31mb"]);
        let blank = r#"{"type":"item.completed","item":{"type":"agent_message","text":"  \nx"}}"#;
        assert!(run(&format!("{blank}\n")).is_empty());
    }
}

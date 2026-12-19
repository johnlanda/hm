//! Step lines for a turn in progress, from an agent's events file (`claude`
//! stream-json or `codex exec --json`): edits, commands and short messages.

use std::path::Path;

use serde_json::Value;

use crate::peek::esc;

const CUT: usize = 120;

/// The steps in the complete lines of `bytes`, each as `  <text>`.
pub fn steps(bytes: &[u8], wt: Option<&Path>) -> Vec<String> {
    let mut lines = bytes.split(|b| *b == b'\n');
    lines.next_back(); // the text after the last newline is not a complete line
    let mut out = Vec::new();
    for line in lines {
        let Ok(ev) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let found: Vec<String> = match str_at(&ev, "/type") {
            Some("assistant") => (ev["message"]["content"].as_array().into_iter().flatten())
                .filter_map(|i| claude(i, wt))
                .collect(),
            Some("item.completed") => codex(&ev["item"], wt),
            _ => continue,
        };
        out.extend(found.into_iter().map(|s| format!("  {s}")));
    }
    out
}

fn str_at<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer)?.as_str()
}

fn claude(item: &Value, wt: Option<&Path>) -> Option<String> {
    let input = |k: &str| str_at(item, &format!("/input/{k}"));
    match (str_at(item, "/type")?, str_at(item, "/name")) {
        ("tool_use", Some("Edit" | "MultiEdit")) => Some(path("edited", input("file_path")?, wt)),
        ("tool_use", Some("Write")) => Some(path("wrote", input("file_path")?, wt)),
        ("tool_use", Some("Bash")) => Some(ran(input("command")?)),
        ("text", _) => said(str_at(item, "/text")?),
        _ => None,
    }
}

fn codex(item: &Value, wt: Option<&Path>) -> Vec<String> {
    match str_at(item, "/type") {
        Some("command_execution") => str_at(item, "/command").map(ran).into_iter().collect(),
        Some("agent_message") => str_at(item, "/text").and_then(said).into_iter().collect(),
        Some("file_change") => item["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let verb = match str_at(c, "/kind")? {
                    "add" => "wrote",
                    "update" => "edited",
                    _ => return None,
                };
                Some(path(verb, str_at(c, "/path")?, wt))
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn path(verb: &str, p: &str, wt: Option<&Path>) -> String {
    let rel = wt
        .filter(|w| !w.as_os_str().is_empty())
        .and_then(|w| p.strip_prefix(&format!("{}/", w.display())));
    format!("{verb} {}", esc(rel.unwrap_or(p)))
}

/// The text before the first `\n`, and whether anything follows that `\n`.
fn first_line(text: &str) -> (&str, bool) {
    match text.split_once('\n') {
        Some((head, rest)) => (head, !rest.is_empty()),
        None => (text, false),
    }
}

fn cut(text: &str) -> String {
    esc(&text.chars().take(CUT).collect::<String>())
}

fn ran(command: &str) -> String {
    let (first, more) = first_line(command);
    format!("ran {}{}", cut(first), if more { " …" } else { "" })
}

fn said(text: &str) -> Option<String> {
    let (first, _) = first_line(text);
    (!first.trim().is_empty()).then(|| format!("said: {}", cut(first)))
}

#[cfg(test)]
mod tests {
    use super::steps;
    use serde_json::json;
    use std::path::Path;

    const WT: &str = "/w/tree";

    fn run(text: &str) -> Vec<String> {
        steps(text.as_bytes(), Some(Path::new(WT)))
    }

    fn fixture(name: &str) -> String {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(path)
            .unwrap()
            .replace("WORKTREE", WT)
    }

    fn claude(item: serde_json::Value) -> String {
        json!({"type": "assistant", "message": {"content": [item]}}).to_string() + "\n"
    }

    fn bash(command: &str) -> String {
        claude(json!({"type": "tool_use", "name": "Bash", "input": {"command": command}}))
    }

    fn say(text: &str) -> String {
        claude(json!({"type": "text", "text": text}))
    }

    #[test]
    fn fixtures() {
        let codex = run(&fixture("codex-exec-events.jsonl")).join("|");
        let want = "  ran bash -lc 'git diff a b'|  edited src/a.rs|  wrote src/b.rs|  said: Checking the tests.";
        assert_eq!(codex, want);
        let claude = run(&fixture("claude-stream-events.jsonl")).join("|");
        let want =
            "  said: I will fix the parser.|  edited src/a.rs|  wrote src/b.rs|  ran cargo test …";
        assert_eq!(claude, want);
    }

    #[test]
    fn commands_show_only_their_first_line() {
        let long = "x".repeat(300);
        assert_eq!(run(&bash(&long)), [format!("  ran {}", "x".repeat(120))]);
        let doc = run(&bash("cat > a.txt <<EOF\nsecret body\nEOF"));
        assert_eq!(doc, ["  ran cat > a.txt <<EOF …"]);
        assert_eq!(run(&bash("cargo test\n\n")), ["  ran cargo test …"]);
    }

    #[test]
    fn bad_lines_are_skipped() {
        let mut bytes = bash("one").into_bytes();
        bytes.extend_from_slice(b"{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"bad \xff\"}]}}\nnot json\n[1]\n");
        bytes.extend_from_slice(bash("two").as_bytes());
        bytes.extend_from_slice(bash("three").trim_end().as_bytes());
        assert_eq!(
            steps(&bytes, Some(Path::new(WT))),
            ["  ran one", "  ran two"]
        );
    }

    #[test]
    fn paths_and_text() {
        let input = json!({"file_path": "/tmp/a.rs"});
        let edit = claude(json!({"type": "tool_use", "name": "Edit", "input": input}));
        for wt in [Some(Path::new(WT)), Some(Path::new("")), None] {
            assert_eq!(steps(edit.as_bytes(), wt), ["  edited /tmp/a.rs"]);
        }
        assert_eq!(run(&say("a\u{1b}[31mb")), ["  said: a\\u{1b}[31mb"]);
        assert_eq!(run(&say("  indented\nmore")), ["  said:   indented"]);
    }
}

//! `hm session install` and `remove`: put the session hook and a
//! session-start `hm queue` into `<dir>/.claude/settings.local.json`, or take
//! them out, leaving the rest of the file alone.

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};

use crate::proc;

/// The oldest Claude Code whose hooks take `args` and `onFailure`.
const MIN_VERSION: (u64, u64, u64) = (2, 1, 295);

pub fn check_claude(path: Option<&OsStr>, dir: Option<&Path>) -> Result<()> {
    let mut cmd = Command::new("claude");
    cmd.arg("--version");
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    if let Some(path) = path {
        cmd.env("PATH", path);
    }
    let done = proc::run(cmd, Duration::from_secs(10)).map_err(|e| {
        let missing = e
            .chain()
            .filter_map(|c| c.downcast_ref::<std::io::Error>())
            .any(|io| io.kind() == ErrorKind::NotFound);
        if missing {
            anyhow!("claude cannot be found on PATH")
        } else {
            e.context("claude cannot be run")
        }
    })?;
    if done.timed_out {
        bail!("claude --version did not finish within 10s");
    }
    if !done.success() {
        bail!("claude --version exited with {:?}", done.code);
    }
    let Some(word) = done.stdout.split_whitespace().next() else {
        bail!("claude --version printed nothing");
    };
    let parts: Vec<Option<u64>> = word
        .split('.')
        .map(|p| {
            if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) {
                p.parse().ok()
            } else {
                None
            }
        })
        .collect();
    let version = match parts[..] {
        [Some(x), Some(y), Some(z)] => (x, y, z),
        _ => bail!("claude --version began with {word:?}, not a version X.Y.Z"),
    };
    if version < MIN_VERSION {
        bail!(
            "claude {word} is older than {}.{}.{}, which the session hook needs",
            MIN_VERSION.0,
            MIN_VERSION.1,
            MIN_VERSION.2
        );
    }
    Ok(())
}

fn canonical_dir(dir: &Path) -> Result<PathBuf> {
    let dir = fs::canonicalize(dir).with_context(|| format!("{}", dir.display()))?;
    if !dir.is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    Ok(dir)
}

/// Whether `element` is one of ours: its `hooks` holds exactly one item
/// whose `args` are `args`, whatever its `command`.
fn is_ours(element: &Value, args: &Value) -> bool {
    match element.get("hooks").and_then(Value::as_array) {
        Some(hooks) if hooks.len() == 1 => hooks[0].get("args") == Some(args),
        _ => false,
    }
}

/// The file as an object; `None` when it does not exist.
fn load(file: &Path) -> Result<Option<Map<String, Value>>> {
    let text = match fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    match serde_json::from_str(&text) {
        Ok(Value::Object(map)) => Ok(Some(map)),
        Ok(_) => bail!("{} is not a JSON object", file.display()),
        Err(e) => bail!("{} is not valid JSON: {e}", file.display()),
    }
}

const EVENTS: [&str; 2] = ["PreToolUse", "SessionStart"];

/// Remove our elements (`ours`, the `args` of each event) from `root`. With
/// `add`, append its element to each event's array; without it, drop what
/// became empty.
fn edit(
    root: &mut Map<String, Value>,
    ours: &[Value; 2],
    add: Option<&[Value; 2]>,
    file: &Path,
) -> Result<()> {
    match root.get("hooks") {
        None => {}
        Some(Value::Object(h)) => {
            for event in EVENTS {
                if h.get(event).is_some_and(|v| !v.is_array()) {
                    bail!("`hooks.{event}` in {} is not an array", file.display());
                }
            }
        }
        Some(_) => bail!("`hooks` in {} is not an object", file.display()),
    }
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .expect("checked above");
    for (i, event) in EVENTS.iter().enumerate() {
        let mut list = match hooks.remove(*event) {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        };
        list.retain(|e| !is_ours(e, &ours[i]));
        if let Some(add) = add {
            list.push(add[i].clone());
        }
        if !list.is_empty() {
            hooks.insert(event.to_string(), Value::Array(list));
        }
    }
    if hooks.is_empty() {
        root.remove("hooks");
    }
    Ok(())
}

fn write(file: &Path, root: Map<String, Value>) -> Result<()> {
    let folder = file.parent().expect("settings file has a folder");
    fs::create_dir_all(folder).with_context(|| format!("creating {}", folder.display()))?;
    let mut text = serde_json::to_string_pretty(&Value::Object(root))?;
    text.push('\n');
    let mut name = file.file_name().expect("file name").to_os_string();
    name.push(format!(".hm-{}.tmp", std::process::id()));
    let tmp = folder.join(name);
    let result = fs::write(&tmp, text).and_then(|()| fs::rename(&tmp, file));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.with_context(|| format!("writing {}", file.display()))
}

fn settings_file(dir: &Path) -> PathBuf {
    dir.join(".claude").join("settings.local.json")
}

fn our_args(dir: &str) -> [Value; 2] {
    [
        json!(["hook", "pre-tool", "--repo", dir]),
        json!(["queue", "--repo", dir]),
    ]
}

/// Install the hook and the session-start queue for `dir`, recording `exe`.
/// `path` replaces `PATH` when looking up `claude`. Returns the settings file.
pub fn install(dir: &Path, exe: &Path, path: Option<&OsStr>) -> Result<PathBuf> {
    let dir = canonical_dir(dir)?;
    check_claude(path, None)?;
    let exe = fs::canonicalize(exe).with_context(|| format!("{}", exe.display()))?;
    let (Some(exe_s), Some(dir_s)) = (exe.to_str(), dir.to_str()) else {
        bail!("the executable and the folder must be valid UTF-8: the settings file holds text");
    };
    let file = settings_file(&dir);
    let mut root = load(&file)?.unwrap_or_default();
    let [pre, queue] = our_args(dir_s);
    let add = [
        json!({"matcher": "*", "hooks": [{
            "type": "command", "command": exe_s, "args": pre,
            "timeout": 30, "onFailure": "block"}]}),
        json!({"hooks": [{"type": "command", "command": exe_s, "args": queue}]}),
    ];
    edit(&mut root, &our_args(dir_s), Some(&add), &file)?;
    write(&file, root)?;
    Ok(file)
}

/// Remove our two entries for `dir`. A missing file is left missing.
pub fn remove(dir: &Path) -> Result<PathBuf> {
    let dir = canonical_dir(dir)?;
    let file = settings_file(&dir);
    let Some(mut root) = load(&file)? else {
        return Ok(file);
    };
    // A folder that is not UTF-8 cannot be in any entry of ours.
    if let Some(dir_s) = dir.to_str() {
        edit(&mut root, &our_args(dir_s), None, &file)?;
        write(&file, root)?;
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Env {
        root: PathBuf,
        dir: PathBuf,
        bin: PathBuf,
    }

    fn env(name: &str, claude: Option<&str>) -> Env {
        let root = fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("hm-sinst-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (dir, bin) = (root.join("repo"), root.join("bin"));
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&bin).unwrap();
        if let Some(body) = claude {
            let p = bin.join("claude");
            fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        Env { root, dir, bin }
    }

    impl Env {
        fn install(&self) -> Result<PathBuf> {
            install(&self.dir, Path::new("/bin/sh"), Some(self.bin.as_os_str()))
        }
        fn file(&self) -> PathBuf {
            self.dir.join(".claude/settings.local.json")
        }
        fn put(&self, text: &str) {
            fs::create_dir_all(self.dir.join(".claude")).unwrap();
            fs::write(self.file(), text).unwrap();
        }
        fn json(&self) -> Value {
            serde_json::from_str(&fs::read_to_string(self.file()).unwrap()).unwrap()
        }
        fn no_tmp(&self) {
            for e in fs::read_dir(self.dir.join(".claude")).into_iter().flatten() {
                let n = e.unwrap().file_name();
                assert!(!n.to_string_lossy().ends_with(".tmp"), "{n:?}");
            }
        }
    }

    impl Drop for Env {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    const OK: &str = "echo '2.1.295 (Claude Code)'";

    fn expected(e: &Env) -> Value {
        let dir = e.dir.to_str().unwrap();
        let exe = fs::canonicalize("/bin/sh").unwrap();
        let exe = exe.to_str().unwrap();
        json!({"hooks": {
            "PreToolUse": [{"matcher": "*", "hooks": [{"type": "command", "command": exe,
                "args": ["hook", "pre-tool", "--repo", dir], "timeout": 30, "onFailure": "block"}]}],
            "SessionStart": [{"hooks": [{"type": "command", "command": exe,
                "args": ["queue", "--repo", dir]}]}]
        }})
    }

    #[test]
    fn install_writes_two_entries_and_is_idempotent() {
        let e = env("idem", Some(OK));
        e.install().unwrap();
        assert_eq!(e.json(), expected(&e));
        let first = fs::read(e.file()).unwrap();
        e.install().unwrap();
        assert_eq!(fs::read(e.file()).unwrap(), first);
        e.no_tmp();
    }

    #[test]
    fn other_content_survives_install_and_remove() {
        let e = env("keep", Some(OK));
        let other = json!({"matcher": "Bash", "hooks": [{"type": "command", "command": "x"}]});
        e.put(&json!({"model": "m", "hooks": {"PreToolUse": [other]}}).to_string());
        e.install().unwrap();
        let v = e.json();
        assert_eq!(v["model"], "m");
        assert_eq!(v["hooks"]["PreToolUse"][0], other);
        assert_eq!(v["hooks"]["PreToolUse"].as_array().unwrap().len(), 2);
        remove(&e.dir).unwrap();
        assert_eq!(
            e.json(),
            json!({"model": "m", "hooks": {"PreToolUse": [other]}})
        );
        e.no_tmp();
    }

    #[test]
    fn remove_after_install_on_empty_object_leaves_it_empty() {
        let e = env("empty", Some(OK));
        e.put("{}");
        e.install().unwrap();
        remove(&e.dir).unwrap();
        assert_eq!(e.json(), json!({}));
        e.no_tmp();
    }

    #[test]
    fn an_entry_of_ours_with_another_command_is_replaced() {
        let e = env("replace", Some(OK));
        let mut v = expected(&e);
        v["hooks"]["PreToolUse"][0]["hooks"][0]["command"] = json!("/old/hm");
        e.put(&v.to_string());
        e.install().unwrap();
        assert_eq!(e.json(), expected(&e));
    }

    #[test]
    fn install_refuses_a_bad_claude_and_writes_nothing() {
        for (name, body) in [
            ("old", Some("echo 2.1.294")),
            ("garbage", Some("echo garbage")),
            ("fail", Some("exit 1")),
            ("silent", Some("true")),
            ("absent", None),
        ] {
            let e = env(name, body);
            assert!(e.install().is_err(), "{name}");
            assert!(!e.dir.join(".claude").exists(), "{name}");
        }
    }

    #[test]
    fn bad_files_fail_and_stay_unchanged() {
        for text in [
            "{not json",
            "[]",
            r#"{"hooks": []}"#,
            r#"{"hooks": {"PreToolUse": {}}}"#,
        ] {
            let e = env("bad", Some(OK));
            e.put(text);
            assert!(e.install().is_err());
            assert!(remove(&e.dir).is_err());
            assert_eq!(fs::read_to_string(e.file()).unwrap(), text);
            e.no_tmp();
        }
    }

    #[test]
    fn remove_without_a_file_creates_nothing() {
        let e = env("nofile", Some(OK));
        remove(&e.dir).unwrap();
        assert!(!e.dir.join(".claude").exists());
    }

    #[test]
    fn a_folder_name_that_is_not_utf8_is_refused() {
        use std::os::unix::ffi::OsStrExt;
        let e = env("utf8", Some(OK));
        let odd = e.root.join(OsStr::from_bytes(b"bad\xff"));
        // Some filesystems (APFS) refuse such a name; there is nothing to test.
        if fs::create_dir_all(&odd).is_err() {
            return;
        }
        assert!(install(&odd, Path::new("/bin/sh"), Some(e.bin.as_os_str())).is_err());
        assert!(!odd.join(".claude").exists());
    }
}

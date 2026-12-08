//! Paths a builder may not change on its own: `.hm/` and the files the gate
//! command names. A thread that changes one goes to a person.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Result, bail};

use crate::{git, proc};

const LIMIT: Duration = Duration::from_secs(60);

/// The paths changed between `base` and `commit` that start with `.hm/` or
/// equal a word of `gate`, in Git's order. Words are split on ASCII
/// whitespace and lose one leading `./`; quoting is not parsed.
pub fn touched(repo: &Path, base: &str, commit: &str, gate: &str) -> Result<Vec<String>> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(["diff", "--name-only", "--no-renames", "-z", base, commit]);
    git::clear_repo_env(&mut cmd);
    let done = proc::run(cmd, LIMIT)?;
    if !done.success() {
        bail!("git diff {base} {commit} failed: {}", done.stderr.trim());
    }
    let words: Vec<&str> = gate
        .split_ascii_whitespace()
        .map(|w| w.strip_prefix("./").unwrap_or(w))
        .collect();
    Ok(done
        .stdout
        .split('\0')
        .filter(|p| !p.is_empty())
        .filter(|p| p.starts_with(".hm/") || words.contains(p))
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    struct Tmp(PathBuf);

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(dir).args(args);
        git::clear_repo_env(&mut cmd);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// A repository with `hm/gate.sh`, `gate.sh`, `src/a.rs` and `.hm/config.yaml`.
    fn repo() -> Tmp {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = Tmp(std::env::temp_dir().join(format!("hm-prot-{}-{n}", std::process::id())));
        let _ = fs::remove_dir_all(&dir.0);
        fs::create_dir_all(&dir.0).unwrap();
        let p = dir.0.as_path();
        git_in(p, &["init", "-q"]);
        git_in(p, &["config", "user.email", "t@example.com"]);
        git_in(p, &["config", "user.name", "t"]);
        git_in(p, &["config", "commit.gpgsign", "false"]);
        for f in ["hm/gate.sh", "gate.sh", "src/a.rs", ".hm/config.yaml"] {
            fs::create_dir_all(p.join(f).parent().unwrap()).unwrap();
            fs::write(p.join(f), "one\n").unwrap();
        }
        git_in(p, &["add", "."]);
        git_in(p, &["commit", "-qm", "base"]);
        dir
    }

    fn change(dir: &Path, file: &str) -> (String, String) {
        let base = git_in(dir, &["rev-parse", "HEAD"]);
        fs::write(dir.join(file), "two\n").unwrap();
        git_in(dir, &["commit", "-qam", "change"]);
        (base, git_in(dir, &["rev-parse", "HEAD"]))
    }

    #[test]
    fn a_change_under_hm_dir_is_returned() {
        let dir = repo();
        let (b, c) = change(dir.0.as_path(), ".hm/config.yaml");
        let got = touched(dir.0.as_path(), &b, &c, "sh hm/gate.sh").unwrap();
        assert_eq!(got, vec![".hm/config.yaml"]);
    }

    #[test]
    fn a_gate_script_word_is_returned() {
        let dir = repo();
        let (b, c) = change(dir.0.as_path(), "hm/gate.sh");
        let got = touched(dir.0.as_path(), &b, &c, "sh hm/gate.sh").unwrap();
        assert_eq!(got, vec!["hm/gate.sh"]);
    }

    #[test]
    fn a_leading_dot_slash_is_removed_from_a_word() {
        let dir = repo();
        let (b, c) = change(dir.0.as_path(), "gate.sh");
        let got = touched(dir.0.as_path(), &b, &c, "./gate.sh").unwrap();
        assert_eq!(got, vec!["gate.sh"]);
    }

    #[test]
    fn an_ordinary_change_returns_nothing() {
        let dir = repo();
        let (b, c) = change(dir.0.as_path(), "src/a.rs");
        let got = touched(dir.0.as_path(), &b, &c, "sh hm/gate.sh").unwrap();
        assert!(got.is_empty());
    }

    #[test]
    fn a_rename_of_the_gate_script_returns_the_old_path() {
        let dir = repo();
        let p = dir.0.as_path();
        let base = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["mv", "hm/gate.sh", "hm/other.sh"]);
        git_in(p, &["commit", "-qm", "rename"]);
        let c = git_in(p, &["rev-parse", "HEAD"]);
        let got = touched(p, &base, &c, "sh hm/gate.sh").unwrap();
        assert_eq!(got, vec!["hm/gate.sh"]);
    }
}

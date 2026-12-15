//! The folder a planner reads (rule G5 of `hm/docs/planner.md`).
//!
//! `planning/<name>/` in the run root holds a `lock` file, kept locked by the
//! returned value, and `source/`, a plain copy of the tracked regular files
//! of one commit. `planning/setup.lock` serialises making a folder and
//! removing abandoned ones. Nothing outside `planning/` is read or removed.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use crate::git;

const SETUP_LOCK: &str = "setup.lock";
const FOLDER_LOCK: &str = "lock";

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A planning folder. Dropping it, or calling [`PlanningFolder::remove`],
/// removes the whole folder.
#[derive(Debug)]
pub struct PlanningFolder {
    dir: PathBuf,
    lock: Option<File>,
}

impl PlanningFolder {
    /// The folder itself; `source/` and the lock file are inside it.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The copy of the commit's tracked files.
    pub fn source(&self) -> PathBuf {
        self.dir.join("source")
    }

    /// Remove the folder now and report a failure.
    pub fn remove(mut self) -> Result<()> {
        self.remove_now()
    }

    fn remove_now(&mut self) -> Result<()> {
        if self.lock.is_none() {
            return Ok(());
        }
        let result = std::fs::remove_dir_all(&self.dir)
            .with_context(|| format!("cannot remove {}", self.dir.display()));
        self.lock = None;
        result
    }
}

impl Drop for PlanningFolder {
    fn drop(&mut self) {
        let _ = self.remove_now();
    }
}

/// Make a new folder under `planning/` in `run_root` holding the tracked
/// regular files of `commit` of the repository at `repo`. Folders in
/// `planning/` whose lock can be taken are removed first.
pub fn make(run_root: &Path, repo: &Path, commit: &str) -> Result<PlanningFolder> {
    let planning = run_root.join("planning");
    std::fs::create_dir_all(&planning)
        .with_context(|| format!("cannot create {}", planning.display()))?;
    let files = git::tracked_files(repo, commit)?;

    let setup_path = planning.join(SETUP_LOCK);
    let setup = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&setup_path)
        .with_context(|| format!("cannot open {}", setup_path.display()))?;
    setup
        .lock()
        .with_context(|| format!("cannot lock {}", setup_path.display()))?;

    remove_abandoned(&planning)?;

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = format!(
        "p-{}-{nanos}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let dir = planning.join(name);
    std::fs::create_dir(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let mut folder = PlanningFolder { dir, lock: None };
    let lock_path = folder.dir.join(FOLDER_LOCK);
    let lock = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("cannot create {}", lock_path.display()))?;
    lock.try_lock()
        .map_err(|e| anyhow::anyhow!("cannot lock {}: {e}", lock_path.display()))?;
    folder.lock = Some(lock);
    // The folder is locked: from here on an error drops it and removes it.
    drop(setup);

    let source = folder.source();
    std::fs::create_dir(&source).with_context(|| format!("cannot create {}", source.display()))?;
    for (path, oid) in files {
        let target = target_path(&source, &path)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        let bytes = git::blob_bytes(repo, &oid)?;
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&target)
            .with_context(|| format!("cannot create {}", target.display()))?;
        file.write_all(&bytes)
            .with_context(|| format!("cannot write {}", target.display()))?;
    }
    Ok(folder)
}

/// Where a tracked path goes under `source`, refusing a path that would
/// leave it or name Git metadata.
fn target_path(source: &Path, path: &[u8]) -> Result<PathBuf> {
    let mut target = source.to_path_buf();
    for part in path.split(|b| *b == b'/') {
        let bad = part.is_empty()
            || part == b"."
            || part == b".."
            || part.contains(&0)
            || part.eq_ignore_ascii_case(b".git");
        if bad {
            bail!(
                "tracked path {:?} cannot be written",
                String::from_utf8_lossy(path)
            );
        }
        target.push(OsStr::from_bytes(part));
    }
    Ok(target)
}

/// Remove every folder of `planning` whose lock can be taken. The caller
/// holds `setup.lock`.
fn remove_abandoned(planning: &Path) -> Result<()> {
    let entries = std::fs::read_dir(planning)
        .with_context(|| format!("cannot read {}", planning.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("cannot read {}", planning.display()))?;
        let path = entry.path();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let lock = match File::open(path.join(FOLDER_LOCK)) {
            Ok(file) => match file.try_lock_shared() {
                Ok(()) => Some(file),
                Err(TryLockError::WouldBlock) => continue,
                Err(TryLockError::Error(e)) => {
                    return Err(e).with_context(|| format!("cannot lock {}", path.display()));
                }
            },
            // Killed after the folder was made and before its lock was.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(e).with_context(|| format!("cannot open lock in {}", path.display()));
            }
        };
        std::fs::remove_dir_all(&path)
            .with_context(|| format!("cannot remove {}", path.display()))?;
        drop(lock);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hm-planning-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn repo(name: &str) -> (PathBuf, PathBuf) {
        let root = temp_dir(name);
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), b"committed\n").unwrap();
        std::fs::write(repo.join("ign.txt"), b"ignored on export\n").unwrap();
        std::fs::write(repo.join("sub.txt"), b"$Format:%H$\n").unwrap();
        std::fs::write(
            repo.join(".gitattributes"),
            b"ign.txt export-ignore\nsub.txt export-subst\n",
        )
        .unwrap();
        std::os::unix::fs::symlink("a.txt", repo.join("link")).unwrap();
        std::fs::create_dir_all(repo.join("d")).unwrap();
        std::fs::write(repo.join("d/b.bin"), [0u8, 255, 1]).unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "one"]);
        (root, repo)
    }

    #[test]
    fn folder_holds_committed_bytes_only() {
        let (root, repo) = repo("content");
        std::fs::write(repo.join("a.txt"), b"changed\n").unwrap();
        let run_root = root.join("run");
        let folder = make(&run_root, &repo, "HEAD").unwrap();
        let src = folder.source();
        assert_eq!(std::fs::read(src.join("a.txt")).unwrap(), b"committed\n");
        assert_eq!(
            std::fs::read(src.join("ign.txt")).unwrap(),
            b"ignored on export\n"
        );
        assert_eq!(
            std::fs::read(src.join("sub.txt")).unwrap(),
            b"$Format:%H$\n"
        );
        assert_eq!(std::fs::read(src.join("d/b.bin")).unwrap(), [0u8, 255, 1]);
        assert!(src.join(".gitattributes").is_file());
        assert!(std::fs::symlink_metadata(src.join("link")).is_err());
        assert!(!src.join(".git").exists());
        assert!(!folder.dir().join(".git").exists());
        drop(folder);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn abandoned_folder_is_removed_and_held_one_stays() {
        let (root, repo) = repo("sweep");
        let run_root = root.join("run");
        let held = make(&run_root, &repo, "HEAD").unwrap();
        let abandoned = run_root.join("planning/old");
        std::fs::create_dir_all(abandoned.join("source")).unwrap();
        std::fs::write(abandoned.join("lock"), b"").unwrap();
        let no_lock = run_root.join("planning/half");
        std::fs::create_dir_all(&no_lock).unwrap();
        let next = make(&run_root, &repo, "HEAD").unwrap();
        assert!(!abandoned.exists());
        assert!(!no_lock.exists());
        assert!(held.dir().is_dir());
        assert!(next.dir().is_dir());
        drop(held);
        drop(next);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn dropping_and_remove_delete_the_folder() {
        let (root, repo) = repo("drop");
        let run_root = root.join("run");
        let folder = make(&run_root, &repo, "HEAD").unwrap();
        let dir = folder.dir().to_path_buf();
        assert!(dir.join("source").is_dir());
        drop(folder);
        assert!(!dir.exists());
        let folder = make(&run_root, &repo, "HEAD").unwrap();
        let dir = folder.dir().to_path_buf();
        folder.remove().unwrap();
        assert!(!dir.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }
}

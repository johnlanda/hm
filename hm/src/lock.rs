//! One engine per run folder: an exclusive advisory lock on `run.lock`.
//!
//! The operating system drops the lock when the process dies, however it
//! dies, so a crash or `kill -9` leaves nothing to clean up. The file itself
//! is never deleted and carries no meaning.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

const WAIT: Duration = Duration::from_secs(1);
const STEP: Duration = Duration::from_millis(25);

/// Held for as long as the value lives; dropping it releases the lock.
#[derive(Debug)]
pub struct RunLock {
    _file: File,
}

impl RunLock {
    /// Take the lock on `run_dir`. A refused lock is retried every 25 ms for
    /// up to 1 s, because a child process that is still starting briefly
    /// holds a copy of the open file and its lock. After that it fails,
    /// naming the folder. Touches nothing but `run.lock`.
    pub fn acquire(run_dir: &Path) -> Result<RunLock> {
        let path = run_dir.join("run.lock");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("cannot open {}", path.display()))?;
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(RunLock { _file: file }),
                Err(TryLockError::WouldBlock) => {
                    if start.elapsed() >= WAIT {
                        bail!(
                            "run folder {} is already in use by another hm engine",
                            run_dir.display()
                        );
                    }
                    std::thread::sleep(STEP);
                }
                Err(TryLockError::Error(e)) => {
                    return Err(e).with_context(|| format!("cannot lock {}", path.display()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hm-lock-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn second_holder_is_refused_while_first_holds() {
        let dir = temp_dir("refuse");
        let first = RunLock::acquire(&dir).unwrap();
        let err = RunLock::acquire(&dir).unwrap_err().to_string();
        assert!(err.contains(&dir.display().to_string()), "{err}");
        drop(first);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn acquire_waits_for_a_lock_released_soon() {
        let dir = temp_dir("wait");
        let first = RunLock::acquire(&dir).unwrap();
        let holder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(first);
        });
        let start = Instant::now();
        let second = RunLock::acquire(&dir).unwrap();
        assert!(start.elapsed() >= Duration::from_millis(100));
        holder.join().unwrap();
        drop(second);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn acquire_gives_up_after_about_a_second() {
        let dir = temp_dir("giveup");
        let first = RunLock::acquire(&dir).unwrap();
        let start = Instant::now();
        let err = RunLock::acquire(&dir).unwrap_err().to_string();
        let waited = start.elapsed();
        assert!(waited >= Duration::from_secs(1), "{waited:?}");
        assert!(waited < Duration::from_secs(3), "{waited:?}");
        assert!(err.contains(&dir.display().to_string()), "{err}");
        drop(first);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lock_can_be_retaken_after_drop() {
        let dir = temp_dir("retake");
        drop(RunLock::acquire(&dir).unwrap());
        let again = RunLock::acquire(&dir).unwrap();
        drop(again);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

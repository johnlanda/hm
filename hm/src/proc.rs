//! Running child processes with a hard time limit.
//!
//! A headless agent turn or a gate must never outlive the thread's deadline,
//! so every child is killed when its limit passes.

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

#[derive(Debug)]
pub struct Finished {
    /// The exit code, or `None` if the process was killed by a signal.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    /// The child was killed because the stop file appeared.
    pub stopped: bool,
}

impl Finished {
    pub fn success(&self) -> bool {
        self.code == Some(0) && !self.timed_out && !self.stopped
    }
}

/// The file whose appearance stops this process's thread, once set.
static STOP_FILE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Make `path` the stop file of this process: `run_watched` kills its child
/// when it exists, and `stop_requested` reports it.
pub fn watch_stop_file(path: PathBuf) {
    *STOP_FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
}

fn stop_file() -> Option<PathBuf> {
    STOP_FILE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Whether the watched stop file exists. False when none is watched.
pub fn stop_requested() -> bool {
    stop_file().is_some_and(|p| p.exists())
}

/// Run `cmd` to completion, killing it if it runs longer than `limit`.
/// The child gets no stdin.
pub fn run(cmd: Command, limit: Duration) -> Result<Finished> {
    run_stoppable(cmd, limit, None)
}

/// `run`, also killing the child when the watched stop file exists.
pub fn run_watched(cmd: Command, limit: Duration) -> Result<Finished> {
    let stop = stop_file();
    run_stoppable(cmd, limit, stop.as_deref())
}

/// `run_watched`, also writing the child's stdout to `stdout_file` as it
/// arrives. The file is created or truncated first; if that fails, no file is
/// written. A failed write stops the writing only. Stderr is not written.
pub fn run_watched_to(cmd: Command, limit: Duration, stdout_file: &Path) -> Result<Finished> {
    run_watched_into(cmd, limit, File::create(stdout_file).ok())
}

/// `run_watched`, also writing the child's stdout to `file`, when given, as it
/// arrives. A failed write stops the writing only. Stderr is not written.
pub fn run_watched_into(cmd: Command, limit: Duration, file: Option<File>) -> Result<Finished> {
    let stop = stop_file();
    run_inner_to(cmd, limit, stop.as_deref(), false, file)
}

/// `run`, also killing the child when `stop` exists. The file is looked for
/// every 50 ms.
pub fn run_stoppable(cmd: Command, limit: Duration, stop: Option<&Path>) -> Result<Finished> {
    run_inner(cmd, limit, stop, false)
}

/// `run`, with the child in its own process group; at the limit the whole
/// group is killed (SIGKILL, no grace) before the child is waited for, so a
/// process the child started does not outlive the call. A process that leaves
/// the group on purpose is not chased.
pub fn run_group(cmd: Command, limit: Duration) -> Result<Finished> {
    run_inner(cmd, limit, None, true)
}

fn run_inner(cmd: Command, limit: Duration, stop: Option<&Path>, group: bool) -> Result<Finished> {
    run_inner_to(cmd, limit, stop, group, None)
}

fn run_inner_to(
    mut cmd: Command,
    limit: Duration,
    stop: Option<&Path>,
    group: bool,
    out_file: Option<File>,
) -> Result<Finished> {
    if group {
        cmd.process_group(0);
    }
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {program}"))?;

    // Drain both pipes on their own threads so a chatty child cannot block.
    let out = child.stdout.take().expect("stdout was piped");
    let err = child.stderr.take().expect("stderr was piped");
    let out_reader = Reader::spawn(out, out_file);
    let err_reader = Reader::spawn(err, None);

    let started = Instant::now();
    let mut timed_out = false;
    let mut stopped = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if stop.is_some_and(Path::exists) {
            stopped = true;
            let _ = child.kill();
            break child.wait()?;
        }
        if started.elapsed() >= limit {
            timed_out = true;
            if group {
                kill_group(child.id());
            }
            let _ = child.kill();
            break child.wait()?;
        }
        thread::sleep(Duration::from_millis(50));
    };

    // A descendant may still hold the pipes after the child exits, so wait for
    // the readers only up to a shared grace deadline.
    let deadline = Some(Instant::now() + GRACE);
    Ok(Finished {
        code: status.code(),
        stdout: out_reader.finish(deadline),
        stderr: err_reader.finish(deadline),
        timed_out,
        stopped,
    })
}

/// How long to wait for the output readers after the child has exited.
const GRACE: Duration = Duration::from_secs(2);

/// A thread draining one pipe into a shared buffer, so that output read so
/// far is still available if the thread is left behind.
struct Reader {
    buf: Arc<Mutex<Option<Vec<u8>>>>,
    done: mpsc::Receiver<()>,
}

impl Reader {
    fn spawn<R: Read + Send + 'static>(mut pipe: R, mut file: Option<File>) -> Reader {
        let buf = Arc::new(Mutex::new(Some(Vec::new())));
        let (tx, done) = mpsc::channel();
        let shared = Arc::clone(&buf);
        thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                    Ok(n) => {
                        // Once `finish` has taken the buffer, a detached
                        // reader drains the pipe and discards the bytes.
                        if let Some(bytes) =
                            shared.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                        {
                            bytes.extend_from_slice(&chunk[..n]);
                            // Written under the same lock, so the file never
                            // holds bytes the buffer does not.
                            if let Some(f) = file.as_mut()
                                && f.write_all(&chunk[..n]).is_err()
                            {
                                file = None;
                            }
                        }
                    }
                }
            }
            let _ = tx.send(());
        });
        Reader { buf, done }
    }

    /// The collected text. With a `deadline`, stops waiting for the pipe to
    /// close at that time and returns what has arrived.
    fn finish(self, deadline: Option<Instant>) -> String {
        match deadline {
            None => {
                let _ = self.done.recv();
            }
            Some(at) => {
                let _ = self
                    .done
                    .recv_timeout(at.saturating_duration_since(Instant::now()));
            }
        }
        let bytes = self
            .buf
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// SIGKILL the process group whose leader is `pid`, as `kill -KILL -- -pid`.
pub fn kill_group(pid: u32) {
    let pgid = format!("-{pid}");
    let _ = Command::new("kill").args(["-KILL", "--", &pgid]).status();
}

/// Whether process `pid` exists, as `kill -0` says. Output is discarded.
pub fn is_running(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The last `max` bytes of `text`, cut on a character boundary.
pub fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        cmd
    }

    #[test]
    fn is_running_is_true_for_this_process_and_false_for_a_reaped_child() {
        assert!(is_running(std::process::id()));
        let mut child = sh("exit 0").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!is_running(pid));
    }

    #[test]
    fn collects_all_output_of_a_child_that_exits_in_time() {
        let done = run(
            sh("echo out; echo err >&2; exit 3"),
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(!done.timed_out);
        assert_eq!(done.code, Some(3));
        assert_eq!(done.stdout, "out\n");
        assert_eq!(done.stderr, "err\n");
    }

    #[test]
    fn kills_a_child_within_two_seconds_of_the_stop_file_appearing() {
        let dir = std::env::temp_dir().join(format!("hm-proc-stop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stop = dir.join("stop");
        let _ = std::fs::remove_file(&stop);
        let appear = stop.clone();
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            std::fs::File::create(&appear).unwrap();
            Instant::now()
        });
        let done =
            run_stoppable(sh("exec sleep 30"), Duration::from_secs(60), Some(&stop)).unwrap();
        let ended = Instant::now();
        let appeared = writer.join().unwrap();
        assert!(done.stopped);
        assert!(!done.timed_out);
        assert!(!done.success());
        assert!(
            ended.duration_since(appeared) < Duration::from_secs(2),
            "took {:?}",
            ended.duration_since(appeared)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_child_is_not_stopped_while_there_is_no_stop_file() {
        let none = Path::new("/nonexistent-hm-stop-file");
        let done = run_stoppable(sh("echo hi"), Duration::from_secs(10), Some(none)).unwrap();
        assert!(!done.stopped);
        assert!(done.success());
    }

    #[test]
    fn returns_at_the_limit_when_a_descendant_holds_the_pipes() {
        let started = Instant::now();
        let done = run(sh("sleep 30 & echo $!; wait"), Duration::from_secs(1)).unwrap();
        let took = started.elapsed();
        assert!(done.timed_out);
        assert!(took < Duration::from_secs(6), "took {took:?}");
        // The output printed before the timeout must survive; it names the
        // leftover sleep, which is cleaned up here.
        let pid: u32 = done
            .stdout
            .trim()
            .parse()
            .expect("pre-timeout output was kept");
        let _ = Command::new("kill").arg(pid.to_string()).status();
    }

    #[test]
    fn run_group_kills_a_grandchild_at_the_limit() {
        let done = run_group(sh("sleep 30 & echo $!; wait"), Duration::from_secs(1)).unwrap();
        assert!(done.timed_out);
        let pid = done.stdout.trim().to_string();
        assert!(pid.parse::<u32>().is_ok(), "stdout {:?}", done.stdout);
        let mut gone = false;
        for _ in 0..40 {
            let alive = Command::new("kill")
                .args(["-0", &pid])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success();
            if !alive {
                gone = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        if !gone {
            let _ = Command::new("kill").args(["-KILL", &pid]).status();
        }
        assert!(gone, "pid {pid} still exists");
    }

    #[test]
    fn run_watched_to_writes_output_as_it_arrives() {
        let dir = std::env::temp_dir().join(format!("hm-proc-to-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("out.jsonl");
        let seen = file.clone();
        let reader = thread::spawn(move || {
            thread::sleep(Duration::from_secs(1));
            std::fs::read_to_string(seen).unwrap()
        });
        let cmd = sh("echo a; sleep 2; echo b");
        let done = run_watched_to(cmd, Duration::from_secs(10), &file).unwrap();
        assert_eq!(reader.join().unwrap(), "a\n");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "a\nb\n");
        assert_eq!(done.stdout, "a\nb\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_watched_to_runs_the_child_when_the_file_cannot_be_created() {
        let file = Path::new("/nonexistent-hm-dir/out.jsonl");
        let done = run_watched_to(sh("echo hi"), Duration::from_secs(10), file).unwrap();
        assert!(done.success());
        assert_eq!(done.stdout, "hi\n");
        assert!(!file.exists());
    }

    #[test]
    fn returns_after_a_normal_exit_when_a_descendant_holds_the_pipes() {
        let started = Instant::now();
        let done = run(
            sh("sleep 30 & echo $!; echo hi; exit 0"),
            Duration::from_secs(20),
        )
        .unwrap();
        let took = started.elapsed();
        assert!(!done.timed_out);
        assert_eq!(done.code, Some(0));
        assert!(done.stdout.contains("hi"), "stdout {:?}", done.stdout);
        assert!(took < Duration::from_secs(6), "took {took:?}");
        let pid: u32 = done
            .stdout
            .lines()
            .next()
            .unwrap()
            .trim()
            .parse()
            .expect("first line is the leftover sleep's pid");
        let _ = Command::new("kill").arg(pid.to_string()).status();
    }
}

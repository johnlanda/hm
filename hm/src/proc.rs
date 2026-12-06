//! Running child processes with a hard time limit.
//!
//! A headless agent turn or a gate must never outlive the thread's deadline,
//! so every child is killed when its limit passes.

use std::io::{ErrorKind, Read};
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
}

impl Finished {
    pub fn success(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }
}

/// Run `cmd` to completion, killing it if it runs longer than `limit`.
/// The child gets no stdin.
pub fn run(mut cmd: Command, limit: Duration) -> Result<Finished> {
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
    let out_reader = Reader::spawn(out);
    let err_reader = Reader::spawn(err);

    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= limit {
            timed_out = true;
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
    fn spawn<R: Read + Send + 'static>(mut pipe: R) -> Reader {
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

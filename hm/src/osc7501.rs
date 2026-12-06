//! Report a thread's status to the terminal with OSC 7501 "program status".
//!
//! The terminal is only a viewer: a failed write is ignored and never changes
//! the thread, its exit code or its stored state. Nothing is read from the
//! terminal and no capability query is sent.

use std::fs::File;
use std::io::{IsTerminal, Write};
use std::os::fd::AsFd;

unsafe extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
}

/// The longest `msg` text, in bytes.
const MSG_LIMIT: usize = 2048;
/// The longest `title` text, in bytes.
const TITLE_LIMIT: usize = 192;

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The text as a base64 value, or `None` when it must be left out: it has a
/// control character (U+0000–U+001F, U+007F–U+009F) or is over `limit` bytes.
fn value(text: &str, limit: usize) -> Option<String> {
    if text.len() > limit || text.chars().any(char::is_control) {
        None
    } else {
        Some(base64(text.as_bytes()))
    }
}

/// The bytes of one report. `blocked` carries `kind=question`. A `title` or
/// `msg` that cannot be sent as it is leaves its pair out.
pub fn report(state: &str, title: Option<&str>, msg: &str) -> Vec<u8> {
    let mut s = format!("\x1b]7501;state={state}");
    if state == "blocked" {
        s.push_str(":kind=question");
    }
    s.push_str(":app=hm");
    if let Some(t) = title.and_then(|t| value(t, TITLE_LIMIT)) {
        s.push_str(":title=");
        s.push_str(&t);
    }
    if let Some(m) = value(msg, MSG_LIMIT) {
        s.push_str(":msg=");
        s.push_str(&m);
    }
    s.push_str("\x1b\\");
    s.into_bytes()
}

/// Writes reports to standard output when active.
pub struct Osc {
    active: bool,
    title: Option<String>,
    finished: bool,
}

impl Osc {
    /// `HM_OSC7501=0`: never. `1`: always. Otherwise only when standard
    /// output is a terminal.
    pub fn from_env() -> Osc {
        let active = match std::env::var_os("HM_OSC7501") {
            Some(v) if v == "0" => false,
            Some(v) if v == "1" => true,
            _ => std::io::stdout().is_terminal(),
        };
        Osc::new(active)
    }

    pub fn new(active: bool) -> Osc {
        Osc {
            active,
            title: None,
            finished: false,
        }
    }

    /// The thread whose id titles the reports.
    pub fn set_thread(&mut self, id: &str) {
        self.title = Some(format!("hm {id}"));
    }

    /// One step line, with the text that follows `hm: `.
    pub fn step(&mut self, text: &str) {
        self.send("working", text);
    }

    /// The thread finished approved at `commit`.
    pub fn approved(&mut self, commit: &str) {
        self.finished = true;
        let short: String = commit.chars().take(10).collect();
        self.send("done", &format!("approved {short}"));
    }

    /// The thread finished stalled, for `reason`.
    pub fn stalled(&mut self, reason: &str) {
        self.finished = true;
        self.send("blocked", &format!("stalled: {reason}"));
    }

    /// `hm` is leaving with an error. Does nothing once the thread finished.
    pub fn stopped(&mut self) {
        if !self.finished {
            self.send("error", "hm stopped");
        }
    }

    fn send(&self, state: &str, msg: &str) {
        if !self.active {
            return;
        }
        let bytes = report(state, self.title.as_deref(), msg);
        let mut out = std::io::stdout().lock();
        // `hm` restores the default SIGPIPE action, which would end the
        // process when the reader of stdout has gone. A report is best
        // effort, so ignore the signal for this write and put it back.
        // SIGPIPE is 13; 1 is SIG_IGN.
        let previous = unsafe { signal(13, 1) };
        // Written to a duplicate of the descriptor, not through the buffered
        // handle: a failed buffered write leaves its bytes queued, and the
        // flush at exit would then raise SIGPIPE again.
        let _ = out
            .flush()
            .and_then(|()| File::from(out.as_fd().try_clone_to_owned()?).write_all(&bytes));
        unsafe {
            signal(13, previous);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_pads() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
    }

    #[test]
    fn working_report_bytes() {
        assert_eq!(
            report("working", Some("hm t1"), "Installing updates"),
            b"\x1b]7501;state=working:app=hm:title=aG0gdDE=:msg=SW5zdGFsbGluZyB1cGRhdGVz\x1b\\"
        );
    }

    #[test]
    fn blocked_carries_kind() {
        let r = String::from_utf8(report("blocked", Some("hm t1"), "x")).unwrap();
        assert!(r.starts_with("\x1b]7501;state=blocked:kind=question:app=hm:title="));
    }

    #[test]
    fn bad_msg_is_left_out() {
        let want = b"\x1b]7501;state=working:app=hm:title=aG0gdDE=\x1b\\".to_vec();
        assert_eq!(report("working", Some("hm t1"), "a\nb"), want);
        assert_eq!(report("working", Some("hm t1"), "a\u{85}b"), want);
        assert_eq!(report("working", Some("hm t1"), &"a".repeat(2049)), want);
        assert_ne!(report("working", Some("hm t1"), &"a".repeat(2048)), want);
    }

    #[test]
    fn bad_title_is_left_out() {
        let r = report("working", Some(&"t".repeat(193)), "m");
        assert_eq!(r, b"\x1b]7501;state=working:app=hm:msg=bQ==\x1b\\");
        assert_eq!(report("working", Some("a\x7fb"), "m"), r);
    }

    #[test]
    fn inactive_writes_nothing() {
        // Nothing to observe but that it does not panic.
        Osc::new(false).step("x");
    }
}

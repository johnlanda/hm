//! Reading and checking a goal (rules G1 and G2 of `docs/planner.md`).
//!
//! `read` applies every check that needs no database; `check_entries` is the
//! one that needs the repository's backlog. A refusal is one line.

use crate::backlog::{Backlog, Status};

/// The longest goal, in bytes (G1).
pub const MAX_BYTES: usize = 8192;

const PREFIX: &str = "Backlog:";

/// A goal that passed `read`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Goal {
    pub text: String,
    /// The numbers of the `Backlog:` line, in order; none without such a line.
    pub backlog: Option<Vec<u32>>,
    /// The items of the numbered `Requirements` section; none without one.
    pub requirements: Option<Vec<String>>,
}

/// G1 and the refusals of G2 that need no database.
pub fn read(bytes: &[u8]) -> Result<Goal, String> {
    if bytes.len() > MAX_BYTES {
        return Err(format!(
            "G1: the goal is {} bytes, more than {MAX_BYTES}",
            bytes.len()
        ));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "G1: the goal is not UTF-8".to_string())?
        .to_string();
    let mut lines = text.split('\n').filter(|l| l.starts_with(PREFIX));
    let backlog = match (lines.next(), lines.next()) {
        (None, _) => None,
        (Some(_), Some(_)) => {
            return Err(format!("G2: two lines of the goal start with {PREFIX}"));
        }
        (Some(line), None) => Some(numbers(line)?),
    };
    let requirements = crate::requirements::parse(&text)?;
    Ok(Goal {
        text,
        backlog,
        requirements,
    })
}

/// The numbers of the goal's `Backlog:` line: Some only when exactly one line
/// starts with `Backlog:` and it passes the checks of `numbers`.
pub fn backlog_line(text: &str) -> Option<Vec<u32>> {
    let mut lines = text.split('\n').filter(|l| l.starts_with(PREFIX));
    match (lines.next(), lines.next()) {
        (Some(line), None) => numbers(line).ok(),
        _ => None,
    }
}

fn numbers(line: &str) -> Result<Vec<u32>, String> {
    let malformed =
        || "G2: a line that starts with Backlog: is not of the form `Backlog: 21, 24`".to_string();
    let list = line.strip_prefix("Backlog: ").ok_or_else(malformed)?;
    let parts: Vec<&str> = list.split(", ").collect();
    for p in &parts {
        let digits = !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
        // `0` alone is a number (out of range); other leading zeros are not the form.
        if !digits || (p.len() > 1 && p.starts_with('0')) {
            return Err(malformed());
        }
    }
    let mut out: Vec<u32> = Vec::new();
    for p in parts {
        match p.parse::<u32>() {
            Ok(n) if n >= 1 => {
                if out.contains(&n) {
                    return Err(format!("G2: the number {n} is repeated"));
                }
                out.push(n);
            }
            _ => return Err(format!("G2: the number {p} is not from 1 to 4294967295")),
        }
    }
    Ok(out)
}

/// G2: refuse a number whose backlog entry does not exist or is closed.
pub fn check_entries(numbers: &[u32], backlog: &Backlog) -> Result<(), String> {
    for &n in numbers {
        match backlog.get(i64::from(n)) {
            Err(e) => return Err(format!("G2: cannot read backlog entry {n}: {e:#}")),
            Ok(None) => return Err(format!("G2: backlog entry {n} does not exist")),
            Ok(Some(e)) if e.status != Status::Open => {
                return Err(format!("G2: backlog entry {n} is closed"));
            }
            Ok(Some(_)) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backlog::{Closing, Filer, NewEntry, Severity};

    fn refused(text: &str) -> String {
        read(text.as_bytes()).unwrap_err()
    }

    #[test]
    fn no_backlog_line() {
        let text = "Do the thing.\nBacklog is not a line.\n backlog: 1";
        let g = read(text.as_bytes()).unwrap();
        assert_eq!(g.backlog, None);
        assert_eq!(g.text, text);
    }

    #[test]
    fn the_form() {
        let g = read(b"Goal\nBacklog: 21, 24\nmore").unwrap();
        assert_eq!(g.backlog, Some(vec![21, 24]));
        assert_eq!(g.text, "Goal\nBacklog: 21, 24\nmore");
        assert_eq!(
            read(b"Backlog: 4294967295").unwrap().backlog,
            Some(vec![4294967295])
        );
    }

    #[test]
    fn backlog_line_needs_one_valid_line() {
        assert_eq!(backlog_line("Goal\nBacklog: 21, 24\n"), Some(vec![21, 24]));
        assert_eq!(backlog_line("Backlog: 1\nBacklog: 2"), None);
        assert_eq!(backlog_line("Backlog: 1,2"), None);
        assert_eq!(backlog_line("Backlog: 3, 3"), None);
        assert_eq!(backlog_line("no line"), None);
    }

    #[test]
    fn requirements_section() {
        let g = read(b"Goal\nRequirements\n1. a\n2. b\n").unwrap();
        assert_eq!(g.requirements, Some(vec!["a".to_string(), "b".to_string()]));
        assert_eq!(read(b"Goal").unwrap().requirements, None);
        let e = refused("Requirements\n1. a\n3. b");
        assert!(e.starts_with("G2a:") && e.contains("3 follows"), "{e}");
    }

    #[test]
    fn not_utf8() {
        let e = read(&[0x66, 0xff]).unwrap_err();
        assert!(e.starts_with("G1:") && e.contains("UTF-8"), "{e}");
    }

    #[test]
    fn length() {
        assert!(read(&[b'a'; 8192]).is_ok());
        let e = read(&[b'a'; 8193]).unwrap_err();
        assert!(e.starts_with("G1:") && e.contains("8193"), "{e}");
    }

    #[test]
    fn two_lines() {
        let e = refused("Backlog: 1\nBacklog: 2");
        assert!(e.starts_with("G2:") && e.contains("two lines"), "{e}");
    }

    #[test]
    fn malformed() {
        for bad in [
            "Backlog:",
            "Backlog: ",
            "Backlog:1",
            "Backlog:  1",
            "Backlog: 1,2",
            "Backlog: 1 , 2",
            "Backlog: 1, 2,",
            "Backlog: 1, 2 ",
            "Backlog: 1,  2",
            "Backlog: 01",
            "Backlog: 1, 007",
            "Backlog: x",
            "Backlog: -1",
            "Backlog: +1",
            "Backlog: 1\r",
        ] {
            let e = refused(bad);
            assert!(
                e.starts_with("G2:") && e.contains("not of the form"),
                "{bad:?}: {e}"
            );
        }
    }

    #[test]
    fn out_of_range() {
        for (bad, n) in [
            ("Backlog: 0", "0"),
            ("Backlog: 1, 4294967296", "4294967296"),
            ("Backlog: 99999999999999999999", "99999999999999999999"),
        ] {
            let e = refused(bad);
            assert!(
                e.starts_with("G2:") && e.contains(n) && e.contains("from 1 to"),
                "{e}"
            );
        }
    }

    #[test]
    fn repeated() {
        let e = refused("Backlog: 3, 5, 3");
        assert!(e.starts_with("G2:") && e.contains("3 is repeated"), "{e}");
    }

    #[test]
    fn entries_must_exist_and_be_open() {
        let dir = std::env::temp_dir().join(format!("hm-goal-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let init = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["init", "-q", "-b", "main"])
            .output()
            .unwrap();
        assert!(init.status.success());
        let mut backlog = Backlog::open(&dir).unwrap();
        let new = |title: &str| NewEntry {
            title: title.to_string(),
            detail: String::new(),
            severity: Severity::Minor,
            filed_by: Filer::Reviewer,
            source_run: None,
            source_key: None,
            commit: None,
            created: 1,
        };
        let open = backlog.file(&new("open")).unwrap() as u32;
        let closed = backlog.file(&new("closed")).unwrap() as u32;
        backlog
            .close(i64::from(closed), Closing::Done, None, 2)
            .unwrap();
        let missing = closed + 100;

        assert_eq!(check_entries(&[open], &backlog), Ok(()));
        assert_eq!(check_entries(&[], &backlog), Ok(()));
        let e = check_entries(&[open, closed], &backlog).unwrap_err();
        assert!(
            e.starts_with("G2:") && e.contains(&format!("entry {closed} is closed")),
            "{e}"
        );
        let e = check_entries(&[missing], &backlog).unwrap_err();
        assert!(
            e.starts_with("G2:") && e.contains(&format!("entry {missing} does not exist")),
            "{e}"
        );
        drop(backlog);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

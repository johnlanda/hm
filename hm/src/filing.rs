//! Copying the findings recorded in a run's store into the repository backlog.
//!
//! The run store stays the record of truth. One SQLite transaction cannot
//! span two database files, so the copy is a separate step that is safe to
//! repeat: an entry is keyed by (source run = thread id, source key =
//! "<filed by>:<finding key>"), and the backlog files such a pair once.

use std::path::Path;
use std::time::Duration;

use anyhow::{Result, anyhow};

use crate::backlog::{Backlog, Filer, NewEntry, Severity};
use crate::model::Finding;
use crate::store::Store;

/// The longest backlog title, in characters.
pub const TITLE_LIMIT: usize = 120;

/// A one-line title from a summary: whitespace runs (including line breaks)
/// become single spaces, and the result is cut at a character boundary.
pub fn title_of(summary: &str) -> String {
    // A NUL is shown as the visible symbol: SQLite stops text at a NUL, so a
    // title that starts with one would count as empty and never be filed.
    let visible = summary.replace('\0', "\u{2400}");
    let one = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = one.chars().take(TITLE_LIMIT).collect();
    let title = cut.trim_end();
    if title.is_empty() {
        "(no summary)".to_string()
    } else {
        title.to_string()
    }
}

/// Whether a recorded severity is the serious kind: the reviewer says
/// `blocking`, the builder says `serious`.
pub fn is_serious(severity: &str) -> bool {
    severity == "blocking" || severity == "serious"
}

/// The backlog entry for a recorded finding.
pub fn entry_for(f: &Finding) -> Result<NewEntry> {
    Ok(NewEntry {
        title: title_of(&f.summary),
        detail: f.summary.clone(),
        severity: if is_serious(&f.severity) {
            Severity::Serious
        } else {
            Severity::Minor
        },
        filed_by: Filer::parse(&f.filed_by)?,
        source_run: Some(f.thread_id.clone()),
        source_key: Some(format!("{}:{}", f.filed_by, f.key)),
        commit: Some(f.commit.clone()),
        created: f.at,
    })
}

/// How long an automatic copy waits for a locked backlog. Short, so that a
/// busy backlog never eats into the thread's time: the next copy retries.
pub const COPY_WAIT: Duration = Duration::from_millis(250);

/// File every finding recorded on the thread into `backlog`. Returns how many
/// were offered. A finding that cannot be turned into an entry is skipped and
/// the others go on; the error names the first. A failed write (for example a
/// lock timeout) stops the copy at once, since the rest would likely wait as
/// long; the next copy starts over and the backlog's filing is idempotent.
pub fn copy_findings(store: &Store, thread_id: &str, backlog: &mut Backlog) -> Result<usize> {
    let findings = store.findings(thread_id)?;
    let mut first_error = None;
    for f in &findings {
        let entry = match entry_for(f) {
            Ok(entry) => entry,
            Err(e) => {
                first_error.get_or_insert(e.context(format!("finding {}:{}", f.filed_by, f.key)));
                continue;
            }
        };
        if let Err(e) = backlog.file(&entry) {
            return Err(e.context(format!("finding {}:{}", f.filed_by, f.key)));
        }
    }
    match first_error {
        Some(e) => Err(e),
        None => Ok(findings.len()),
    }
}

/// Copy the thread's findings into the backlog of the repository that
/// contains `worktree`. Does not touch the backlog when there is nothing to
/// copy.
pub fn copy_to_repo(store: &Store, thread_id: &str, worktree: &Path) -> Result<usize> {
    if store.findings(thread_id)?.is_empty() {
        return Ok(0);
    }
    let mut backlog = Backlog::open_waiting(worktree, COPY_WAIT)
        .map_err(|e| anyhow!("open the backlog from {}: {e:#}", worktree.display()))?;
    copy_findings(store, thread_id, &mut backlog)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multi_line_summary_becomes_one_line() {
        assert_eq!(
            title_of("first line\n\n  second\tline\r\nthird"),
            "first line second line third"
        );
    }

    #[test]
    fn a_nul_in_a_title_is_made_visible() {
        assert_eq!(title_of("\0boom"), "\u{2400}boom");
    }

    #[test]
    fn a_short_summary_is_kept() {
        assert_eq!(title_of("  plain  "), "plain");
    }

    #[test]
    fn an_empty_summary_still_has_a_title() {
        assert_eq!(title_of(" \n "), "(no summary)");
    }

    #[test]
    fn a_long_summary_is_cut_at_a_character_boundary() {
        // The multi-byte character straddles the limit in bytes.
        let text = format!("{}é{}", "a".repeat(TITLE_LIMIT - 1), "b".repeat(50));
        let t = title_of(&text);
        assert_eq!(t.chars().count(), TITLE_LIMIT);
        assert!(t.ends_with('é'), "{t}");
        let exact = "é".repeat(TITLE_LIMIT + 5);
        assert_eq!(title_of(&exact), "é".repeat(TITLE_LIMIT));
    }

    #[test]
    fn severity_maps_blocking_and_serious_to_serious() {
        assert!(is_serious("blocking") && is_serious("serious"));
        assert!(!is_serious("minor") && !is_serious("anything"));
    }
}

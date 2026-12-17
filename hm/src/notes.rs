//! What the reviewer left open: read-only presentation of the final notice.

use anyhow::Result;

use crate::engine::{Issue, Verdict};
use crate::filing::is_serious;
use crate::model::*;
use crate::store::Store;

/// The task-scope issues listed in the final verdict of a finished thread, in
/// the verdict's order. Issues outside the task are filed as findings instead.
/// A thread with no notice, or a notice whose body is not a verdict (a
/// deadline or claims stall has a plain-text body), gives none.
pub fn open_issues(store: &Store, thread_id: &str) -> Result<Vec<Issue>> {
    let notice = store
        .outstanding(thread_id)?
        .filter(|m| m.kind == Kind::Notice);
    Ok(notice.map(|n| task_issues(&n.body)).unwrap_or_default())
}

/// The task-scope issues of a stored verdict body; none when the body is not
/// a verdict.
pub fn task_issues(body: &str) -> Vec<Issue> {
    serde_json::from_str::<Verdict>(body)
        .ok()
        .map(|v| v.issues.into_iter().filter(Issue::is_task).collect())
        .unwrap_or_default()
}

/// The findings recorded for a thread, serious ones first, otherwise in the
/// order they were filed.
pub fn filed_findings(store: &Store, thread_id: &str) -> Result<Vec<Finding>> {
    let mut all = store.findings(thread_id)?;
    all.sort_by_key(|f| !is_serious(&f.severity));
    Ok(all)
}

/// The section "Filed outside this task", one `- [serious|minor] (filer)
/// summary` line per finding. `None` when there are none.
pub fn filed_section(findings: &[Finding]) -> Option<String> {
    if findings.is_empty() {
        return None;
    }
    let mut out = String::from("Filed outside this task:");
    for f in findings {
        let label = if is_serious(&f.severity) {
            "serious"
        } else {
            "minor"
        };
        out.push_str(&format!(
            "\n- [{label}] ({}) {}",
            f.filed_by,
            one_line(&f.summary)
        ));
    }
    Some(out)
}

/// The line saying where filed findings are kept. `repo` is the repository
/// the thread works in.
pub fn backlog_pointer(repo: &str) -> String {
    format!(
        "The findings are in the repository backlog; `hm backlog list --repo {}` shows them.",
        shell_quote(repo)
    )
}

/// The text as one shell word: unchanged when it is plainly safe, otherwise
/// in single quotes with each `'` written as `'\''`.
pub fn shell_quote(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-./+=:@,%".contains(c));
    if plain {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// Display only: line breaks and runs of whitespace become single spaces, so
/// one issue is always one line. The stored text is not changed.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The plain-text section printed before a notice's raw body: a heading and
/// one `- [severity] summary` line per issue. `None` when there is nothing to
/// show.
pub fn open_notes_section(phase: Phase, reason: Reason, issues: &[Issue]) -> Option<String> {
    if issues.is_empty() {
        return None;
    }
    let n = issues.len();
    let heading = match (phase, reason) {
        (Phase::Approved, _) => {
            let noun = if n == 1 { "note" } else { "notes" };
            format!("Approved with {n} open {noun}:")
        }
        (_, Reason::ReviewIssues) => {
            let noun = if n == 1 { "issue was" } else { "issues were" };
            format!("{n} {noun} unresolved at the round cap:")
        }
        (_, Reason::ApproachUnsound) => {
            let noun = if n == 1 { "issue was" } else { "issues were" };
            format!("The reviewer found the approach unsound; {n} {noun} open:")
        }
        _ => return None,
    };
    let mut out = heading;
    for i in issues {
        out.push_str(&format!(
            "\n- [{}] {}",
            one_line(&i.severity),
            one_line(&i.summary)
        ));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(id: &str) -> Issue {
        Issue {
            id: id.into(),
            severity: "blocking".into(),
            summary: format!("problem {id}"),
            scope: "task".into(),
        }
    }

    #[test]
    fn the_unsound_heading_counts_issues() {
        let one = open_notes_section(Phase::Stalled, Reason::ApproachUnsound, &[issue("a")]);
        assert_eq!(
            one.unwrap(),
            "The reviewer found the approach unsound; 1 issue was open:\n- [blocking] problem a"
        );
        let two = open_notes_section(
            Phase::Stalled,
            Reason::ApproachUnsound,
            &[issue("a"), issue("b")],
        );
        assert!(
            two.unwrap()
                .starts_with("The reviewer found the approach unsound; 2 issues were open:")
        );
    }
}

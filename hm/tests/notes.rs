//! What the reviewer left open, read back from the final notice.

mod common;

use common::*;
use hm::model::*;
use hm::notes::{filed_findings, filed_section, open_issues, open_notes_section};

fn verdict(kind: &str, commit: &str, issues: &[(&str, &str, &str)]) -> String {
    let issues: Vec<_> = issues
        .iter()
        .map(|(id, severity, summary)| {
            serde_json::json!({ "id": id, "severity": severity, "summary": summary })
        })
        .collect();
    serde_json::json!({
        "verdict": kind,
        "commit": commit,
        "approach_sound": true,
        "issues": issues,
        "summary": "overall",
    })
    .to_string()
}

fn approved_with(h: &mut Harness, body: String) {
    let rr = h.first_request();
    let g = h.claim(rr);
    let mut reply = approval("rev1", rr, g, "c1");
    reply.body = body;
    h.accept(reply);
    assert_eq!(h.thread().phase, Phase::Approved);
}

#[test]
fn approved_with_no_issues() {
    let mut h = Harness::new();
    approved_with(&mut h, verdict("approved", "c1", &[]));
    let issues = open_issues(&h.store, TID).unwrap();
    assert!(issues.is_empty());
    let n = h.outstanding();
    assert_eq!(open_notes_section(Phase::Approved, n.reason, &issues), None);
}

#[test]
fn approved_with_minor_issues() {
    let mut h = Harness::new();
    let body = verdict(
        "approved",
        "c1",
        &[("a", "minor", "rename x"), ("b", "minor", "add a doc")],
    );
    approved_with(&mut h, body);
    let issues = open_issues(&h.store, TID).unwrap();
    let got: Vec<_> = issues
        .iter()
        .map(|i| (i.id.as_str(), i.severity.as_str(), i.summary.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![("a", "minor", "rename x"), ("b", "minor", "add a doc")]
    );
    let n = h.outstanding();
    assert_eq!(
        open_notes_section(Phase::Approved, n.reason, &issues).unwrap(),
        "Approved with 2 open notes:\n- [minor] rename x\n- [minor] add a doc"
    );
}

#[test]
fn multiline_summary_is_one_line_but_stored_intact() {
    let mut h = Harness::new();
    let body = verdict(
        "approved",
        "c1",
        &[("a", "minor", "first\nsecond\r\n  third")],
    );
    approved_with(&mut h, body.clone());
    let issues = open_issues(&h.store, TID).unwrap();
    assert_eq!(issues[0].summary, "first\nsecond\r\n  third");
    let n = h.outstanding();
    assert_eq!(n.body, body);
    assert_eq!(
        open_notes_section(Phase::Approved, n.reason, &issues).unwrap(),
        "Approved with 1 open note:\n- [minor] first second third"
    );
}

#[test]
fn stalled_on_review_issues() {
    let mut h = Harness::new();
    let (_, rr2) = h.second_request();
    let g = h.claim(rr2);
    let mut reply = feedback("rev1", rr2, g, "c2");
    reply.body = verdict(
        "feedback",
        "c2",
        &[("x", "blocking", "wrong result"), ("y", "minor", "naming")],
    );
    h.accept(reply);
    assert_eq!(h.thread().phase, Phase::Stalled);
    let issues = open_issues(&h.store, TID).unwrap();
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0].id, "x");
    assert_eq!(issues[1].severity, "minor");
    let n = h.outstanding();
    assert_eq!(
        open_notes_section(Phase::Stalled, n.reason, &issues).unwrap(),
        "2 issues were unresolved at the round cap:\n- [blocking] wrong result\n- [minor] naming"
    );
}

#[test]
fn stall_with_a_plain_text_notice_has_no_issues() {
    let mut h = Harness::new();
    assert!(
        h.store
            .abort(TID, Reason::DeadlinePassed, "the deadline passed", h.now)
            .unwrap()
    );
    assert_eq!(h.thread().phase, Phase::Stalled);
    assert!(open_issues(&h.store, TID).unwrap().is_empty());
}

fn finding(key: &str, severity: &str, summary: &str) -> NewFinding {
    NewFinding {
        key: key.to_string(),
        summary: summary.to_string(),
        severity: severity.to_string(),
        filed_by: "reviewer".to_string(),
    }
}

fn scoped_verdict(issues: &[(&str, &str, &str, &str)]) -> String {
    let issues: Vec<_> = issues
        .iter()
        .map(|(id, severity, scope, summary)| {
            serde_json::json!({ "id": id, "severity": severity, "scope": scope,
                                "summary": summary })
        })
        .collect();
    serde_json::json!({
        "verdict": "approved",
        "commit": "c1",
        "approach_sound": true,
        "issues": issues,
        "summary": "overall",
    })
    .to_string()
}

#[test]
fn a_rejected_reply_files_nothing() {
    let mut h = Harness::new();
    let rr = h.first_request();
    let g = h.claim(rr);
    let reply = approval("rev1", rr, g + 1, "c1"); // not the current claim
    let out = h
        .store
        .submit_with_findings(TID, &reply, h.now, true, &[finding("o", "minor", "x")])
        .unwrap();
    assert!(out.is_err());
    assert!(h.store.findings(TID).unwrap().is_empty());

    // The same finding with an accepted reply is filed.
    let reply = approval("rev1", rr, g, "c1");
    let out = h
        .store
        .submit_with_findings(TID, &reply, h.now, true, &[finding("o", "minor", "x")])
        .unwrap();
    assert_eq!(out, Ok(()));
    let found = h.store.findings(TID).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].commit.as_str(), found[0].at), ("c1", h.now));
}

#[test]
fn open_notes_count_only_task_issues() {
    let mut h = Harness::new();
    let body = scoped_verdict(&[
        ("t", "minor", "task", "in the task"),
        ("o", "blocking", "outside", "not in the task"),
    ]);
    approved_with(&mut h, body);
    let issues = open_issues(&h.store, TID).unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].id, "t");
    h.check();
}

#[test]
fn filed_section_lists_serious_first() {
    let mut h = Harness::new();
    assert_eq!(filed_section(&filed_findings(&h.store, TID).unwrap()), None);
    let rr = h.first_request();
    let g = h.claim(rr);
    let reply = approval("rev1", rr, g, "c1");
    h.store
        .submit_with_findings(
            TID,
            &reply,
            h.now,
            true,
            &[
                finding("a", "minor", "rename\nthis"),
                finding("b", "blocking", "crashes on empty input"),
            ],
        )
        .unwrap()
        .unwrap();
    let found = filed_findings(&h.store, TID).unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(
        filed_section(&found).unwrap(),
        "Filed outside this task:\n- [serious] (reviewer) crashes on empty input\n- [minor] (reviewer) rename this"
    );
}

#[test]
fn the_backlog_pointer_quotes_the_repository_path() {
    use hm::notes::backlog_pointer;
    assert!(backlog_pointer("/tmp/repo").contains("--repo /tmp/repo`"));
    assert!(backlog_pointer("/tmp/my repo").contains("--repo '/tmp/my repo'`"));
    assert!(backlog_pointer("/tmp/it's").contains(r"--repo '/tmp/it'\''s'`"));
}

#[test]
fn status_and_notice_list_filed_findings_serious_first() {
    let mut h = Harness::new();
    let rr = h.first_request();
    let g = h.claim(rr);
    let reply = approval("rev1", rr, g, "c1");
    h.store
        .submit_with_findings(
            TID,
            &reply,
            h.now,
            true,
            &[
                finding("a", "minor", "rename this"),
                finding("b", "blocking", "crashes on empty input"),
            ],
        )
        .unwrap()
        .unwrap();
    let repo = h.dir().join("my repo");
    let run_json = serde_json::json!({ "id": TID, "repo": repo });
    std::fs::write(h.dir().join("run.json"), run_json.to_string()).unwrap();
    let want = "Filed outside this task:\n- [serious] (reviewer) crashes on empty input\n- [minor] (reviewer) rename this";
    for cmd in ["status", "notice"] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_hm"))
            .args([cmd, "--run-dir"])
            .arg(h.dir())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{cmd}: {:?} {text} {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.contains(want), "{cmd}: {text}");
        assert!(text.contains("filed:"), "{cmd}: {text}");
        if cmd == "notice" {
            let line = format!("`hm backlog list --repo '{}'`", repo.display());
            assert!(text.contains(&line), "{cmd}: {text}");
        }
    }
}

#[test]
fn invariant_flags_an_approval_with_a_blocking_task_issue() {
    let mut h = Harness::new();
    approved_with(
        &mut h,
        scoped_verdict(&[("t", "blocking", "task", "wrong result")]),
    );
    let bad = hm::invariants::check(&h.store, TID).unwrap();
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert!(bad[0].starts_with("approvedHasNoBlockingTaskIssue"));

    // A blocking issue outside the task is fine.
    let mut h = Harness::new();
    approved_with(
        &mut h,
        scoped_verdict(&[("o", "blocking", "outside", "old bug")]),
    );
    h.check();
}

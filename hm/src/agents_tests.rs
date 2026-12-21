use super::*;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hm-agents-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn allow_list(dir: &Path, gate: &str, allow: &[String]) -> Vec<String> {
    let support = write_support_files(dir, gate, allow).unwrap();
    let text = fs::read_to_string(support.settings).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    v["permissions"]["allow"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn settings_without_allow_have_only_git_and_gate() {
    let dir = temp_dir("plain");
    let list = allow_list(&dir, "sh hm/gate.sh", &[]);
    let bash: Vec<_> = list.iter().filter(|e| e.starts_with("Bash(")).collect();
    assert_eq!(bash.len(), 7, "{bash:?}");
    assert!(list.contains(&"Bash(sh hm/gate.sh:*)".to_string()));
    assert!(list.contains(&"Bash(git commit:*)".to_string()));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn settings_with_allow_add_one_entry_each() {
    let dir = temp_dir("extra");
    let allow = parse_allow("cargo, sh gate.sh,,").unwrap();
    assert_eq!(allow, vec!["cargo", "sh gate.sh"]);
    let list = allow_list(&dir, "sh hm/gate.sh", &allow);
    assert!(list.contains(&"Bash(sh hm/gate.sh:*)".to_string()));
    assert!(list.contains(&"Bash(cargo:*)".to_string()));
    assert!(list.contains(&"Bash(sh gate.sh:*)".to_string()));
    assert_eq!(list.iter().filter(|e| e.starts_with("Bash(")).count(), 9);
    assert!(!list.contains(&"Bash".to_string()));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn bad_allow_items_are_rejected() {
    for bad in [
        "cargo(",
        "a)b",
        "x\ny",
        "cargo,rm)",
        "cargo\n",
        "\ncargo",
        "\n",
        "cargo,\n,git",
        "cargo\r",
    ] {
        let err = parse_allow(bad).unwrap_err().to_string();
        assert!(err.contains("--allow"), "{err}");
    }
    let dir = temp_dir("bad");
    assert!(write_support_files(&dir, "g", &["a)".to_string()]).is_err());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn builder_prompt_names_the_allowed_commands() {
    let allow = vec!["cargo".to_string(), "sh gate.sh".to_string()];
    let text = builder_rules("sh hm/gate.sh", &allow);
    for want in [
        "git status",
        "git commit",
        "`sh hm/gate.sh`",
        "`cargo`",
        "`sh gate.sh`",
        "refused",
        "exactly as written",
        "worktree root",
        "not a reason to end your turn without committing",
    ] {
        assert!(text.contains(want), "missing {want:?} in {text}");
    }
    assert!(!builder_rules("g", &[]).contains("commands starting with"));
}

#[test]
fn schema_requires_scope_and_has_no_verdict() {
    let dir = temp_dir("schema");
    let support = write_support_files(&dir, "g", &[]).unwrap();
    let v: Value = serde_json::from_str(&fs::read_to_string(support.schema).unwrap()).unwrap();
    assert!(v["properties"].get("verdict").is_none());
    assert!(
        !v["required"]
            .as_array()
            .unwrap()
            .contains(&json!("verdict"))
    );
    let item = &v["properties"]["issues"]["items"];
    assert!(
        item["required"]
            .as_array()
            .unwrap()
            .contains(&json!("scope"))
    );
    assert_eq!(
        item["properties"]["scope"]["enum"],
        json!(["task", "outside"])
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn builder_rules_ask_for_a_summary_of_the_whole_change() {
    assert!(builder_rules("g", &[]).contains(
        "Finish with a one-paragraph summary of the whole change this branch makes for the task, as it stands now, not only what you changed in this turn."
    ));
}

#[test]
fn reviewer_prompt_requires_a_whole_change_summary() {
    let input = ReviewInput {
        worktree: Path::new("."),
        task: "Do it.",
        base_commit: "base123",
        commit: "head456",
        summary: "S.",
        round: 1,
        max_rounds: 3,
        gate_command: "g",
        earlier: &[],
        filed: &[],
        limit: Duration::from_secs(1),
    };
    assert!(CodexReviewer::prompt(&input).contains(
        "The summary must describe the whole change the commit makes for the task; one that describes only the latest round's edits is a blocking `task` issue."
    ));
}

#[test]
fn reviewer_prompt_defines_scope() {
    let earlier = [EarlierReview {
        commit: "c1".into(),
        feedback: "{}".into(),
    }];
    let input = ReviewInput {
        worktree: Path::new("."),
        task: "Do it.",
        base_commit: "base123",
        commit: "head456",
        summary: "Added the command.",
        round: 2,
        max_rounds: 3,
        gate_command: "sh hm/gate.sh",
        earlier: &earlier,
        filed: &[],
        limit: Duration::from_secs(1),
    };
    let p = CodexReviewer::prompt(&input);
    assert!(
        !p.contains("ALREADY FILED"),
        "no section when nothing is filed"
    );
    assert!(p.contains("BUILDER'S SUMMARY for commit head456:\nAdded the command.\n"));
    assert!(p.contains("may be published in a pull request"));
    assert!(p.contains("is a blocking `task` issue; the fix is to reword it"));
    for want in [
        "`outside`",
        "already present at the base commit base123",
        "introduces, breaks or fails to deliver",
        "independently of scope",
        "never sent to the builder",
        "do not hold back approval",
        "Do not re-raise an earlier `outside` finding as a `task` issue",
        "reuse the same id",
        "stays `outside` even when the commit makes its consequences worse",
        "what the commit adds to the harm",
        "severity that reflects the harm after the commit",
        "`task` only when the commit itself widens the defect",
        "opens a new way in, weakens an existing check",
        "the change can simply be removed",
        "do not ask for a more complete fix of the old defect",
        "would occur in ordinary use as the task describes it",
        "harm that cannot be undone",
        "hand-made symlinks, control characters or newlines in paths",
        "they do not stop the change",
        "ordinary safety checks are `blocking`",
        "exhaustive hardening against contrived states is `minor`",
        "how a person would reach the defect in normal use",
        "review round 2 of 3",
        "Issues still blocking after round 3 stop the thread for a person",
        "must be `minor`, not `blocking`",
        "ran the gate command `sh hm/gate.sh` on commit head456 and it passed",
        "You do not need to run it again",
        "unable to run builds or tests in your read-only sandbox is not something to report",
        "whether the tests are honest and whether they cover what the task asks",
        "another Git operation in progress in a different checkout of the repository (a rebase or bisect elsewhere)",
        "a storage device that is disconnected",
    ] {
        assert!(p.contains(want), "missing {want:?} in {p}");
    }
}

#[test]
fn the_reviewer_prompt_lists_what_is_already_filed() {
    let filed = [crate::model::Finding {
        id: 1,
        thread_id: "t".into(),
        key: "B1".into(),
        summary: "leaks a\nhandle".into(),
        severity: "serious".into(),
        filed_by: "builder".into(),
        commit: "c1".into(),
        at: 0,
    }];
    let input = ReviewInput {
        worktree: Path::new("."),
        task: "Do it.",
        base_commit: "base123",
        commit: "head456",
        summary: "",
        round: 2,
        max_rounds: 3,
        gate_command: "sh hm/gate.sh",
        earlier: &[],
        filed: &filed,
        limit: Duration::from_secs(1),
    };
    let p = CodexReviewer::prompt(&input);
    assert!(p.contains("ALREADY FILED FOR A PERSON on this task"), "{p}");

    // With earlier rounds too, the filed section is the stated exception.
    let earlier = [EarlierReview {
        commit: "c1".into(),
        feedback: "{}".into(),
    }];
    let both = CodexReviewer::prompt(&ReviewInput {
        earlier: &earlier,
        ..input
    });
    let rounds_at = both.find("EARLIER ROUNDS").unwrap();
    let filed_at = both
        .find("ALREADY FILED FOR A PERSON on this task")
        .unwrap();
    assert!(rounds_at < filed_at, "{both}");
    assert!(
        both[rounds_at..filed_at].contains("is not to be reported again at all"),
        "{both}"
    );
    assert!(
        p.contains("- [serious] (builder) B1: leaks a handle"),
        "{p}"
    );

    // A NUL from a JSON \u0000 escape must not reach the command line.
    let nul = [crate::model::Finding {
        key: "B\0".into(),
        summary: "bad\0text".into(),
        ..filed[0].clone()
    }];
    let p = CodexReviewer::prompt(&ReviewInput {
        filed: &nul,
        ..input
    });
    assert!(!p.contains('\0'));
    assert!(p.contains("B\\u0000: bad\\u0000text"), "{p}");
}

#[test]
fn the_builder_schema_has_optional_findings_and_the_prompt_explains_them() {
    let s = builder_schema();
    assert_eq!(s["required"], json!(["summary"]));
    let item = &s["properties"]["findings"]["items"];
    assert_eq!(item["required"], json!(["id", "severity", "summary"]));
    assert_eq!(
        item["properties"]["severity"]["enum"],
        json!(["serious", "minor"])
    );
    let rules = builder_rules("sh gate.sh", &[]);
    assert!(rules.contains("may be published in a pull request"));
    assert!(rules.contains("must not mention findings, how many were filed, or the backlog"));
    assert!(rules.contains("`findings`") && rules.contains("do not fix it"));
    assert!(rules.contains("Do not file things you did fix"));
    assert!(rules.contains("already there before your change"));
    assert!(rules.contains("even when your change makes it more harmful"));
    assert!(rules.contains("and the task requires that use"));
    assert!(rules.contains("do not fix it, file it as a finding"));
    assert!(rules.contains("Exposure your change adds beyond what the task requires"));
    assert!(rules.contains("is your defect: correct it"));
}

#[test]
fn absent_or_malformed_findings_mean_none() {
    assert!(parse_builder_findings(None).is_empty());
    assert!(parse_builder_findings(Some(&json!("nope"))).is_empty());
    assert!(parse_builder_findings(Some(&json!([{"id": 1}]))).is_empty());
    let ok = parse_builder_findings(Some(&json!([
        {"id": "a", "severity": "minor", "summary": "x"}
    ])));
    assert_eq!(ok.len(), 1);
    assert_eq!(ok[0].id, "a");
    // A positional array or an extra field is malformed, even beside a valid one.
    let valid = json!({"id": "a", "severity": "minor", "summary": "x"});
    for bad in [
        json!(["B1", "minor", "example"]),
        json!({"id": "b", "severity": "minor", "summary": "y", "extra": 1}),
    ] {
        assert!(parse_builder_findings(Some(&json!([bad.clone()]))).is_empty());
        assert!(
            parse_builder_findings(Some(&json!([valid.clone(), bad]))).is_empty(),
            "a malformed item next to a valid one yields none"
        );
    }
    // One invalid item makes the whole array malformed, valid ones included.
    let mixed = parse_builder_findings(Some(&json!([
        {"id": "a", "severity": "minor", "summary": "x"},
        {"id": "b", "severity": "blocking", "summary": "y"}
    ])));
    assert!(mixed.is_empty(), "{mixed:?}");
    let empty_id = parse_builder_findings(Some(&json!([
        {"id": " ", "severity": "minor", "summary": "x"}
    ])));
    assert!(empty_id.is_empty());
}

#[test]
fn the_builder_prompt_separates_task_issues_from_outside_findings() {
    let body = r#"{"verdict":"feedback","commit":"c","approach_sound":true,"summary":"s",
        "issues":[{"id":"T1","severity":"blocking","scope":"task","summary":"do this"},
                  {"id":"O1","severity":"blocking","scope":"outside","summary":"not that"}]}"#;
    let message = crate::model::Message {
        id: 1,
        thread_id: "t".into(),
        kind: Kind::ReviewFeedback,
        to: "builder".into(),
        commit: Some("c".into()),
        reason: crate::model::Reason::ReviewIssues,
        body: body.into(),
        status: crate::model::MsgStatus::Pending,
        claim_gen: 0,
        lease_until: None,
        in_reply_to: None,
    };
    let input = BuilderInput {
        worktree: Path::new("."),
        message: &message,
        task: "Do it.",
        previous_failure: None,
        limit: Duration::from_secs(1),
        round: 0,
    };
    let builder = ClaudeBuilder {
        model: "m".into(),
        settings: PathBuf::new(),
        logs: PathBuf::new(),
        session_file: PathBuf::new(),
        gate_command: "sh gate.sh".into(),
        allow: vec![],
        usage: None,
    };
    let p = builder.prompt(&input);
    let (before, after) = p.split_once("filed for a person").unwrap();
    assert!(
        before.contains("do this") && !before.contains("not that"),
        "{p}"
    );
    assert!(
        after.contains("not that") && after.contains("must not be worked on"),
        "{p}"
    );
    assert!(
        !p.contains("\"scope\""),
        "the raw verdict must not be sent: {p}"
    );
}

#[test]
fn builder_is_told_task_issues_apart_from_outside_findings() {
    let body = r#"{"verdict":"feedback","commit":"c","approach_sound":true,"summary":"s",
        "issues":[{"id":"T1","severity":"blocking","scope":"task","summary":"do this"},
                  {"id":"O1","severity":"blocking","scope":"outside","summary":"not that"}]}"#;
    let text = review_feedback_text(body);
    let (before, after) = text.split_once("filed for a person").unwrap();
    assert!(before.contains("do this") && !before.contains("not that"));
    assert!(after.contains("not that") && after.contains("must not be worked on"));

    // No outside findings: no such section.
    let only = r#"{"commit":"c","approach_sound":true,"summary":"s",
        "issues":[{"id":"T1","severity":"minor","summary":"do this"}]}"#;
    assert!(!review_feedback_text(only).contains("filed for a person"));

    // Not a verdict: shown as it is.
    assert!(review_feedback_text("plain text body").contains("plain text body"));
}

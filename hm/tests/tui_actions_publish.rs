use std::cell::RefCell;
use std::path::Path;

use hm::queue::{Approval, Need, Queue, QueuedPlan, QueuedTask};
use hm::tui::actions::{Confirm, Kind, Prepared, offered, prepare, publish};
use hm::tui::dispatch::Item;

/// One need `n` (publish, then clean) and one task `a` whose pull request is `u1`.
fn queue(run_dir: Option<&str>, abandon: bool, pr_url: Option<&str>) -> Queue {
    let need = Need {
        id: "n".into(),
        kind: "publish",
        text: String::new(),
        plan: "p".into(),
        key: Some("a".into()),
        thread: Some("t1".into()),
        actions: vec!["publish", "clean"],
        run_dir: run_dir.map(String::from),
        abandon: Some(abandon),
        proposal: None,
        halted: None,
        pr_url: pr_url.map(String::from),
    };
    let task = QueuedTask {
        key: "a".into(),
        pr_url: Some("u1".into()),
        ..Default::default()
    };
    let plan = QueuedPlan {
        id: "p".into(),
        approval: Approval::NotApproved,
        load_error: None,
        halted: None,
        finished: false,
        approved_at: None,
        approval_id: None,
        review: None,
        reviews: None,
        review_dir: None,
        tasks: vec![task],
        actions: vec![],
        goal_first_line: None,
        base_branch: None,
        ready: Vec::new(),
        open_attempt: false,
        acceptance: None,
        finish: None,
        unrun: false,
        checking: false,
    };
    Queue {
        needs_you: vec![need],
        plans: vec![plan],
        ..Queue::default()
    }
}

fn need_item() -> Item {
    Item::Need {
        plan: "p".into(),
        id: "n".into(),
    }
}

type Out = (Result<Prepared, String>, Vec<String>);

/// Prepares the first (publish) or second (clean) action; also the calls made to `run`.
fn go(dir: Option<&str>, abandon: bool, which: usize, reply: Result<&str, &str>) -> Out {
    let seen = RefCell::new(Vec::new());
    let run = |a: &[String]| {
        seen.borrow_mut().push(a.join(" "));
        reply.map(String::from).map_err(String::from)
    };
    let act = offered(&queue(dir, abandon, None), &need_item()).remove(which);
    (prepare(Path::new("/repo"), &act, &run), seen.into_inner())
}

const JSON: &str = r#"{"commit":"c1","text_hash":"th","destination_hash":"dh","title":"T","body":"B","destination":{"repo":"o/r","remote":"origin","push_url":"u","branch":"b"},"base":"main","scan":false}"#;

#[test]
fn publish_asks_preview_and_builds_args() {
    let (r, seen) = go(Some("/runs/a"), false, 0, Ok(JSON));
    assert_eq!(seen, ["pr --run-dir /runs/a --dry-run --json"]);
    let p = r.unwrap();
    assert_eq!(p.action.kind, Kind::Publish);
    assert_eq!(p.action.label, "Publish a");
    assert_eq!(p.confirm, Confirm::Yes);
    let want = "pr --run-dir /runs/a --expect-repo /repo --expect-commit c1 --expect-text th --expect-destination dh";
    assert_eq!(p.args.join(" "), want);
    let text = "Commit: c1\nDestination: o/r (remote origin, u), branch b\nBase: main\nScan: false\n\nTitle: T\n\nB";
    assert_eq!(p.text, text);
}

#[test]
fn publish_without_destination_hash() {
    let j = r#"{"commit":"c1","text_hash":"th","destination_hash":null,"destination":null,"title":"T","body":"B"}"#;
    let p = go(Some("/runs/a"), false, 0, Ok(j)).0.unwrap();
    let want = "pr --run-dir /runs/a --expect-repo /repo --expect-commit c1 --expect-text th";
    assert_eq!(p.args.join(" "), want);
    assert!(p.text.contains("Destination: none recorded"));
}

#[test]
fn publish_refusal_and_missing_run_dir() {
    assert_eq!(go(Some("/r"), false, 0, Err("no")).0.unwrap_err(), "no");
    let (r, seen) = go(None, false, 0, Ok(JSON));
    let msg = "hm gave no run folder for this entry; nothing was run.";
    assert_eq!(r.unwrap_err(), msg);
    assert!(seen.is_empty());
}

#[test]
fn clean_with_and_without_abandon() {
    for abandon in [false, true] {
        let (r, seen) = go(Some("/runs/a"), abandon, 1, Ok(""));
        let p = r.unwrap();
        assert!(seen.is_empty());
        let flag = if abandon { " --abandon" } else { "" };
        let base = "clean --run-dir /runs/a --expect-repo /repo";
        assert_eq!(p.args.join(" "), format!("{base}{flag}"));
        let typed = Confirm::Typed("a".into());
        assert_eq!(p.confirm, if abandon { typed } else { Confirm::Yes });
        let head = "Clean up after a?\n\nThread: t1\nRun folder: /runs/a\n\n";
        assert!(p.text.starts_with(head));
        assert_eq!(p.text.contains("--abandon"), abandon);
    }
}

#[test]
fn pr_url_of_task_and_need() {
    let (q, own) = (queue(None, false, None), queue(None, false, Some("u9")));
    let task = Item::Task {
        plan: "p".into(),
        key: "a".into(),
    };
    let url = |q: &Queue, i: &Item| publish::pr_url(q, i);
    assert_eq!(url(&q, &task).as_deref(), Some("u1"));
    assert_eq!(url(&q, &need_item()).as_deref(), Some("u1"));
    assert_eq!(url(&own, &need_item()).as_deref(), Some("u9"));
}

#[test]
fn opener_names_the_platform_program() {
    #[cfg(target_os = "macos")]
    assert_eq!(publish::opener(), "open");
    #[cfg(not(target_os = "macos"))]
    assert_eq!(publish::opener(), "xdg-open");
}

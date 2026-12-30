use std::cell::RefCell;
use std::path::Path;

use hm::queue::{Approval, Need, Queue, QueuedPlan, QueuedTask};
use hm::tui::actions::{Confirm, Kind, Prepared, offered, prepare, publish};
use hm::tui::dispatch::Item;

fn need(kind: &'static str, actions: Vec<&'static str>, abandon: Option<bool>) -> Need {
    Need {
        id: format!("{kind}:p:a"),
        kind,
        text: String::new(),
        plan: "p".into(),
        key: Some("a".into()),
        thread: Some("t1".into()),
        actions,
        run_dir: Some("/runs/a".into()),
        abandon,
        proposal: None,
        halted: None,
        pr_url: None,
    }
}

fn queue(n: Need) -> Queue {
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
        tasks: vec![QueuedTask {
            key: "a".into(),
            pr_url: Some("https://x/pull/1".into()),
            ..Default::default()
        }],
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
        needs_you: vec![n],
        plans: vec![plan],
        ..Queue::default()
    }
}

fn item(id: &str) -> Item {
    Item::Need {
        plan: "p".into(),
        id: id.into(),
    }
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

type Got = (Result<Prepared, String>, Vec<Vec<String>>);

fn prepared(q: &Queue, id: &str, reply: Result<String, String>) -> Got {
    let seen = RefCell::new(Vec::new());
    let run = |a: &[String]| {
        seen.borrow_mut().push(a.to_vec());
        reply.clone()
    };
    let act = offered(q, &item(id)).remove(0);
    let r = prepare(Path::new("/repo"), &act, &run);
    (r, seen.into_inner())
}

const JSON: &str = r#"{"commit":"c1","text_hash":"th","destination_hash":"dh","title":"T","body":"B","destination":{"repo":"o/r","remote":"origin","push_url":"u","branch":"b"},"base":"main","scan":{"n":1}}"#;

#[test]
fn publish_asks_preview_and_builds_args() {
    let q = queue(need("publish", vec!["publish"], None));
    let (r, seen) = prepared(&q, "publish:p:a", Ok(JSON.into()));
    assert_eq!(
        seen,
        [s(&["pr", "--run-dir", "/runs/a", "--dry-run", "--json"])]
    );
    let p = r.unwrap();
    assert_eq!(p.action.kind, Kind::Publish);
    assert_eq!(p.action.label, "Publish a");
    assert_eq!(p.confirm, Confirm::Yes);
    let want = [
        "pr",
        "--run-dir",
        "/runs/a",
        "--expect-repo",
        "/repo",
        "--expect-commit",
        "c1",
        "--expect-text",
        "th",
        "--expect-destination",
        "dh",
    ];
    assert_eq!(p.args, s(&want));
    assert_eq!(
        p.text,
        "Commit: c1\nDestination: o/r (remote origin, u), branch b\nBase: main\nScan: {\"n\":1}\n\nTitle: T\n\nB"
    );
}

#[test]
fn publish_without_destination_hash() {
    let q = queue(need("publish", vec!["publish"], None));
    let j = r#"{"commit":"c1","text_hash":"th","destination_hash":null,"destination":null,"title":"T","body":"B"}"#;
    let p = prepared(&q, "publish:p:a", Ok(j.into())).0.unwrap();
    assert_eq!(p.args.last().unwrap(), "th");
    assert!(!p.args.iter().any(|a| a == "--expect-destination"));
    assert!(p.text.contains("Destination: none recorded"));
}

#[test]
fn publish_refusal_and_missing_run_dir() {
    let q = queue(need("publish", vec!["publish"], None));
    let r = prepared(&q, "publish:p:a", Err("no".into())).0;
    assert_eq!(r.unwrap_err(), "no");
    let mut n = need("publish", vec!["publish"], None);
    n.run_dir = None;
    let (r, seen) = prepared(&queue(n), "publish:p:a", Ok(JSON.into()));
    assert_eq!(
        r.unwrap_err(),
        "hm gave no run folder for this entry; nothing was run."
    );
    assert!(seen.is_empty());
}

#[test]
fn clean_with_and_without_abandon() {
    for abandon in [false, true] {
        let q = queue(need("cleanup", vec!["clean"], Some(abandon)));
        let (r, seen) = prepared(&q, "cleanup:p:a", Ok(String::new()));
        assert!(seen.is_empty());
        let p = r.unwrap();
        assert_eq!(p.action.label, "Clean up a");
        let mut args = s(&["clean", "--run-dir", "/runs/a", "--expect-repo", "/repo"]);
        if abandon {
            args.push("--abandon".into());
        }
        assert_eq!(p.args, args);
        let confirm = if abandon {
            Confirm::Typed("a".into())
        } else {
            Confirm::Yes
        };
        assert_eq!(p.confirm, confirm);
        assert!(
            p.text
                .starts_with("Clean up after a?\n\nThread: t1\nRun folder: /runs/a\n\n")
        );
        assert_eq!(p.text.contains("--abandon"), abandon);
    }
}

#[test]
fn pr_url_of_task_and_need() {
    let q = queue(need("publish", vec!["publish"], None));
    let t = Item::Task {
        plan: "p".into(),
        key: "a".into(),
    };
    assert_eq!(publish::pr_url(&q, &t).as_deref(), Some("https://x/pull/1"));
    let through = publish::pr_url(&q, &item("publish:p:a"));
    assert_eq!(through.as_deref(), Some("https://x/pull/1"));
    let mut n = need("merge", vec![], None);
    n.pr_url = Some("https://x/pull/9".into());
    let own = publish::pr_url(&queue(n), &item("merge:p:a"));
    assert_eq!(own.as_deref(), Some("https://x/pull/9"));
}

#[test]
fn opener_names_the_platform_program() {
    let want = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    assert_eq!(publish::opener(), want);
}

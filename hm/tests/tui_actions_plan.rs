use std::cell::RefCell;
use std::path::Path;

use hm::plan_run::{Listed, State};
use hm::queue::{Approval, Queue, QueuedPlan, QueuedTask};
use hm::tui::actions::{Confirm, Kind, Target, plan, prepare};
use hm::tui::dispatch::Item;

fn queue() -> Queue {
    let task = QueuedTask {
        key: "a".into(),
        attempt: Some(2),
        ..Default::default()
    };
    let p = QueuedPlan {
        id: "p".into(),
        approval: Approval::Approved,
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
        goal_first_line: Some("Ship it".into()),
        base_branch: None,
        ready: Vec::new(),
        open_attempt: false,
        acceptance: None,
        finish: None,
        unrun: false,
        checking: false,
    };
    let r = Listed {
        id: "r1".into(),
        goal_first_line: "Plan it".into(),
        goal: "Plan it\nmore".into(),
        started_at: 0,
        state: State::Running,
        dismissed: false,
        dir: "/tmp/r1".into(),
    };
    Queue {
        plans: vec![p],
        planning: vec![r],
        ..Queue::default()
    }
}

const PREVIEW: &str = r#"{"proposal":"k1","attempt":2,"before":"old\nline","after":"new","plan_hash":"ph","config_hash":"ch","destination_hash":"dh"}"#;

fn task_item() -> Item {
    Item::Task {
        plan: "p".into(),
        key: "a".into(),
    }
}

#[test]
fn amend_asks_for_the_preview_and_builds_the_approval() {
    let q = queue();
    let a = plan::action(&q, &task_item(), "amend").unwrap();
    assert_eq!(a.label, "Approve rewording of a");
    assert_eq!(a.kind, Kind::Amend);
    let seen = RefCell::new(Vec::new());
    let run = |args: &[String]| {
        seen.borrow_mut().push(args.join(" "));
        Ok(PREVIEW.to_string())
    };
    let p = prepare(Path::new("/r"), &a, &run).unwrap();
    assert_eq!(seen.borrow()[0], "plan amend p a --preview --repo /r");
    assert_eq!(
        p.args.join(" "),
        "plan amend p a --approve --repo /r --expect-repo /r --expect-proposal k1 --expect-plan ph --expect-config ch --expect-destination dh"
    );
    assert_eq!(p.confirm, Confirm::Typed("p".into()));
    assert_eq!(
        p.text,
        "Stalled attempt: 2\n\nBefore:\n  old\n  line\n\nAfter:\n  new"
    );
    let need = Item::Need {
        plan: "p".into(),
        id: "needs_person:p:a".into(),
    };
    assert!(matches!(
        plan::action(&q, &need, "amend").unwrap().target,
        Target::Task { .. }
    ));
}

#[test]
fn amend_refusals_and_missing_fields_are_errors() {
    let q = queue();
    let a = plan::action(&q, &task_item(), "amend").unwrap();
    let refuse = |_: &[String]| Err("no proposal".to_string());
    assert_eq!(
        prepare(Path::new("/r"), &a, &refuse).unwrap_err(),
        "no proposal"
    );
    let thin =
        |_: &[String]| Ok(r#"{"proposal":"k1","attempt":2,"before":"x","after":"y"}"#.to_string());
    assert!(prepare(Path::new("/r"), &a, &thin).is_err());
}

#[test]
fn dismiss_a_plan_and_a_run() {
    let q = queue();
    let none = |_: &[String]| Err("unused".to_string());
    let a = plan::action(&q, &Item::Plan("p".into()), "dismiss").unwrap();
    assert_eq!(a.kind, Kind::Dismiss);
    assert_eq!(a.label, "Dismiss plan p");
    let p = prepare(Path::new("/r"), &a, &none).unwrap();
    assert_eq!(p.args.join(" "), "plan dismiss p --repo /r");
    assert_eq!(p.confirm, Confirm::Typed("p".into()));
    assert_eq!(p.text, "Withdraw plan p: Ship it\nThis cannot be undone.");

    let a = plan::action(&q, &Item::Planning("r1".into()), "dismiss").unwrap();
    assert_eq!(a.kind, Kind::DismissRun);
    assert_eq!(a.label, "Dismiss planner run r1");
    let p = prepare(Path::new("/r"), &a, &none).unwrap();
    assert_eq!(p.args.join(" "), "plan dismiss r1 --repo /r");
    assert_eq!(p.confirm, Confirm::Typed("r1".into()));
    assert!(p.text.contains("running") && p.text.contains("Plan it\nmore"));
}

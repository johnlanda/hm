//! The task actions of the Belay window: cancel, stop and continue.

use std::path::Path;

use hm::proposal::State;
use hm::queue::{Approval, Need, Queue, QueuedPlan, QueuedTask};
use hm::tui::actions::task::{action, prepare};
use hm::tui::actions::{Confirm, Kind, Target};
use hm::tui::dispatch::Item;

fn queue(approval_id: Option<i64>, proposal: Option<State>) -> Queue {
    let task = QueuedTask {
        key: "a".into(),
        title: Some("Add it".into()),
        state: "needs_person".into(),
        attempt: Some(2),
        actions: vec!["cancel", "stop", "continue"],
        proposal,
        ..Default::default()
    };
    let plan = QueuedPlan {
        id: "p".into(),
        approval: Approval::Approved,
        load_error: None,
        halted: None,
        finished: false,
        approved_at: None,
        approval_id,
        review: None,
        reviews: None,
        review_dir: None,
        tasks: vec![task],
        actions: Vec::new(),
        goal_first_line: None,
        base_branch: None,
        ready: Vec::new(),
        open_attempt: false,
        acceptance: None,
        finish: None,
        unrun: false,
        checking: false,
    };
    let need = Need {
        id: "needs_person:p:a".into(),
        kind: "needs_person",
        text: String::new(),
        plan: "p".into(),
        key: Some("a".into()),
        thread: None,
        actions: vec!["cancel"],
        run_dir: None,
        abandon: None,
        proposal: None,
        halted: None,
        pr_url: None,
    };
    Queue {
        needs_you: vec![need],
        plans: vec![plan],
        ..Queue::default()
    }
}

fn task() -> Item {
    Item::Task {
        plan: "p".into(),
        key: "a".into(),
    }
}

fn run(_: &[String]) -> Result<String, String> {
    panic!("prepare runs nothing")
}

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

#[test]
fn cancel_stop_continue_args_and_confirm() {
    let q = queue(Some(7), None);
    let cases = [
        ("cancel", Kind::Cancel, Confirm::Typed("a".into())),
        ("stop", Kind::Stop, Confirm::Yes),
        ("continue", Kind::Continue, Confirm::Yes),
    ];
    for (name, kind, confirm) in cases {
        let a = action(&q, &task(), name).unwrap();
        assert_eq!(a.kind, kind);
        assert_eq!(
            a.target,
            Target::Task {
                plan: "p".into(),
                key: "a".into(),
                attempt: 2,
                approval: "7".into()
            }
        );
        let p = prepare(Path::new("/r"), &a, &run).unwrap().unwrap();
        assert_eq!(
            p.args,
            args(&[
                name,
                "p",
                "a",
                "--repo",
                "/r",
                "--expect-repo",
                "/r",
                "--expect-approval",
                "7",
                "--expect-attempt",
                "2"
            ])
        );
        assert_eq!(p.confirm, confirm);
    }
}

#[test]
fn labels_and_text() {
    let q = queue(Some(7), None);
    let a = action(&q, &task(), "cancel").unwrap();
    assert_eq!(a.label, "Cancel a");
    let t = prepare(Path::new("/r"), &a, &run).unwrap().unwrap().text;
    assert_eq!(
        t,
        "Cancel this task?\n\nRepository: /r\nPlan: p\nTask: a  Add it\nState: needs you\nAttempt: 2\nApproval: 7\n\nPlanned tasks that need it will then need you. This cannot be undone."
    );
}

#[test]
fn continue_discards_a_ready_proposal() {
    let q = queue(Some(7), Some(State::Running));
    let a = action(&q, &task(), "continue").unwrap();
    let t = prepare(Path::new("/r"), &a, &run).unwrap().unwrap().text;
    assert!(t.starts_with("Continuing discards the rewording and runs the task as it is written now.\n\nContinue this task?"));
    assert!(!t.contains("Proposal:"));
}

#[test]
fn approval_is_none_without_an_approval_id() {
    let q = queue(None, None);
    let a = action(&q, &task(), "stop").unwrap();
    let p = prepare(Path::new("/r"), &a, &run).unwrap().unwrap();
    assert_eq!(p.args[8], "none");
}

#[test]
fn a_need_offering_cancel_gives_the_cancel_action() {
    let q = queue(Some(7), None);
    let item = Item::Need {
        plan: "p".into(),
        id: "needs_person:p:a".into(),
    };
    let a = action(&q, &item, "cancel").unwrap();
    assert_eq!(a.kind, Kind::Cancel);
    assert_eq!(a.label, "Cancel a");
}

#[test]
fn other_names_give_none() {
    let q = queue(Some(7), None);
    assert!(action(&q, &task(), "publish").is_none());
    assert!(action(&q, &Item::Plan("p".into()), "cancel").is_none());
}

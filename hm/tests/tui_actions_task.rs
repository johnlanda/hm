//! The task actions of the Belay window: cancel, stop and continue.

use std::path::Path;

use hm::proposal::State;
use hm::queue::{Approval, Need, Queue, QueuedPlan, QueuedTask};
use hm::tui::actions::task::{action, prepare};
use hm::tui::actions::{Action, Confirm, Kind, Prepared, Target};
use hm::tui::dispatch::Item;

#[rustfmt::skip]
fn queue(approval_id: Option<i64>, proposal: Option<State>) -> Queue {
    let task = QueuedTask {
        key: "a".into(), title: Some("Add it".into()), state: "needs_person".into(),
        attempt: Some(2), proposal, ..Default::default()
    };
    let plan = QueuedPlan {
        id: "p".into(), approval: Approval::Approved, load_error: None, halted: None,
        finished: false, approved_at: None, approval_id, review: None, reviews: None,
        review_dir: None, tasks: vec![task], actions: Vec::new(), goal_first_line: None,
        base_branch: None, ready: Vec::new(), open_attempt: false, acceptance: None,
        finish: None, unrun: false, checking: false,
    };
    let need = Need {
        id: "needs_person:p:a".into(), kind: "needs_person", text: String::new(),
        plan: "p".into(), key: Some("a".into()), thread: None, actions: vec!["cancel"],
        run_dir: None, abandon: None, proposal: None, halted: None, pr_url: None,
    };
    Queue { needs_you: vec![need], plans: vec![plan], ..Queue::default() }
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

fn offer(q: &Queue, name: &str) -> Action {
    action(q, &task(), name).unwrap()
}

fn prep(a: &Action) -> Prepared {
    prepare(Path::new("/r"), a, &run).unwrap().unwrap()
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
        let a = offer(&q, name);
        assert_eq!(a.kind, kind);
        let t = Target::Task {
            plan: "p".into(),
            key: "a".into(),
            attempt: 2,
            approval: "7".into(),
        };
        assert_eq!(a.target, t);
        let p = prep(&a);
        let want = [name, "p", "a", "--repo", "/r", "--expect-repo", "/r"];
        let tail = ["--expect-approval", "7", "--expect-attempt", "2"];
        assert_eq!(p.args, [want.as_slice(), tail.as_slice()].concat());
        assert_eq!(p.confirm, confirm);
    }
}

#[test]
fn labels_and_text() {
    let a = offer(&queue(Some(7), None), "cancel");
    assert_eq!(a.label, "Cancel a");
    assert_eq!(
        prep(&a).text,
        "Cancel this task?\n\nRepository: /r\nPlan: p\nTask: a  Add it\nState: needs you\nAttempt: 2\nApproval: 7\n\nPlanned tasks that need it will then need you. This cannot be undone."
    );
}

#[test]
fn continue_discards_a_ready_or_running_proposal() {
    let ready = State::Ready {
        key: "a".into(),
        title: "t".into(),
    };
    for s in [State::Running, ready] {
        let t = prep(&offer(&queue(Some(7), Some(s)), "continue")).text;
        assert!(t.starts_with("Continuing discards the rewording and runs the task as it is written now.\n\nContinue this task?"));
        assert!(!t.contains("Proposal:"));
    }
}

#[test]
fn approval_is_none_without_an_approval_id() {
    let p = prep(&offer(&queue(None, None), "stop"));
    assert_eq!(p.args[8], "none");
}

#[test]
fn a_need_gives_the_cancel_action_and_other_names_give_none() {
    let q = queue(Some(7), None);
    let need = Item::Need {
        plan: "p".into(),
        id: "needs_person:p:a".into(),
    };
    let a = action(&q, &need, "cancel").unwrap();
    assert_eq!((a.kind, a.label.as_str()), (Kind::Cancel, "Cancel a"));
    assert!(action(&q, &task(), "publish").is_none());
    assert!(action(&q, &Item::Plan("p".into()), "cancel").is_none());
}

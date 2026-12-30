//! The actions overlay of the Belay window, drawn into a buffer and driven by
//! keys. No terminal, no process and no repository is used.

use hm::plan_run::{Ended, Listed, State};
use hm::queue::{Approval, Queue, QueuedPlan, QueuedTask};
use hm::tui::actions::{Action, Confirm, Kind, Prepared, Target};
use hm::tui::belay::{self, Act};
use hm::tui::dispatch::Item;
use hm::tui::{App, Dest, Effect, Screen, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

const SIZES: [(u16, u16); 3] = [(80, 24), (110, 32), (140, 40)];

fn task(key: &str, actions: Vec<&'static str>) -> QueuedTask {
    QueuedTask {
        key: key.into(),
        state: "running".into(),
        has_row: true,
        actions,
        ..Default::default()
    }
}

fn plan(id: &str, tasks: Vec<QueuedTask>) -> QueuedPlan {
    QueuedPlan {
        id: id.into(),
        approval: Approval::Approved,
        load_error: None,
        halted: None,
        finished: false,
        approved_at: None,
        approval_id: None,
        review: None,
        reviews: None,
        review_dir: None,
        base_branch: None,
        tasks,
        actions: Vec::new(),
        goal_first_line: None,
        ready: Vec::new(),
        open_attempt: false,
        acceptance: None,
        finish: None,
        unrun: false,
        checking: false,
    }
}

fn queue(tasks: Vec<QueuedTask>) -> Queue {
    let run = Listed {
        id: "r1".into(),
        goal_first_line: String::new(),
        goal: "goal".into(),
        started_at: 0,
        state: State::Ended(Ended::Questions(vec!["why?".into()])),
        dismissed: false,
        dir: "/tmp/r1".into(),
    };
    Queue {
        plans: vec![plan("p1", tasks)],
        planning: vec![run],
        ..Queue::default()
    }
}

fn app_on(item: Option<Item>) -> App {
    let mut app = App::new("r");
    app.set_queue(queue(vec![task("a", vec!["cancel"]), task("b", vec![])]));
    app.stack[0].selected = item;
    app
}

fn task_item(key: &str) -> Option<Item> {
    Some(Item::Task {
        plan: "p1".into(),
        key: key.into(),
    })
}

fn press(app: &mut App, code: KeyCode) -> Option<Effect> {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn rows(app: &App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| view::draw(f, app)).unwrap();
    let b = t.backend().buffer().clone();
    (0..h)
        .map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn prepared(text: &str, confirm: Confirm) -> Prepared {
    let action = Action {
        kind: Kind::Cancel,
        label: "Cancel a".into(),
        target: Target::Repo,
        detail: String::new(),
    };
    Prepared {
        action,
        text: text.into(),
        confirm,
        args: vec!["cancel".into()],
    }
}

fn confirm(app: &mut App, p: Prepared) {
    app.act = Some(Act::Confirm {
        prepared: p,
        typed: String::new(),
        top: 0,
    });
}

#[test]
fn the_list_shows_the_actions_of_the_item_and_the_repository() {
    for (w, h) in SIZES {
        let mut app = app_on(task_item("a"));
        press(&mut app, KeyCode::Char('a'));
        let all = rows(&app, w, h);
        assert!(
            all.contains("Cancel a") && all.contains("Hold starts"),
            "{w}x{h}"
        );
        assert!(!all.contains("No action applies"), "{w}x{h}");
    }
}

#[test]
fn the_list_says_when_no_action_applies_to_the_entry() {
    for (w, h) in SIZES {
        let mut app = app_on(task_item("b"));
        press(&mut app, KeyCode::Char('a'));
        let all = rows(&app, w, h);
        let none = all.find("No action applies to this entry now.").unwrap();
        assert!(none < all.find("Hold starts").unwrap(), "{w}x{h}");
    }
}

#[test]
fn a_on_the_own_screen_of_a_planner_run_lists_its_dismissal() {
    for (w, h) in SIZES {
        let mut app = app_on(None);
        app.stack
            .push(Dest::new(Screen::Planning("r1".into()), None));
        press(&mut app, KeyCode::Char('a'));
        assert!(
            rows(&app, w, h).contains("Dismiss planner run r1"),
            "{w}x{h}"
        );
    }
}

#[test]
fn confirmations_show_their_text_and_what_to_press() {
    for (w, h) in SIZES {
        let mut app = app_on(None);
        confirm(&mut app, prepared("Cancel task a of p1?", Confirm::Yes));
        let all = rows(&app, w, h);
        assert!(
            all.contains("Cancel task a of p1?") && all.contains("y runs it"),
            "{w}x{h}"
        );
        confirm(&mut app, prepared("Abandon a?", Confirm::Typed("a".into())));
        let all = rows(&app, w, h);
        assert!(
            all.contains("Abandon a?") && all.contains("Type a + enter"),
            "{w}x{h}"
        );
    }
}

#[test]
fn a_long_confirmation_pages_and_keeps_its_prompt_in_view() {
    let text = (0..60)
        .map(|i| format!("line {i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut app = app_on(None);
    confirm(&mut app, prepared(&text, Confirm::Typed("key".into())));
    let first = rows(&app, 80, 24);
    assert!(first.contains("more below") && !first.contains("more above"));
    assert!(first.contains("line 00") && !first.contains("line 59"));
    assert!(first.contains("Type key + enter"));
    for _ in 0..10 {
        press(&mut app, KeyCode::PageDown);
    }
    let end = rows(&app, 80, 24);
    assert!(end.contains("line 59") && end.contains("more above"));
    assert!(!end.contains("more below") && end.contains("Type key + enter"));
    press(&mut app, KeyCode::PageUp);
    assert!(rows(&app, 80, 24).contains("more below"));
}

#[test]
fn esc_runs_nothing_in_either_overlay() {
    let mut app = app_on(task_item("a"));
    press(&mut app, KeyCode::Char('a'));
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert_eq!(app.act, None);
    confirm(&mut app, prepared("t", Confirm::Yes));
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert_eq!(app.act, None);
    confirm(&mut app, prepared("t", Confirm::Typed("k".into())));
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert_eq!(app.act, None);
}

#[test]
fn enter_in_the_list_asks_for_the_preparation() {
    let mut app = app_on(task_item("a"));
    press(&mut app, KeyCode::Char('a'));
    let Some(Effect::Prepare(a)) = press(&mut app, KeyCode::Enter) else {
        panic!("no Prepare");
    };
    assert_eq!(a.label, "Cancel a");
    assert_eq!(app.act, Some(Act::Preparing));
    assert_eq!(press(&mut app, KeyCode::Char('a')), None);
    assert_eq!(app.notice.as_deref(), Some("An action is running."));
    // Nothing else opens under the wait: no chat, and no y to answer later.
    assert_eq!(press(&mut app, KeyCode::Char('i')), None);
    assert_eq!(press(&mut app, KeyCode::Char('y')), None);
    assert_eq!(app.mode, hm::tui::Mode::Normal);
    belay::on_prepared(&mut app, Ok(prepared("t", Confirm::Yes)));
    assert!(matches!(app.act, Some(Act::Confirm { top: 0, .. })));
}

#[test]
fn y_and_a_fully_typed_key_run_the_action_a_partial_one_does_not() {
    let mut app = app_on(None);
    confirm(&mut app, prepared("t", Confirm::Yes));
    assert!(press(&mut app, KeyCode::Enter).is_none());
    assert!(matches!(
        press(&mut app, KeyCode::Char('y')),
        Some(Effect::Act(_))
    ));
    assert_eq!(app.act, Some(Act::Running));

    confirm(&mut app, prepared("t", Confirm::Typed("ab".into())));
    press(&mut app, KeyCode::Char('a'));
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(matches!(app.act, Some(Act::Confirm { .. })));
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Char('b'));
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Act(_))
    ));
}

#[test]
fn o_opens_a_pull_request_or_says_there_is_none() {
    let mut app = app_on(None);
    let dest = Dest::new(Screen::Plan("p1".into()), task_item("a"));
    app.stack.push(dest);
    assert_eq!(press(&mut app, KeyCode::Char('o')), None);
    assert_eq!(
        app.notice.as_deref(),
        Some("No pull request for this entry.")
    );
    let mut q = queue(vec![task("a", vec![])]);
    q.plans[0].tasks[0].pr_url = Some("https://example.com/pr/1".into());
    app.set_queue(q);
    assert_eq!(
        press(&mut app, KeyCode::Char('o')),
        Some(Effect::Open("https://example.com/pr/1".into()))
    );
}

#[test]
fn the_outcome_of_an_action_survives_the_refresh_that_drops_its_target() {
    for (w, h) in SIZES {
        let mut app = app_on(None);
        app.stack
            .push(Dest::new(Screen::Plan("p1".into()), task_item("a")));
        belay::on_acted(&mut app, "Cancel a: done.".into());
        app.set_queue(queue(vec![task("b", vec![])]));
        assert_eq!(app.notice.as_deref(), Some("Cancel a: done."));
        assert!(rows(&app, w, h).contains("Cancel a: done."), "{w}x{h}");
    }
}

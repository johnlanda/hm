//! The plan screen drawn as a graph, into a buffer.

use hm::queue::{Approval, Queue, QueuedAcceptance, QueuedPlan, QueuedTask};
use hm::tui::dispatch::Item;
use hm::tui::{App, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Modifier;

fn at_sizes(check: impl Fn(u16, u16)) {
    for (w, h) in [(80, 24), (110, 32), (140, 40)] {
        check(w, h);
    }
}

fn task(key: &str, state: &str, needs: &[&str]) -> QueuedTask {
    QueuedTask {
        key: key.into(),
        title: None,
        state: state.into(),
        has_row: true,
        waits_on: None,
        waits_for: None,
        forecast: None,
        conflicts_with: None,
        pr_url: None,
        thread: None,
        run_dir: None,
        blocking_per_round: None,
        cleaned: None,
        reason: None,
        parent: None,
        needs: needs.iter().map(|s| s.to_string()).collect(),
        attempt: None,
        starts_used: 0,
        starts_allowed: None,
        cleanup: Vec::new(),
        actions: Vec::new(),
        proposal: None,
    }
}

fn plan(tasks: Vec<QueuedTask>) -> QueuedPlan {
    QueuedPlan {
        id: "p1".into(),
        approval: Approval::Approved,
        load_error: None,
        halted: None,
        finished: false,
        approved_at: None,
        approval_id: None,
        review: None,
        reviews: None,
        review_dir: Some("/runs/review".into()),
        base_branch: None,
        tasks,
        actions: Vec::new(),
        goal_first_line: Some("The goal".into()),
        ready: Vec::new(),
        open_attempt: false,
        acceptance: None,
        finish: None,
        unrun: false,
        checking: false,
    }
}

fn fork_join(states: [&str; 4]) -> QueuedPlan {
    plan(vec![
        task("a", states[0], &[]),
        task("b", states[1], &["a"]),
        task("c", states[2], &["a"]),
        task("d", states[3], &["b", "c"]),
    ])
}

fn opened(p: QueuedPlan) -> App {
    let mut app = App::new("r");
    app.set_queue(Queue {
        plans: vec![p],
        ..Queue::default()
    });
    app.on_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.stack.len(), 2);
    app
}

fn press(app: &mut App, c: char) {
    app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
}

fn buffer(app: &App, w: u16, h: u16) -> Buffer {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| view::draw(f, app)).unwrap();
    t.backend().buffer().clone()
}

fn rows(app: &App, w: u16, h: u16) -> Vec<String> {
    let b = buffer(app, w, h);
    (0..h)
        .map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect())
        .collect()
}

fn row_of(rows: &[String], needle: &str) -> usize {
    rows.iter()
        .position(|r| r.contains(needle))
        .unwrap_or_else(|| panic!("no row with {needle:?} in {rows:#?}"))
}

fn col(row: &str, needle: &str) -> usize {
    let i = row.find(needle).unwrap();
    row[..i].chars().count()
}

fn selected(app: &App) -> Option<Item> {
    app.stack.last().unwrap().selected.clone()
}

fn task_item(key: &str) -> Option<Item> {
    Some(Item::Task {
        plan: "p1".into(),
        key: key.into(),
    })
}

#[test]
fn a_fork_and_join_draw_marks_then_key_then_state_above_the_review() {
    at_sizes(|w, h| {
        let app = opened(fork_join(["merged", "running", "planned", "planned"]));
        let r = rows(&app, w, h);
        let a = row_of(&r, " a  ✓ merged");
        let b = row_of(&r, " b  ▶ running");
        let c = row_of(&r, " c  · planned");
        let d = row_of(&r, " d  · planned");
        assert!(a < b && b < c && c < d, "{w}x{h}");
        assert!(r[a].trim_start().starts_with("> "), "{w}x{h}");
        // The mark is drawn in the lane area, before the key.
        assert!(col(&r[a], "✓") < col(&r[a], " a  "), "{w}x{h}");
        assert!(
            r[b].contains('╰') || r.iter().any(|l| l.contains('╰')),
            "{w}x{h}"
        );
        // The line into a task not started is dashed.
        assert!(r.iter().any(|l| l.contains('┆')), "{w}x{h}");
        assert!(
            r.iter().any(|l| l.contains("needs, not started")),
            "{w}x{h}"
        );
        assert!(row_of(&r, "plan review") > d, "{w}x{h}");
    });
}

#[test]
fn a_plan_that_does_not_load_has_every_mark_in_one_column() {
    at_sizes(|w, h| {
        let mut p = plan(vec![
            task("x", "running", &[]),
            task("y", "running", &["x"]),
            task("z", "running", &["x"]),
        ]);
        p.load_error = Some("bad plan".into());
        let app = opened(p);
        let r = rows(&app, w, h);
        let cols: Vec<usize> = ["x", "y", "z"]
            .iter()
            .map(|k| col(&r[row_of(&r, &format!(" {k}  ▶ running"))], "▶"))
            .collect();
        assert!(cols.iter().all(|c| *c == cols[0]), "{w}x{h} {cols:?}");
        assert!(r.iter().all(|l| !l.contains('┆') && !l.contains('╰')));
    });
}

#[test]
fn a_stack_out_of_order_selects_its_first_row_and_j_goes_down() {
    let p = plan(vec![
        task("c", "planned", &["b"]),
        task("b", "planned", &["a"]),
        task("a", "planned", &[]),
    ]);
    let mut app = opened(p);
    assert_eq!(selected(&app), task_item("a"));
    press(&mut app, 'j');
    assert_eq!(selected(&app), task_item("b"));
}

#[test]
fn the_acceptance_section_is_kept() {
    at_sizes(|w, h| {
        let mut p = fork_join(["merged"; 4]);
        p.acceptance = Some(QueuedAcceptance {
            dir: "/runs/acc".into(),
            status: hm::acceptance::Status::DidNotRun("no gate".into()),
            stale: false,
        });
        let app = opened(p);
        let r = rows(&app, w, h);
        assert!(
            row_of(&r, "ACCEPTANCE") > row_of(&r, " d  ✓ merged"),
            "{w}x{h}"
        );
    });
}

#[test]
fn the_chat_context_holds_the_whole_wait_text() {
    let wait: Vec<String> = (0..60).map(|i| format!("word{i}")).collect();
    let mut p = fork_join(["running", "planned", "planned", "planned"]);
    p.tasks[0].waits_on = Some(wait.join(" "));
    let app = opened(p);
    let ctx = app.context();
    let words: Vec<&str> = ctx.split_whitespace().collect();
    for w in &wait {
        assert!(words.contains(&w.as_str()), "{w} missing from {ctx}");
    }
}

#[test]
fn t_traces_the_selected_task_and_a_second_t_turns_it_off() {
    at_sizes(|w, h| {
        let mut app = opened(fork_join(["merged", "running", "planned", "planned"]));
        // On a: nothing is other branch; t on the review does nothing.
        press(&mut app, 'j');
        assert_eq!(selected(&app), task_item("b"));
        press(&mut app, 't');
        let r = rows(&app, w, h);
        let c = row_of(&r, " c  · planned");
        assert!(r[c].contains("other branch"), "{w}x{h}");
        assert!(r.iter().any(|l| l.contains("upstream 1 · downstream 1")));
        let b = buffer(&app, w, h);
        let x = col(&r[c], "other branch") as u16;
        assert!(b[(x, c as u16)].modifier.contains(Modifier::DIM));
        // Moving down traces the new task.
        press(&mut app, 'j');
        let r = rows(&app, w, h);
        assert!(
            r[row_of(&r, " c  · planned")].contains("selected"),
            "{w}x{h}"
        );
        assert!(r[row_of(&r, " b  ▶ running")].contains("other branch"));
        // Off the tasks, rows are drawn as usual.
        for _ in 0..2 {
            press(&mut app, 'j');
        }
        let r = rows(&app, w, h);
        assert!(r.iter().all(|l| !l.contains("other branch")), "{w}x{h}");
        press(&mut app, 'k');
        press(&mut app, 'k');
        press(&mut app, 't');
        let r = rows(&app, w, h);
        assert!(r.iter().all(|l| !l.contains("other branch")), "{w}x{h}");
        assert!(r.iter().all(|l| !l.contains("downstream")), "{w}x{h}");
    });
}

#[test]
fn t_does_nothing_off_a_task() {
    let mut app = opened(fork_join(["merged"; 4]));
    for _ in 0..4 {
        press(&mut app, 'j');
    }
    assert!(matches!(selected(&app), Some(Item::Plan(_))));
    press(&mut app, 't');
    assert!(!app.stack.last().unwrap().trace);
}

#[test]
fn a_refresh_keeps_every_key_and_mark_and_the_selection() {
    // The place of each key and of the mark before it.
    fn places(r: &[String]) -> Vec<(usize, usize, usize)> {
        ["a", "b", "c", "d"]
            .iter()
            .map(|k| {
                let y = row_of(r, &format!(" {k}  "));
                let key = col(&r[y], &format!(" {k}  "));
                let mark = r[y]
                    .chars()
                    .take(key)
                    .position(|c| "✓▶✗◆·".contains(c))
                    .expect("a mark in the lane area");
                (y, key, mark)
            })
            .collect()
    }
    at_sizes(|w, h| {
        let mut app = opened(fork_join(["merged", "running", "planned", "planned"]));
        press(&mut app, 'j');
        press(&mut app, 't');
        let before = places(&rows(&app, w, h));
        let q = Queue {
            plans: vec![fork_join(["merged", "merged", "running", "stalled"])],
            ..Queue::default()
        };
        app.set_queue(q);
        let r = rows(&app, w, h);
        assert_eq!(places(&r), before, "{w}x{h}");
        assert_eq!(selected(&app), task_item("b"), "{w}x{h}");
        assert!(
            r[row_of(&r, " b  ✓ merged")].trim_start().starts_with("> "),
            "{w}x{h}"
        );
    });
}

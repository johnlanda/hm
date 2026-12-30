//! The Belay frame, drawn into a buffer. No terminal, no process and no
//! repository is used.

use hm::queue::Queue;
use hm::tui::{App, Effect, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Run `check` at 80x24, 110x32 and 140x40.
pub fn at_sizes(check: impl Fn(u16, u16)) {
    for (w, h) in [(80, 24), (110, 32), (140, 40)] {
        check(w, h);
    }
}

fn belay_app() -> App {
    let mut app = App::new("payments-api");
    app.set_queue(Queue::default());
    app
}

fn buffer(app: &App, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| view::draw(f, app)).unwrap();
    terminal.backend().buffer().clone()
}

fn rows(app: &App, width: u16, height: u16) -> Vec<String> {
    let b = buffer(app, width, height);
    (0..height)
        .map(|y| (0..width).map(|x| b[(x, y)].symbol()).collect())
        .collect()
}

fn col(row: &str, needle: &str) -> Option<usize> {
    row.find(needle).map(|i| row[..i].chars().count())
}

fn press(app: &mut App, code: KeyCode) -> Option<Effect> {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
}

#[test]
fn wide_chat_text_is_not_lost_in_the_overlay() {
    use hm::tui::ChatLine;
    let text = "中文字符".repeat(40);
    at_sizes(|w, h| {
        let mut app = belay_app();
        app.chat.push(ChatLine::Claude(text.clone()));
        app.chat.push(ChatLine::You(text.clone()));
        press(&mut app, KeyCode::Char('i'));
        let seen: usize = rows(&app, w, h)
            .iter()
            .map(|r| r.matches('字').count())
            .sum();
        assert_eq!(seen, 80, "{w}x{h}");
    });
}

#[test]
fn the_breadcrumb_and_the_state_sit_inside_the_padding() {
    at_sizes(|w, h| {
        let pad = if w >= 110 { 2 } else { 1 };
        let rows = rows(&belay_app(), w, h);
        assert_eq!(col(&rows[0], "BELAY payments-api › Dispatch"), Some(pad));
        assert_eq!(rows[0].trim_end().chars().count(), w as usize - pad);
        assert!(rows[0].trim_end().ends_with("no supervisor"));
        assert!(rows[h as usize - 1].starts_with(&format!("{}j/k move", " ".repeat(pad))));
        assert!(rows[h as usize - 1].contains("r refresh"));
    });
}

#[test]
fn belay_draws_none_of_the_classic_panes() {
    at_sizes(|w, h| {
        for app in [belay_app(), App::new("r")] {
            let all = rows(&app, w, h).join("\n");
            for word in ["CHAT · CLAUDE", "QUEUE", "EVIDENCE"] {
                assert!(!all.contains(word), "{word} at {w}x{h}");
            }
        }
    });
}

#[test]
fn the_body_says_so_until_the_queue_is_read() {
    at_sizes(|w, h| {
        let all = rows(&App::new("r"), w, h).join("\n");
        assert!(all.contains("Reading the queue"), "{w}x{h}");
        let read = rows(&belay_app(), w, h).join("\n");
        assert!(!read.contains("Reading the queue"), "{w}x{h}");
    });
}

#[test]
fn a_notice_takes_the_row_above_the_shortcuts() {
    let mut app = belay_app();
    app.notice = Some("Refreshed".into());
    at_sizes(|w, h| {
        let rows = rows(&app, w, h);
        assert!(rows[h as usize - 2].contains("Refreshed"));
        assert!(rows[h as usize - 1].contains("r refresh"));
    });
}

#[test]
fn the_shortcut_row_is_cut_at_the_right_edge() {
    let narrow = rows(&belay_app(), 40, 10);
    assert_eq!(narrow[9].chars().count(), 40);
    assert!(!narrow[9].contains("q quit"));
    at_sizes(|w, h| {
        let rows = rows(&belay_app(), w, h);
        let last = &rows[h as usize - 1];
        assert_eq!(last.chars().count(), w as usize, "{w}x{h}");
        // The whole row fits inside the padding at 110 and 140, not at 80.
        assert_eq!(last.contains("q quit"), w >= 110, "{w}x{h}");
        assert!(last.contains("j/k move"), "{w}x{h}");
    });
}

#[test]
fn q_r_and_question_mark_are_the_keys_so_far() {
    let mut app = belay_app();
    assert_eq!(press(&mut app, KeyCode::Char('r')), Some(Effect::Refresh));
    assert_eq!(press(&mut app, KeyCode::Char('?')), None);
    at_sizes(|w, h| {
        let all = rows(&app, w, h).join("\n");
        assert!(all.contains("ctrl-x"), "{w}x{h}");
        assert!(all.contains("interrupt claude"), "{w}x{h}");
        assert!(
            all.contains("approve the shown plan, by typing its id"),
            "{w}x{h}"
        );
    });
    // Any key closes the overlay, and it is not also acted on.
    assert_eq!(press(&mut app, KeyCode::Char('q')), None);
    assert!(!app.help);
    assert_eq!(press(&mut app, KeyCode::Char('q')), Some(Effect::Quit));
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(app.on_key(ctrl_c), Some(Effect::Quit));
}

#[test]
fn the_classic_layout_is_still_drawn_behind_the_switch() {
    at_sizes(|w, h| {
        let mut app = belay_app();
        app.classic = true;
        let rows = rows(&app, w, h).join("\n");
        assert!(rows.contains("QUEUE"));
        assert!(rows.contains("CHAT · CLAUDE") || w >= 110 || rows.contains("EVIDENCE"));
        if w >= 110 {
            assert!(rows.contains("CHAT · CLAUDE") && rows.contains("EVIDENCE"));
        } else {
            assert!(rows.contains("CHAT · CLAUDE") && !rows.contains("EVIDENCE"));
        }
    });
}

#[test]
fn the_launch_screen_is_the_same_in_both_layouts() {
    at_sizes(|w, h| {
        let mut belay = App::new("payments-api");
        belay.launch = Some(0.4);
        let mut classic = App::new("payments-api");
        classic.classic = true;
        classic.launch = Some(0.4);
        assert_eq!(buffer(&belay, w, h), buffer(&classic, w, h));
    });
}

#[test]
fn a_long_repository_name_gives_way_to_the_supervisor_state() {
    at_sizes(|w, h| {
        let name = format!("{}日本語", "a-repository-name-".repeat(8));
        let mut app = App::new(name);
        let mut queue = Queue::default();
        queue.supervisor = Some(hm::queue::SupervisorInfo {
            scope: "repository",
            plan: None,
            watch: false,
            pid: 1,
            stale: true,
        });
        app.set_queue(queue);
        let row = rows(&app, w, h).remove(0);
        assert!(row.trim_end().ends_with("! supervisor runs an older build"));
        assert!(row.contains('…') && row.contains("› Dispatch"));
    });
}

// ---- Dispatch ----

use hm::queue::{Approval, Need, QueuedPlan, QueuedTask};
use hm::tui::dispatch::Item;
use ratatui::style::Modifier;

fn task(key: &str, state: &str) -> QueuedTask {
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
        needs: Vec::new(),
        attempt: None,
        starts_used: 0,
        starts_allowed: None,
        cleanup: Vec::new(),
        actions: Vec::new(),
        proposal: None,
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
        goal_first_line: Some(format!("The goal of {id}")),
        ready: Vec::new(),
        open_attempt: false,
        acceptance: None,
        finish: None,
        unrun: false,
        checking: false,
    }
}

fn need(kind: &'static str, plan: &str, key: Option<&str>) -> Need {
    Need {
        id: format!("{kind}:{plan}"),
        kind,
        text: String::new(),
        plan: plan.into(),
        key: key.map(Into::into),
        thread: None,
        actions: Vec::new(),
        run_dir: None,
        abandon: None,
        proposal: None,
        halted: None,
        pr_url: None,
    }
}

fn run(id: &str) -> hm::plan_run::Listed {
    hm::plan_run::Listed {
        id: id.into(),
        goal_first_line: format!("planning goal {id}"),
        goal: String::new(),
        started_at: 0,
        state: hm::plan_run::State::Running,
        dismissed: false,
        dir: Default::default(),
    }
}

fn finished(id: &str) -> QueuedPlan {
    let mut p = plan(id, vec![task("a", "merged")]);
    p.finished = true;
    p
}

fn synthetic() -> Queue {
    Queue {
        plans: vec![
            plan("p1", vec![task("a", "needs_person")]),
            finished("p2"),
            plan("p3", vec![task("b", "running"), task("c", "planned")]),
            plan("p4", vec![task("d", "planned")]),
            finished("p5"),
        ],
        needs_you: vec![
            need("needs_person", "p1", Some("a")),
            need("acceptance_gaps", "p2", None),
        ],
        planning: vec![run("run-1-1")],
        ..Queue::default()
    }
}

fn app_with(q: Queue) -> App {
    let mut app = App::new("r");
    app.set_queue(q);
    app
}

fn selected(app: &App) -> Option<Item> {
    app.stack[0].selected.clone()
}

fn plan_item(id: &str) -> Option<Item> {
    Some(Item::Plan(id.into()))
}

fn waiting_plans(ids: &[&str]) -> Queue {
    Queue {
        plans: ids
            .iter()
            .map(|id| plan(id, vec![task("a", "planned")]))
            .collect(),
        ..Queue::default()
    }
}

#[test]
fn dispatch_groups_the_plans_in_order() {
    at_sizes(|w, h| {
        let all = rows(&app_with(synthetic()), w, h).join("\n");
        let at = |s: &str| all.find(s).unwrap_or_else(|| panic!("{s} at {w}x{h}"));
        assert!(
            at("Needs you · 2") < at("In progress · 1")
                && at("In progress · 1") < at("Waiting · 1")
                && at("Waiting · 1") < at("Planning · 1")
        );
        assert!(!all.contains("p5"));
        let rows = rows(&app_with(synthetic()), w, h);
        let row = |id: &str| rows.iter().find(|r| r.contains(id)).unwrap().clone();
        assert!(row("p2  ").contains('✓'), "{w}x{h}");
        assert!(row("p3  ").contains('▶'), "{w}x{h}");
        assert!(row("p4  ").contains('·'), "{w}x{h}");
        assert!(all.contains("p1  a needs you") && all.contains("p2  acceptance gaps"));
        assert!(all.contains("p3  b running  0/2") && all.contains("p4  approved"));
        assert!(all.contains("planner running  planning goal run-1-1"));
    });
}

#[test]
fn a_long_row_keeps_its_reason_and_ends_in_one_ellipsis() {
    at_sizes(|w, h| {
        let key = "k".repeat(32);
        let mut q = Queue::default();
        let mut p = plan("p3", vec![task(&key, "running")]);
        p.goal_first_line = Some("a very long goal ".repeat(12));
        q.plans = vec![p];
        let rows = rows(&app_with(q), w, h);
        let row = rows.iter().find(|r| r.contains("p3")).unwrap();
        let pad = if w >= 110 { 2 } else { 1 };
        assert!(row.contains(&format!("p3  {key} running  0/1 ▶  a very long")));
        assert_eq!(row.matches('…').count(), 1);
        assert!(row.trim_end().chars().count() <= w as usize - pad);
    });
}

/// The p3 row read from the cells of the body, each wide character counted
/// once: its text and the padding used.
fn body_row_text(goal: String, w: u16, h: u16) -> (String, u16) {
    let mut p = plan("p3", vec![task("a", "running")]);
    p.goal_first_line = Some(goal);
    let b = buffer(
        &app_with(Queue {
            plans: vec![p],
            ..Queue::default()
        }),
        w,
        h,
    );
    let pad = if w >= 110 { 2 } else { 1 };
    for y in 0..h {
        let (mut s, mut skip) = (String::new(), 0);
        for x in pad..w - pad {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let sym = b[(x, y)].symbol();
            s.push_str(sym);
            skip = ratatui::text::Span::raw(sym).width().max(1) - 1;
        }
        if s.contains("p3") {
            return (s, pad);
        }
    }
    panic!("no p3 row at {w}x{h}");
}

#[test]
fn a_wide_goal_is_cut_in_cells_and_ends_in_one_ellipsis() {
    at_sizes(|w, h| {
        let (row, pad) = body_row_text("中文字符".repeat(30), w, h);
        assert_eq!(row.matches('…').count(), 1, "{w}x{h}");
        assert!(row.trim_end().ends_with('…'), "{w}x{h}: {row}");
        let cells = ratatui::text::Span::raw(row.trim_end()).width();
        assert!(cells <= (w - 2 * pad) as usize, "{w}x{h}: {cells}");
        assert!(row.contains('中'), "{w}x{h}");
    });
}

#[test]
fn a_wide_goal_that_fits_is_shown_whole() {
    at_sizes(|w, h| {
        let (row, _) = body_row_text("中文".into(), w, h);
        assert!(row.contains("中文") && !row.contains('…'), "{w}x{h}");
    });
}

#[test]
fn a_goal_that_fits_keeps_its_own_ellipsis() {
    at_sizes(|w, h| {
        let mut q = Queue::default();
        let mut p = plan("p3", vec![task("a", "running")]);
        p.goal_first_line = Some("Add a More… menu".into());
        q.plans = vec![p];
        let rows = rows(&app_with(q), w, h);
        let row = rows.iter().find(|r| r.contains("p3")).unwrap();
        assert!(row.contains("Add a More… menu"), "{w}x{h}");
    });
}

#[test]
fn a_goal_that_is_cut_has_only_the_cuts_ellipsis() {
    at_sizes(|w, h| {
        let mut q = Queue::default();
        let mut p = plan("p3", vec![task("a", "running")]);
        p.goal_first_line = Some("More… ".repeat(30));
        q.plans = vec![p];
        let rows = rows(&app_with(q), w, h);
        let row = rows.iter().find(|r| r.contains("p3")).unwrap();
        assert_eq!(row.matches('…').count(), 1, "{w}x{h}");
    });
}

#[test]
fn a_narrow_body_cuts_the_marks_whole_then_the_goal_then_the_reason() {
    use hm::tui::dispatch::{Mark, PlanRow, fit};
    let row = |reason: &str| PlanRow {
        id: "p1".into(),
        goal: "goal of the plan, quite long".into(),
        marks: vec![Mark::Merged; 5],
        merged: 5,
        total: 5,
        reason: reason.into(),
    };
    let f = fit(&row("a running"), 38);
    assert!(!f.marks && f.goal.is_some());
    assert!(fit(&row("a running"), 60).marks);
    // Id, reason and count take 2 + 2 + 2 + 9 + 2 + 3 = 20 cells of 22.
    let f = fit(&row("a running"), 22);
    assert!(f.goal.is_none() && f.reason == "a running");
    let f = fit(&row("a running"), 12);
    assert!(f.reason.ends_with('…') && f.goal.is_none() && f.reason.chars().count() < 9);
}

#[test]
fn thirty_tasks_show_thirty_marks() {
    let tasks = (0..30)
        .map(|i| task(&format!("t{i}"), if i < 10 { "merged" } else { "planned" }))
        .collect();
    let q = Queue {
        plans: vec![plan("p1", tasks)],
        ..Queue::default()
    };
    let app = app_with(q);
    at_sizes(|w, h| {
        let rows = rows(&app, w, h);
        let row = rows.iter().find(|r| r.contains("p1")).unwrap();
        let marks = row.chars().filter(|c| "✓·".contains(*c)).count();
        // Where the marks do not all fit, none is drawn.
        assert!(marks == 30 || marks == 0, "{marks} marks at {w}x{h}");
        if w == 140 {
            assert_eq!(marks, 30);
        }
    });
}

#[test]
fn g_and_capital_g_select_the_first_and_last_item() {
    let mut app = app_with(synthetic());
    assert_eq!(selected(&app), plan_item("p1"));
    press(&mut app, KeyCode::Char('G'));
    assert_eq!(selected(&app), Some(Item::Planning("run-1-1".into())));
    press(&mut app, KeyCode::Char('k'));
    assert_eq!(selected(&app), plan_item("p4"));
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Char('g'));
    assert_eq!(selected(&app), plan_item("p1"));
    press(&mut app, KeyCode::Down);
    assert_eq!(selected(&app), plan_item("p2"));
}

#[test]
fn the_selected_row_is_in_reverse_video() {
    at_sizes(|w, h| {
        let app = app_with(synthetic());
        let b = buffer(&app, w, h);
        let pad = if w >= 110 { 2 } else { 1 };
        let y = rows(&app, w, h)
            .iter()
            .position(|r| r.contains("> p1"))
            .unwrap() as u16;
        assert!(b[(pad, y)].modifier.contains(Modifier::REVERSED));
        assert!(b[(w - pad - 1, y)].modifier.contains(Modifier::REVERSED));
        assert!(!b[(pad, y + 1)].modifier.contains(Modifier::REVERSED));
    });
}

#[test]
fn a_refresh_removing_the_selection_and_two_after_it_selects_the_one_before() {
    let mut q = waiting_plans(&["p1", "p2", "p3", "p4", "p5"]);
    let mut app = app_with(q.clone());
    press(&mut app, KeyCode::Char('j'));
    assert_eq!(selected(&app), plan_item("p2"));
    q.plans.drain(1..4);
    app.set_queue(q);
    assert_eq!(selected(&app), plan_item("p1"));
    assert_eq!(app.notice.as_deref(), Some("p2 is no longer on Dispatch"));
}

#[test]
fn a_refresh_removing_the_selected_plan_selects_the_next_one() {
    at_sizes(|w, h| {
        let mut q = waiting_plans(&["p1", "p2", "p3"]);
        let mut app = app_with(q.clone());
        press(&mut app, KeyCode::Char('j'));
        q.plans.remove(1);
        app.set_queue(q);
        assert_eq!(selected(&app), plan_item("p3"));
        let all = rows(&app, w, h).join("\n");
        assert!(all.contains("p2 is no longer on Dispatch"));
    });
}

#[test]
fn a_refresh_moving_the_selection_between_groups_keeps_it_and_the_draft() {
    use hm::tui::Mode;
    let mut q = waiting_plans(&["p1", "p2"]);
    let mut app = app_with(q.clone());
    press(&mut app, KeyCode::Char('j'));
    app.stack[0].scroll = 3;
    app.input = "a draft".into();
    app.mode = Mode::Write;
    q.plans[1].tasks[0].state = "running".into();
    app.set_queue(q);
    assert_eq!(selected(&app), plan_item("p2"));
    assert_eq!(app.stack[0].scroll, 3);
    // The viewport is the stored one: line 3 is the first body line drawn.
    at_sizes(|w, h| assert!(rows(&app, w, h)[1].contains("Waiting · 1"), "{w}x{h}"));
    assert_eq!((app.input.as_str(), &app.mode), ("a draft", &Mode::Write));
    assert_eq!(app.notice, None);
}

#[test]
fn the_scroll_follows_the_selection_only_as_far_as_needed() {
    at_sizes(|w, h| {
        let ids: Vec<String> = (0..60).map(|i| format!("p{i:02}")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut app = app_with(waiting_plans(&ids));
        let _ = rows(&app, w, h); // the first draw learns the body height
        for _ in 0..50 {
            press(&mut app, KeyCode::Char('j'));
        }
        let body = app.body_height.get();
        assert!(body > 0 && body < 53, "{w}x{h}");
        let scroll = app.stack[0].scroll;
        // Three headings come first, then the rows: row 50 is on line 53.
        assert_eq!(scroll, 53 + 1 - body);
        assert!(rows(&app, w, h).join("\n").contains("> p50"));
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.stack[0].scroll, scroll);
    });
}

// ---- Plan detail ----

use hm::tui::{Mode, Screen, Shown};

fn top_selected(app: &App) -> Option<Item> {
    app.stack.last().unwrap().selected.clone()
}

fn task_item(plan: &str, key: &str) -> Option<Item> {
    Some(Item::Task {
        plan: plan.into(),
        key: key.into(),
    })
}

fn need_item(plan: &str, id: &str) -> Option<Item> {
    Some(Item::Need {
        plan: plan.into(),
        id: id.into(),
    })
}

/// Press `g`, then `j` until `item` is selected on the screen on top.
fn go_to(app: &mut App, item: Option<Item>) {
    press(app, KeyCode::Char('g'));
    for _ in 0..20 {
        if top_selected(app) == item {
            return;
        }
        press(app, KeyCode::Char('j'));
    }
    panic!("{item:?} is not reachable");
}

fn open(app: &mut App, id: &str) {
    go_to(app, plan_item(id));
    assert_eq!(press(app, KeyCode::Enter), None);
}

/// A plan with a review folder, two tasks with a run folder and three
/// entries that need the person.
fn detail_queue() -> Queue {
    let mut p = plan("p1", vec![task("a", "needs_person"), task("b", "planned")]);
    p.review_dir = Some("/runs/review".into());
    p.tasks[0].run_dir = Some("/runs/a".into());
    p.tasks[1].run_dir = Some("/runs/b".into());
    let mut n1 = need("needs_person", "p1", Some("a"));
    n1.id = "n1".into();
    n1.text = "Decide the schema".into();
    let mut n2 = need("blocked", "p1", Some("b"));
    n2.id = "n2".into();
    n2.text = "Waiting on a key".into();
    let mut n3 = need("cleanup", "p1", None);
    n3.id = "n3".into();
    n3.text = "Clean the thread".into();
    n3.run_dir = Some("/runs/clean".into());
    n3.actions = vec!["clean"];
    Queue {
        plans: vec![p],
        needs_you: vec![n1, n2, n3],
        ..Queue::default()
    }
}

#[test]
fn esc_returns_to_the_same_selection_and_scroll() {
    at_sizes(|w, h| {
        let ids: Vec<String> = (0..60).map(|i| format!("p{i:02}")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut app = app_with(waiting_plans(&ids));
        let _ = rows(&app, w, h);
        for _ in 0..40 {
            press(&mut app, KeyCode::Char('j'));
        }
        let (item, scroll) = (selected(&app), app.stack[0].scroll);
        assert!(scroll > 0);
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.stack.len(), 2);
        assert_eq!(app.stack[1].screen, Screen::Plan("p40".into()));
        assert_eq!(top_selected(&app), task_item("p40", "a"));
        let _ = rows(&app, w, h);
        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert_eq!(app.stack.len(), 1);
        assert_eq!((selected(&app), app.stack[0].scroll), (item, scroll));
        let b = buffer(&app, w, h);
        let y = rows(&app, w, h)
            .iter()
            .position(|r| r.contains("> p40"))
            .unwrap() as u16;
        let pad = if w >= 110 { 2 } else { 1 };
        assert!(b[(pad, y)].modifier.contains(Modifier::REVERSED), "{w}x{h}");
        // Esc on Dispatch does nothing.
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.stack.len(), 1);
    });
}

#[test]
fn a_plan_detail_shows_its_tasks_its_needs_and_the_way_back() {
    at_sizes(|w, h| {
        let mut app = app_with(detail_queue());
        open(&mut app, "p1");
        let rows = rows(&app, w, h);
        let all = rows.join("\n");
        assert!(rows[0].contains("› Dispatch › p1"), "{w}x{h}");
        assert!(
            all.contains("> ✗ ") && all.contains(" a  ✗ needs_person"),
            "{w}x{h}"
        );
        assert!(all.contains(" b  · planned"), "{w}x{h}");
        assert!(all.contains("plan review"), "{w}x{h}");
        assert!(all.contains("Decide the schema") && all.contains("Waiting on a key"));
        assert!(all.contains("Applies now, from the command line: clean"));
        let sel = rows.iter().position(|r| r.contains("> ✗ ")).unwrap() as u16;
        let pad = if w >= 110 { 2 } else { 1 };
        assert!(
            buffer(&app, w, h)[(pad, sel)]
                .modifier
                .contains(Modifier::REVERSED)
        );
    });
}

#[test]
fn a_planning_detail_shows_the_run() {
    at_sizes(|w, h| {
        let mut app = app_with(synthetic());
        press(&mut app, KeyCode::Char('G'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.stack[1].screen, Screen::Planning("run-1-1".into()));
        let all = rows(&app, w, h).join("\n");
        assert!(all.contains("› Dispatch › run-1-1") && all.contains("PLANNER RUNNING"));
        // Nothing to read here.
        assert_eq!(press(&mut app, KeyCode::Enter), None);
    });
}

#[test]
fn the_selection_runs_over_tasks_then_review_then_needs() {
    let mut app = app_with(detail_queue());
    open(&mut app, "p1");
    let mut seen = vec![top_selected(&app)];
    for _ in 0..6 {
        press(&mut app, KeyCode::Char('j'));
        seen.push(top_selected(&app));
    }
    assert_eq!(
        seen,
        vec![
            task_item("p1", "a"),
            task_item("p1", "b"),
            plan_item("p1"),
            need_item("p1", "n1"),
            need_item("p1", "n2"),
            need_item("p1", "n3"),
            need_item("p1", "n3"),
        ]
    );
}

#[test]
fn enter_asks_for_the_folder_the_classic_reads() {
    let mut app = app_with(detail_queue());
    open(&mut app, "p1");
    let dir = |app: &App| app.peek_dir().map(|d| d.display().to_string());
    assert_eq!(press(&mut app, KeyCode::Enter), Some(Effect::LoadDetail));
    assert_eq!(dir(&app).as_deref(), Some("/runs/a"));
    press(&mut app, KeyCode::Esc);
    go_to(&mut app, plan_item("p1"));
    assert_eq!(press(&mut app, KeyCode::Enter), Some(Effect::LoadDetail));
    assert_eq!(dir(&app).as_deref(), Some("/runs/review"));
    press(&mut app, KeyCode::Esc);
    // A need without a folder of its own takes the folder of its task.
    go_to(&mut app, need_item("p1", "n2"));
    assert_eq!(dir(&app).as_deref(), Some("/runs/b"));
    go_to(&mut app, need_item("p1", "n3"));
    assert_eq!(dir(&app).as_deref(), Some("/runs/clean"));
    assert_eq!(press(&mut app, KeyCode::Enter), Some(Effect::LoadDetail));
}

#[test]
fn every_need_without_a_folder_can_be_selected() {
    let mut q = detail_queue();
    q.plans[0].review_dir = None;
    q.plans[0].tasks[1].run_dir = None;
    q.needs_you[0].key = None;
    let mut app = app_with(q);
    open(&mut app, "p1");
    for id in ["n1", "n2", "n3"] {
        go_to(&mut app, need_item("p1", id));
    }
    assert_eq!(app.peek_dir().unwrap().display().to_string(), "/runs/clean");
    go_to(&mut app, need_item("p1", "n1"));
    assert_eq!(app.peek_dir(), None);
}

fn ok_read(text: &str) -> Result<(String, String), String> {
    Ok(("transcript".into(), text.into()))
}

#[test]
fn the_read_shows_reading_then_the_text_and_esc_drops_it() {
    at_sizes(|w, h| {
        let mut app = app_with(detail_queue());
        open(&mut app, "p1");
        press(&mut app, KeyCode::Enter);
        let seq = app.read_seq;
        assert!(rows(&app, w, h).join("\n").contains("reading…"));
        // Keys continue while it reads.
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(top_selected(&app), task_item("p1", "b"));
        app.on_read(seq, ok_read("the transcript text"));
        let all = rows(&app, w, h).join("\n");
        assert!(all.contains("the transcript text") && !all.contains("TASKS"));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.stack.len(), 2);
        assert!(rows(&app, w, h).join("\n").contains("TASKS"));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.stack.len(), 1);
    });
}

#[test]
fn a_late_reply_to_an_old_or_cancelled_request_is_dropped() {
    let mut app = app_with(detail_queue());
    open(&mut app, "p1");
    press(&mut app, KeyCode::Enter);
    let first = app.read_seq;
    press(&mut app, KeyCode::Enter);
    app.on_read(first, ok_read("old"));
    assert_eq!(app.detail, None);
    assert!(app.reading.is_some());
    // Esc while reading cancels it and does not leave the plan.
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.stack.len(), 2);
    app.on_read(app.read_seq, ok_read("cancelled"));
    assert_eq!(app.detail, None);
    // A reply after leaving is dropped too.
    press(&mut app, KeyCode::Enter);
    let seq = app.read_seq;
    app.stack.pop();
    app.on_read(seq, ok_read("elsewhere"));
    assert_eq!(app.detail, None);
}

#[test]
fn a_failed_read_keeps_the_plan_lines() {
    at_sizes(|w, h| {
        let mut app = app_with(detail_queue());
        open(&mut app, "p1");
        press(&mut app, KeyCode::Enter);
        app.on_read(app.read_seq, Err("no such folder".into()));
        let all = rows(&app, w, h).join("\n");
        assert!(
            all.contains("no such folder") && all.contains("TASKS"),
            "{w}x{h}"
        );
    });
}

fn shown() -> Shown {
    Shown {
        plan: "p1".into(),
        plan_hash: "a".into(),
        config_hash: "b".into(),
        destination_hash: "c".into(),
    }
}

#[test]
fn a_asks_for_the_preview_first_and_then_for_the_plan_id() {
    at_sizes(|w, h| {
        let mut q = detail_queue();
        q.plans[0].actions = vec!["approve"];
        let mut app = app_with(q);
        open(&mut app, "p1");
        assert!(rows(&app, w, h).last().unwrap().contains("[A] approve"));
        press(&mut app, KeyCode::Char('A'));
        let notice = app.notice.clone().unwrap();
        assert!(notice.starts_with("Read what approving p1"));
        assert_eq!(app.mode, Mode::Normal);
        app.shown = Some(shown());
        press(&mut app, KeyCode::Char('A'));
        assert!(matches!(app.mode, Mode::Confirm { .. }));
        assert!(
            rows(&app, w, h)
                .last()
                .unwrap()
                .contains("Type p1 to approve")
        );
        for c in "p2".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Char('1'));
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Effect::Approve(shown()))
        );
        assert_eq!(app.mode, Mode::Normal);
    });
}

#[test]
fn a_plan_without_the_approve_action_has_no_approve_key() {
    at_sizes(|w, h| {
        let mut app = app_with(detail_queue());
        open(&mut app, "p1");
        assert!(!rows(&app, w, h).last().unwrap().contains("[A]"));
        press(&mut app, KeyCode::Char('A'));
        assert_eq!(
            app.notice.as_deref(),
            Some("The selected entry has no plan to approve.")
        );
    });
}

#[test]
fn on_an_approvable_plan_only_a_task_asks_for_the_preview() {
    let mut q = detail_queue();
    q.plans[0].actions = vec!["approve"];
    let mut app = app_with(q);
    open(&mut app, "p1");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.reading.as_ref().unwrap().plan.as_deref(), Some("p1"));
    press(&mut app, KeyCode::Esc);
    go_to(&mut app, plan_item("p1"));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.reading.as_ref().unwrap().plan, None);
    press(&mut app, KeyCode::Esc);
    go_to(&mut app, need_item("p1", "n3"));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.reading.as_ref().unwrap().plan, None);
}

#[test]
fn a_plan_leaving_the_queue_drops_its_read_and_its_text() {
    at_sizes(|w, h| {
        let mut app = app_with(detail_queue());
        open(&mut app, "p1");
        press(&mut app, KeyCode::Enter);
        let seq = app.read_seq;
        app.set_queue(Queue::default());
        assert!(
            rows(&app, w, h)
                .join("\n")
                .contains("p1 is no longer in the queue.")
        );
        app.on_read(seq, ok_read("late"));
        assert_eq!(app.detail, None);
        let mut app = app_with(detail_queue());
        open(&mut app, "p1");
        press(&mut app, KeyCode::Enter);
        app.on_read(app.read_seq, ok_read("text"));
        app.set_queue(Queue::default());
        assert!(
            rows(&app, w, h)
                .join("\n")
                .contains("p1 is no longer in the queue.")
        );
    });
}

#[test]
fn esc_closes_the_keys_overlay_and_keeps_the_stack() {
    let mut app = app_with(detail_queue());
    open(&mut app, "p1");
    press(&mut app, KeyCode::Char('?'));
    assert!(app.help);
    press(&mut app, KeyCode::Esc);
    assert!(!app.help);
    assert_eq!(app.stack.len(), 2);
}

#[test]
fn a_refresh_removing_the_selected_need_selects_the_nearest_line() {
    at_sizes(|w, h| {
        let mut q = detail_queue();
        let mut app = app_with(q.clone());
        open(&mut app, "p1");
        go_to(&mut app, need_item("p1", "n2"));
        q.needs_you.remove(1);
        app.set_queue(q.clone());
        assert_eq!(top_selected(&app), need_item("p1", "n3"));
        let say = "an entry of p1 is no longer listed";
        assert_eq!(app.notice.as_deref(), Some(say));
        assert!(rows(&app, w, h).join("\n").contains(say));
        go_to(&mut app, task_item("p1", "b"));
        q.plans[0].tasks.remove(1);
        app.set_queue(q);
        // The plan review line follows the removed task.
        assert_eq!(top_selected(&app), plan_item("p1"));
        assert_eq!(app.notice.as_deref(), Some("b of p1 is no longer listed"));
    });
}

#[test]
fn a_plan_that_leaves_the_queue_stays_on_the_stack_with_its_say() {
    at_sizes(|w, h| {
        let mut app = app_with(detail_queue());
        open(&mut app, "p1");
        app.set_queue(Queue::default());
        assert_eq!(app.stack.len(), 2);
        let all = rows(&app, w, h).join("\n");
        assert!(all.contains("p1 is no longer in the queue."));
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.stack.len(), 1);
    });
}

#[test]
fn j_k_and_page_keys_scroll_the_text_of_a_detail() {
    at_sizes(|w, h| {
        let mut q = detail_queue();
        q.needs_you[0].text = "word ".repeat(400);
        let mut app = app_with(q);
        open(&mut app, "p1");
        let _ = rows(&app, w, h);
        press(&mut app, KeyCode::Char('J'));
        assert_eq!(app.stack[1].scroll, 1);
        press(&mut app, KeyCode::PageDown);
        assert!(app.stack[1].scroll > 1);
        press(&mut app, KeyCode::PageUp);
        press(&mut app, KeyCode::Char('K'));
        press(&mut app, KeyCode::Char('K'));
        assert_eq!(app.stack[1].scroll, 0);
    });
}

#[test]
fn the_context_is_the_screen_on_top() {
    let mut app = app_with(detail_queue());
    open(&mut app, "p1");
    assert!(app.context().contains("Decide the schema"));
    assert!(app.selected_plan().is_some());
}

fn ctrl(app: &mut App, c: char) -> Option<Effect> {
    app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

fn type_in(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn shows(app: &App, w: u16, h: u16, s: &str) -> bool {
    rows(app, w, h).iter().any(|r| r.contains(s))
}

#[test]
fn the_draft_is_kept_when_the_overlay_is_closed_and_shown_when_it_is_opened() {
    at_sizes(|w, h| {
        let mut app = belay_app();
        press(&mut app, KeyCode::Char('i'));
        type_in(&mut app, "hello");
        assert!(shows(&app, w, h, "CHAT · CLAUDE"));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.mode, Mode::Normal);
        assert!(!shows(&app, w, h, "CHAT · CLAUDE"));
        press(&mut app, KeyCode::Char('i'));
        assert!(shows(&app, w, h, "> hello"), "{w}x{h}");
    });
}

#[test]
fn a_reorder_leaves_the_draft_and_the_selected_plan() {
    at_sizes(|w, h| {
        let mut q = waiting_plans(&["p1", "p2"]);
        let mut app = app_with(q.clone());
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('i'));
        type_in(&mut app, "hello");
        q.plans.reverse();
        app.set_queue(q);
        assert!(shows(&app, w, h, "> hello"), "{w}x{h}");
        press(&mut app, KeyCode::Esc);
        assert_eq!(selected(&app), plan_item("p2"));
        let y = rows(&app, w, h)
            .iter()
            .position(|r| r.contains("> p2"))
            .unwrap() as u16;
        let pad = if w >= 110 { 2 } else { 1 };
        let b = buffer(&app, w, h);
        assert!(b[(pad, y)].modifier.contains(Modifier::REVERSED));
    });
}

#[test]
fn typed_keys_are_the_draft_and_enter_sends_it() {
    let mut app = belay_app();
    press(&mut app, KeyCode::Char('i'));
    type_in(&mut app, "qjh/?A");
    assert_eq!(app.input, "qjh/?A");
    assert_eq!(app.mode, Mode::Write);
    assert_eq!(ctrl(&mut app, 'a'), None);
    assert_eq!(app.input, "qjh/?A");
    app.input = "hello".into();
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Send("hello".into()))
    );
    assert!(app.chat_busy);
    // Busy: enter sends nothing.
    type_in(&mut app, "more");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
}

#[test]
fn ctrl_x_interrupts_only_while_claude_is_busy() {
    let mut app = belay_app();
    assert_eq!(ctrl(&mut app, 'x'), None);
    app.chat_busy = true;
    assert_eq!(ctrl(&mut app, 'x'), Some(Effect::Interrupt));
    press(&mut app, KeyCode::Char('i'));
    assert_eq!(ctrl(&mut app, 'x'), Some(Effect::Interrupt));
    at_sizes(|w, h| {
        let keys = "enter send  esc close, draft kept  ctrl-x interrupt";
        assert!(shows(&app, w, h, keys), "{w}x{h}");
    });
    app.chat_busy = false;
    assert_eq!(ctrl(&mut app, 'x'), None);
    at_sizes(|w, h| {
        assert!(shows(&app, w, h, "enter send  esc close, draft kept"));
        assert!(!shows(&app, w, h, "ctrl-x interrupt"));
    });
}

#[test]
fn a_long_wide_draft_shows_its_end() {
    at_sizes(|w, h| {
        let mut app = belay_app();
        press(&mut app, KeyCode::Char('i'));
        type_in(&mut app, &"字".repeat(100));
        type_in(&mut app, "END");
        assert!(shows(&app, w, h, "END"), "{w}x{h}");
    });
}

#[test]
fn page_down_works_after_the_window_grows() {
    at_sizes(|w, h| {
        let mut app = belay_app();
        for i in 0..80 {
            let line = hm::tui::ChatLine::Tool(format!("tool {i:02}"));
            app.chat.push(line);
        }
        press(&mut app, KeyCode::Char('i'));
        // An offset left over from a smaller window is above the maximum.
        app.chat_scroll = 500;
        assert!(shows(&app, w, h, "tool 00"), "{w}x{h}");
        press(&mut app, KeyCode::PageDown);
        assert!(app.chat_scroll < 80, "{w}x{h}");
        assert!(!shows(&app, w, h, "tool 00"), "{w}x{h}");
        // One page on from the first line: neither end is in view.
        assert!(!shows(&app, w, h, "tool 79"), "{w}x{h}");
    });
}

#[test]
fn page_up_and_page_down_scroll_the_chat() {
    at_sizes(|w, h| {
        let mut app = belay_app();
        for i in 0..80 {
            let line = hm::tui::ChatLine::Tool(format!("tool {i:02}"));
            app.chat.push(line);
        }
        press(&mut app, KeyCode::Char('i'));
        assert!(shows(&app, w, h, "tool 79") && !shows(&app, w, h, "tool 00"));
        for _ in 0..20 {
            press(&mut app, KeyCode::PageUp);
        }
        assert!(shows(&app, w, h, "tool 00") && !shows(&app, w, h, "tool 79"));
        for _ in 0..20 {
            press(&mut app, KeyCode::PageDown);
        }
        assert!(shows(&app, w, h, "tool 79"), "{w}x{h}");
    });
}

// ---- History ----

/// A finished plan `id` with its finish at `at` and its approval at `approved`.
fn done(id: &str, at: Option<i64>, approved: Option<i64>) -> QueuedPlan {
    let mut p = finished(id);
    p.approved_at = approved;
    p.finish = at.map(|at| hm::finish::Finish {
        kind: "owed".into(),
        at: Some(at),
        claimed_at: None,
        started_at: None,
    });
    p
}

/// Sixty finished plans p00..p59: the finish times are all different and
/// their order is not the order of the approvals.
fn sixty() -> Queue {
    let plans = (0..60)
        .map(|i| {
            let mut p = done(&format!("p{i:02}"), Some(1000 + (i * 7) % 60), Some(i));
            p.tasks.push(task("b", "cancelled"));
            p
        })
        .collect();
    Queue {
        plans,
        ..Queue::default()
    }
}

/// The id of the plan finished `rank` places from the newest.
fn by_finish(rank: usize) -> String {
    let mut ids: Vec<(i64, String)> = (0..60)
        .map(|i| (1000 + (i * 7) % 60, format!("p{i:02}")))
        .collect();
    ids.sort();
    ids.reverse();
    ids[rank].1.clone()
}

/// An app on History, drawn once so the page size is known.
fn history_app(q: Queue, w: u16, h: u16) -> App {
    let mut app = app_with(q);
    press(&mut app, KeyCode::Char('l'));
    let _ = rows(&app, w, h);
    app
}

fn page_size(app: &App) -> usize {
    app.body_height.get() - 2
}

fn paging(app: &App, w: u16, h: u16) -> String {
    let all = rows(app, w, h);
    all.iter()
        .find(|r| r.contains("rows ") || r.contains("no finished"))
        .unwrap_or_else(|| panic!("no paging line at {w}x{h}"))
        .trim()
        .to_string()
}

/// The ids of the rows drawn, from the top.
fn ids_shown(app: &App, w: u16, h: u16) -> Vec<String> {
    rows(app, w, h)
        .iter()
        .filter(|r| r.contains("The goal of") || r.contains("Zebra"))
        .filter_map(|r| r.split_whitespace().find(|t| *t != ">").map(String::from))
        .collect()
}

fn type_find(app: &mut App, text: &str) {
    press(app, KeyCode::Char('/'));
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

#[test]
fn history_lists_the_newest_finish_first_and_pages() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        let k = page_size(&app);
        assert!(k > 0 && k < 60);
        let all = rows(&app, w, h);
        assert!(all[0].contains("› History"), "{w}x{h}");
        assert!(all[1].contains("History · 60 finished"), "{w}x{h}");
        assert_eq!(paging(&app, w, h), format!("rows 1-{k} of 60"));
        let shown = ids_shown(&app, w, h);
        assert_eq!(shown.len(), k);
        assert_eq!(shown[0], by_finish(0));
        assert_eq!(shown[1], by_finish(1));
        assert!(
            all.iter()
                .any(|r| r.contains("> ") && r.contains(&shown[0]))
        );
        press(&mut app, KeyCode::PageDown);
        let last = (2 * k).min(60);
        assert_eq!(
            paging(&app, w, h),
            format!("rows {}-{last} of 60", k + 1),
            "{w}x{h}"
        );
        assert_eq!(ids_shown(&app, w, h)[0], by_finish(k));
        press(&mut app, KeyCode::PageUp);
        assert_eq!(paging(&app, w, h), format!("rows 1-{k} of 60"));
    });
}

#[test]
fn history_orders_by_finish_then_approval_then_id() {
    let q = Queue {
        plans: vec![
            done("a", None, None),
            done("b", None, Some(50)),
            done("c", Some(10), Some(99)),
            done("d", Some(10), None),
            done("e", None, Some(60)),
        ],
        ..Queue::default()
    };
    at_sizes(|w, h| {
        let mut app = history_app(q.clone(), w, h);
        assert_eq!(ids_shown(&app, w, h), ["e", "b", "d", "c", "a"]);
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(top_selected(&app), plan_item("a"));
    });
}

#[test]
fn history_rows_show_merged_of_total() {
    at_sizes(|w, h| {
        let app = history_app(sixty(), w, h);
        let first = rows(&app, w, h)
            .into_iter()
            .find(|r| r.contains(&by_finish(0)))
            .unwrap();
        assert!(first.contains("  1/2  The goal of "), "{first}");
    });
}

#[test]
fn history_with_no_plans_says_so() {
    at_sizes(|w, h| {
        let app = history_app(Queue::default(), w, h);
        assert_eq!(paging(&app, w, h), "no finished plans");
        let mut app = history_app(sixty(), w, h);
        type_find(&mut app, "zzz");
        assert_eq!(paging(&app, w, h), "no finished plan matches");
    });
}

#[test]
fn find_filters_by_id_goal_task_key_and_path() {
    at_sizes(|w, h| {
        let mut q = sixty();
        // No goal holds an id: "P3" can only match the plan id.
        for p in &mut q.plans {
            p.goal_first_line = Some("The goal of work".into());
        }
        q.plans[3].goal_first_line = Some("Rework the Zebra crossing".into());
        q.plans[4].tasks.push(task("lonely-key", "merged"));
        let mut app = history_app(q, w, h);
        type_find(&mut app, "P3");
        // p30 to p39.
        assert_eq!(paging(&app, w, h), "rows 1-10 of 10");
        let want: Vec<String> = (0..60)
            .map(by_finish)
            .filter(|id| id.starts_with("p3"))
            .collect();
        assert_eq!(ids_shown(&app, w, h), want);
        assert!(rows(&app, w, h).iter().any(|r| r.contains("find: P3")));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.mode, Mode::Normal);
        // The page keeps its top plan, so it need not start at row 1.
        assert!(paging(&app, w, h).ends_with(" of 60"));

        type_find(&mut app, "zebra");
        assert_eq!(paging(&app, w, h), "rows 1-1 of 1");
        assert_eq!(ids_shown(&app, w, h), ["p03"]);
        press(&mut app, KeyCode::Esc);

        type_find(&mut app, "LONELY");
        assert_eq!(ids_shown(&app, w, h), ["p04"]);
        assert_eq!(paging(&app, w, h), "rows 1-1 of 1");
        press(&mut app, KeyCode::Esc);

        // A path matches once it is loaded, not before.
        type_find(&mut app, "src/deep");
        assert_eq!(paging(&app, w, h), "no finished plan matches");
        app.paths
            .insert("p07".into(), vec!["hm/src/Deep/mod.rs".into()]);
        assert_eq!(ids_shown(&app, w, h), ["p07"]);
        assert_eq!(paging(&app, w, h), "rows 1-1 of 1");
    });
}

#[test]
fn enter_keeps_the_filter_and_backspace_edits_it() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        type_find(&mut app, "p5x");
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.find_history, "p5");
        assert_eq!(paging(&app, w, h), "rows 1-10 of 10");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.find_history, "p5");
        // Typed keys are text only while the input is open.
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.find_history, "p5");
        let second = ids_shown(&app, w, h)[1].clone();
        assert_eq!(top_selected(&app), Some(Item::Plan(second)));
    });
}

#[test]
fn dispatch_find_counts_the_matching_rows_in_the_headings() {
    at_sizes(|w, h| {
        let mut app = app_with(synthetic());
        type_find(&mut app, "P3");
        let all = rows(&app, w, h).join("\n");
        assert!(all.contains("In progress · 1"), "{all}");
        assert!(all.contains("Waiting · 0") && all.contains("Needs you · 0"));
        assert!(!all.contains("p4  "));
        press(&mut app, KeyCode::Esc);
        // Task key b: only p3.
        type_find(&mut app, "b");
        assert_eq!(selected(&app), plan_item("p3"));
    });
}

#[test]
fn enter_on_the_second_page_and_esc_return_to_the_same_row_and_page() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        let k = page_size(&app);
        press(&mut app, KeyCode::PageDown);
        press(&mut app, KeyCode::Char('j'));
        let sel = top_selected(&app);
        assert_eq!(sel, Some(Item::Plan(by_finish(k + 1))));
        let before = (paging(&app, w, h), ids_shown(&app, w, h));
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.stack.len(), 2);
        let crumb = rows(&app, w, h).remove(0);
        assert!(crumb.contains("History") && crumb.contains(&by_finish(k + 1)));
        press(&mut app, KeyCode::Esc);
        assert_eq!(top_selected(&app), sel);
        assert_eq!((paging(&app, w, h), ids_shown(&app, w, h)), before);
    });
}

#[test]
fn j_and_g_make_the_page_follow_the_selection() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        let k = page_size(&app);
        for _ in 0..k {
            press(&mut app, KeyCode::Char('j'));
        }
        assert_eq!(paging(&app, w, h), format!("rows 2-{} of 60", k + 1));
        assert_eq!(top_selected(&app), Some(Item::Plan(by_finish(k))));
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(paging(&app, w, h), format!("rows {}-60 of 60", 60 - k + 1));
    });
}

#[test]
fn h_and_l_switch_tabs_and_restore_each_selection_and_scroll() {
    at_sizes(|w, h| {
        let ids: Vec<String> = (0..60).map(|i| format!("w{i:02}")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut q = waiting_plans(&ids);
        q.plans.extend(sixty().plans);
        let mut app = app_with(q);
        let _ = rows(&app, w, h);
        for _ in 0..55 {
            press(&mut app, KeyCode::Char('j'));
        }
        let (sel, scroll) = (selected(&app), app.stack[0].scroll);
        assert!(scroll > 0);
        press(&mut app, KeyCode::Char('h'));
        assert_eq!(app.stack[0].screen, Screen::History);
        let _ = rows(&app, w, h);
        press(&mut app, KeyCode::Char('j'));
        let hist = top_selected(&app);
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.stack[0].screen, Screen::Dispatch);
        assert_eq!((selected(&app), app.stack[0].scroll), (sel, scroll));
        press(&mut app, KeyCode::Char('h'));
        assert_eq!(top_selected(&app), hist);
        // A detail on top keeps the tabs where they are.
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.stack[0].screen, Screen::History);
        assert_eq!(app.stack.len(), 2);
    });
}

#[test]
fn a_refresh_adding_a_newer_plan_keeps_the_selection_and_the_page() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        let k = page_size(&app);
        press(&mut app, KeyCode::PageDown);
        press(&mut app, KeyCode::Char('j'));
        let sel = top_selected(&app);
        let before = ids_shown(&app, w, h);
        let mut q = sixty();
        q.plans.push(done("new", Some(99_999), Some(1)));
        q.plans.push(done("new2", Some(99_998), Some(1)));
        app.set_queue(q);
        assert_eq!(top_selected(&app), sel);
        assert_eq!(ids_shown(&app, w, h), before);
        let (a, b) = (k + 3, (2 * k + 2).min(62));
        assert_eq!(paging(&app, w, h), format!("rows {a}-{b} of 62"));
        assert_eq!(app.notice, None);
    });
}

#[test]
fn a_refresh_removing_the_selected_plan_selects_its_neighbour_and_says_so() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        let gone = by_finish(2);
        assert_eq!(top_selected(&app), Some(Item::Plan(gone.clone())));
        let mut q = sixty();
        q.plans.retain(|p| p.id != gone);
        app.set_queue(q);
        // The later row of the old order.
        assert_eq!(top_selected(&app), Some(Item::Plan(by_finish(3))));
        let said = format!("{gone} is no longer in History");
        assert_eq!(app.notice, Some(said.clone()));
        assert!(rows(&app, w, h).join("\n").contains(&said), "{w}x{h}");
        assert!(!ids_shown(&app, w, h).contains(&gone));
    });
}

#[test]
fn a_refresh_reaches_the_tab_that_is_not_shown() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        press(&mut app, KeyCode::Char('j'));
        let sel = top_selected(&app);
        press(&mut app, KeyCode::Char('h'));
        let mut q = sixty();
        q.plans.push(done("new", Some(99_999), None));
        app.set_queue(q);
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(top_selected(&app), sel);
        // The page keeps its rows; the new plan is above it.
        assert_eq!(ids_shown(&app, w, h)[0], by_finish(0));
        assert!(paging(&app, w, h).starts_with("rows 2-"));
        assert!(paging(&app, w, h).ends_with("of 61"));
    });
}

#[test]
fn the_paths_are_asked_for_once_per_show_and_the_paging_line_says_so() {
    at_sizes(|w, h| {
        let mut app = app_with(sixty());
        assert!(app.take_paths_request().is_empty());
        press(&mut app, KeyCode::Char('l'));
        let ids = app.take_paths_request();
        assert_eq!(ids.len(), 60);
        assert!(app.paths_loading);
        let _ = rows(&app, w, h);
        assert!(paging(&app, w, h).ends_with("of 60  · paths loading"));
        // Shown again while it runs: no second loader.
        press(&mut app, KeyCode::Char('h'));
        press(&mut app, KeyCode::Char('l'));
        assert!(app.take_paths_request().is_empty());
        app.on_paths("p00".into(), vec!["a".into()]);
        app.on_paths_done();
        assert!(!paging(&app, w, h).contains("loading"));
        // A plan whose read failed is asked for again; the one loaded is not.
        press(&mut app, KeyCode::Char('h'));
        press(&mut app, KeyCode::Char('l'));
        let again = app.take_paths_request();
        assert_eq!(again.len(), 59);
        assert!(!again.contains(&"p00".to_string()));
    });
}

#[test]
fn a_show_during_a_load_does_not_restart_it_when_it_ends() {
    let mut app = app_with(sixty());
    press(&mut app, KeyCode::Char('l'));
    assert_eq!(app.take_paths_request().len(), 60);
    press(&mut app, KeyCode::Char('h'));
    press(&mut app, KeyCode::Char('l'));
    // The loop asks on every turn: this show is spent while the load runs.
    assert!(app.take_paths_request().is_empty());
    press(&mut app, KeyCode::Char('h'));
    app.on_paths_done();
    assert!(app.take_paths_request().is_empty());
    // The next visit tries the plans that were not loaded.
    press(&mut app, KeyCode::Char('l'));
    assert_eq!(app.take_paths_request().len(), 60);
}

fn history_with_first_load() -> App {
    let mut app = app_with(sixty());
    press(&mut app, KeyCode::Char('l'));
    assert_eq!(app.take_paths_request().len(), 60);
    app.on_paths("p00".into(), vec!["a".into()]);
    app
}

fn sixty_and_new() -> Queue {
    let mut q = sixty();
    q.plans.push(done("new", Some(5000), Some(100)));
    q
}

#[test]
fn a_plan_finishing_while_history_shows_gets_its_paths_loaded() {
    let mut app = history_with_first_load();
    app.on_paths_done();
    app.set_queue(sixty_and_new());
    assert_eq!(app.take_paths_request(), vec!["new".to_string()]);
    app.on_paths("new".into(), vec!["src/fresh_one.rs".into()]);
    app.on_paths_done();
    type_find(&mut app, "fresh_one");
    press(&mut app, KeyCode::Enter);
    assert_eq!(ids_shown(&app, 100, 40), vec!["new".to_string()]);
}

#[test]
fn a_refresh_during_a_load_does_not_queue_a_request() {
    let mut app = history_with_first_load();
    app.set_queue(sixty_and_new());
    assert!(app.take_paths_request().is_empty());
    app.on_paths_done();
    assert!(app.take_paths_request().is_empty());
}

#[test]
fn a_refresh_on_dispatch_asks_for_no_paths() {
    let mut app = history_with_first_load();
    app.on_paths_done();
    press(&mut app, KeyCode::Char('h'));
    app.set_queue(sixty_and_new());
    assert!(app.take_paths_request().is_empty());
}

#[test]
fn a_refresh_with_no_new_plan_asks_for_no_paths() {
    let mut app = history_with_first_load();
    app.on_paths_done();
    app.set_queue(sixty());
    assert!(app.take_paths_request().is_empty());
}

#[test]
fn a_refresh_under_a_plan_detail_asks_for_no_paths() {
    let mut app = history_with_first_load();
    app.on_paths_done();
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.stack.len(), 2);
    app.set_queue(sixty_and_new());
    assert!(app.take_paths_request().is_empty());
}

#[test]
fn two_refreshes_before_one_ask_lose_no_plan() {
    let mut app = history_with_first_load();
    app.on_paths_done();
    app.set_queue(sixty_and_new());
    app.set_queue(sixty_and_new());
    assert_eq!(app.take_paths_request(), vec!["new".to_string()]);
}

#[test]
fn a_plan_whose_read_failed_is_not_asked_again_by_a_refresh() {
    let mut app = history_with_first_load();
    app.on_paths_done();
    app.set_queue(sixty_and_new());
    assert_eq!(app.take_paths_request(), vec!["new".to_string()]);
    app.on_paths_done();
    app.set_queue(sixty());
    assert!(app.take_paths_request().is_empty());
    app.set_queue(sixty_and_new());
    assert!(app.take_paths_request().is_empty());
}

#[test]
fn a_dispatch_notice_does_not_move_the_saved_history_page() {
    at_sizes(|w, h| {
        let mut q = waiting_plans(&["w00", "w01"]);
        q.plans.extend(sixty().plans);
        let mut app = history_app(q.clone(), w, h);
        let k = page_size(&app);
        for _ in 0..k - 1 {
            press(&mut app, KeyCode::Char('j'));
        }
        let sel = top_selected(&app);
        press(&mut app, KeyCode::Char('h'));
        let _ = rows(&app, w, h);
        // Dispatch loses its selected plan: its notice shortens the body.
        let mut q1 = q.clone();
        q1.plans.retain(|p| p.id != "w00");
        app.set_queue(q1.clone());
        assert!(app.notice.is_some());
        let _ = rows(&app, w, h);
        // An automatic refresh with nothing changed.
        app.set_queue(q1);
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(top_selected(&app), sel);
        assert_eq!(paging(&app, w, h), format!("rows 1-{k} of 60"), "{w}x{h}");
    });
}

#[test]
fn a_path_arriving_selects_the_row_it_makes_match() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        type_find(&mut app, "src/deep");
        press(&mut app, KeyCode::Enter);
        assert_eq!(top_selected(&app), None);
        app.on_paths("p07".into(), vec!["hm/src/deep.rs".into()]);
        // The result changes no selection; the next key settles it.
        assert_eq!(top_selected(&app), None);
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.stack.len(), 2, "{w}x{h}");
        assert_eq!(app.stack[1].screen, Screen::Plan("p07".into()));
    });
}

#[test]
fn a_removal_on_the_parked_tab_is_silent_and_selects_the_first_row_on_return() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        press(&mut app, KeyCode::Char('j'));
        let gone = by_finish(1);
        press(&mut app, KeyCode::Char('h'));
        let mut q = sixty();
        q.plans.retain(|p| p.id != gone);
        app.set_queue(q);
        assert_eq!(app.notice, None);
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.notice, None);
        let shown = rows(&app, w, h);
        assert!(!shown.join("\n").contains("no longer"), "{w}x{h}");
        assert!(
            shown
                .iter()
                .any(|r| r.contains(&format!("> {}", by_finish(0))))
        );
        // The next key works from that row.
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(top_selected(&app), plan_item(&by_finish(2)));
    });
}

#[test]
fn the_selection_a_draw_resolved_is_kept_when_a_newer_match_arrives() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        type_find(&mut app, "src/deep");
        press(&mut app, KeyCode::Enter);
        let (a, b) = (by_finish(5), by_finish(2));
        app.on_paths(a.clone(), vec!["src/deep/a.rs".into()]);
        assert!(
            rows(&app, w, h)
                .iter()
                .any(|r| r.contains(&format!("> {a}")))
        );
        app.on_paths(b, vec!["src/deep/b.rs".into()]);
        assert!(
            rows(&app, w, h)
                .iter()
                .any(|r| r.contains(&format!("> {a}")))
        );
        // A refresh that removes the plan on show says so.
        let mut q = sixty();
        q.plans.retain(|p| p.id != a);
        app.set_queue(q);
        assert_eq!(app.notice, Some(format!("{a} is no longer in History")));
    });
}

#[test]
fn a_refresh_under_a_detail_leaves_history_to_settle_on_return() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        press(&mut app, KeyCode::Char('j'));
        let gone = by_finish(1);
        press(&mut app, KeyCode::Enter);
        let mut q = sixty();
        q.plans.retain(|p| p.id != gone);
        app.set_queue(q);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.notice, None);
        let first = by_finish(0);
        assert!(
            rows(&app, w, h)
                .iter()
                .any(|r| r.contains(&format!("> {first}")))
        );
    });
}

#[test]
fn a_filter_edit_keeps_the_page_when_the_selection_stays_in_it() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        let k = page_size(&app);
        press(&mut app, KeyCode::PageDown);
        let before = ids_shown(&app, w, h);
        // Every id holds "p": the rows and the page stay as they were.
        type_find(&mut app, "p");
        // The find line takes one row of the page; the top stays.
        assert_eq!(
            ids_shown(&app, w, h),
            before[..before.len().min(k - 1)],
            "{w}x{h}"
        );
        assert!(paging(&app, w, h).starts_with(&format!("rows {}-", k + 1)));
    });
}

#[test]
fn a_smaller_window_keeps_the_selection_in_view() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        let k = page_size(&app);
        for _ in 0..k - 1 {
            press(&mut app, KeyCode::Char('j'));
        }
        let sel = by_finish(k - 1);
        // The same plans in a window three lines shorter.
        let small = rows(&app, w, h - 3);
        assert!(
            small.iter().any(|r| r.contains(&format!("> {sel}"))),
            "{w}x{h}"
        );
        assert_eq!(top_selected(&app), plan_item(&sel));
    });
}

#[test]
fn a_show_of_history_before_the_queue_loads_lapses_when_the_tab_is_left() {
    let mut app = App::new("repo");
    press(&mut app, KeyCode::Char('l'));
    press(&mut app, KeyCode::Char('h'));
    assert!(app.take_paths_request().is_empty());
    app.set_queue(sixty());
    assert!(app.take_paths_request().is_empty());
}

#[test]
fn the_notice_row_does_not_hide_the_selection_at_the_page_end() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        let k = page_size(&app);
        for _ in 0..k - 1 {
            press(&mut app, KeyCode::Char('j'));
        }
        let gone = by_finish(k - 1);
        assert_eq!(top_selected(&app), plan_item(&gone));
        let mut q = sixty();
        q.plans.retain(|p| p.id != gone);
        app.set_queue(q);
        let next = by_finish(k);
        assert_eq!(top_selected(&app), plan_item(&next));
        let on = rows(&app, w, h)
            .into_iter()
            .find(|r| r.contains(&format!("> {next}")));
        assert!(on.is_some(), "{w}x{h}");
    });
}

#[test]
fn an_empty_draw_is_kept_so_a_later_refresh_announces_nothing() {
    at_sizes(|w, h| {
        let mut app = history_app(sixty(), w, h);
        type_find(&mut app, "p07");
        press(&mut app, KeyCode::Enter);
        assert_eq!(paging(&app, w, h), "rows 1-1 of 1");
        press(&mut app, KeyCode::Char('h'));
        let mut q = sixty();
        q.plans.retain(|p| p.id != "p07");
        app.set_queue(q.clone());
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(paging(&app, w, h), "no finished plan matches");
        // A later refresh has no selected plan to lose.
        q.plans.push(done("p99", Some(5000), Some(99)));
        app.set_queue(q);
        assert_eq!(app.notice, None);
        assert!(
            !rows(&app, w, h).join("\n").contains("no longer"),
            "{w}x{h}"
        );
    });
}

/// The overlay's log rows: inside the border, above the input line.
fn log_rows(app: &App, w: u16, h: u16) -> Vec<String> {
    let all = rows(app, w, h);
    let top = all
        .iter()
        .position(|r| r.contains("CHAT · CLAUDE"))
        .unwrap()
        + 1;
    let end = all.iter().rposition(|r| r.contains("│>")).unwrap();
    all[top..end].to_vec()
}

fn long_chat(app: &mut App) {
    use hm::tui::ChatLine;
    for i in 0..60 {
        app.chat.push(ChatLine::Claude(format!("note {i:02}")));
    }
}

#[test]
fn a_scrolled_back_overlay_stays_still_when_text_arrives() {
    use hm::tui::chat::ChatEvent;
    let mut app = belay_app();
    long_chat(&mut app);
    press(&mut app, KeyCode::Char('i'));
    app.chat_busy = true;
    rows(&app, 100, 30);
    press(&mut app, KeyCode::PageUp);
    let before = log_rows(&app, 100, 30);
    assert!(app.chat_scroll > 0);
    app.on_chat(ChatEvent::Text("word ".repeat(60)));
    assert_eq!(log_rows(&app, 100, 30), before);
    app.on_chat(ChatEvent::Done);
    assert_eq!(log_rows(&app, 100, 30), before);
}

#[test]
fn an_overlay_at_the_end_shows_the_last_line_of_new_text() {
    use hm::tui::chat::ChatEvent;
    let mut app = belay_app();
    long_chat(&mut app);
    press(&mut app, KeyCode::Char('i'));
    rows(&app, 100, 30);
    app.on_chat(ChatEvent::Text("first\nthe very last line".into()));
    assert_eq!(app.chat_scroll, 0);
    let log = log_rows(&app, 100, 30);
    assert!(
        log.last().unwrap().contains("the very last line"),
        "{log:?}"
    );
}

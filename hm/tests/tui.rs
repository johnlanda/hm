//! The terminal window, drawn into a buffer and driven by keys. No terminal,
//! no process and no repository is used.

use hm::acceptance::{GateResult, Part, Record, ReviewResult, Status, Verdict};
use hm::queue::{Approval, Need, PlanReview, Queue, QueuedAcceptance, QueuedPlan, QueuedTask};
use hm::tui::chat::ChatEvent;
use hm::tui::{App, Effect, Focus, Mode, Row, Shown, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn task(key: &str, state: &str) -> QueuedTask {
    QueuedTask {
        key: key.into(),
        title: Some(format!("The {key} task")),
        state: state.into(),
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
        attempt: Some(1),
        starts_used: 1,
        starts_allowed: Some(3),
        cleanup: Vec::new(),
        actions: Vec::new(),
        proposal: None,
        has_row: true,
    }
}

fn plan(id: &str, approval: Approval, tasks: Vec<QueuedTask>) -> QueuedPlan {
    QueuedPlan {
        id: id.into(),
        approval,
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

fn need(kind: &'static str, plan: &str, text: &str) -> Need {
    Need {
        id: format!("{kind}:{plan}"),
        kind,
        text: text.into(),
        plan: plan.into(),
        key: None,
        thread: None,
        actions: Vec::new(),
        run_dir: None,
        abandon: None,
        proposal: None,
        halted: None,
        pr_url: None,
    }
}

/// p42 is finished with one criterion partly met; p43 waits for approval
/// with a blocking review finding; p44 has a running task.
fn queue() -> Queue {
    let mut p42 = plan("p42", Approval::Approved, vec![task("retry", "merged")]);
    p42.finished = true;
    p42.acceptance = Some(QueuedAcceptance {
        dir: "/nowhere".into(),
        stale: false,
        status: Status::Done(Record {
            version: 1,
            plan: "p42".into(),
            commit: None,
            branch: None,
            started_at: 0,
            finished_at: 0,
            gate: GateResult::Passed { duration_ms: 10 },
            review: ReviewResult::Done {
                summary: String::new(),
                observations: Vec::new(),
                parts: vec![Part {
                    id: Some("C2".into()),
                    part: "Never retry a payment POST".into(),
                    verdict: Verdict::Partly,
                    evidence: "retry.rs:41 retries every method".into(),
                }],
            },
            filed: None,
            plan_key: None,
        }),
    });
    let mut p43 = plan("p43", Approval::NotApproved, Vec::new());
    p43.actions = vec!["approve", "dismiss"];
    p43.review = Some(PlanReview::Done {
        findings: 2,
        blocking: 1,
    });
    let mut building = task("ledger", "running");
    building.blocking_per_round = Some(vec![2, 1]);
    let p44 = plan(
        "p44",
        Approval::Approved,
        vec![building, task("audit", "pending")],
    );
    Queue {
        needs_you: vec![need(
            "acceptance_gaps",
            "p42",
            "p42 acceptance: 1 partly met",
        )],
        plans: vec![p42, p43, p44],
        ..Queue::default()
    }
}

fn app() -> App {
    let mut app = App::new("payments-api");
    app.classic = true;
    app.set_queue(queue());
    app
}

fn screen(app: &App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| view::draw(f, app)).unwrap();
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buffer[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn press(app: &mut App, code: KeyCode) -> Option<Effect> {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        assert_eq!(press(app, KeyCode::Char(c)), None);
    }
}

#[test]
fn a_wide_window_shows_the_queue_the_chat_and_the_evidence() {
    let s = screen(&app(), 130, 32);
    for text in [
        "BELAY  payments-api",
        "! 1 need you",
        "! NEEDS YOU · 1",
        "> p42 acceptance gaps",
        "RUNNING · 1",
        "p44 ledger",
        "running · attempt 1 · round 2 ▃▂",
        "PLANS · 2",
        "p43 waiting for approval",
        "FINISHED · 1",
        "CHAT · CLAUDE",
        "press i to write to claude",
        "EVIDENCE",
        "[ok] gate passed",
        "partly  C2 Never retry a payment POST",
        "retry.rs:41 retries every method",
        " NORMAL ",
        "[?] help",
    ] {
        assert!(s.contains(text), "{text:?} is not in:\n{s}");
    }
    assert!(!s.contains("[A]"), "no plan to approve is selected:\n{s}");
}

#[test]
fn a_narrow_window_leaves_the_evidence_out_until_it_has_the_focus() {
    let mut app = app();
    let s = screen(&app, 80, 24);
    assert!(
        s.contains("CHAT · CLAUDE") && !s.contains("EVIDENCE"),
        "{s}"
    );
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, Focus::Evidence);
    let s = screen(&app, 80, 24);
    assert!(
        s.contains("EVIDENCE") && !s.contains("CHAT · CLAUDE"),
        "{s}"
    );
}

#[test]
fn j_and_k_move_the_selection_and_the_evidence_follows() {
    let mut app = app();
    assert_eq!(app.selected_row(), Some(Row::Need(0)));
    press(&mut app, KeyCode::Char('j'));
    assert_eq!(app.selected_row(), Some(Row::Task(2, 0)));
    let s = screen(&app, 130, 32);
    assert!(
        s.contains("LEDGER · RUNNING") && s.contains("starts used: 1 of 3"),
        "{s}"
    );
    press(&mut app, KeyCode::Char('k'));
    press(&mut app, KeyCode::Char('k'));
    assert_eq!(app.selected, 0);
    press(&mut app, KeyCode::Char('G'));
    assert_eq!(app.selected_row(), Some(Row::Plan(2)));

    // After writing in the chat, the same keys still move the queue.
    press(&mut app, KeyCode::Char('i'));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.focus, Focus::Chat);
    press(&mut app, KeyCode::Char('k'));
    assert_eq!(app.selected_row(), Some(Row::Plan(1)));
    // J and K scroll the pane in focus, and leave the selection alone.
    press(&mut app, KeyCode::Char('K'));
    assert_eq!((app.chat_scroll, app.selected), (1, 2));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char('J'));
    assert_eq!((app.evidence_scroll, app.chat_scroll), (1, 1));
}

#[test]
fn long_evidence_wraps_and_claude_is_told_the_selection() {
    let mut app = app();
    let mut q = queue();
    if let Some(a) = &mut q.plans[0].acceptance
        && let Status::Done(r) = &mut a.status
        && let ReviewResult::Done { parts, .. } = &mut r.review
    {
        parts[0].part =
            "Never retry a payment POST, whatever the status the server answered".into();
    }
    q.plans[0].tasks[0].pr_url = None;
    q.plans[0].tasks[0].waits_on =
        Some("https://github.com/acme/payments-api/pull/83-with-a-long-tail".into());
    app.set_queue(q);
    let s = screen(&app, 130, 32);
    for text in [
        "partly  C2 Never retry a payment POST,",
        "        whatever the status the server",
        "    https://github.com/acme/payments",
        "    l/83-with-a-long-tail",
    ] {
        assert!(s.contains(text), "{text:?} is not in:\n{s}");
    }
    let context = app.context();
    assert!(context.starts_with("p42 acceptance gaps\n"), "{context}");
    assert!(
        context.contains("partly  C2 Never retry a payment POST, whatever the status"),
        "{context}"
    );
}

#[test]
fn in_write_mode_keys_are_text_and_enter_sends() {
    let mut app = app();
    press(&mut app, KeyCode::Char('i'));
    assert_eq!(app.mode, Mode::Write);
    type_text(&mut app, "why did p42 fail? qA");
    assert_eq!(app.input, "why did p42 fail? qA");
    assert!(screen(&app, 130, 32).contains(" WRITE "));
    let sent = press(&mut app, KeyCode::Enter);
    assert_eq!(sent, Some(Effect::Send("why did p42 fail? qA".into())));
    assert!(app.chat_busy && app.input.is_empty());

    // A second message waits for the turn to end.
    type_text(&mut app, "more");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(press(&mut app, KeyCode::Esc), Some(Effect::Interrupt));

    app.on_chat(ChatEvent::Session("4f2a9c1e77".into()));
    app.on_chat(ChatEvent::Tool("Bash hm plan approve p43".into()));
    app.on_chat(ChatEvent::Refused("only a person approves a plan".into()));
    app.on_chat(ChatEvent::Text("The gate passed; C2 is partly met.".into()));
    app.on_chat(ChatEvent::Done);
    assert!(!app.chat_busy);
    let s = screen(&app, 130, 32);
    for text in [
        "YOU  why did p42 fail? qA",
        "■ Bash hm plan approve p43",
        "[refused] only a person approves a plan",
        "│ The gate passed; C2 is partly met.",
        "session 4f2a9c1e ",
    ] {
        assert!(s.contains(text), "{text:?} is not in:\n{s}");
    }
}

#[test]
fn a_plan_is_approved_only_by_typing_its_id() {
    let mut app = app();
    // Nothing to approve on the first row.
    press(&mut app, KeyCode::Char('A'));
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.notice.is_some());

    press(&mut app, KeyCode::Char('G'));
    press(&mut app, KeyCode::Char('k'));
    assert_eq!(app.selected_row(), Some(Row::Plan(1)));
    let s = screen(&app, 130, 32);
    assert!(
        s.contains("[A] approve") && s.contains("[blocking] review: 1 blocking of 2"),
        "{s}"
    );

    press(&mut app, KeyCode::Char('A'));
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.notice.is_some());
    let shown = Shown {
        plan: "p43".into(),
        plan_hash: "ph".into(),
        config_hash: "ch".into(),
        destination_hash: "dh".into(),
    };
    app.shown = Some(shown.clone());
    press(&mut app, KeyCode::Char('j'));
    assert_eq!(app.shown, None);
    press(&mut app, KeyCode::Char('k'));
    press(&mut app, KeyCode::Char('A'));
    assert_eq!(app.mode, Mode::Normal);
    app.shown = Some(shown.clone());
    press(&mut app, KeyCode::Char('A'));
    assert!(matches!(app.mode, Mode::Confirm { .. }));
    // Enter alone, a wrong id, and q do nothing.
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    type_text(&mut app, "q");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    let s = screen(&app, 130, 32);
    assert!(
        s.contains("APPROVE PLAN p43") && s.contains(" CONFIRM "),
        "{s}"
    );
    press(&mut app, KeyCode::Backspace);
    type_text(&mut app, "p43");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Approve(shown.clone()))
    );
    assert_eq!(app.mode, Mode::Normal);

    // Esc leaves without approving.
    press(&mut app, KeyCode::Char('A'));
    type_text(&mut app, "p43");
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert_eq!(app.mode, Mode::Normal);

    let mut q = queue();
    q.plans[2].actions = vec!["approve"];
    app.set_queue(q);
    press(&mut app, KeyCode::Char('j'));
    app.shown = Some(shown);
    press(&mut app, KeyCode::Char('A'));
    assert_eq!(app.mode, Mode::Normal);
}

#[test]
fn a_new_queue_keeps_the_selection_on_the_same_entry() {
    let mut app = app();
    press(&mut app, KeyCode::Char('G'));
    assert_eq!(app.selected_row(), Some(Row::Plan(2)));
    // The need is gone, so every row moves up by one.
    let mut q = queue();
    q.needs_you.clear();
    app.set_queue(q);
    assert_eq!(app.selected_row(), Some(Row::Plan(2)));
    assert_eq!(app.selected, 2);

    let mut unread = App::new("r");
    unread.classic = true;
    assert!(screen(&unread, 130, 32).contains("Reading the queue"));
    app.set_queue(Queue::default());
    assert_eq!(app.selected_row(), None);
    assert!(screen(&app, 130, 32).contains("No plans."));
}

#[test]
fn text_is_wrapped_at_spaces_and_long_words_are_cut() {
    assert_eq!(view::wrap("one two three", 7), ["one two", "three"]);
    assert_eq!(view::wrap("abcdefgh ij", 3), ["abc", "def", "gh", "ij"]);
    assert_eq!(view::wrap("a\n\nb", 9), ["a", "", "b"]);
}

fn cells(s: &str) -> usize {
    ratatui::text::Span::raw(s).width()
}

#[test]
fn wrap_measures_terminal_cells_not_chars() {
    assert_eq!(view::wrap("中文字符测试", 5), ["中文", "字符", "测试"]);

    let mix = view::wrap("ab 中文 cd 字符", 6);
    assert!(mix.iter().all(|l| cells(l) <= 6), "{mix:?}");
    assert_eq!(mix.join(" "), "ab 中文 cd 字符");

    let word = view::wrap("a中文字符b", 4);
    assert!(word.iter().all(|l| cells(l) <= 4), "{word:?}");
    assert!(word.len() > 1);
    assert_eq!(word.concat(), "a中文字符b");

    assert_eq!(view::wrap("中文", 1), ["中", "文"]);
    assert_eq!(view::wrap("\n", 3), [""]);

    // A prefix is measured as a whole: "❤\u{fe0f}" is wider than its chars.
    let emoji = view::wrap("❤\u{fe0f}ab", 2);
    assert!(emoji.iter().all(|l| cells(l) <= 2), "{emoji:?}");
    assert_eq!(emoji.concat(), "❤\u{fe0f}ab");

    // A selector stays with its base, and a sequence that is narrower as a
    // whole than its start is not split.
    let heart = view::wrap("a❤\u{fe0f}b", 2);
    assert!(heart.iter().all(|l| cells(l) <= 2), "{heart:?}");
    assert!(heart.iter().any(|l| l.contains("❤\u{fe0f}")), "{heart:?}");
    let medic = view::wrap("👩\u{200d}⚕\u{fe0f}x", 2);
    assert!(medic.iter().all(|l| cells(l) <= 2), "{medic:?}");
    assert!(
        medic.iter().any(|l| l.contains("👩\u{200d}⚕\u{fe0f}")),
        "{medic:?}"
    );

    let marked = view::wrap("abe\u{301}cd", 3);
    assert!(marked.iter().all(|l| cells(l) <= 3), "{marked:?}");
    assert!(marked.iter().any(|l| l.contains("e\u{301}")), "{marked:?}");
    assert_eq!(marked.concat(), "abe\u{301}cd");
}

#[test]
fn wide_chat_text_is_not_lost_in_the_classic_chat() {
    use hm::tui::ChatLine;
    let text = "中文字符".repeat(40);
    let mut app = app();
    app.focus = Focus::Chat;
    app.chat.push(ChatLine::Claude(text.clone()));
    app.chat.push(ChatLine::You(text));
    for (w, h) in [(120, 40), (80, 40)] {
        let seen = screen(&app, w, h).matches('字').count();
        assert_eq!(seen, 80, "{w}x{h}");
    }
}

#[test]
fn a_wide_classic_draft_shows_its_end_in_the_input_box() {
    let mut app = app();
    press(&mut app, KeyCode::Char('i'));
    assert_eq!(app.mode, Mode::Write);
    type_text(&mut app, &"字".repeat(100));
    type_text(&mut app, "END");
    assert!(screen(&app, 120, 40).contains("END"));
}

fn buffer(app: &App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| view::draw(f, app)).unwrap();
    terminal.backend().buffer().clone()
}

#[test]
fn the_launch_screen_fills_the_window_and_waits_for_the_queue() {
    use ratatui::style::Color;
    let orange = Color::from_u32(0xff5b13);
    let mut app = App::new("payments-api");
    app.classic = true;
    app.launch = Some(0.0);
    // At twice the art's size every pixel is two cells wide and one high.
    let first = buffer(&app, 192, 48);
    assert!(first.content().iter().all(|c| c.symbol() == "▀"));

    // The picture moves, and ends on the orange knot under the name.
    app.tick_launch(0.6);
    assert_ne!(buffer(&app, 192, 48), first);
    app.tick_launch(1.2);
    let last = buffer(&app, 192, 48);
    // Pixel 32,34 is the left end of the knot's rope.
    assert_eq!((last[(64, 34)].fg, last[(65, 34)].fg), (orange, orange));
    assert_ne!(last[(63, 34)].fg, orange);

    // The sequence is over and the queue is not read: the screen stays, and
    // only now says what it waits for.
    assert!(app.launch.is_some());
    assert!(screen(&app, 192, 48).contains("reading the queue"));
    // Every key but q waits; escape does not skip the read.
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert_eq!(press(&mut app, KeyCode::Char('i')), None);
    assert!(app.launch.is_some() && app.mode == Mode::Normal);
    assert_eq!(press(&mut app, KeyCode::Char('q')), Some(Effect::Quit));

    app.set_queue(queue());
    assert!(!screen(&app, 192, 48).contains("reading the queue"));
    app.tick_launch(1.3);
    assert_eq!(app.launch, None);
    assert!(screen(&app, 192, 48).contains("NEEDS YOU"));
}

#[test]
fn a_window_of_another_shape_shows_more_of_the_scene_around_the_picture() {
    use ratatui::style::Color;
    let sky = Color::from_u32(0x20211f);
    let mut app = app();
    app.launch = Some(1.0);
    // 208 by 76 cells: two cells a pixel, the picture in the middle, and 8
    // columns and 14 rows of the scene on each side of it.
    let tall = buffer(&app, 208, 76);
    assert!(tall.content().iter().all(|c| c.symbol() == "▀"));
    // The picture is the same as in a window of exactly its size...
    let exact = buffer(&app, 192, 48);
    for (x, y) in [(64, 34), (10, 3), (150, 40), (191, 47)] {
        assert_eq!(tall[(x + 8, y + 14)].fg, exact[(x, y)].fg, "cell {x},{y}");
    }
    // ...with sky above it, rock down its right side and ground below.
    assert_eq!(tall[(0, 0)].fg, sky);
    assert_ne!(tall[(207, 0)].fg, sky);
    assert_ne!(tall[(0, 75)].bg, sky);
    // One cell a pixel in a window too small for two.
    let small = buffer(&app, 120, 50);
    assert_eq!(small[(12 + 32, 13 + 17)].fg, Color::from_u32(0xff5b13));
    // The fall is a different picture from the climb.
    app.fall = true;
    assert_ne!(buffer(&app, 208, 76), tall);
}

#[test]
fn a_small_or_16_colour_terminal_gets_the_knot_and_the_name_as_text() {
    let mut app = app();
    app.launch = Some(0.1);
    let s = screen(&app, 80, 20);
    assert!(
        s.contains("B E L A Y") && !s.contains("▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀"),
        "{s}"
    );
    // Escape ends the sequence at once when the queue is already read.
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.launch, None);

    let mut app = App::new("r");
    app.classic = true;
    app.true_color = false;
    app.launch = Some(1.0);
    let s = screen(&app, 120, 40);
    for text in [
        "▄▀▀▀▀█▄ ▄█▀▀▀▀▄",
        "B E L A Y",
        "the agent climbs, you hold the rope",
        "reading the queue",
    ] {
        assert!(s.contains(text), "{text:?} is not in:\n{s}");
    }
}

/// The whole screen rows of the chat log: below the title, above the input box.
fn log_rows(s: &str) -> Vec<String> {
    let all: Vec<&str> = s.lines().collect();
    let top = all
        .iter()
        .position(|r| r.contains("CHAT · CLAUDE"))
        .unwrap()
        + 1;
    let input = all
        .iter()
        .position(|r| r.contains("> claude is working") || r.contains("> press i to write"))
        .unwrap();
    all[top..input - 1].iter().map(|r| r.to_string()).collect()
}

fn classic_long_chat() -> App {
    use hm::tui::ChatLine;
    let mut app = app();
    app.focus = Focus::Chat;
    for i in 0..60 {
        app.chat.push(ChatLine::Claude(format!("note {i:02}")));
    }
    app
}

#[test]
fn a_scrolled_back_classic_chat_stays_still_when_text_arrives() {
    let mut app = classic_long_chat();
    app.chat_busy = true;
    screen(&app, 120, 40);
    press(&mut app, KeyCode::PageUp);
    assert!(app.chat_scroll > 0);
    let before = log_rows(&screen(&app, 120, 40));
    assert!(before.iter().any(|r| r.contains("note ")));
    app.on_chat(ChatEvent::Text("word ".repeat(60)));
    assert_eq!(log_rows(&screen(&app, 120, 40)), before);
    app.on_chat(ChatEvent::Done);
    assert_eq!(log_rows(&screen(&app, 120, 40)), before);
}

#[test]
fn a_classic_chat_at_the_end_shows_the_last_line_of_new_text() {
    let mut app = classic_long_chat();
    screen(&app, 120, 40);
    app.on_chat(ChatEvent::Text("first\nthe very last line".into()));
    assert_eq!(app.chat_scroll, 0);
    let log = log_rows(&screen(&app, 120, 40));
    assert!(
        log.last().unwrap().contains("the very last line"),
        "{log:?}"
    );
}

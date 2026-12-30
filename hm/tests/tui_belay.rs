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
    let all = rows(&App::new("r"), 80, 24).join("\n");
    assert!(all.contains("Reading the queue"));
    assert!(
        !rows(&belay_app(), 80, 24)
            .join("\n")
            .contains("Reading the queue")
    );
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
    let rows = rows(&belay_app(), 40, 10);
    assert_eq!(rows[9].chars().count(), 40);
    assert!(!rows[9].contains("q quit"));
}

#[test]
fn q_r_and_question_mark_are_the_keys_so_far() {
    let mut app = belay_app();
    assert_eq!(press(&mut app, KeyCode::Char('r')), Some(Effect::Refresh));
    assert_eq!(press(&mut app, KeyCode::Char('?')), None);
    let all = rows(&app, 100, 30).join("\n");
    assert!(all.contains("ctrl-x"));
    assert!(all.contains("interrupt claude"));
    assert!(all.contains("approve the shown plan, by typing its id"));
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

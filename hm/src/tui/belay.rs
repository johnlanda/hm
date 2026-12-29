//! The Belay frame: a breadcrumb on the first row, one main surface, a notice
//! line when there is something to say and a row of shortcuts at the bottom.
//! Only the terminal's palette colours are used.

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use super::view::WIDE;
use super::{App, Effect};

const KEYS: &str =
    "j/k move  enter open  esc back  h/l tabs  / find  i chat  ? keys  r refresh  q quit";

/// What the keys overlay lists.
const OVERLAY: [(&str, &str); 11] = [
    ("j/k", "move"),
    ("enter", "open"),
    ("esc", "back"),
    ("h/l", "tabs"),
    ("/", "find"),
    ("i", "chat"),
    ("?", "keys"),
    ("r", "refresh"),
    ("q", "quit"),
    ("ctrl-x", "interrupt claude"),
    ("A", "approve the shown plan, by typing its id"),
];

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

/// The cells at the left and right of every row.
fn padding(width: u16) -> u16 {
    if width >= WIDE { 2 } else { 1 }
}

/// Apply one key press of the Belay layout.
pub fn on_key(app: &mut App, key: KeyEvent) -> Option<Effect> {
    if app.help {
        app.help = false;
        return None;
    }
    app.notice = None;
    match key.code {
        KeyCode::Char('q') => Some(Effect::Quit),
        KeyCode::Char('r') => Some(Effect::Refresh),
        KeyCode::Char('?') => {
            app.help = true;
            None
        }
        _ => None,
    }
}

fn state(app: &App) -> Span<'static> {
    let q = &app.queue;
    match &q.supervisor {
        Some(s) if s.stale => Span::styled(
            "! supervisor runs an older build",
            Style::new().fg(Color::Yellow),
        ),
        Some(_) => Span::styled("supervisor running", Style::new().fg(Color::Green)),
        None if q.supervisor_needed => {
            Span::styled("! supervisor needed", Style::new().fg(Color::Yellow))
        }
        None if !app.loaded => Span::styled("reading the queue", dim()),
        None => Span::styled("no supervisor", dim()),
    }
}

pub fn draw(f: &mut Frame, app: &App) {
    let area = f.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pad = padding(area.width);
    let inner_w = area.width.saturating_sub(2 * pad);
    let row = |y: u16| Rect::new(area.x + pad, area.y + y, inner_w, 1);

    // Row 0: the breadcrumb, with the supervisor state at the right padding.
    // The state keeps its place; the repository name gives way to it.
    let state = state(app);
    let w = (state.width() as u16).min(inner_w);
    let crumb_w = inner_w.saturating_sub(w + 2);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    // The cells of "BELAY", two spaces, "›" and "Dispatch", and one space more.
    const FIXED: usize = 5 + 2 + 1 + 8 + 1;
    let repo = truncate(&app.repo_name, (crumb_w as usize).saturating_sub(FIXED));
    let crumbs = Line::from(vec![
        Span::styled("BELAY", bold),
        Span::raw(format!(" {repo} › ")),
        Span::styled("Dispatch", bold),
    ]);
    f.render_widget(
        Paragraph::new(crumbs),
        Rect::new(area.x + pad, area.y, crumb_w, 1),
    );
    let r = Rect::new(area.x + pad + inner_w - w, area.y, w, 1);
    f.render_widget(Paragraph::new(Line::from(state)), r);

    // The last row: the shortcuts, cut at the right edge.
    if area.height >= 2 {
        f.render_widget(
            Paragraph::new(Span::styled(KEYS, dim())),
            row(area.height - 1),
        );
    }

    let notice = app.notice.as_ref().or(app.queue_error.as_ref());
    let show_notice = notice.is_some() && area.height >= 3;
    if let Some(text) = notice.filter(|_| show_notice) {
        let style = if app.notice.is_some() {
            Style::new().add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(Color::Red)
        };
        f.render_widget(
            Paragraph::new(Span::styled(text.clone(), style)),
            row(area.height - 2),
        );
    }

    let below = if show_notice { 2 } else { 1 };
    let body_h = area.height.saturating_sub(1 + below);
    let body = Rect::new(area.x + pad, area.y + 1, inner_w, body_h);
    if !app.loaded && body_h > 0 {
        f.render_widget(
            Paragraph::new(Span::styled("Reading the queue", dim())),
            Rect::new(body.x, body.y, body.width, 1),
        );
    }
    if app.help {
        draw_keys(f, body);
    }
}

/// `text` cut to at most `max` terminal cells, ending in `…` when cut.
fn truncate(text: &str, max: usize) -> String {
    if Span::raw(text).width() <= max {
        return text.to_string();
    }
    let mut out = String::new();
    for c in text.chars() {
        out.push(c);
        if Span::raw(out.as_str()).width() + 1 > max {
            out.pop();
            break;
        }
    }
    if max > 0 {
        out.push('…');
    }
    out
}

fn draw_keys(f: &mut Frame, body: Rect) {
    let lines: Vec<Line> = OVERLAY
        .iter()
        .map(|(k, what)| {
            Line::from(vec![
                Span::styled(format!("{k:<8}"), Style::new().add_modifier(Modifier::BOLD)),
                Span::raw(*what),
            ])
        })
        .collect();
    let h = (lines.len() as u16).min(body.height);
    let w = 56.min(body.width);
    let area = Rect::new(body.x, body.y, w, h);
    f.render_widget(Clear, area);
    f.render_widget(Paragraph::new(lines), area);
}

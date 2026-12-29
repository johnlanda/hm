//! The Belay frame: a breadcrumb on the first row, one main surface, a notice
//! line when there is something to say and a row of shortcuts at the bottom.
//! Only the terminal's palette colours are used.

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use super::dispatch::{self, DispatchRow, Item, Mark, PlanRow};
use super::view::WIDE;
use super::{App, Effect};
use crate::queue::Queue;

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
        KeyCode::Char('j') | KeyCode::Down => move_by(app, 1),
        KeyCode::Char('k') | KeyCode::Up => move_by(app, -1),
        KeyCode::Char('g') => move_to(app, false),
        KeyCode::Char('G') => move_to(app, true),
        _ => None,
    }
}

/// Select `item` on the current screen and keep its line in view.
fn select(app: &mut App, item: Option<Item>) {
    let line = item.as_ref().and_then(|i| dispatch::line_of(&app.queue, i));
    let height = app.body_height.get();
    let Some(dest) = app.stack.last_mut() else {
        return;
    };
    dest.selected = item;
    if let (Some(line), true) = (line, height > 0) {
        dest.scroll = visible(dest.scroll, line, height);
    }
}

/// `scroll`, moved only as far as it takes to show `line` in `height` lines.
fn visible(scroll: usize, line: usize, height: usize) -> usize {
    if line < scroll {
        line
    } else if line >= scroll + height {
        line + 1 - height
    } else {
        scroll
    }
}

fn move_by(app: &mut App, by: isize) -> Option<Effect> {
    let items = dispatch::items(&app.queue);
    let at = app
        .stack
        .last()
        .and_then(|d| d.selected.as_ref())
        .and_then(|s| items.iter().position(|i| i == s));
    let to = match at {
        Some(i) => i
            .saturating_add_signed(by)
            .min(items.len().saturating_sub(1)),
        None => 0,
    };
    select(app, items.get(to).cloned());
    None
}

fn move_to(app: &mut App, last: bool) -> Option<Effect> {
    let mut items = dispatch::items(&app.queue);
    let item = if last {
        items.pop()
    } else {
        items.into_iter().next()
    };
    select(app, item);
    None
}

/// Called with the queue about to replace the current one: keep the selected
/// item when it is still listed, else take the surviving item nearest to it
/// in the old order, the later one on a tie, and say so. The scroll is only
/// clamped to the last line.
pub(super) fn reselect(app: &mut App, queue: &Queue) {
    let old = dispatch::items(&app.queue);
    let new = dispatch::items(queue);
    let lines = dispatch::line_count(queue);
    let Some(dest) = app.stack.last_mut() else {
        return;
    };
    dest.scroll = dest.scroll.min(lines.saturating_sub(1));
    let Some(sel) = dest.selected.clone() else {
        dest.selected = new.first().cloned();
        return;
    };
    if new.contains(&sel) {
        return;
    }
    let at = old.iter().position(|i| *i == sel);
    let near = at.and_then(|p| {
        (1..old.len()).find_map(|d| {
            let later = old.get(p + d).filter(|i| new.contains(i));
            let earlier = p.checked_sub(d).and_then(|e| old.get(e));
            later.or(earlier.filter(|i| new.contains(i))).cloned()
        })
    });
    dest.selected = near.or_else(|| new.first().cloned());
    app.notice = Some(format!("{} is no longer on Dispatch", sel.label()));
}

fn mark_span(m: Mark) -> Span<'static> {
    let (glyph, color) = match m {
        Mark::Merged => ("✓", Color::Green),
        Mark::Running => ("▶", Color::Cyan),
        Mark::Stalled => ("✗", Color::Red),
        Mark::PrOpen => ("◆", Color::Yellow),
        Mark::Waiting => ("·", Color::DarkGray),
    };
    Span::styled(glyph, Style::new().fg(color))
}

/// The body of Dispatch: a heading a group and a row a plan or planner run.
fn draw_dispatch(f: &mut Frame, app: &App, body: Rect) {
    let width = body.width as usize;
    let height = body.height as usize;
    app.body_height.set(height);
    let groups = dispatch::groups(&app.queue);
    let selected = app.stack.last().and_then(|d| d.selected.as_ref());
    let mut lines: Vec<(Line, bool)> = Vec::new();
    for (group, rows) in &groups {
        let title = format!("{} · {}", group.title(), rows.len());
        lines.push((
            Line::styled(title, Style::new().add_modifier(Modifier::BOLD)),
            false,
        ));
        for row in rows {
            let is_sel = selected == Some(&row.item());
            let sel = if is_sel { "> " } else { "  " };
            let line = match row {
                DispatchRow::Plan(p) => plan_line(sel, p, width),
                DispatchRow::Planning { state, goal, .. } => {
                    let text = format!("{sel}{state}  {goal}");
                    Line::raw(truncate(&text, width))
                }
            };
            lines.push((line, is_sel));
        }
    }
    // The stored scroll is the first line drawn; only keys move it.
    let scroll = app
        .stack
        .last()
        .map_or(0, |d| d.scroll)
        .min(lines.len().saturating_sub(1));
    for (i, (line, is_sel)) in lines.into_iter().skip(scroll).take(height).enumerate() {
        let mut p = Paragraph::new(line);
        if is_sel {
            p = p.style(Style::new().add_modifier(Modifier::REVERSED));
        }
        f.render_widget(p, Rect::new(body.x, body.y + i as u16, body.width, 1));
    }
}

fn plan_line(sel: &'static str, p: &PlanRow, width: usize) -> Line<'static> {
    let fit = dispatch::fit(p, width);
    let mut spans = vec![Span::raw(format!(
        "{sel}{}  {}  {}",
        p.id, fit.reason, fit.count
    ))];
    if fit.marks {
        spans.push(Span::raw(" "));
        spans.extend(p.marks.iter().map(|m| mark_span(*m)));
    }
    if let Some(goal) = fit.goal {
        spans.push(Span::raw(format!("  {goal}")));
    }
    Line::from(spans)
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
    // The body height of this draw; draw_dispatch sets it when there is a body.
    app.body_height.set(0);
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
    } else if body_h > 0 {
        draw_dispatch(f, app, body);
    }
    if app.help {
        draw_keys(f, body);
    }
}

/// `text` cut to at most `max` terminal cells, ending in `…` when cut. A `…`
/// already in a text that is cut becomes `.`, so the cut is the only one.
pub(super) fn truncate(text: &str, max: usize) -> String {
    if Span::raw(text).width() <= max {
        return text.to_string();
    }
    let text = text.replace('…', ".");
    let text = text.as_str();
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

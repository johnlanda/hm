//! The Belay frame: a breadcrumb on the first row, one main surface, a notice
//! line when there is something to say and a row of shortcuts at the bottom.
//! Only the terminal's palette colours are used.

use std::collections::HashMap;
use std::path::PathBuf;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::actions::{self, Action, Confirm, Prepared, publish, repo};
use super::dispatch::{self, DispatchRow, Item, Mark, PlanRow};
use super::graph::{Layout, Row, RowTask, TaskNeeds};
use super::graph_layout;
use super::graph_row;
use super::graph_trace;
use super::history;
use super::view::{self, WIDE};
use super::{App, ChatLine, Dest, Effect, Mode, Pending, Screen};
use crate::queue::{Queue, QueuedPlan};

const KEYS: &str = "j/k move  enter open  esc back  h/l tabs  / find  i chat  ? keys  r refresh  q quit  a actions  o pr";

/// What the keys overlay lists.
const OVERLAY: [(&str, &str); 13] = [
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
    ("a", "actions"),
    ("o", "pull request"),
];

/// The overlay of actions: the list, the wait for the preparation, the
/// confirmation (`top` is the first text line shown) and the wait for the run.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Act {
    List {
        actions: Vec<Action>,
        at: usize,
        none: bool,
    },
    Preparing,
    Confirm {
        prepared: Prepared,
        typed: String,
        top: usize,
    },
    Running,
}

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

/// The cells at the left and right of every row.
fn padding(width: u16) -> u16 {
    if width >= WIDE { 2 } else { 1 }
}

/// Apply one key press of the Belay layout.
pub fn on_key(app: &mut App, key: KeyEvent) -> Option<Effect> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    app.kept = false;
    if ctrl && key.code == KeyCode::Char('x') {
        return app.chat_busy.then_some(Effect::Interrupt);
    }
    match app.act {
        Some(Act::List { .. } | Act::Confirm { .. }) => return act_key(app, key, ctrl),
        Some(_) if app.mode == Mode::Normal && matches!(key.code, KeyCode::Char('a' | 'o')) => {
            app.notice = Some("An action is running.".into());
            return None;
        }
        _ => {}
    }
    settle_history(app);
    if app.mode == Mode::Write {
        return write_key(app, key, ctrl);
    }
    if app.mode == Mode::Find {
        return find_key(app, key, ctrl);
    }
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
        KeyCode::Char('J') => scroll_by(app, true, false),
        KeyCode::Char('K') => scroll_by(app, false, false),
        KeyCode::PageDown => scroll_by(app, true, true),
        KeyCode::PageUp => scroll_by(app, false, true),
        KeyCode::Enter => enter(app),
        KeyCode::Esc => {
            back(app);
            None
        }
        KeyCode::Char('A') => {
            app.begin_approval();
            None
        }
        KeyCode::Char('a') => {
            open_actions(app);
            None
        }
        KeyCode::Char('o') => open_pr(app),
        KeyCode::Char('t') => {
            if let Some(d) = app.stack.last_mut()
                && matches!(d.screen, Screen::Plan(_))
                && matches!(d.selected, Some(Item::Task { .. }))
            {
                d.trace = !d.trace;
            }
            None
        }
        KeyCode::Char('i') => {
            app.mode = Mode::Write;
            None
        }
        KeyCode::Char('h' | 'l') => {
            switch_tab(app);
            None
        }
        KeyCode::Char('/') => {
            // Only a tab has something to find in.
            if app.stack.len() == 1 {
                app.mode = Mode::Find;
            }
            None
        }
        _ => None,
    }
}

/// The item `a` and `o` act on: the selected one, or the planner run shown.
fn acted_item(app: &App) -> Option<Item> {
    let d = app.stack.last()?;
    match &d.screen {
        Screen::Planning(id) => Some(Item::Planning(id.clone())),
        _ => d.selected.clone(),
    }
}

/// `a`: list what the queue offers on the item, then the repository's.
fn open_actions(app: &mut App) {
    let q = &app.queue;
    let item = acted_item(app);
    let none = item
        .as_ref()
        .is_none_or(|i| actions::item_actions(q, i).is_empty());
    let actions = match &item {
        Some(i) => actions::offered(q, i),
        None => repo::offered(q),
    };
    app.act = Some(Act::List {
        actions,
        at: 0,
        none,
    });
}

/// `o`: open the pull request of the item.
fn open_pr(app: &mut App) -> Option<Effect> {
    let url = acted_item(app).and_then(|i| publish::pr_url(&app.queue, &i));
    if url.is_none() {
        app.notice = Some("No pull request for this entry.".into());
    }
    url.map(Effect::Open)
}

/// The lines of a confirmation's text, and how many fit above its prompt.
fn confirm_page(app: &App, text: &str) -> (Vec<String>, usize) {
    let (w, h) = (app.body_width.get(), app.body_height.get());
    let (_, text_w, log_h) = overlay_of(Rect::new(0, 0, w as u16, h as u16));
    (view::wrap(text, text_w), log_h.max(1))
}

/// A key press while the list or the confirmation is open.
fn act_key(app: &mut App, key: KeyEvent, ctrl: bool) -> Option<Effect> {
    app.notice = None;
    match app.act.take()? {
        Act::List {
            actions,
            mut at,
            none,
        } => {
            match key.code {
                KeyCode::Esc => return None,
                KeyCode::Enter if !actions.is_empty() => {
                    app.act = Some(Act::Preparing);
                    return Some(Effect::Prepare(actions[at].clone()));
                }
                KeyCode::Char('j') | KeyCode::Down => at = (at + 1).min(actions.len().max(1) - 1),
                KeyCode::Char('k') | KeyCode::Up => at = at.saturating_sub(1),
                _ => {}
            }
            app.act = Some(Act::List { actions, at, none });
            None
        }
        Act::Confirm {
            prepared,
            mut typed,
            mut top,
        } => {
            let run = match (&prepared.confirm, key.code) {
                (_, KeyCode::Esc) => return None,
                (Confirm::Yes, KeyCode::Char('y')) => true,
                (Confirm::Typed(s), KeyCode::Enter) => &typed == s,
                (Confirm::Typed(_), KeyCode::Backspace) => {
                    typed.pop();
                    false
                }
                (Confirm::Typed(_), KeyCode::Char(c)) if !ctrl => {
                    typed.push(c);
                    false
                }
                (_, KeyCode::PageDown | KeyCode::PageUp) => {
                    let (lines, page) = confirm_page(app, &prepared.text);
                    let max = lines.len().saturating_sub(page);
                    top = match key.code {
                        KeyCode::PageDown => (top + page).min(max),
                        _ => top.saturating_sub(page),
                    };
                    false
                }
                _ => false,
            };
            if run {
                app.act = Some(Act::Running);
                return Some(Effect::Act(prepared));
            }
            app.act = Some(Act::Confirm {
                prepared,
                typed,
                top,
            });
            None
        }
        other => {
            app.act = Some(other);
            None
        }
    }
}

/// The answer of the preparation: the confirmation, or why there is none.
pub fn on_prepared(app: &mut App, result: Result<Prepared, String>) {
    if app.act != Some(Act::Preparing) {
        return;
    }
    app.act = None;
    match result {
        Ok(prepared) => {
            app.act = Some(Act::Confirm {
                prepared,
                typed: String::new(),
                top: 0,
            })
        }
        Err(e) => app.notice = Some(e),
    }
}

/// The outcome of an action: it stays over the next refresh of the queue.
pub fn on_acted(app: &mut App, notice: String) {
    app.act = None;
    app.notice = Some(notice);
    app.kept = true;
}

/// The overlay of the actions over the body.
fn draw_act(f: &mut Frame, app: &App, body: Rect) {
    let Some(act) = &app.act else {
        return;
    };
    let (area, text_w, log_h) = overlay_of(body);
    if area.width < 3 || area.height < 4 {
        return;
    }
    f.render_widget(Clear, area);
    let title = match act {
        Act::Confirm { prepared, .. } => format!("CONFIRM · {}", prepared.action.label),
        _ => "ACTIONS".into(),
    };
    let block = Block::bordered().title(title);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let row = |y: usize| Rect::new(inner.x, inner.y + y as u16, inner.width, 1);
    let mut lines: Vec<Line> = Vec::new();
    let (mut more, mut last) = (String::new(), String::new());
    let mut first = 0;
    match act {
        Act::List { actions, at, none } => {
            if *none {
                lines.push(Line::raw("No action applies to this entry now."));
            }
            first = (lines.len() + at + 1).saturating_sub(log_h);
            lines.extend(actions.iter().enumerate().map(|(i, a)| {
                let on = i == *at;
                let line = Line::raw(format!("{} {}", if on { ">" } else { " " }, a.label));
                if on {
                    line.style(Style::new().add_modifier(Modifier::REVERSED))
                } else {
                    line
                }
            }));
            last = "j/k move  enter choose  esc close".into();
        }
        Act::Preparing => lines.push(Line::raw("Preparing…")),
        Act::Running => lines.push(Line::raw("Running…")),
        Act::Confirm {
            prepared,
            typed,
            top,
        } => {
            let all = view::wrap(&prepared.text, text_w);
            first = (*top).min(all.len().saturating_sub(log_h));
            let (above, below) = (first > 0, first + log_h < all.len());
            more = match (above, below) {
                (true, true) => "more above  more below",
                (true, false) => "more above",
                (false, true) => "more below",
                _ => "",
            }
            .into();
            let scroll = if above || below {
                "PageDown/PageUp  "
            } else {
                ""
            };
            last = match &prepared.confirm {
                Confirm::Yes => format!("{scroll}y runs it, esc closes"),
                Confirm::Typed(s) => format!("{scroll}Type {s} + enter: {typed}▏ esc closes"),
            };
            lines = all.into_iter().map(Line::raw).collect();
        }
    }
    let shown: Vec<Line> = lines.into_iter().skip(first).take(log_h).collect();
    let page = Rect::new(inner.x, inner.y, inner.width, log_h as u16);
    f.render_widget(Paragraph::new(shown), page);
    f.render_widget(Paragraph::new(Span::styled(more, dim())), row(log_h));
    f.render_widget(Paragraph::new(last), row(log_h + 1));
}

/// h and l: the other tab, as it was left. Only a tab on its own can switch.
fn switch_tab(app: &mut App) {
    if app.stack.len() != 1 {
        return;
    }
    let to = match app.stack[0].screen {
        Screen::History => Screen::Dispatch,
        _ => Screen::History,
    };
    let at = app.parked.take().filter(|d| d.screen == to);
    let dest = at.unwrap_or(Dest::new(to.clone(), None));
    let left = std::mem::replace(&mut app.stack[0], dest);
    app.parked = Some(left);
    if app.stack[0].selected.is_none() {
        app.stack[0].selected = items_of(app, &to).into_iter().next();
    }
    if to == Screen::History {
        // A show while a load runs is spent at once.
        app.paths_wanted = !app.paths_loading;
    }
}

/// A key press while the find text is typed.
fn find_key(app: &mut App, key: KeyEvent, ctrl: bool) -> Option<Effect> {
    app.notice = None;
    if ctrl {
        return None;
    }
    let screen = app.stack.last()?.screen.clone();
    let text = match screen {
        Screen::History => &mut app.find_history,
        _ => &mut app.find_dispatch,
    };
    match key.code {
        KeyCode::Enter => {
            app.mode = Mode::Normal;
            return None;
        }
        KeyCode::Esc => {
            app.mode = Mode::Normal;
            text.clear();
        }
        KeyCode::Backspace => {
            text.pop();
        }
        KeyCode::Char(c) => text.push(c),
        _ => return None,
    }
    refilter(app);
    None
}

/// The find text changed: keep the selected item if it is still listed, else
/// take the first; Dispatch shows the top of the list, History keeps its page
/// and settles it as little as it must.
fn refilter(app: &mut App) {
    let Some(top) = app.stack.last() else {
        return;
    };
    let items = items_of(app, &top.screen);
    let kept = top.selected.clone().filter(|s| items.contains(s));
    if let Some(dest) = app.stack.last_mut().filter(|d| d.screen != Screen::History) {
        dest.scroll = 0;
    }
    select(app, kept.or_else(|| items.into_iter().next()));
}

/// A key press while the chat overlay is open: what is typed goes to the
/// draft, except the few keys that act on the overlay itself.
fn write_key(app: &mut App, key: KeyEvent, ctrl: bool) -> Option<Effect> {
    app.notice = None;
    if ctrl {
        return None;
    }
    match key.code {
        KeyCode::Esc => app.mode = Mode::Normal,
        KeyCode::Backspace => {
            app.input.pop();
        }
        KeyCode::Char(c) => app.input.push(c),
        KeyCode::PageUp => scroll_chat(app, false),
        KeyCode::PageDown => scroll_chat(app, true),
        KeyCode::Enter if !app.chat_busy && !app.input.trim().is_empty() => {
            let text = std::mem::take(&mut app.input);
            app.chat.push(ChatLine::You(text.clone()));
            app.chat_busy = true;
            app.chat_scroll = 0;
            return Some(Effect::Send(text));
        }
        _ => {}
    }
    None
}

/// The overlay's rectangle in `body`, the width of its text and the height of
/// its log (the border, the input line and the last line are not in it).
fn overlay_of(body: Rect) -> (Rect, usize, usize) {
    let area = Rect::new(
        body.x + 2.min(body.width / 2),
        body.y + 1.min(body.height / 2),
        body.width.saturating_sub(4),
        body.height.saturating_sub(2),
    );
    let text_w = area.width.saturating_sub(2) as usize;
    let log_h = area.height.saturating_sub(4) as usize;
    (area, text_w, log_h)
}

/// The width of the overlay's chat text, or 0 before the body has been drawn.
pub(super) fn chat_text_width(app: &App) -> usize {
    let (w, h) = (app.body_width.get(), app.body_height.get());
    if w == 0 {
        return 0;
    }
    overlay_of(Rect::new(0, 0, w as u16, h as u16)).1
}

/// PageUp and PageDown in the overlay: `chat_scroll` counts the lines back
/// from the end, and stays within the chat.
fn scroll_chat(app: &mut App, down: bool) {
    let (w, h) = (app.body_width.get(), app.body_height.get());
    let (_, text_w, log_h) = overlay_of(Rect::new(0, 0, w as u16, h as u16));
    let by = log_h.max(1);
    let max = if w > 0 {
        view::chat_lines(app, text_w).len().saturating_sub(log_h)
    } else {
        usize::MAX
    };
    // A bigger window can leave the offset above the new maximum.
    let at = (app.chat_scroll as usize).min(max);
    let to = if down {
        at.saturating_sub(by)
    } else {
        (at + by).min(max)
    };
    app.chat_scroll = to.min(u16::MAX as usize) as u16;
}

/// The chat laid over the body: the log from its end, the draft and the keys.
fn draw_chat(f: &mut Frame, app: &App, body: Rect) {
    let (area, text_w, log_h) = overlay_of(body);
    if area.width < 3 || area.height < 4 {
        return;
    }
    f.render_widget(Clear, area);
    let block = Block::bordered().title("CHAT · CLAUDE");
    let inner = block.inner(area);
    f.render_widget(block, area);
    let lines = view::chat_lines(app, text_w);
    let over = lines.len().saturating_sub(log_h);
    let top = over.saturating_sub(app.chat_scroll as usize) as u16;
    let log = Rect::new(inner.x, inner.y, inner.width, log_h as u16);
    f.render_widget(Paragraph::new(lines).scroll((top, 0)), log);
    // The end of a draft longer than the line.
    let room = text_w.saturating_sub(3);
    let mut used = 0;
    let mut tail: Vec<char> = Vec::new();
    for c in app.input.chars().rev() {
        used += Span::raw(c.to_string()).width();
        if used > room {
            break;
        }
        tail.push(c);
    }
    let shown: String = tail.into_iter().rev().collect();
    let input = Line::from(vec![
        Span::raw(format!("> {shown}")),
        Span::styled(" ", Style::new().add_modifier(Modifier::REVERSED)),
    ]);
    let y = inner.y + inner.height - 2;
    f.render_widget(Paragraph::new(input), Rect::new(inner.x, y, inner.width, 1));
    let mut keys = "enter send  esc close, draft kept".to_string();
    if app.chat_busy {
        keys.push_str("  ctrl-x interrupt");
    }
    f.render_widget(
        Paragraph::new(Span::styled(keys, dim())),
        Rect::new(inner.x, y + 1, inner.width, 1),
    );
}

/// Enter: open the selected plan or planner run of Dispatch; on a plan
/// detail ask for the transcript or preview of the selected line.
fn enter(app: &mut App) -> Option<Effect> {
    let top = app.stack.last()?;
    let (screen, selected) = (top.screen.clone(), top.selected.clone());
    match screen {
        Screen::Dispatch | Screen::History => {
            let dest = match selected? {
                Item::Plan(id) => {
                    let first = dispatch::detail_items(&app.queue, &id)
                        .into_iter()
                        .find(|i| matches!(i, Item::Task { .. }));
                    Dest::new(Screen::Plan(id), first)
                }
                Item::Planning(id) => Dest::new(Screen::Planning(id), None),
                _ => return None,
            };
            app.stack.push(dest);
            None
        }
        Screen::Planning(_) => None,
        Screen::Plan(_) => {
            if app.detail.is_some() || app.selected_plan().is_none() {
                return None;
            }
            let plan = preview_plan(app);
            if selected.is_none() && plan.is_none() {
                return None;
            }
            app.read_seq += 1;
            app.reading = Some(Pending {
                seq: app.read_seq,
                screen,
                plan,
            });
            Some(Effect::LoadDetail)
        }
    }
}

/// The plan whose preview Enter reads: only on a task line (or with nothing
/// selected); the review and the needs open their own transcripts.
pub(super) fn preview_plan(app: &App) -> Option<String> {
    let selected = app.stack.last()?.selected.as_ref();
    let on_task = matches!(selected, None | Some(Item::Task { .. }));
    app.approvable().filter(|_| on_task)
}

/// Esc: drop the loaded text, else cancel the read being waited for, else
/// leave the screen. The screen uncovered is left as it was.
fn back(app: &mut App) {
    if app.detail.is_some() {
        app.detail = None;
        app.evidence_scroll = 0;
    } else if app.reading.is_some() {
        app.reading = None;
    } else if app.stack.len() > 1 {
        app.stack.pop();
        if app.stack.len() == 1 && app.stack[0].screen == Screen::History {
            app.paths_wanted = !app.paths_loading;
        }
    }
}

/// Settle History on top against the rows shown: the first row is selected
/// when the selected plan is not shown, the page starts at row 0 when its top
/// plan is not shown, then the page moves as little as it takes to show the
/// selection. Only a draw or a key handled on History calls this.
fn settle_history(app: &mut App) {
    if app.stack.last().is_none_or(|d| d.screen != Screen::History) {
        return;
    }
    let items = items_of(app, &Screen::History);
    let page = history::page_size(app.body_height.get(), &app.find_history);
    if let Some(dest) = app.stack.last_mut() {
        let top = dest.top.borrow().clone();
        let (sel, first) = history::place(&items, dest.chosen().as_ref(), top.as_ref(), page);
        dest.adopt();
        dest.selected = items.get(sel).cloned();
        *dest.top.borrow_mut() = items.get(first).cloned();
    }
}

/// PageDown and PageUp on History: the page and the selection move by one
/// page, the selection keeping its place in the page.
fn page_history(app: &mut App, down: bool) {
    let items = items_of(app, &Screen::History);
    let page = history::page_size(app.body_height.get(), &app.find_history);
    let Some(dest) = app.stack.last_mut() else {
        return;
    };
    let top = dest.top.borrow().clone();
    let (sel, first) = history::place(&items, dest.selected.as_ref(), top.as_ref(), page);
    let (page, offset) = (page.max(1), sel - first);
    let to = if down {
        if first + page >= items.len() {
            return;
        }
        first + page
    } else {
        first.saturating_sub(page)
    };
    *dest.top.borrow_mut() = items.get(to).cloned();
    dest.selected = items
        .get((to + offset).min(items.len().saturating_sub(1)))
        .cloned();
}

/// Scroll the loaded text, else the text of a detail, by a line or a page.
fn scroll_by(app: &mut App, down: bool, page: bool) -> Option<Effect> {
    let by = if page {
        app.body_height.get().max(1)
    } else {
        1
    };
    let width = app.body_width.get();
    let step = |at: usize, len: usize| {
        if down {
            (at + by).min(len.saturating_sub(1))
        } else {
            at.saturating_sub(by)
        }
    };
    if app.detail.is_some() {
        let len = if width > 0 {
            loaded_lines(app, width).len()
        } else {
            usize::MAX
        };
        app.evidence_scroll = step(app.evidence_scroll as usize, len).min(u16::MAX as usize) as u16;
        return None;
    }
    let screen = app.stack.last()?.screen.clone();
    if screen == Screen::History {
        if page {
            page_history(app, down);
        }
        return None;
    }
    if screen != Screen::Dispatch {
        let (sel, trace) = app
            .stack
            .last()
            .map_or((None, false), |d| (d.selected.clone(), d.trace));
        let len = if width > 0 {
            screen_body(&app.queue, &screen, width, sel.as_ref(), trace, false)
                .0
                .len()
        } else {
            usize::MAX
        };
        let dest = app.stack.last_mut()?;
        dest.scroll = step(dest.scroll, len);
    }
    None
}

/// The selectable items of `screen`, in the order drawn.
fn items_in(
    q: &Queue,
    screen: &Screen,
    find: &str,
    paths: &HashMap<String, Vec<String>>,
) -> Vec<Item> {
    match screen {
        Screen::Dispatch => dispatch::items(q, find),
        Screen::History => history::items(q, find, paths),
        Screen::Plan(id) => dispatch::detail_items(q, id),
        Screen::Planning(_) => Vec::new(),
    }
}

/// The find text of a tab.
fn find_in<'a>(dispatch: &'a str, history: &'a str, screen: &Screen) -> &'a str {
    match screen {
        Screen::Dispatch => dispatch,
        Screen::History => history,
        _ => "",
    }
}

fn items_of(app: &App, screen: &Screen) -> Vec<Item> {
    let find = find_in(&app.find_dispatch, &app.find_history, screen);
    items_in(&app.queue, screen, find, &app.paths)
}

/// The body line of `item` on the screen on top; on History, its row.
fn line_of(app: &App, item: &Item) -> Option<usize> {
    let screen = &app.stack.last()?.screen;
    match screen {
        Screen::Dispatch => dispatch::line_of(&app.queue, &app.find_dispatch, item),
        Screen::History => items_of(app, screen).iter().position(|i| i == item),
        Screen::Plan(_) => {
            let width = app.body_width.get();
            let d = app.stack.last()?;
            let sel = d.selected.as_ref();
            let (_, at) = screen_body(&app.queue, screen, width, sel, d.trace, false);
            at.into_iter().find(|(i, _)| i == item).map(|(_, l)| l)
        }
        Screen::Planning(_) => None,
    }
    .filter(|_| app.body_width.get() > 0)
}

/// The plan the screen on top is about, or the one that is selected on Dispatch.
pub(super) fn selected_plan(app: &App) -> Option<&QueuedPlan> {
    let d = app.stack.last()?;
    let id = match (&d.screen, &d.selected) {
        (Screen::Plan(id), _) => id,
        (
            Screen::Dispatch | Screen::History,
            Some(Item::Plan(id) | Item::Task { plan: id, .. } | Item::Need { plan: id, .. }),
        ) => id,
        _ => return None,
    };
    app.queue.plans.iter().find(|p| &p.id == id)
}

/// The folder `hm peek` reads for the selected line of a plan detail.
pub(super) fn peek_dir(app: &App) -> Option<PathBuf> {
    let d = app.stack.last()?;
    let Screen::Plan(id) = &d.screen else {
        return None;
    };
    let q = &app.queue;
    let p = q.plans.iter().find(|p| &p.id == id)?;
    match d.selected.as_ref()? {
        Item::Task { key, .. } => {
            let t = p.tasks.iter().find(|t| &t.key == key)?;
            t.run_dir.clone().or_else(|| p.review_dir.clone())
        }
        Item::Plan(_) => p.review_dir.clone(),
        Item::Need { id, .. } => {
            let n = q.needs_you.iter().find(|n| &n.id == id)?;
            n.run_dir.clone().or_else(|| {
                let key = n.key.as_ref()?;
                p.tasks.iter().find(|t| &t.key == key)?.run_dir.clone()
            })
        }
        Item::Planning(_) => None,
    }
    .map(PathBuf::from)
}

/// The screen on top as plain text, for Claude.
pub(super) fn context(app: &App) -> String {
    let q = &app.queue;
    let Some(d) = app.stack.last() else {
        return "Nothing is selected.".into();
    };
    let screen = match (&d.screen, &d.selected) {
        (Screen::Dispatch, Some(Item::Planning(id))) => Screen::Planning(id.clone()),
        (Screen::Dispatch | Screen::History, _) => match selected_plan(app) {
            Some(p) => Screen::Plan(p.id.clone()),
            None => return "Nothing is selected.".into(),
        },
        (screen, _) => screen.clone(),
    };
    let mut out = String::new();
    for line in screen_body(q, &screen, 100, None, false, true).0 {
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        out.push_str(text.trim_end());
        out.push('\n');
    }
    out.chars().take(6000).collect()
}

/// The lines of the plan or planner run `screen` shows, and the line each
/// selectable item starts on. The item `selected` is marked with `> `.
fn screen_body(
    q: &Queue,
    screen: &Screen,
    width: usize,
    selected: Option<&Item>,
    trace: bool,
    plain: bool,
) -> (Vec<Line<'static>>, Vec<(Item, usize)>) {
    match screen {
        Screen::Plan(id) => plan_body(q, id, width, selected, trace, plain),
        Screen::Planning(id) => {
            let mut out = Vec::new();
            match q.planning.iter().find(|r| &r.id == id) {
                Some(r) => view::planning_lines(&mut out, r, width),
                None => out.push(gone(id)),
            }
            (out, Vec::new())
        }
        Screen::Dispatch | Screen::History => (Vec::new(), Vec::new()),
    }
}

fn gone(id: &str) -> Line<'static> {
    Line::raw(format!("{id} is no longer in the queue."))
}

/// A selectable line, led by `> ` when it is the selected one.
fn led(mut line: Line<'static>, on: bool) -> Line<'static> {
    line.spans
        .insert(0, Span::raw(if on { "> " } else { "  " }));
    line
}

/// The layout of a plan's tasks and what each row shows, in row order. A plan
/// that does not load is one lane with no lines, in queue order.
pub(super) fn plan_graph(p: &QueuedPlan) -> (Layout, Vec<RowTask>) {
    let layout = if p.load_error.is_some() {
        let rows = p.tasks.iter().enumerate().map(|(i, t)| Row {
            task: i,
            key: t.key.clone(),
            lane: 0,
            needs: Vec::new(),
        });
        Layout {
            rows: rows.collect(),
            lanes: 1,
        }
    } else {
        let input: Vec<TaskNeeds> = (p.tasks.iter())
            .map(|t| TaskNeeds {
                key: t.key.clone(),
                needs: t.needs.clone(),
            })
            .collect();
        graph_layout::layout(&input)
    };
    let tasks = (layout.rows.iter())
        .map(|r| {
            let t = &p.tasks[r.task];
            RowTask {
                key: t.key.clone(),
                state: t.state.clone(),
                waits_on: t.waits_on.clone(),
                pr_url: t.pr_url.clone(),
                blocking_per_round: t.blocking_per_round.clone().unwrap_or_default(),
            }
        })
        .collect();
    (layout, tasks)
}

fn plan_body(
    q: &Queue,
    id: &str,
    width: usize,
    selected: Option<&Item>,
    trace: bool,
    plain: bool,
) -> (Vec<Line<'static>>, Vec<(Item, usize)>) {
    let Some(p) = q.plans.iter().find(|p| p.id == id) else {
        return (vec![gone(id)], Vec::new());
    };
    // The terminal's own palette: no 24-bit colour here.
    let mut out = Vec::new();
    let task_lines = view::plan_lines(&mut out, false, p, width);
    // The blank line that opens a plan's lines is not wanted at the top.
    out.remove(0);
    let item = |key: &str| Item::Task {
        plan: id.to_string(),
        key: key.to_string(),
    };
    let mut at: Vec<(Item, usize)> = Vec::new();
    if plain || p.tasks.is_empty() {
        for (t, line) in p.tasks.iter().zip(task_lines) {
            at.push((item(&t.key), line - 1));
        }
    } else {
        // Where the task lines end: the lines of the plan without what follows.
        let mut head = p.clone();
        head.acceptance = None;
        head.actions.clear();
        let mut scratch = Vec::new();
        view::plan_lines(&mut scratch, false, &head, width);
        let end = scratch.len() - 1;
        let start = task_lines[0] - 1;
        let (layout, tasks) = plan_graph(p);
        let rows = layout.rows.len();
        let sel = selected.and_then(|s| (0..rows).find(|&r| *s == item(&layout.rows[r].key)));
        let tr = sel
            .filter(|_| trace)
            .map(|s| graph_trace::trace(&layout, s));
        let w = width.saturating_sub(2);
        let cells = graph_row::lane_cells(layout.lanes, w);
        let mut block: Vec<Line<'static>> = (0..rows)
            .map(|r| graph_row::row_line(&layout, r, &tasks, tr.as_ref(), cells, w))
            .collect();
        for (r, row) in layout.rows.iter().enumerate() {
            at.push((item(&row.key), start + r));
        }
        block.extend(graph_row::footer_lines(
            &layout,
            tr.as_ref(),
            sel,
            cells,
            width,
        ));
        out.splice(start..end, block);
    }
    if p.review_dir.is_some() {
        out.push(Line::default());
        at.push((Item::Plan(id.to_string()), out.len()));
        out.push(Line::raw("plan review"));
    }
    for n in q.needs_you.iter().filter(|n| n.plan == id) {
        out.push(Line::default());
        let item = Item::Need {
            plan: id.to_string(),
            id: n.id.clone(),
        };
        at.push((item, out.len()));
        view::need_lines(&mut out, n, width, true);
    }
    for (item, line) in &at {
        out[*line] = led(std::mem::take(&mut out[*line]), selected == Some(item));
    }
    (out, at)
}

/// The text loaded for the screen on top, led by what it is.
fn loaded_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let Some((what, text)) = &app.detail else {
        return Vec::new();
    };
    let mut out = vec![Line::styled(what.clone(), dim())];
    out.extend(view::wrap(text, width).into_iter().map(Line::raw));
    out
}

/// Select `item` on the current screen and keep its line in view.
fn select(app: &mut App, item: Option<Item>) {
    if app
        .stack
        .last()
        .is_some_and(|d| d.screen == Screen::History)
    {
        if let Some(dest) = app.stack.last_mut() {
            dest.selected = item;
        }
        return settle_history(app);
    }
    // Measure the body as it is drawn with the incoming selection.
    let Some(dest) = app.stack.last_mut() else {
        return;
    };
    dest.selected = item.clone();
    let line = item.as_ref().and_then(|i| line_of(app, i));
    let known = app.body_height.get() > 0;
    let height = app.body_height.get().max(1);
    let Some(dest) = app.stack.last_mut() else {
        return;
    };
    if let (Some(line), true) = (line, known) {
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
    if app.detail.is_some() {
        return None;
    }
    let items = items_of(app, &app.stack.last()?.screen);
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
    if app.detail.is_some() {
        return None;
    }
    let mut items = items_of(app, &app.stack.last()?.screen);
    let item = if last {
        items.pop()
    } else {
        items.into_iter().next()
    };
    select(app, item);
    None
}

/// Called with the queue about to replace the current one: on every screen,
/// keep the selected item when it is still listed, else take the surviving
/// item nearest to it in the old order, the later one on a tie. Only the
/// screen on top says so. The scroll of Dispatch is only clamped to the last
/// line.
pub(super) fn reselect(app: &mut App, queue: &Queue) {
    let top = app.stack.len().saturating_sub(1);
    // The tab that is not shown is kept up to date as well, without a notice;
    // a parked History is settled when it is drawn again.
    let dests = app.stack.iter_mut().chain(app.parked.iter_mut());
    for (i, dest) in dests.enumerate() {
        // Only the History on show is reselected; any other is settled when
        // it is drawn again.
        if i != top && dest.screen == Screen::History {
            continue;
        }
        dest.adopt();
        let find = find_in(&app.find_dispatch, &app.find_history, &dest.screen);
        let lens = Lens {
            find,
            paths: &app.paths,
        };
        let notice = reselect_dest(dest, &app.queue, queue, &lens);
        if i == top && notice.is_some() && !app.kept {
            app.notice = notice;
        }
    }
    // A plan that has left the queue says so; no read of it is kept or awaited.
    let gone = matches!(app.stack.last().map(|d| &d.screen),
        Some(Screen::Plan(id)) if !queue.plans.iter().any(|p| &p.id == id));
    if gone {
        app.detail = None;
        app.reading = None;
        app.evidence_scroll = 0;
    }
}

/// What a screen shows its items by.
struct Lens<'a> {
    find: &'a str,
    paths: &'a HashMap<String, Vec<String>>,
}

/// The item of `new` nearest to `sel` in the order of `old`, the later one on
/// a tie.
fn nearest(old: &[Item], new: &[Item], sel: &Item) -> Option<Item> {
    let p = old.iter().position(|i| i == sel)?;
    (1..old.len()).find_map(|d| {
        let later = old.get(p + d).filter(|i| new.contains(i));
        let earlier = p.checked_sub(d).and_then(|e| old.get(e));
        later.or(earlier.filter(|i| new.contains(i))).cloned()
    })
}

/// A refresh never changes the page of History: only the selection moves,
/// and the page is settled when History is drawn.
fn reselect_dest(dest: &mut Dest, oldq: &Queue, newq: &Queue, lens: &Lens) -> Option<String> {
    let screen = dest.screen.clone();
    match &screen {
        Screen::Dispatch => {
            let lines = dispatch::line_count(newq, lens.find);
            dest.scroll = dest.scroll.min(lines.saturating_sub(1));
        }
        // A plan that has left the queue is said so in the body; its
        // selection waits in case it comes back.
        Screen::Plan(id) if !newq.plans.iter().any(|p| &p.id == id) => return None,
        Screen::Plan(_) | Screen::History => {}
        Screen::Planning(_) => return None,
    }
    let old = items_in(oldq, &screen, lens.find, lens.paths);
    let new = items_in(newq, &screen, lens.find, lens.paths);
    let Some(sel) = dest.selected.clone() else {
        dest.selected = new.first().cloned();
        return None;
    };
    if new.contains(&sel) {
        return None;
    }
    dest.selected = nearest(&old, &new, &sel).or_else(|| new.first().cloned());
    Some(match (&screen, &sel) {
        (Screen::History, _) => format!("{} is no longer in History", sel.label()),
        (Screen::Plan(id), Item::Task { key, .. }) => format!("{key} of {id} is no longer listed"),
        (Screen::Plan(id), _) => format!("an entry of {id} is no longer listed"),
        _ => format!("{} is no longer on Dispatch", sel.label()),
    })
}

pub(crate) fn mark_span(m: Mark) -> Span<'static> {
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
    app.body_width.set(width);
    let groups = dispatch::groups(&app.queue, &app.find_dispatch);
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
    let scroll = app.stack.last().map_or(0, |d| d.scroll);
    render_lines(f, body, lines, scroll);
}

/// `lines` from the line `scroll` on, the one flagged in reverse video.
fn render_lines(f: &mut Frame, body: Rect, lines: Vec<(Line, bool)>, scroll: usize) {
    let scroll = scroll.min(lines.len().saturating_sub(1));
    for (i, (line, is_sel)) in lines
        .into_iter()
        .skip(scroll)
        .take(body.height as usize)
        .enumerate()
    {
        let mut p = Paragraph::new(line);
        if is_sel {
            p = p.style(Style::new().add_modifier(Modifier::REVERSED));
        }
        f.render_widget(p, Rect::new(body.x, body.y + i as u16, body.width, 1));
    }
}

/// The body of a plan or planner run: its lines, or the text loaded for it, or
/// a word while the text is being read.
fn draw_detail(f: &mut Frame, app: &App, body: Rect) {
    let width = body.width as usize;
    app.body_height.set(body.height as usize);
    app.body_width.set(width);
    let Some(dest) = app.stack.last() else {
        return;
    };
    let reading = app
        .reading
        .as_ref()
        .is_some_and(|p| p.screen == dest.screen);
    let (lines, selected, scroll) = if reading {
        (vec![Line::styled("reading…", dim())], None, 0)
    } else if app.detail.is_some() {
        (loaded_lines(app, width), None, app.evidence_scroll as usize)
    } else {
        let sel = dest.selected.as_ref();
        let (lines, at) = screen_body(&app.queue, &dest.screen, width, sel, dest.trace, false);
        let line = dest
            .selected
            .as_ref()
            .and_then(|s| at.iter().find(|(i, _)| i == s))
            .map(|(_, l)| *l);
        (lines, line, dest.scroll)
    };
    let lines = (lines.into_iter().enumerate())
        .map(|(i, l)| (l, Some(i) == selected))
        .collect();
    render_lines(f, body, lines, scroll);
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
    app.body_width.set(0);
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
    // The plan or planner run a detail is of.
    let here = app.stack.last().and_then(|d| match &d.screen {
        Screen::Dispatch | Screen::History => None,
        Screen::Plan(id) | Screen::Planning(id) => Some(id.as_str()),
    });
    // The tab at the bottom of the stack.
    let tab = match app.stack.first().map(|d| &d.screen) {
        Some(Screen::History) => "History",
        _ => "Dispatch",
    };
    // The cells of "BELAY", two spaces, "›" and the tab, and one space more,
    // and of " › " and the id of a detail.
    let fixed =
        5 + 2 + 1 + Span::raw(tab).width() + 1 + here.map_or(0, |id| 3 + Span::raw(id).width());
    let repo = truncate(&app.repo_name, (crumb_w as usize).saturating_sub(fixed));
    let mut crumbs = vec![
        Span::styled("BELAY", bold),
        Span::raw(format!(" {repo} › ")),
        Span::styled(tab, bold),
    ];
    if let Some(id) = here {
        crumbs.push(Span::raw(" › "));
        crumbs.push(Span::styled(id.to_string(), bold));
    }
    let crumbs = Line::from(crumbs);
    f.render_widget(
        Paragraph::new(crumbs),
        Rect::new(area.x + pad, area.y, crumb_w, 1),
    );
    let r = Rect::new(area.x + pad + inner_w - w, area.y, w, 1);
    f.render_widget(Paragraph::new(Line::from(state)), r);

    // The last row: the shortcuts, cut at the right edge.
    if area.height >= 2 {
        // The terminal's own palette: no 24-bit colour here.
        let keys = match &app.mode {
            Mode::Find => {
                let text = find_in(&app.find_dispatch, &app.find_history, &app.stack[0].screen);
                Line::from(vec![
                    Span::raw(format!("find: {text}")),
                    Span::styled(" ", Style::new().add_modifier(Modifier::REVERSED)),
                    Span::styled("  enter keep  esc clear", dim()),
                ])
            }
            Mode::Confirm { plan, typed, .. } => Line::from(vec![
                Span::raw(format!("Type {plan} to approve: {typed}  ")),
                view::person_key(false, "enter"),
                Span::raw(" approve  esc back, nothing changes"),
            ]),
            _ if app.approvable().is_some() => Line::from(vec![
                view::person_key(false, "A"),
                Span::raw(" approve  "),
                Span::styled(KEYS, dim()),
            ]),
            _ => Line::styled(KEYS, dim()),
        };
        f.render_widget(Paragraph::new(keys), row(area.height - 1));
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
        match app.stack.last().map(|d| &d.screen) {
            Some(Screen::Plan(_) | Screen::Planning(_)) => draw_detail(f, app, body),
            Some(Screen::History) => history::draw(f, app, body),
            _ => draw_dispatch(f, app, body),
        }
    }
    if app.help {
        draw_keys(f, body);
    }
    if app.mode == Mode::Write && body_h > 0 {
        draw_chat(f, app, body);
    }
    if body_h > 0 {
        draw_act(f, app, body);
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
                Span::styled(
                    view::pad_cells(k, 8),
                    Style::new().add_modifier(Modifier::BOLD),
                ),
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

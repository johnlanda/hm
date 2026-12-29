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

use super::dispatch::{self, DispatchRow, Item, Mark, PlanRow};
use super::history;
use super::view::{self, WIDE};
use super::{App, ChatLine, Dest, Effect, Mode, Pending, Screen};
use crate::queue::{Queue, QueuedPlan};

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
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && key.code == KeyCode::Char('x') {
        return app.chat_busy.then_some(Effect::Interrupt);
    }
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
    let dest = at.unwrap_or(Dest {
        screen: to.clone(),
        selected: None,
        scroll: 0,
    });
    let left = std::mem::replace(&mut app.stack[0], dest);
    app.parked = Some(left);
    if app.stack[0].selected.is_none() {
        app.stack[0].selected = items_of(app, &to).into_iter().next();
    }
    if to == Screen::History {
        app.paths_wanted = true;
    }
    // What the tab could not say while it was away; the row it takes from
    // the body must not hide the selection.
    app.notice = app.parked_notice.take();
    let height = app.body_full.get();
    if let (true, true, Some(sel)) = (
        app.notice.is_some(),
        height > 0,
        app.stack[0].selected.clone(),
    ) {
        let at = line_of_in(app, &to, &sel);
        let find = find_in(&app.find_dispatch, &app.find_history, &to);
        let h = match to {
            Screen::History => history::page_size(height - 1, find),
            _ => height - 1,
        };
        if let Some(at) = at {
            let d = &mut app.stack[0];
            d.scroll = visible(d.scroll, at, h.max(1));
        }
    }
}

/// The body line of `item` on tab `screen`; on History, its row.
fn line_of_in(app: &App, screen: &Screen, item: &Item) -> Option<usize> {
    match screen {
        Screen::Dispatch => dispatch::line_of(&app.queue, &app.find_dispatch, item),
        _ => items_of(app, screen).iter().position(|i| i == item),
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
/// take the first, and show the top of the list.
fn refilter(app: &mut App) {
    let Some(top) = app.stack.last() else {
        return;
    };
    let items = items_of(app, &top.screen);
    let kept = top.selected.clone().filter(|s| items.contains(s));
    if let Some(dest) = app.stack.last_mut() {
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
                    let first = app.queue.plans.iter().find(|p| p.id == id);
                    let first = first.and_then(|p| p.tasks.first()).map(|t| Item::Task {
                        plan: id.clone(),
                        key: t.key.clone(),
                    });
                    Dest {
                        screen: Screen::Plan(id),
                        selected: first,
                        scroll: 0,
                    }
                }
                Item::Planning(id) => Dest {
                    screen: Screen::Planning(id),
                    selected: None,
                    scroll: 0,
                },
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
            app.paths_wanted = true;
        }
    }
}

/// PageDown and PageUp on History: the page and the selection move by one
/// page, the selection keeping its place in the page.
fn page_history(app: &mut App, down: bool) {
    let height = app.body_height.get();
    let items = items_of(app, &Screen::History);
    if height == 0 || items.is_empty() {
        return;
    }
    let page = view_height(app).max(1);
    let Some(dest) = app.stack.last_mut() else {
        return;
    };
    let first = dest.scroll.min(items.len() - 1);
    let at = (dest.selected.as_ref()).and_then(|s| items.iter().position(|i| i == s));
    let offset = at.map_or(0, |i| i.saturating_sub(first)).min(page - 1);
    let to = if down {
        if first + page >= items.len() {
            return;
        }
        first + page
    } else {
        first.saturating_sub(page)
    };
    dest.scroll = to;
    dest.selected = items.get((to + offset).min(items.len() - 1)).cloned();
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
        let len = if width > 0 {
            screen_body(&app.queue, &screen, width, None).0.len()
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

/// The lines that show the rows of the screen on top: the body, but for
/// History the page.
fn view_height(app: &App) -> usize {
    match app.stack.last().map(|d| &d.screen) {
        Some(Screen::History) => history::page_size(app.body_height.get(), &app.find_history),
        _ => app.body_height.get(),
    }
}

/// The body line of `item` on the screen on top; on History, its row.
fn line_of(app: &App, item: &Item) -> Option<usize> {
    let screen = &app.stack.last()?.screen;
    match screen {
        Screen::Dispatch => dispatch::line_of(&app.queue, &app.find_dispatch, item),
        Screen::History => items_of(app, screen).iter().position(|i| i == item),
        Screen::Plan(_) => {
            let width = app.body_width.get();
            let (_, at) = screen_body(&app.queue, screen, width, None);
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
    for line in screen_body(q, &screen, 100, None).0 {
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
) -> (Vec<Line<'static>>, Vec<(Item, usize)>) {
    match screen {
        Screen::Plan(id) => plan_body(q, id, width, selected),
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

fn plan_body(
    q: &Queue,
    id: &str,
    width: usize,
    selected: Option<&Item>,
) -> (Vec<Line<'static>>, Vec<(Item, usize)>) {
    let Some(p) = q.plans.iter().find(|p| p.id == id) else {
        return (vec![gone(id)], Vec::new());
    };
    // The terminal's own palette: no 24-bit colour here.
    let mut out = Vec::new();
    let task_lines = view::plan_lines(&mut out, false, p, width);
    // The blank line that opens a plan's lines is not wanted at the top.
    out.remove(0);
    let mut at: Vec<(Item, usize)> = p
        .tasks
        .iter()
        .zip(task_lines)
        .map(|(t, line)| {
            let item = Item::Task {
                plan: id.to_string(),
                key: t.key.clone(),
            };
            (item, line - 1)
        })
        .collect();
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
        view::need_lines(&mut out, n, width);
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
    let line = item.as_ref().and_then(|i| line_of(app, i));
    let known = app.body_height.get() > 0;
    let height = view_height(app).max(1);
    let Some(dest) = app.stack.last_mut() else {
        return;
    };
    dest.selected = item;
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
    // The tab that is not shown is kept up to date as well.
    let dests = app.stack.iter_mut().chain(app.parked.iter_mut());
    for (i, dest) in dests.enumerate() {
        let find = find_in(&app.find_dispatch, &app.find_history, &dest.screen);
        // The tab not shown is paged as if no notice took a row, whatever the
        // tab shown says.
        let parked = i > top;
        let lens = Lens {
            find,
            paths: &app.paths,
            body_height: if parked {
                app.body_full.get()
            } else {
                app.body_height.get()
            },
            notice_shown: !parked && (app.notice.is_some() || app.queue_error.is_some()),
        };
        let notice = reselect_dest(dest, &app.queue, queue, &lens);
        if i == top && notice.is_some() {
            app.notice = notice;
        } else if i > top && notice.is_some() {
            // Said when the tab is shown again.
            app.parked_notice = notice;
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
    body_height: usize,
    /// Whether a notice or a queue error takes a row of the body now.
    notice_shown: bool,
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

/// History after a refresh: the selected plan is kept by id, and so is the
/// first row of the page, so the page shows the same rows.
fn reselect_history(dest: &mut Dest, oldq: &Queue, newq: &Queue, lens: &Lens) -> Option<String> {
    let old = history::items(oldq, lens.find, lens.paths);
    let new = history::items(newq, lens.find, lens.paths);
    let mut notice = None;
    match dest.selected.clone() {
        Some(sel) if new.contains(&sel) => {}
        Some(sel) => {
            let near = nearest(&old, &new, &sel);
            dest.selected = near.or_else(|| new.first().cloned());
            notice = Some(format!("{} is no longer in History", sel.label()));
        }
        None => dest.selected = new.first().cloned(),
    }
    let first = old.get(dest.scroll).and_then(|f| {
        let f = if new.contains(f) {
            Some(f.clone())
        } else {
            nearest(&old, &new, f)
        };
        f.and_then(|f| new.iter().position(|i| *i == f))
    });
    dest.scroll = first.unwrap_or(0).min(new.len().saturating_sub(1));
    let at = dest
        .selected
        .as_ref()
        .and_then(|s| new.iter().position(|i| i == s));
    if let (Some(at), true) = (at, lens.body_height > 0) {
        // A new notice takes a row from the body when none was shown.
        let lost = usize::from(notice.is_some() && !lens.notice_shown);
        let height = lens.body_height.saturating_sub(lost);
        let page = history::page_size(height, lens.find).max(1);
        dest.scroll = visible(dest.scroll, at, page);
    }
    notice
}

/// The planned paths of a plan arrived: a History that had nothing selected,
/// or had its selection filtered out, takes the first row now listed, and its
/// page keeps the selection in view.
pub(super) fn paths_changed(app: &mut App) {
    let height = app.body_height.get();
    let find = app.find_history.as_str();
    let items = history::items(&app.queue, find, &app.paths);
    let dests = app.stack.iter_mut().chain(app.parked.iter_mut());
    for dest in dests.filter(|d| d.screen == Screen::History) {
        if !dest.selected.as_ref().is_some_and(|s| items.contains(s)) {
            dest.selected = items.first().cloned();
            dest.scroll = 0;
        }
        dest.scroll = dest.scroll.min(items.len().saturating_sub(1));
        let at = (dest.selected.as_ref()).and_then(|s| items.iter().position(|i| i == s));
        if let (Some(at), true) = (at, height > 0) {
            let page = history::page_size(height, find).max(1);
            dest.scroll = visible(dest.scroll, at, page);
        }
    }
}

fn reselect_dest(dest: &mut Dest, oldq: &Queue, newq: &Queue, lens: &Lens) -> Option<String> {
    let screen = dest.screen.clone();
    match &screen {
        Screen::History => return reselect_history(dest, oldq, newq, lens),
        Screen::Dispatch => {
            let lines = dispatch::line_count(newq, lens.find);
            dest.scroll = dest.scroll.min(lines.saturating_sub(1));
        }
        // A plan that has left the queue is said so in the body; its
        // selection waits in case it comes back.
        Screen::Plan(id) if !newq.plans.iter().any(|p| &p.id == id) => return None,
        Screen::Plan(_) => {}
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
        (Screen::Plan(id), Item::Task { key, .. }) => format!("{key} of {id} is no longer listed"),
        (Screen::Plan(id), _) => format!("an entry of {id} is no longer listed"),
        _ => format!("{} is no longer on Dispatch", sel.label()),
    })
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
        let (lines, at) = screen_body(&app.queue, &dest.screen, width, dest.selected.as_ref());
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
    app.body_full.set(0);
    if area.width == 0 || area.height == 0 {
        return;
    }
    app.body_full.set(area.height.saturating_sub(2) as usize);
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
    let fixed = 5 + 2 + 1 + tab.len() + 1 + here.map_or(0, |id| 3 + Span::raw(id).width());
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

//! History, the index of finished plans of Belay: which plans are listed, in
//! which order, how a page of them is drawn. The rows come from the queue;
//! the planned paths a find can match come from `plan_snapshot`, loaded off
//! the key-handling thread.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::Paragraph;

use super::App;
use super::belay::truncate;
use super::dispatch::{Item, clean, has, plan_matches};
use crate::plan_snapshot::PlanSnapshot;
use crate::queue::{Queue, QueuedPlan};

/// A finished plan as History lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRow {
    pub id: String,
    pub goal: String,
    pub merged: usize,
    pub total: usize,
}

/// When the plan finished, else when it was approved.
fn when(p: &QueuedPlan) -> Option<i64> {
    p.finish.as_ref().and_then(|f| f.at).or(p.approved_at)
}

/// Newest first; a plan with no time last; ties by id, descending.
fn newest_first(a: &QueuedPlan, b: &QueuedPlan) -> Ordering {
    let by_time = match (when(a), when(b)) {
        (Some(x), Some(y)) => y.cmp(&x),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    };
    by_time.then_with(|| b.id.cmp(&a.id))
}

/// The number of finished plans, found or not.
pub fn finished_count(q: &Queue) -> usize {
    q.plans.iter().filter(|p| p.finished).count()
}

/// The finished plans that match `find`, in the order History lists them. A
/// plan whose paths have not loaded matches on its other words only.
pub fn rows(q: &Queue, find: &str, paths: &HashMap<String, Vec<String>>) -> Vec<HistoryRow> {
    let mut plans: Vec<&QueuedPlan> = q
        .plans
        .iter()
        .filter(|p| p.finished)
        .filter(|p| {
            plan_matches(p, find)
                || paths
                    .get(&p.id)
                    .is_some_and(|ps| ps.iter().any(|path| has(path, find)))
        })
        .collect();
    plans.sort_by(|a, b| newest_first(a, b));
    plans
        .into_iter()
        .map(|p| HistoryRow {
            id: p.id.clone(),
            goal: clean(p.goal_first_line.as_deref().unwrap_or("")),
            merged: p.tasks.iter().filter(|t| t.state == "merged").count(),
            total: p.tasks.len(),
        })
        .collect()
}

/// The selectable items, in the order drawn.
pub fn items(q: &Queue, find: &str, paths: &HashMap<String, Vec<String>>) -> Vec<Item> {
    rows(q, find, paths)
        .into_iter()
        .map(|r| Item::Plan(r.id))
        .collect()
}

/// The rows of a page in a body `height` lines high: what is left of it after
/// the heading, the find line and the paging line.
pub fn page_size(height: usize, find: &str) -> usize {
    height.saturating_sub(2 + usize::from(!find.is_empty()))
}

/// Where the selection and the page of a History with these `items` are: the
/// selection is the first row when `selected` is not shown, the page starts at
/// row 0 when `top` is not shown, and the page moves as little as it takes to
/// show the selection. Returns the row of the selection and of the page top.
pub fn place(
    items: &[Item],
    selected: Option<&Item>,
    top: Option<&Item>,
    page: usize,
) -> (usize, usize) {
    let at = |i: Option<&Item>| i.and_then(|i| items.iter().position(|x| x == i));
    let sel = at(selected).unwrap_or(0);
    let first = at(top).unwrap_or(0);
    let page = page.max(1);
    let first = if sel < first {
        sel
    } else if sel >= first + page {
        sel + 1 - page
    } else {
        first
    };
    (sel, first)
}

/// The finished plans whose paths are not loaded yet.
pub fn unloaded(q: &Queue, paths: &HashMap<String, Vec<String>>) -> Vec<String> {
    (q.plans.iter())
        .filter(|p| p.finished && !paths.contains_key(&p.id))
        .map(|p| p.id.clone())
        .collect()
}

/// The paths of every task of the plan, once each.
pub fn planned_paths(s: &PlanSnapshot) -> Vec<String> {
    let all: BTreeSet<&String> = s.tasks.iter().flat_map(|t| &t.paths).collect();
    all.into_iter().cloned().collect()
}

/// The paging line: the rows of the page, or why there are none.
fn paging(first: usize, shown: usize, matching: usize, finished: usize, find: &str) -> String {
    if matching == 0 {
        let none = if find.is_empty() || finished == 0 {
            "no finished plans"
        } else {
            "no finished plan matches"
        };
        return none.to_string();
    }
    let a = first + 1;
    let b = (first + shown).max(a - 1);
    format!("rows {a}-{b} of {matching}")
}

/// The body of History, in `body`.
pub fn draw(f: &mut Frame, app: &App, body: Rect) {
    let width = body.width as usize;
    let height = body.height as usize;
    app.body_height.set(height);
    app.body_width.set(width);
    let Some(dest) = app.stack.last() else {
        return;
    };
    let find = app.find_history.as_str();
    let rows = rows(&app.queue, find, &app.paths);
    let finished = finished_count(&app.queue);
    let page = page_size(height, find);
    // The page and the selection are settled here, against the rows shown.
    let ids: Vec<Item> = rows.iter().map(|r| Item::Plan(r.id.clone())).collect();
    let top = dest.top.borrow().clone();
    let (sel, first) = place(&ids, dest.chosen().as_ref(), top.as_ref(), page);
    *dest.top.borrow_mut() = ids.get(first).cloned();
    *dest.picked.borrow_mut() = Some(ids.get(sel).cloned());
    let selected = rows.get(sel).map(|r| r.id.as_str());
    let at = |y: usize| Rect::new(body.x, body.y + y as u16, body.width, 1);
    let dim = Style::new().fg(ratatui::style::Color::DarkGray);
    let put = |f: &mut Frame, y: usize, text: String, style: Style| {
        if y < height {
            let text = truncate(&text, width);
            f.render_widget(Paragraph::new(Span::styled(text, style)), at(y));
        }
    };
    put(
        f,
        0,
        format!("History · {finished} finished"),
        Style::new().add_modifier(Modifier::BOLD),
    );
    let mut y = 1;
    if !find.is_empty() {
        put(f, y, format!("find: {find}"), Style::new());
        y += 1;
    }
    for row in rows.iter().skip(first).take(page) {
        let on = selected == Some(row.id.as_str());
        let sel = if on { "> " } else { "  " };
        let text = format!(
            "{sel}{}  {}/{}  {}",
            row.id, row.merged, row.total, row.goal
        );
        let style = if on {
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::new()
        };
        put(f, y, text.trim_end().to_string(), style);
        y += 1;
    }
    let shown = rows.len().saturating_sub(first).min(page);
    let mut line = paging(first, shown, rows.len(), finished, find);
    if app.paths_loading {
        line.push_str("  · paths loading");
    }
    if height > 0 {
        put(f, height - 1, line, dim);
    }
}

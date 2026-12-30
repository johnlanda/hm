//! Dispatch, the plan index of Belay: which plans are shown, in which group,
//! why, and how a row is fitted to the body. Pure: no file, clock or process.

use ratatui::text::Span;

use super::belay::truncate;
use super::planning_state;
use super::view::{need_label, plan_fact};
use crate::queue::{Queue, QueuedPlan};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    NeedsYou,
    InProgress,
    Waiting,
    Planning,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::NeedsYou => "Needs you",
            Group::InProgress => "In progress",
            Group::Waiting => "Waiting",
            Group::Planning => "Planning",
        }
    }
}

/// What a task is, in one cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Merged,
    Running,
    Stalled,
    PrOpen,
    Waiting,
}

/// A thing that can be selected; it is named so that it survives a refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Plan(String),
    Planning(String),
    Task { plan: String, key: String },
    Need { plan: String, id: String },
}

impl Item {
    /// What the notice calls the item.
    pub fn label(&self) -> String {
        match self {
            Item::Plan(id) | Item::Planning(id) => id.clone(),
            Item::Task { plan, key } => format!("{plan} {key}"),
            Item::Need { id, .. } => id.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRow {
    pub id: String,
    pub goal: String,
    pub marks: Vec<Mark>,
    pub merged: usize,
    pub total: usize,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchRow {
    Plan(PlanRow),
    Planning {
        id: String,
        state: &'static str,
        goal: String,
    },
}

impl DispatchRow {
    pub fn item(&self) -> Item {
        match self {
            DispatchRow::Plan(p) => Item::Plan(p.id.clone()),
            DispatchRow::Planning { id, .. } => Item::Planning(id.clone()),
        }
    }
}

/// One line of text: runs of white space become one space. A `…` in it stays
/// until the text has to be cut; `truncate` then replaces it.
pub(super) fn clean(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn mark(state: &str) -> Mark {
    match state {
        "merged" => Mark::Merged,
        "running" => Mark::Running,
        "needs_person" | "stalled" => Mark::Stalled,
        "pr_open" => Mark::PrOpen,
        _ => Mark::Waiting,
    }
}

const GATE_NEEDS: [&str; 3] = ["gate_fails", "acceptance_gaps", "acceptance_unrun"];

fn plan_row(q: &Queue, p: &QueuedPlan) -> (Group, PlanRow) {
    let need = q.needs_you.iter().find(|n| n.plan == p.id);
    let live = p.tasks.iter().find(|t| {
        matches!(
            t.state.as_str(),
            "running" | "approved" | "pushing" | "pr_open"
        )
    });
    let (group, reason) = if let Some(n) = need {
        let label = need_label(n);
        let reason = match &n.key {
            Some(k) => format!("{k} {label}"),
            None => label.to_string(),
        };
        (Group::NeedsYou, reason)
    } else if live.is_some() || p.open_attempt {
        let reason = live.map_or("attempt open".to_string(), |t| {
            format!("{} {}", t.key, t.state)
        });
        (Group::InProgress, reason)
    } else {
        let waiting = p
            .tasks
            .iter()
            .find(|t| t.state == "planned" && t.waits_on.is_some());
        let reason = match (p.halted, waiting) {
            (Some(h), _) => h.to_string(),
            (None, Some(t)) => format!("{} waiting", t.key),
            (None, None) => plan_fact(p).to_string(),
        };
        (Group::Waiting, reason)
    };
    let row = PlanRow {
        id: p.id.clone(),
        goal: clean(p.goal_first_line.as_deref().unwrap_or("")),
        marks: p.tasks.iter().map(|t| mark(&t.state)).collect(),
        merged: p.tasks.iter().filter(|t| t.state == "merged").count(),
        total: p.tasks.len(),
        reason: clean(&reason),
    };
    (group, row)
}

/// Whether `text` is in `hay`, ignoring case. An empty `text` is in all.
pub(super) fn has(hay: &str, text: &str) -> bool {
    text.is_empty() || hay.to_lowercase().contains(&text.to_lowercase())
}

/// Whether plan `p` matches the find text: its id, the first line of its
/// goal or one of its task keys holds the text.
pub(super) fn plan_matches(p: &QueuedPlan, find: &str) -> bool {
    has(&p.id, find)
        || p.goal_first_line.as_deref().is_some_and(|g| has(g, find))
        || p.tasks.iter().any(|t| has(&t.key, find))
}

/// The groups of Dispatch in the order they are drawn, with the rows that
/// match `find`. The first three are always there; `Planning` only when there
/// are planner runs that match.
pub fn groups(q: &Queue, find: &str) -> Vec<(Group, Vec<DispatchRow>)> {
    let mut needs: Vec<(usize, DispatchRow)> = Vec::new();
    let mut progress = Vec::new();
    let mut waiting = Vec::new();
    for p in &q.plans {
        let shown = !p.finished
            || q.needs_you
                .iter()
                .any(|n| n.plan == p.id && GATE_NEEDS.contains(&n.kind));
        if !shown || !plan_matches(p, find) {
            continue;
        }
        let (group, row) = plan_row(q, p);
        let row = DispatchRow::Plan(row);
        match group {
            Group::NeedsYou => {
                let at = q.needs_you.iter().position(|n| n.plan == p.id).unwrap_or(0);
                needs.push((at, row));
            }
            Group::InProgress => progress.push(row),
            _ => waiting.push(row),
        }
    }
    needs.sort_by_key(|(at, _)| *at);
    let mut out = vec![
        (Group::NeedsYou, needs.into_iter().map(|(_, r)| r).collect()),
        (Group::InProgress, progress),
        (Group::Waiting, waiting),
    ];
    if !q.planning.is_empty() {
        let runs = (q.planning.iter())
            .filter(|r| has(&r.id, find) || has(&r.goal_first_line, find))
            .map(|r| DispatchRow::Planning {
                id: r.id.clone(),
                state: planning_state(r),
                goal: clean(&r.goal_first_line),
            });
        out.push((Group::Planning, runs.collect()));
    }
    out
}

/// Every selectable item, in the order drawn.
pub fn items(q: &Queue, find: &str) -> Vec<Item> {
    groups(q, find)
        .iter()
        .flat_map(|(_, rows)| rows.iter().map(DispatchRow::item))
        .collect()
}

/// Every selectable item of the detail of plan `id`, in the order drawn: its
/// tasks, its review when it has a folder, then the entries that need you.
pub fn detail_items(q: &Queue, id: &str) -> Vec<Item> {
    let Some(p) = q.plans.iter().find(|p| p.id == id) else {
        return Vec::new();
    };
    let (layout, _) = super::belay::plan_graph(p);
    let tasks = layout.rows.into_iter().map(|r| Item::Task {
        plan: id.to_string(),
        key: r.key,
    });
    let review = p.review_dir.is_some().then(|| Item::Plan(id.to_string()));
    let needs = q
        .needs_you
        .iter()
        .filter(|n| n.plan == id)
        .map(|n| Item::Need {
            plan: id.to_string(),
            id: n.id.clone(),
        });
    tasks.chain(review).chain(needs).collect()
}

/// The body line of `item`, counting one heading line a group.
pub fn line_of(q: &Queue, find: &str, item: &Item) -> Option<usize> {
    let mut line = 0;
    for (_, rows) in groups(q, find) {
        line += 1;
        for r in rows {
            if &r.item() == item {
                return Some(line);
            }
            line += 1;
        }
    }
    None
}

/// The number of body lines.
pub fn line_count(q: &Queue, find: &str) -> usize {
    groups(q, find).iter().map(|(_, rows)| 1 + rows.len()).sum()
}

/// A plan row fitted to a body: what is drawn of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fit {
    pub reason: String,
    pub count: String,
    pub marks: bool,
    pub goal: Option<String>,
}

/// The least the goal is given when the marks are drawn.
const GOAL_MIN: usize = 12;
/// Under this many cells the goal is left out.
const GOAL_LEAST: usize = 4;

/// Fit a row to `width` cells. The id, the reason and the count come first;
/// the goal gets at least `GOAL_MIN` cells and the marks are drawn only when
/// all of them fit beside that. The reason is cut only when the id, the
/// reason and the count alone do not fit.
pub fn fit(row: &PlanRow, width: usize) -> Fit {
    let w = |s: &str| Span::raw(s).width();
    let count = format!("{}/{}", row.merged, row.total);
    // The selection, the id, the reason and the count, and the gaps between.
    let base = 2 + w(&row.id) + 2 + w(&row.reason) + 2 + w(&count);
    if base > width {
        let keep = width.saturating_sub(base - w(&row.reason));
        return Fit {
            reason: truncate(&row.reason, keep),
            count,
            marks: false,
            goal: None,
        };
    }
    let left = width - base;
    let m = row.marks.len();
    let marks_w = if m == 0 { 0 } else { 1 + m };
    let marks = m > 0 && left >= marks_w + 2 + GOAL_MIN;
    let room = left.saturating_sub(2 + if marks { marks_w } else { 0 });
    let goal = (!row.goal.is_empty() && room >= GOAL_LEAST).then(|| truncate(&row.goal, room));
    Fit {
        reason: row.reason.clone(),
        count,
        marks,
        goal,
    }
}

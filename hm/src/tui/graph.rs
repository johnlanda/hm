//! Shared types of the task graph: layout, trace and row drawing.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskNeeds {
    pub key: String,
    pub needs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub task: usize, // index into the input slice (plan order)
    pub key: String,
    pub lane: usize,       // 0 = leftmost
    pub needs: Vec<usize>, // rows of the tasks it needs, in its needs order
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Layout {
    pub rows: Vec<Row>,
    pub lanes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kin {
    Selected,
    Upstream,
    Downstream,
    Other,
}

/// `kin` has one entry per row.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Trace {
    pub kin: Vec<Kin>,
    pub upstream: usize,
    pub downstream: usize,
}

/// What a row shows of a task; the wiring fills it from the queue's task.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RowTask {
    pub key: String,
    pub state: String,
    pub waits_on: Option<String>,
    pub pr_url: Option<String>,
    pub blocking_per_round: Vec<u32>,
}

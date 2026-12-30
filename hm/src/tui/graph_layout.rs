use super::graph::{Layout, Row, TaskNeeds};

/// Stub: one row per task in input order, all in lane 0.
pub fn layout(tasks: &[TaskNeeds]) -> Layout {
    let rows = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| Row {
            task: i,
            key: t.key.clone(),
            lane: 0,
            needs: Vec::new(),
        })
        .collect();
    Layout {
        rows,
        lanes: usize::from(!tasks.is_empty()),
    }
}

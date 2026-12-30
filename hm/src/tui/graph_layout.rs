use super::graph::{Layout, Row, TaskNeeds};
use std::collections::HashMap;

/// Rows and lanes from the keys and needs alone, so a state change never
/// moves a task. Needs that are not another task's key (or are the task's
/// own key) are ignored.
pub fn layout(tasks: &[TaskNeeds]) -> Layout {
    let mut index: HashMap<&str, usize> = HashMap::new();
    for (i, t) in tasks.iter().enumerate().rev() {
        index.insert(t.key.as_str(), i);
    }
    // Needs of each task as input indexes.
    let needs: Vec<Vec<usize>> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| {
            t.needs
                .iter()
                .filter_map(|k| index.get(k.as_str()).copied())
                .filter(|&j| tasks[j].key != tasks[i].key)
                .collect()
        })
        .collect();

    // Row order: the first task, in input order, whose needs are all placed.
    let mut order: Vec<usize> = Vec::with_capacity(tasks.len());
    let mut row_of: Vec<Option<usize>> = vec![None; tasks.len()];
    while order.len() < tasks.len() {
        let next = (0..tasks.len())
            .find(|&i| row_of[i].is_none() && needs[i].iter().all(|&j| row_of[j].is_some()));
        match next {
            Some(i) => {
                row_of[i] = Some(order.len());
                order.push(i);
            }
            None => {
                for (i, slot) in row_of.iter_mut().enumerate() {
                    if slot.is_none() {
                        *slot = Some(order.len());
                        order.push(i);
                    }
                }
            }
        }
    }
    let row = |i: usize| row_of[i].unwrap_or(0);

    // The lowest row that needs each task, in any position.
    let mut last_needer: Vec<Option<usize>> = vec![None; tasks.len()];
    for (i, ns) in needs.iter().enumerate() {
        for &j in ns {
            last_needer[j] = last_needer[j].max(Some(row(i)));
        }
    }

    let mut lane_of: Vec<Option<usize>> = vec![None; tasks.len()];
    let mut lanes = 0;
    for (r, &t) in order.iter().enumerate() {
        let inherited = needs[t]
            .first()
            .filter(|&&f| last_needer[f] <= Some(r))
            .and_then(|&f| lane_of[f]);
        lane_of[t] = Some(inherited.unwrap_or_else(|| {
            lanes += 1;
            lanes - 1
        }));
    }

    let rows = order
        .iter()
        .map(|&t| Row {
            task: t,
            key: tasks[t].key.clone(),
            lane: lane_of[t].unwrap_or(0),
            needs: needs[t].iter().map(|&j| row(j)).collect(),
        })
        .collect();
    Layout { rows, lanes }
}

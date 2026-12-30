use super::graph::{Kin, Layout, Trace};

/// Rows reachable from `start` (excluding it) along `next`, each visited once.
fn reach(n: usize, start: usize, next: &[Vec<usize>]) -> Vec<bool> {
    let mut seen = vec![false; n];
    seen[start] = true;
    let mut stack = vec![start];
    while let Some(i) = stack.pop() {
        for &j in &next[i] {
            if j < n && !seen[j] {
                seen[j] = true;
                stack.push(j);
            }
        }
    }
    seen[start] = false;
    seen
}

/// Mark the rows upstream (needed, directly or not) and downstream (needing,
/// directly or not) of `selected`. A row on a cycle with `selected` is
/// `Upstream`.
pub fn trace(layout: &Layout, selected: usize) -> Trace {
    let n = layout.rows.len();
    let mut kin = vec![Kin::Other; n];
    if selected >= n {
        return Trace {
            kin,
            upstream: 0,
            downstream: 0,
        };
    }
    let needs: Vec<Vec<usize>> = layout.rows.iter().map(|r| r.needs.clone()).collect();
    let mut needed_by = vec![Vec::new(); n];
    for (i, ns) in needs.iter().enumerate() {
        for &j in ns.iter().filter(|&&j| j < n) {
            needed_by[j].push(i);
        }
    }
    let up = reach(n, selected, &needs);
    let down = reach(n, selected, &needed_by);
    let (mut upstream, mut downstream) = (0, 0);
    for i in 0..n {
        if i == selected {
            kin[i] = Kin::Selected;
        } else if up[i] {
            kin[i] = Kin::Upstream;
            upstream += 1;
        } else if down[i] {
            kin[i] = Kin::Downstream;
            downstream += 1;
        }
    }
    Trace {
        kin,
        upstream,
        downstream,
    }
}

//! Tracing a task's ancestors and descendants in hand-written layouts.

use hm::tui::graph::{Kin, Layout, Row};
use hm::tui::graph_trace::trace;

fn layout(needs: &[&[usize]]) -> Layout {
    let rows = needs
        .iter()
        .enumerate()
        .map(|(i, n)| Row {
            task: i,
            key: format!("t{i}"),
            lane: 0,
            needs: n.to_vec(),
        })
        .collect();
    Layout { rows, lanes: 1 }
}

use Kin::{Downstream as D, Other as O, Selected as S, Upstream as U};

#[test]
fn one_task() {
    let t = trace(&layout(&[&[]]), 0);
    assert_eq!(t.kin, vec![S]);
    assert_eq!((t.upstream, t.downstream), (0, 0));
}

#[test]
fn middle_of_a_chain() {
    let t = trace(&layout(&[&[], &[0], &[1]]), 1);
    assert_eq!(t.kin, vec![U, S, D]);
    assert_eq!((t.upstream, t.downstream), (1, 1));
}

#[test]
fn fork_and_join() {
    // a <- {b, c} <- d, selecting b.
    let t = trace(&layout(&[&[], &[0], &[0], &[1, 2]]), 1);
    assert_eq!(t.kin, vec![U, S, O, D]);
    assert_eq!((t.upstream, t.downstream), (1, 1));
}

#[test]
fn top_of_a_stack() {
    let t = trace(&layout(&[&[], &[0], &[1]]), 0);
    assert_eq!(t.kin, vec![S, D, D]);
    assert_eq!((t.upstream, t.downstream), (0, 2));
}

#[test]
fn selected_out_of_range() {
    let t = trace(&layout(&[&[], &[0]]), 5);
    assert_eq!(t.kin, vec![O, O]);
    assert_eq!((t.upstream, t.downstream), (0, 0));
}

#[test]
fn cycle_terminates() {
    let t = trace(&layout(&[&[1], &[0]]), 0);
    assert_eq!(t.kin, vec![S, U]);
}

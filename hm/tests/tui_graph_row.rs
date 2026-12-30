use hm::tui::graph::{Kin, Layout, Row, RowTask, Trace};
use hm::tui::graph_row::{footer_lines, lane_cells, row_line};
use ratatui::style::Modifier;
use ratatui::text::Line;

fn t(key: &str, state: &str) -> RowTask {
    RowTask {
        key: key.into(),
        state: state.into(),
        ..Default::default()
    }
}

fn layout(rows: &[(&str, usize, &[usize])]) -> Layout {
    let lanes = rows.iter().map(|r| r.1 + 1).max().unwrap_or(0);
    let rows = rows
        .iter()
        .enumerate()
        .map(|(i, (k, l, n))| Row {
            task: i,
            key: k.to_string(),
            lane: *l,
            needs: n.to_vec(),
        })
        .collect();
    Layout { rows, lanes }
}

fn text(l: &Line) -> String {
    l.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn rows(l: &Layout, tasks: &[RowTask], w: usize) -> Vec<String> {
    let lc = lane_cells(l.lanes, w);
    (0..l.rows.len())
        .map(|r| text(&row_line(l, r, tasks, None, lc, w)))
        .collect()
}

fn merged3() -> Vec<RowTask> {
    vec![t("a", "merged"), t("b", "merged"), t("c", "merged")]
}

#[test]
fn chain_has_no_line() {
    let l = layout(&[("a", 0, &[]), ("b", 0, &[0]), ("c", 0, &[1])]);
    for r in rows(&l, &merged3(), 80) {
        assert!(r.starts_with("✓ "), "{r}");
    }
}

#[test]
fn fork_tee_and_dashed() {
    let l = layout(&[("a", 0, &[]), ("b", 1, &[0]), ("c", 0, &[0])]);
    let r = rows(&l, &merged3(), 80);
    assert!(r[0].starts_with("✓    a"), "{}", r[0]);
    assert!(r[1].starts_with("├─✓"), "{}", r[1]);
    let mut ts = merged3();
    ts[1].state = "planned".into();
    assert!(rows(&l, &ts, 80)[1].starts_with("├┄"));
}

#[test]
fn join_lines() {
    let l = layout(&[("a", 0, &[]), ("b", 1, &[]), ("c", 1, &[1, 0])]);
    let r = rows(&l, &merged3(), 80);
    assert!(r[1].starts_with("│ ✓"), "{}", r[1]);
    assert!(r[2].starts_with("╰─✓"), "{}", r[2]);
    let mut ts = merged3();
    ts[2].state = "planned".into();
    let r = rows(&l, &ts, 80);
    assert!(r[1].starts_with("┆ ✓"), "{}", r[1]);
    assert!(r[2].starts_with("╰┄·"), "{}", r[2]);
}

#[test]
fn reasons_and_order() {
    let l = layout(&[("a", 0, &[]), ("b", 0, &[0])]);
    let mut ts = vec![t("a", "pr_open"), t("b", "running")];
    ts[0].pr_url = Some("https://x/pull/12".into());
    ts[0].waits_on = ts[0].pr_url.clone();
    ts[1].blocking_per_round = vec![4, 2, 0];
    let r = rows(&l, &ts, 80);
    assert_eq!(r[0], "◆  a  ◆ pr_open  #12");
    assert_eq!(r[1], "▶  b  ▶ running  rounds 4→2→0");
}

#[test]
fn folded_lanes() {
    let keys: Vec<String> = (0..12).map(|i| format!("k{i}")).collect();
    let needs: [&[usize]; 2] = [&[], &[0, 1]];
    let specs: Vec<(&str, usize, &[usize])> = keys
        .iter()
        .enumerate()
        .map(|(i, k)| (k.as_str(), i, needs[usize::from(i == 11)]))
        .collect();
    let l = layout(&specs);
    let ts: Vec<RowTask> = keys.iter().map(|k| t(k, "merged")).collect();
    let lc = lane_cells(12, 20);
    assert_eq!(lc, 5);
    assert!(text(&row_line(&l, 3, &ts, None, lc, 20)).contains("+12"));
    let f = footer_lines(&l, None, Some(11), lc, 20);
    assert!(f.iter().any(|x| text(x).starts_with("needs: k0")));
}

#[test]
fn dashed_vertical_crossed_by_solid_horizontal_is_solid() {
    let l = layout(&[("x", 0, &[]), ("y", 1, &[]), ("z", 2, &[0]), ("q", 1, &[1])]);
    let mut ts: Vec<RowTask> = ["x", "y", "z", "q"].map(|k| t(k, "merged")).to_vec();
    ts[3].state = "planned".into();
    assert!(rows(&l, &ts, 80)[2].starts_with("╰─│─"));
}

#[test]
fn long_needed_key_wraps_by_cells() {
    let long = "k".repeat(30);
    let keys: Vec<String> = (0..12)
        .map(|i| {
            if i == 0 {
                long.clone()
            } else {
                format!("k{i}")
            }
        })
        .collect();
    let needs: [&[usize]; 2] = [&[], &[0]];
    let specs: Vec<(&str, usize, &[usize])> = keys
        .iter()
        .enumerate()
        .map(|(i, k)| (k.as_str(), i, needs[usize::from(i == 11)]))
        .collect();
    let f = footer_lines(&layout(&specs), None, Some(11), lane_cells(12, 20), 20);
    let wrapped: Vec<String> = f.iter().skip(1).map(text).collect();
    assert!(
        wrapped.iter().all(|s| s.chars().count() <= 20),
        "{wrapped:?}"
    );
    assert!(wrapped.concat().contains(&long));
}

#[test]
fn trace_words_dim_and_count() {
    let l = layout(&[
        ("a", 0, &[]),
        ("b", 0, &[0]),
        ("c", 0, &[1]),
        ("d", 0, &[2]),
    ]);
    let ts: Vec<RowTask> = ["a", "b", "c", "d"].map(|k| t(k, "merged")).to_vec();
    let kin = vec![Kin::Upstream, Kin::Selected, Kin::Downstream, Kin::Other];
    let tr = Trace {
        kin,
        upstream: 3,
        downstream: 2,
    };
    let rl = |r| row_line(&l, r, &ts, Some(&tr), 2, 80);
    for (r, word) in ["upstream", "selected", "downstream", "other branch"]
        .iter()
        .enumerate()
    {
        assert!(text(&rl(r)).ends_with(word), "{r}");
    }
    let dim = |r: usize| {
        rl(r)
            .spans
            .iter()
            .all(|s| s.style.add_modifier.contains(Modifier::DIM))
    };
    assert!(dim(3) && !dim(0) && !dim(1) && !dim(2));
    let f = footer_lines(&l, Some(&tr), None, 2, 80);
    assert_eq!(text(f.last().unwrap()), "upstream 3 · downstream 2");
}

#[test]
fn tiny_widths_do_not_panic() {
    let l = layout(&[("a", 0, &[]), ("b", 1, &[0])]);
    let ts = vec![t("a", "merged"), t("b", "merged")];
    for w in [0, 1] {
        let lc = lane_cells(l.lanes, w);
        for r in 0..2 {
            let _ = row_line(&l, r, &ts, None, lc, w);
        }
        let _ = footer_lines(&l, None, Some(1), lc, w);
    }
}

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
fn trace_words_dim_and_count() {
    let l = layout(&[("a", 0, &[]), ("b", 0, &[0])]);
    let ts = vec![t("a", "merged"), t("b", "merged")];
    let tr = Trace {
        kin: vec![Kin::Selected, Kin::Other],
        upstream: 3,
        downstream: 2,
    };
    assert!(text(&row_line(&l, 0, &ts, Some(&tr), 2, 80)).ends_with("selected"));
    let o = row_line(&l, 1, &ts, Some(&tr), 2, 80);
    assert!(text(&o).ends_with("other branch"));
    assert!(
        o.spans
            .iter()
            .all(|s| s.style.add_modifier.contains(Modifier::DIM))
    );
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

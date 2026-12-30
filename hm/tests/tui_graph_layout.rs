use hm::tui::graph::{Layout, TaskNeeds};
use hm::tui::graph_layout::layout;

fn t(key: &str, needs: &[&str]) -> TaskNeeds {
    TaskNeeds {
        key: key.to_string(),
        needs: needs.iter().map(|s| s.to_string()).collect(),
    }
}

fn lanes_of(l: &Layout) -> Vec<usize> {
    l.rows.iter().map(|r| r.lane).collect()
}

fn keys_of(l: &Layout) -> Vec<&str> {
    l.rows.iter().map(|r| r.key.as_str()).collect()
}

#[test]
fn one_task() {
    let l = layout(&[t("a", &[])]);
    assert_eq!(l.rows.len(), 1);
    assert_eq!((l.rows[0].task, l.rows[0].lane), (0, 0));
    assert_eq!(l.lanes, 1);
}

#[test]
fn chain_keeps_one_lane() {
    let l = layout(&[t("a", &[]), t("b", &["a"]), t("c", &["b"])]);
    assert_eq!(keys_of(&l), ["a", "b", "c"]);
    assert_eq!(lanes_of(&l), [0, 0, 0]);
    assert_eq!(l.lanes, 1);
    assert_eq!(l.rows[2].needs, [1]);
}

#[test]
fn fork_and_join() {
    let l = layout(&[t("a", &[]), t("b", &["a"]), t("c", &["a"])]);
    assert_eq!(lanes_of(&l), [0, 1, 0]);
    assert_eq!(l.lanes, 2);

    let l = layout(&[
        t("a", &[]),
        t("b", &["a"]),
        t("c", &["a"]),
        t("d", &["b", "c"]),
    ]);
    assert_eq!(lanes_of(&l), [0, 1, 0, 1]);
    assert_eq!(l.lanes, 2);
    assert_eq!(l.rows[3].needs, [1, 2]);
}

#[test]
fn stack_out_of_order() {
    let l = layout(&[t("c", &["b"]), t("b", &["a"]), t("a", &[])]);
    assert_eq!(keys_of(&l), ["a", "b", "c"]);
    assert_eq!(l.rows.iter().map(|r| r.task).collect::<Vec<_>>(), [2, 1, 0]);
    assert_eq!(lanes_of(&l), [0, 0, 0]);
}

#[test]
fn more_lanes_than_fit() {
    let tasks: Vec<_> = (0..12).map(|i| t(&format!("k{i}"), &[])).collect();
    let l = layout(&tasks);
    assert_eq!(l.lanes, 12);
    assert_eq!(lanes_of(&l), (0..12).collect::<Vec<_>>());
}

#[test]
fn long_key_lays_out_like_a_short_one() {
    let long = "k".repeat(60);
    let a = layout(&[t("a", &[]), t("b", &["a"]), t("c", &["a"])]);
    let b = layout(&[t(&long, &[]), t("b", &[&long]), t("c", &[&long])]);
    assert_eq!(lanes_of(&a), lanes_of(&b));
    assert_eq!(a.lanes, b.lanes);
    assert_eq!(b.rows[0].key, long);
}

#[test]
fn unknown_and_own_needs_are_ignored() {
    let l = layout(&[t("a", &["a", "zzz"]), t("b", &["zzz", "a"])]);
    assert_eq!(l.rows[0].needs, Vec::<usize>::new());
    assert_eq!(l.rows[1].needs, [0]);
    assert_eq!(lanes_of(&l), [0, 0]);
}

#[test]
fn cycle_places_the_rest_in_input_order() {
    let l = layout(&[t("a", &["b"]), t("b", &["a"]), t("c", &[])]);
    assert_eq!(keys_of(&l), ["c", "a", "b"]);
}

#[test]
fn layout_is_the_same_when_laid_out_twice() {
    let tasks = [t("a", &[]), t("b", &["a"]), t("c", &["a"])];
    assert_eq!(layout(&tasks), layout(&tasks));
}

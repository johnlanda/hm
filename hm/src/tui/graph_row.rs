use ratatui::text::Line;

use super::graph::{Layout, RowTask, Trace};

pub fn lane_cells(lanes: usize, width: usize) -> usize {
    (2 * lanes).min(width / 4)
}

/// `tasks[i]` is the task of layout row i; the row drawn is `tasks[row]`.
pub fn row_line(
    _layout: &Layout,
    row: usize,
    tasks: &[RowTask],
    _trace: Option<&Trace>,
    _lane_cells: usize,
    width: usize,
) -> Line<'static> {
    Line::from(tasks[row].key.chars().take(width).collect::<String>())
}

pub fn footer_lines(
    _layout: &Layout,
    _trace: Option<&Trace>,
    _selected: Option<usize>,
    _lane_cells: usize,
    _width: usize,
) -> Vec<Line<'static>> {
    Vec::new()
}

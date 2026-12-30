use super::graph::{Kin, Layout, Trace};

/// Stub: the selected row is `Selected`, every other row `Other`.
pub fn trace(layout: &Layout, selected: usize) -> Trace {
    let kin = (0..layout.rows.len())
        .map(|i| {
            if i == selected {
                Kin::Selected
            } else {
                Kin::Other
            }
        })
        .collect();
    Trace {
        kin,
        upstream: 0,
        downstream: 0,
    }
}

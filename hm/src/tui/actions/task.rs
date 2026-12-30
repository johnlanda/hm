use std::path::Path;

use super::{Action, Prepared, Run};
use crate::queue::Queue;
use crate::tui::dispatch::Item;

pub fn action(_q: &Queue, _item: &Item, _name: &str) -> Option<Action> {
    None
}

pub fn prepare(_repo: &Path, _a: &Action, _run: Run) -> Option<Result<Prepared, String>> {
    None
}

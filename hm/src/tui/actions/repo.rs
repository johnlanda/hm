use std::path::{Path, PathBuf};

use super::{Action, Prepared, Run};
use crate::queue::Queue;

pub fn offered(_q: &Queue) -> Vec<Action> {
    Vec::new()
}

pub fn prepare(_repo: &Path, _a: &Action, _run: Run) -> Option<Result<Prepared, String>> {
    None
}

pub fn start_supervisor(_repo: &Path) -> Result<PathBuf, String> {
    Err("not yet".into())
}

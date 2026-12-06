//! Folders holding `hm`'s stored data are closed to other local users.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Create `dir` and its missing parents, then set `dir` itself to mode 0700.
pub fn create_dir_all(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

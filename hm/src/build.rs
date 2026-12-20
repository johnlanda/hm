//! Which build of hm a process runs: the size and modification time of its
//! executable, read with `std::fs::metadata`. No hashing and no build script.
//!
//! The limit: two builds differ in identity only if their size or mtime
//! differs, so a different build copied with its size and mtime kept would
//! not be seen, and which of two builds is newer is not told.

use std::path::Path;
use std::time::UNIX_EPOCH;

/// "<len>-<mtime secs>.<mtime nanos, 9 digits>" of the file at `path`; None when its metadata or mtime cannot be read.
pub fn identity_of(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let since = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(format!(
        "{}-{}.{:09}",
        meta.len(),
        since.as_secs(),
        since.subsec_nanos()
    ))
}

/// identity_of(std::env::current_exe()); None when that fails.
pub fn current() -> Option<String> {
    identity_of(&std::env::current_exe().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_has_the_documented_shape() {
        let id = current().unwrap();
        let (len, time) = id.split_once('-').unwrap();
        let (secs, nanos) = time.split_once('.').unwrap();
        assert!(len.parse::<u64>().is_ok() && secs.parse::<u64>().is_ok());
        assert_eq!(nanos.len(), 9);
        assert_eq!(identity_of(Path::new("/no/such/file")), None);
    }
}

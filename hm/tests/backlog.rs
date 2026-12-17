//! The per-repository backlog against a real temporary Git repository.

mod common;

use std::path::Path;
use std::process::Command;

use common::TempDir;
use hm::backlog::*;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn repo(dir: &TempDir) -> std::path::PathBuf {
    repo_at(dir.0.join("repo"))
}

fn repo_at(repo: std::path::PathBuf) -> std::path::PathBuf {
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "hm test"]);
    git(&repo, &["config", "user.email", "hm@example.invalid"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README"), "base").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    repo
}

fn entry(title: &str, severity: Severity, created: i64) -> NewEntry {
    NewEntry {
        title: title.to_string(),
        detail: String::new(),
        severity,
        filed_by: Filer::Reviewer,
        source_run: None,
        source_key: None,
        commit: None,
        created,
    }
}

#[test]
fn open_creates_the_database_under_the_common_git_dir() {
    let dir = TempDir::new("backlog-open");
    let repo = repo(&dir);
    let sub = repo.join("src");
    std::fs::create_dir_all(&sub).unwrap();
    let b = Backlog::open(&sub).unwrap();
    let expected = std::fs::canonicalize(repo.join(".git"))
        .unwrap()
        .join("hm")
        .join("backlog.db");
    assert!(expected.is_file());
    assert_eq!(b.path(), expected);
}

#[test]
fn a_worktree_shares_the_backlog() {
    let dir = TempDir::new("backlog-wt");
    let repo = repo(&dir);
    let wt = dir.0.join("wt");
    git(
        &repo,
        &["worktree", "add", "-q", "-b", "other", wt.to_str().unwrap()],
    );
    let id = Backlog::open(&repo)
        .unwrap()
        .file(&entry("shared", Severity::Minor, 1))
        .unwrap();
    let from_wt = Backlog::open(&wt).unwrap();
    assert_eq!(from_wt.path(), Backlog::open(&repo).unwrap().path());
    assert_eq!(from_wt.get(id).unwrap().unwrap().title, "shared");
    assert!(!wt.join(".git").is_dir(), "no database in the worktree");
}

#[test]
fn filing_with_a_source_is_idempotent() {
    let dir = TempDir::new("backlog-idem");
    let mut b = Backlog::open(repo(&dir)).unwrap();
    let mut e = entry("first", Severity::Minor, 1);
    e.source_run = Some("run1".into());
    e.source_key = Some("k".into());
    let id = b.file(&e).unwrap();
    e.title = "changed".into();
    e.severity = Severity::Serious;
    e.created = 99;
    assert_eq!(b.file(&e).unwrap(), id);
    let got = b.get(id).unwrap().unwrap();
    assert_eq!(got.title, "first");
    assert_eq!(got.severity, Severity::Minor);
    assert_eq!(got.created, 1);
    assert_eq!(b.list(Filter::All).unwrap().len(), 1);
    // A retry with an unusable title still returns the existing id.
    e.title = "  ".into();
    assert_eq!(b.file(&e).unwrap(), id);
    e.title = "two\nlines".into();
    assert_eq!(b.file(&e).unwrap(), id);
    assert_eq!(b.get(id).unwrap().unwrap().title, "first");
    e.title = "changed".into();
    // A different key, or a different run, is a new entry.
    e.source_key = Some("k2".into());
    assert_ne!(b.file(&e).unwrap(), id);
    e.source_run = Some("run2".into());
    e.source_key = Some("k".into());
    assert_ne!(b.file(&e).unwrap(), id);
    // Without a source, always new.
    let plain = entry("same", Severity::Minor, 2);
    assert_ne!(b.file(&plain).unwrap(), b.file(&plain).unwrap());
    // Only half a source is not enough to dedupe.
    let mut half = entry("half", Severity::Minor, 3);
    half.source_run = Some("run1".into());
    assert_ne!(b.file(&half).unwrap(), b.file(&half).unwrap());
}

#[test]
fn list_is_serious_first_then_oldest_first() {
    let dir = TempDir::new("backlog-order");
    let mut b = Backlog::open(repo(&dir)).unwrap();
    let m1 = b.file(&entry("m1", Severity::Minor, 1)).unwrap();
    let s3 = b.file(&entry("s3", Severity::Serious, 3)).unwrap();
    let m2 = b.file(&entry("m2", Severity::Minor, 2)).unwrap();
    let s2 = b.file(&entry("s2", Severity::Serious, 2)).unwrap();
    fn ids(b: &Backlog, f: Filter) -> Vec<i64> {
        b.list(f).unwrap().into_iter().map(|e| e.id).collect()
    }
    assert_eq!(ids(&b, Filter::Open), vec![s2, s3, m1, m2]);
    b.close(s2, Closing::Done, None, 10).unwrap();
    assert_eq!(ids(&b, Filter::Open), vec![s3, m1, m2]);
    assert_eq!(ids(&b, Filter::All), vec![s2, s3, m1, m2]);
}

#[test]
fn close_records_status_time_and_note_and_errors_twice() {
    let dir = TempDir::new("backlog-close");
    let mut b = Backlog::open(repo(&dir)).unwrap();
    let id = b.file(&entry("t", Severity::Minor, 1)).unwrap();
    b.close(id, Closing::Dismissed, Some("not a bug"), 50)
        .unwrap();
    let e = b.get(id).unwrap().unwrap();
    assert_eq!(e.status, Status::Dismissed);
    assert_eq!(e.closed, Some(50));
    assert_eq!(e.note.as_deref(), Some("not a bug"));
    let again = b.close(id, Closing::Done, None, 60).unwrap_err();
    assert!(again.to_string().contains("already dismissed"), "{again}");
    assert_eq!(b.get(id).unwrap().unwrap().closed, Some(50));
    let unknown = b.close(999, Closing::Done, None, 60).unwrap_err();
    assert!(
        unknown.to_string().contains("no backlog entry 999"),
        "{unknown}"
    );
    assert!(b.get(999).unwrap().is_none());
}

fn hm_backlog(repo: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_hm"))
        .arg("backlog")
        .args(args)
        .arg("--repo")
        .arg(repo)
        .output()
        .unwrap()
}

fn one_json_line(out: &std::process::Output) -> serde_json::Value {
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout.clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    serde_json::from_str(&text).unwrap()
}

/// The directory, the repository, and the id filed for the serious entry.
fn json_fixture(name: &str) -> (TempDir, std::path::PathBuf, i64) {
    let dir = TempDir::new(name);
    let r = repo(&dir);
    let mut b = Backlog::open(&r).unwrap();
    let mut minor = entry("minor", Severity::Minor, 1_797_000_000);
    minor.filed_by = Filer::Person;
    b.file(&minor).unwrap();
    let mut serious = entry("serious", Severity::Serious, 1_797_000_005);
    serious.detail = "why".into();
    serious.source_run = Some("run".into());
    serious.source_key = Some("key".into());
    serious.commit = Some("abc".into());
    let serious_id = b.file(&serious).unwrap();
    let old = b
        .file(&entry("old", Severity::Minor, 1_796_000_000))
        .unwrap();
    b.close(old, Closing::Dismissed, Some("nope"), 1_797_000_100)
        .unwrap();
    (dir, r, serious_id)
}

#[test]
fn list_json_prints_open_entries_in_order() {
    let (_d, r, serious_id) = json_fixture("backlog-json");
    let v = one_json_line(&hm_backlog(&r, &["list", "--json"]));
    assert_eq!(v["version"], 1);
    let entries = v["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[0],
        serde_json::json!({"id": serious_id, "title": "serious", "detail": "why",
            "status": "open", "severity": "serious", "filed_by": "reviewer",
            "created": 1_797_000_005_i64, "source_run": "run", "source_key": "key",
            "commit": "abc", "closed": null, "note": null})
    );
    assert_eq!(entries[1]["title"], "minor");
    assert_eq!(entries[1]["filed_by"], "person");
    assert!(entries[1]["source_run"].is_null());
}

#[test]
fn list_all_json_includes_closed_entries() {
    let (_d, r, _) = json_fixture("backlog-json-all");
    let v = one_json_line(&hm_backlog(&r, &["list", "--all", "--json"]));
    let want = Backlog::open(&r).unwrap().list(Filter::All).unwrap();
    let entries = v["entries"].as_array().unwrap();
    let got: Vec<i64> = entries.iter().map(|e| e["id"].as_i64().unwrap()).collect();
    let want_ids: Vec<i64> = want.iter().map(|e| e.id).collect();
    assert_eq!(got, want_ids);
    let titles: Vec<&str> = entries
        .iter()
        .map(|e| e["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["serious", "old", "minor"]);
    let closed = entries.iter().find(|e| e["title"] == "old").unwrap();
    assert_eq!(closed["status"], "dismissed");
    assert_eq!(closed["closed"], 1_797_000_100_i64);
    assert_eq!(closed["note"], "nope");
}

#[test]
fn list_json_on_an_empty_backlog() {
    let dir = TempDir::new("backlog-json-empty");
    let v = one_json_line(&hm_backlog(&repo(&dir), &["list", "--json"]));
    assert_eq!(v, serde_json::json!({"version": 1, "entries": []}));
}

#[test]
fn show_json_is_still_refused() {
    let (_d, r, _) = json_fixture("backlog-show-json");
    assert!(
        !hm_backlog(&r, &["show", "--id", "1", "--json"])
            .status
            .success()
    );
}

#[test]
fn a_path_outside_a_repository_is_an_error() {
    let dir = TempDir::new("backlog-outside");
    let err = match Backlog::open(&dir.0) {
        Ok(_) => panic!("opened a backlog outside a repository"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("not inside a Git repository"), "{err}");
    assert!(Backlog::open(dir.0.join("missing")).is_err());
}

#[test]
fn an_empty_or_multiline_title_is_rejected() {
    let dir = TempDir::new("backlog-title");
    let mut b = Backlog::open(repo(&dir)).unwrap();
    assert!(b.file(&entry("", Severity::Minor, 1)).is_err());
    assert!(b.file(&entry("  \t ", Severity::Minor, 1)).is_err());
    assert!(b.file(&entry("two\nlines", Severity::Minor, 1)).is_err());
    assert!(b.list(Filter::All).unwrap().is_empty());
    let id = b.file(&entry("  padded  ", Severity::Minor, 1)).unwrap();
    assert_eq!(b.get(id).unwrap().unwrap().title, "padded");
}

#[test]
fn a_common_dir_path_that_is_not_utf8_is_kept_intact() {
    use std::os::unix::ffi::OsStringExt;
    let dir = TempDir::new("backlog-bytes");
    let mut name = b"repo-".to_vec();
    name.push(0xff);
    let main = dir.0.join(std::ffi::OsString::from_vec(name));
    // Some filesystems (APFS) refuse such names; there is nothing to test then.
    if std::fs::create_dir_all(&main).is_err() {
        return;
    }
    let main = repo_at(main);
    let wt = dir.0.join("wt");
    git(
        &main,
        &["worktree", "add", "-q", "-b", "other", wt.to_str().unwrap()],
    );
    let b = Backlog::open(&wt).unwrap();
    let expected = std::fs::canonicalize(main.join(".git"))
        .unwrap()
        .join("hm")
        .join("backlog.db");
    assert_eq!(b.path(), expected);
    assert!(!wt.join("hm").exists());
}

#[test]
fn a_symlink_file_is_searched_from_where_it_lives() {
    let dir = TempDir::new("backlog-symlink");
    let a = repo_at(dir.0.join("a"));
    let b = repo_at(dir.0.join("b"));
    std::os::unix::fs::symlink(b.join("README"), a.join("link")).unwrap();
    let opened = Backlog::open(a.join("link")).unwrap();
    let in_a = Backlog::open(&a).unwrap();
    let in_b = Backlog::open(&b).unwrap();
    assert_eq!(opened.path(), in_a.path());
    assert_ne!(opened.path(), in_b.path());
    // A plain file works too.
    assert_eq!(Backlog::open(b.join("README")).unwrap().path(), in_b.path());
}

#[test]
fn a_dangling_symlink_is_a_path_in_its_repository() {
    let dir = TempDir::new("backlog-dangling");
    let a = repo_at(dir.0.join("a"));
    let b = repo_at(dir.0.join("b"));
    std::os::unix::fs::symlink(b.join("missing"), a.join("dangling")).unwrap();
    let opened = Backlog::open(a.join("dangling")).unwrap();
    assert_eq!(opened.path(), Backlog::open(&a).unwrap().path());
    assert!(Backlog::open(a.join("nothing-here")).is_err());
}

#[test]
fn many_processes_can_open_and_file_in_a_fresh_backlog() {
    let dir = TempDir::new("backlog-race");
    let repo = repo(&dir);
    for _round in 0..5 {
        let _ = std::fs::remove_dir_all(repo.join(".git/hm"));
        let start = std::sync::Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|n| {
                let (repo, start) = (repo.clone(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    let mut b = Backlog::open(&repo).unwrap();
                    b.file(&entry(&format!("t{n}"), Severity::Minor, n))
                        .unwrap()
                })
            })
            .collect();
        let mut ids: Vec<i64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 8);
    }
}

#[test]
fn a_repo_argument_that_is_not_utf8_does_not_panic() {
    use std::os::unix::ffi::OsStringExt;
    let dir = TempDir::new("backlog-cli-bytes");
    let mut name = b"repo-".to_vec();
    name.push(0xff);
    let main = dir.0.join(std::ffi::OsString::from_vec(name));
    if std::fs::create_dir_all(&main).is_err() {
        return; // the filesystem refuses such names
    }
    let main = repo_at(main);
    let out = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["backlog", "list", "--repo"])
        .arg(&main)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("The backlog is empty."));
    assert!(main.join(".git/hm/backlog.db").is_file());
    // A title is still required to be text.
    let bad = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["backlog", "add", "--title"])
        .arg(std::ffi::OsString::from_vec(vec![b'a', 0xff]))
        .arg("--repo")
        .arg(&main)
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(!String::from_utf8_lossy(&bad.stderr).contains("panicked"));
}

fn hm_add(repo: &Path, git_dir: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["backlog", "add", "--title", "x", "--repo"])
        .arg(repo)
        .env("GIT_DIR", git_dir)
        .env("GIT_WORK_TREE", git_dir.parent().unwrap())
        .output()
        .unwrap()
}

#[test]
fn git_environment_does_not_override_the_supplied_path() {
    let dir = TempDir::new("backlog-env");
    let a = repo_at(dir.0.join("a"));
    let outside = dir.0.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let out = hm_add(&outside, &a.join(".git"));
    assert!(!out.status.success());
    assert!(
        !a.join(".git/hm").exists(),
        "wrote into the other repository"
    );

    let b = repo_at(dir.0.join("b"));
    let out = hm_add(&b, &a.join(".git"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(b.join(".git/hm/backlog.db").is_file());
    assert!(!a.join(".git/hm").exists());
}

#[test]
fn a_finding_with_a_nul_does_not_block_the_ones_after_it() {
    let mut h = common::Harness::new();
    let rr = h.first_request();
    let g = h.claim(rr);
    let find = |key: &str, summary: &str| hm::model::NewFinding {
        key: key.to_string(),
        summary: summary.to_string(),
        severity: "minor".to_string(),
        filed_by: "builder".to_string(),
    };
    h.store
        .submit_with_findings(
            common::TID,
            &common::approval("rev1", rr, g, "c1"),
            h.now,
            true,
            &[find("a", "\0starts with a NUL"), find("b", "ordinary")],
        )
        .unwrap()
        .unwrap();

    let dir = TempDir::new("backlog-nul");
    let mut b = Backlog::open(repo(&dir)).unwrap();
    for _ in 0..2 {
        assert_eq!(
            hm::filing::copy_findings(&h.store, common::TID, &mut b).unwrap(),
            2
        );
    }
    let entries = b.list(Filter::All).unwrap();
    assert_eq!(entries.len(), 2);
    let nul = entries
        .iter()
        .find(|e| e.source_key.as_deref() == Some("builder:a"))
        .unwrap();
    assert_eq!(nul.title, "\u{2400}starts with a NUL");
    assert_eq!(nul.detail, "\0starts with a NUL");
    assert!(
        entries
            .iter()
            .any(|e| e.source_key.as_deref() == Some("builder:b") && e.title == "ordinary")
    );
}

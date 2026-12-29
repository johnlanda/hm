//! `plan_snapshot::read` on plans stored in a temporary repository.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::{TempDir, write_editable};
use hm::plan;
use hm::plan_snapshot::{self, Mapping};

fn repo(label: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new(label);
    let out = Command::new("git")
        .arg("-C")
        .arg(&dir.0)
        .args(["init", "-q"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let path = dir.0.clone();
    (dir, path)
}

fn task(key: &str, needs: &[&str]) -> String {
    let needs = if needs.is_empty() {
        String::new()
    } else {
        format!("    needs: [{}]\n", needs.join(", "))
    };
    format!(
        "  - key: {key}\n    title: Title of {key}\n    why: Because {key}.\n    change:\n      - Do {key}.\n    \
         limits:\n      - Nothing else.\n    done_when:\n      - {key} works.\n    paths:\n      - src/{key}.rs\n{needs}"
    )
}

const GOAL: &str = "# The goal\n\nSome prose.\n\n## Requirements\n\n\
1. First requirement, which is long enough\n   to wrap onto a second line.\n\
2. Second\n3. Third\n4. Fourth\n5. Fifth\n6. Sixth\n7. Seventh\n";

const TEXTS: [&str; 7] = [
    "First requirement, which is long enough to wrap onto a second line.",
    "Second",
    "Third",
    "Fourth",
    "Fifth",
    "Sixth",
    "Seventh",
];

fn diamond() -> String {
    let maps = [
        "tasks: [requirements-section]",
        "tasks: [plan-mark, planner-from-goal]",
        "tasks: [review-prompt]",
        "tasks: [docs]",
        "already: Done in an earlier plan.",
        "tasks: [plan-mark]",
        "tasks: [docs, review-prompt]",
    ];
    let mut y = String::from("version: 1\ngoal: goal.md\ncriteria_from: goal\ncriteria:\n");
    for (i, m) in maps.iter().enumerate() {
        y += &format!("  - id: C{}\n    text: {}\n    {m}\n", i + 1, TEXTS[i]);
    }
    y += "tasks:\n";
    y += &task("requirements-section", &[]);
    y += &task("plan-mark", &["requirements-section"]);
    y += &task("planner-from-goal", &["plan-mark"]);
    y += &task("review-prompt", &["plan-mark"]);
    y += &task("docs", &["planner-from-goal", "review-prompt"]);
    y
}

fn listing(dir: &Path) -> Vec<String> {
    let mut all = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            all.push(p.display().to_string());
            if p.is_dir() {
                stack.push(p);
            }
        }
    }
    all.sort();
    all
}

#[test]
fn diamond_structure() {
    let (_t, repo) = repo("snap-diamond");
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    let s = plan_snapshot::read(&repo, &id, None).unwrap();
    assert_eq!(s.id, id);
    assert_eq!(s.goal_first_line.as_deref(), Some("# The goal"));
    let keys: Vec<&str> = s.tasks.iter().map(|t| t.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "requirements-section",
            "plan-mark",
            "planner-from-goal",
            "review-prompt",
            "docs"
        ]
    );
    assert_eq!(s.tasks[4].needs, ["planner-from-goal", "review-prompt"]);
    assert_eq!(s.tasks[1].needs, ["requirements-section"]);
    assert!(s.tasks[0].needs.is_empty());
    assert_eq!(s.tasks[4].paths, ["src/docs.rs"]);
    assert_eq!(s.tasks[4].title, "Title of docs");
}

#[test]
fn criteria_in_order() {
    let (_t, repo) = repo("snap-criteria");
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    let c = plan_snapshot::read(&repo, &id, None)
        .unwrap()
        .criteria
        .unwrap();
    let ids: Vec<&str> = c.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["C1", "C2", "C3", "C4", "C5", "C6", "C7"]);
    for (c, t) in c.iter().zip(TEXTS) {
        assert_eq!(c.text, t);
    }
    assert_eq!(
        c[0].mapping,
        Mapping::Tasks(vec!["requirements-section".into()])
    );
    assert_eq!(
        c[1].mapping,
        Mapping::Tasks(vec!["plan-mark".into(), "planner-from-goal".into()])
    );
    assert_eq!(
        c[4].mapping,
        Mapping::Already("Done in an earlier plan.".into())
    );
    assert_eq!(
        c[6].mapping,
        Mapping::Tasks(vec!["docs".into(), "review-prompt".into()])
    );

    let plain = format!("version: 1\ntasks:\n{}", task("a", &[]));
    let id = plan::store_in(&repo, plain.as_bytes(), None).unwrap();
    let s = plan_snapshot::read(&repo, &id, None).unwrap();
    assert_eq!(s.criteria, None);
    assert_eq!(s.goal_first_line, None);
}

#[test]
fn revision_changes() {
    let (_t, repo) = repo("snap-revision");
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    let dir = plan::stored_dir(&repo, &id).unwrap();
    let rev = || plan_snapshot::read(&repo, &id, None).unwrap().revision;
    let first = rev();
    assert_eq!(first, rev());

    write_editable(
        dir.join("goal.md"),
        GOAL.replace("Some prose.", "Other prose."),
    );
    let second = rev();
    assert_ne!(first, second);

    write_editable(
        dir.join("plan.yaml"),
        diamond().replace("Title of docs", "Another title"),
    );
    let third = rev();
    assert_ne!(third, second);
    assert_ne!(third, first);
}

#[test]
fn unknown_ids_are_refused() {
    let (_t, repo) = repo("snap-unknown");
    plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    let before = listing(&repo);
    let e = plan_snapshot::read(&repo, "p99", None).unwrap_err();
    assert_eq!(e.to_string(), "p99 is not a stored plan");
    for id in ["../p1", "p1/..", "/tmp", "", "x1"] {
        assert!(plan_snapshot::read(&repo, id, None).is_err(), "{id:?}");
    }
    assert_eq!(listing(&repo), before);
}

// ---- the live join ----

use hm::approval;
use hm::queue::Approval;
use hm::work;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A repository that can approve plans; `stack` is `work.stack`.
fn live_repo(label: &str, stack: bool) -> (TempDir, PathBuf) {
    let (t, repo) = self::repo(label);
    std::fs::create_dir_all(repo.join(".hm")).unwrap();
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    git(&repo, &["remote", "add", "origin", "/nowhere/remote.git"]);
    let config = format!(
        "version: 1\ngate: \"true\"\nwork:\n  max_tasks: 12\n  stack: {stack}\n{}",
        "publish:\n  repo: org/repo\n  remote: origin\n  branch: main\n"
    );
    std::fs::write(repo.join(".hm/config.yaml"), config).unwrap();
    (t, repo)
}

fn rows(repo: &Path, id: &str) {
    let plan = plan::load_stored(id, repo).unwrap();
    work::ensure_tasks(&mut approval::open(repo).unwrap(), id, &plan).unwrap();
}

fn set(repo: &Path, id: &str, key: &str, state: &str, url: Option<&str>) {
    approval::open(repo)
        .unwrap()
        .execute(
            "UPDATE tasks SET state = ?3, pr_url = ?4 WHERE plan_id = ?1 AND key = ?2",
            rusqlite::params![id, key, state, url],
        )
        .unwrap();
}

fn all_states(repo: &Path, id: &str, state: &str) {
    for k in [
        "requirements-section",
        "plan-mark",
        "planner-from-goal",
        "review-prompt",
        "docs",
    ] {
        set(repo, id, k, state, None);
    }
}

const PR: &str = "https://github.com/org/repo/pull/1";

fn chain(keys: &[(&str, &[&str])]) -> String {
    let mut y = String::from("version: 1\ntasks:\n");
    for (k, n) in keys {
        y += &task(k, n);
    }
    y
}

#[test]
fn diamond_live() {
    let (_t, repo) = live_repo("snap-diamond-live", true);
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    rows(&repo, &id);
    all_states(&repo, &id, "merged");
    let s = plan_snapshot::read(&repo, &id, None).unwrap();
    for t in &s.tasks {
        assert_eq!(t.live.as_ref().unwrap().state, "merged", "{}", t.key);
        assert_eq!(t.wait, None, "{}", t.key);
    }
    assert_eq!(s.tasks[4].needs, ["planner-from-goal", "review-prompt"]);
    assert!(s.orphans.is_empty() && s.diagnostics.is_empty());
}

#[test]
fn missing_row_is_not_invented() {
    let (_t, repo) = live_repo("snap-norow", true);
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    let s = plan_snapshot::read(&repo, &id, None).unwrap();
    assert_eq!(s.tasks.len(), 5);
    for t in &s.tasks {
        assert_eq!((&t.live, &t.wait), (&None, &None), "{}", t.key);
    }
}

#[test]
fn orphan_row_is_reported() {
    let (_t, repo) = live_repo("snap-orphan", true);
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    rows(&repo, &id);
    approval::open(&repo)
        .unwrap()
        .execute(
            "INSERT INTO tasks (plan_id, key, state) VALUES (?1, 'gone', 'cancelled')",
            [&id],
        )
        .unwrap();
    let s = plan_snapshot::read(&repo, &id, None).unwrap();
    assert_eq!(s.orphans.len(), 1);
    assert_eq!(s.orphans[0].key, "gone");
    assert_eq!(
        s.diagnostics,
        [plan_snapshot::Diagnostic::OrphanRow {
            key: "gone".into(),
            state: "cancelled".into()
        }]
    );
    assert!(s.tasks.iter().all(|t| t.key != "gone"));
}

#[test]
fn waits_are_kept_apart_from_needs() {
    for stack in [true, false] {
        let (_t, repo) = live_repo("snap-waits", stack);
        let text = chain(&[("a", &[]), ("b", &["a"])]);
        let id = plan::store_in(&repo, text.as_bytes(), None).unwrap();
        approval::approve(&repo, &id).unwrap();
        rows(&repo, &id);
        let child = |repo: &Path| {
            plan_snapshot::read(repo, &id, None)
                .unwrap()
                .tasks
                .remove(1)
        };
        set(&repo, &id, "a", "pr_open", Some(PR));
        let b = child(&repo);
        assert_eq!(b.needs, ["a"]);
        if stack {
            assert_eq!(b.wait, None);
        } else {
            assert_eq!(b.wait.unwrap().waits_for.unwrap().until, "merged");
        }
        if stack {
            set(&repo, &id, "a", "running", None);
            let b = child(&repo);
            assert_eq!(b.needs, ["a"]);
            assert_eq!(b.wait.unwrap().waits_for.unwrap().until, "pull_request");
        }
    }
}

#[test]
fn closed_work_db_gets_no_sidecar_files() {
    let (_t, repo) = live_repo("snap-sidecar", true);
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    rows(&repo, &id);
    let db = approval::db_path(&repo).unwrap();
    let sidecar = |s: &str| PathBuf::from(format!("{}{s}", db.display()));
    assert!(!sidecar("-wal").exists());
    let s = plan_snapshot::read(&repo, &id, None).unwrap();
    assert!(s.tasks[0].live.is_some());
    assert!(!sidecar("-wal").exists() && !sidecar("-shm").exists());
}

#[test]
fn plan_status_is_copied() {
    let (_t, repo) = live_repo("snap-status", true);
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    let st = plan_snapshot::read(&repo, &id, None)
        .unwrap()
        .status
        .unwrap();
    assert_eq!(st.approval, Approval::NotApproved);
    assert!(!st.finished);
    approval::approve(&repo, &id).unwrap();
    rows(&repo, &id);
    all_states(&repo, &id, "merged");
    let st = plan_snapshot::read(&repo, &id, None)
        .unwrap()
        .status
        .unwrap();
    assert_eq!(st.approval, Approval::Approved);
    assert!(st.finished);
    assert!(st.approval_id.is_some() && st.approved_at.is_some());
}

#[test]
fn wal_without_shm_is_not_read() {
    for name in ["work.db", "backlog.db"] {
        let (_t, repo) = live_repo("snap-wal", true);
        let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
        rows(&repo, &id);
        let dir = approval::db_path(&repo)
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        if name == "backlog.db" {
            std::fs::write(dir.join("backlog.db"), b"").unwrap();
        }
        std::fs::write(dir.join(format!("{name}-wal")), b"").unwrap();
        let before = listing(&dir);
        let s = plan_snapshot::read(&repo, &id, None).unwrap();
        assert_eq!(s.tasks.len(), 5);
        assert!(s.tasks.iter().all(|t| t.live.is_none() && t.wait.is_none()));
        assert_eq!(s.status, None);
        assert_eq!(s.diagnostics.len(), 1, "{name}");
        assert!(matches!(
            s.diagnostics[0],
            plan_snapshot::Diagnostic::LiveUnreadable { .. }
        ));
        assert_eq!(listing(&dir), before, "{name}");
    }
}

#[test]
fn cross_plan_wait() {
    let (_t, repo) = live_repo("snap-cross", true);
    let p1 = plan::store_in(&repo, chain(&[("a", &[])]).as_bytes(), None).unwrap();
    let p2 = plan::store_in(&repo, chain(&[("a", &[]), ("b", &[])]).as_bytes(), None).unwrap();
    for id in [&p1, &p2] {
        approval::approve(&repo, id).unwrap();
        rows(&repo, id);
    }
    set(&repo, &p1, "a", "pr_open", Some(PR));
    let s = plan_snapshot::read(&repo, &p2, None).unwrap();
    let a = &s.tasks[0];
    let w = a.wait.as_ref().unwrap().waits_for.as_ref().unwrap();
    assert_eq!(w.plan, p1);
    assert_eq!(w.until, "merged");
    assert!(a.needs.is_empty());
}

// ---- recorded acceptance ----

use hm::acceptance::{self, GateResult, Part, Record, ReviewResult, Verdict};
use hm::plan_snapshot::{AcceptanceView, Diagnostic};

fn part(id: Option<&str>, verdict: Verdict) -> Part {
    Part {
        id: id.map(str::to_string),
        part: format!("part {id:?}"),
        verdict,
        evidence: "seen".into(),
    }
}

fn record(plan: &str, key: Option<String>, parts: Vec<Part>) -> Record {
    Record {
        version: 1,
        plan: plan.into(),
        commit: None,
        branch: None,
        started_at: 1,
        finished_at: 2,
        gate: GateResult::Passed { duration_ms: 1 },
        review: ReviewResult::Done {
            summary: "s".into(),
            parts,
            observations: Vec::new(),
        },
        filed: None,
        plan_key: key,
    }
}

fn all_parts(except: &[&str]) -> Vec<Part> {
    (1..=7)
        .map(|i| format!("C{i}"))
        .filter(|id| !except.contains(&id.as_str()))
        .map(|id| {
            let v = if id == "C7" {
                Verdict::Partly
            } else {
                Verdict::Met
            };
            part(Some(&id), v)
        })
        .collect()
}

fn recorded(s: plan_snapshot::PlanSnapshot) -> plan_snapshot::RecordedAcceptance {
    match s.acceptance {
        AcceptanceView::Recorded(r) => r,
        other => panic!("{other:?}"),
    }
}

#[test]
fn finished_plan_partial_acceptance() {
    let (_t, repo) = live_repo("snap-acc-partial", true);
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    rows(&repo, &id);
    all_states(&repo, &id, "merged");
    let dir = plan::stored_dir(&repo, &id).unwrap();
    let rev = plan_snapshot::read(&repo, &id, None).unwrap().revision;
    acceptance::write_record(&dir, &record(&id, Some(rev), all_parts(&[]))).unwrap();
    let r = recorded(plan_snapshot::read(&repo, &id, None).unwrap());
    assert_eq!(r.stale, Some(false));
    assert_eq!(r.criteria.len(), 7);
    for (i, c) in r.criteria.iter().enumerate() {
        assert_eq!(c.id, format!("C{}", i + 1));
        assert_eq!(c.parts.len(), 1);
        let want = if i == 6 {
            Verdict::Partly
        } else {
            Verdict::Met
        };
        assert_eq!(c.parts[0].verdict, want, "{}", c.id);
    }
    assert!(r.unmatched.is_empty());
}

#[test]
fn missing_evidence() {
    let (_t, repo) = live_repo("snap-acc-missing", true);
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    let dir = plan::stored_dir(&repo, &id).unwrap();
    let mut parts = all_parts(&["C3"]);
    parts.push(part(Some("C99"), Verdict::Met));
    parts.push(part(None, Verdict::Missing));
    acceptance::write_record(&dir, &record(&id, None, parts)).unwrap();
    let r = recorded(plan_snapshot::read(&repo, &id, None).unwrap());
    assert_eq!(r.stale, None);
    assert!(r.criteria[2].parts.is_empty());
    assert!(
        r.criteria
            .iter()
            .enumerate()
            .all(|(i, c)| i == 2 || c.parts.len() == 1)
    );
    let ids: Vec<Option<&str>> = r.unmatched.iter().map(|p| p.id.as_deref()).collect();
    assert_eq!(ids, [Some("C99"), None]);
}

#[test]
fn stale_evidence() {
    let (_t, repo) = repo("snap-acc-stale");
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    let dir = plan::stored_dir(&repo, &id).unwrap();
    let rev = plan_snapshot::read(&repo, &id, None).unwrap().revision;
    acceptance::write_record(&dir, &record(&id, Some(rev), all_parts(&[]))).unwrap();
    write_editable(
        dir.join("goal.md"),
        GOAL.replace("Some prose.", "Other prose."),
    );
    let r = recorded(plan_snapshot::read(&repo, &id, None).unwrap());
    assert_eq!(r.stale, Some(true));
    assert_eq!(r.criteria.len(), 7);
    assert!(r.criteria.iter().all(|c| c.parts.len() == 1));
}

/// Every file and directory under `dir`: relative path, length, modification
/// time and bytes (a link's target text for a link), sorted by path.
type Entry = (String, u64, Option<std::time::SystemTime>, Vec<u8>);

fn full_listing(dir: &Path) -> Vec<Entry> {
    let mut all = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let meta = std::fs::symlink_metadata(&p).unwrap();
            let bytes = if meta.is_dir() {
                stack.push(p.clone());
                Vec::new()
            } else if meta.file_type().is_symlink() {
                std::fs::read_link(&p)
                    .unwrap()
                    .display()
                    .to_string()
                    .into_bytes()
            } else {
                std::fs::read(&p).unwrap()
            };
            let rel = p.strip_prefix(dir).unwrap().display().to_string();
            all.push((rel, meta.len(), meta.modified().ok(), bytes));
        }
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

#[test]
fn read_leaves_repository_unchanged() {
    let (_t, repo) = live_repo("snap-readonly", true);
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    rows(&repo, &id);
    approval::approve(&repo, &id).unwrap();
    all_states(&repo, &id, "merged");
    approval::open(&repo)
        .unwrap()
        .execute(
            "INSERT INTO tasks (plan_id, key, state) VALUES (?1, 'gone', 'cancelled')",
            [&id],
        )
        .unwrap();
    let dir = plan::stored_dir(&repo, &id).unwrap();
    // The revision is computed directly, so no read comes before the listing.
    let stored = plan::read_stored(&id, &repo).unwrap();
    let rev = hm::plan_review::key(
        &stored.bytes,
        &plan::goal_state(&stored.plan.unwrap(), &dir),
    )
    .unwrap();
    acceptance::write_record(&dir, &record(&id, Some(rev), all_parts(&[]))).unwrap();
    // Every connection above was a temporary, closed before this listing.
    let before = full_listing(&repo);
    assert!(before.iter().any(|e| e.0.ends_with("work.db")));
    let s = plan_snapshot::read(&repo, &id, None).unwrap();
    assert_eq!(s.orphans.len(), 1);
    assert!(matches!(s.acceptance, AcceptanceView::Recorded(_)));
    let after = full_listing(&repo);
    assert!(before == after, "the repository changed during the read");
}

#[test]
fn read_without_work_db_creates_nothing() {
    let (_t, repo) = live_repo("snap-nodb", true);
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    let db = approval::db_path(&repo).unwrap();
    let name = |s: &str| PathBuf::from(format!("{}{s}", db.display()));
    assert!(!db.exists());
    let s = plan_snapshot::read(&repo, &id, None).unwrap();
    assert_eq!(s.tasks.len(), 5);
    assert!(!db.exists());
    assert!(!name("-wal").exists());
    assert!(!name("-shm").exists());
}

#[test]
fn merged_tasks_do_not_imply_acceptance() {
    let (_t, repo) = live_repo("snap-acc-none", true);
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    rows(&repo, &id);
    all_states(&repo, &id, "merged");
    let s = plan_snapshot::read(&repo, &id, None).unwrap();
    assert_eq!(s.acceptance, AcceptanceView::NotRun);
}

#[cfg(unix)]
#[test]
fn dangling_record_link_is_unreadable() {
    let (_t, repo) = live_repo("snap-acc-dangling", true);
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    rows(&repo, &id);
    let dir = plan::stored_dir(&repo, &id).unwrap();
    std::os::unix::fs::symlink(dir.join("nowhere.json"), dir.join("acceptance.json")).unwrap();
    let s = plan_snapshot::read(&repo, &id, None).unwrap();
    assert!(matches!(s.acceptance, AcceptanceView::DidNotRun { .. }));
    assert_eq!(s.diagnostics.len(), 1);
    assert!(matches!(
        s.diagnostics[0],
        Diagnostic::AcceptanceUnreadable { .. }
    ));
    assert_eq!(s.tasks.len(), 5);
    assert!(s.tasks.iter().all(|t| t.live.is_some()));
}

#[test]
fn unreadable_record_keeps_the_plan() {
    let (_t, repo) = live_repo("snap-acc-broken", true);
    let id = plan::store_in(&repo, diamond().as_bytes(), Some(GOAL.as_bytes())).unwrap();
    rows(&repo, &id);
    all_states(&repo, &id, "merged");
    let dir = plan::stored_dir(&repo, &id).unwrap();
    std::fs::write(dir.join("acceptance.json"), "{").unwrap();
    let s = plan_snapshot::read(&repo, &id, None).unwrap();
    assert!(matches!(s.acceptance, AcceptanceView::DidNotRun { .. }));
    assert_eq!(s.diagnostics.len(), 1);
    assert!(matches!(
        s.diagnostics[0],
        Diagnostic::AcceptanceUnreadable { .. }
    ));
    assert_eq!(s.tasks.len(), 5);
    assert!(
        s.tasks
            .iter()
            .all(|t| t.live.as_ref().unwrap().state == "merged")
    );
}

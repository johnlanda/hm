//! `hm plan check` and `hm plan import`, through the binary.

mod common;

use std::path::Path;
use std::process::{Command, Output};

use common::TempDir;

fn hm(args: &[&str], dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn task(key: &str) -> String {
    format!(
        "  - key: {key}\n    title: Title of {key}\n    why: w\n    change: [c]\n    limits: [l]\n    \
         done_when: [d]\n    paths: [a/b]\n"
    )
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn check_lists_tasks_and_bad_file_writes_nothing() {
    let dir = TempDir::new("plan-check");
    let good = format!(
        "version: 1\ntasks:\n{}{}    needs: [a]\n",
        task("a"),
        task("b")
    );
    std::fs::write(dir.0.join("good.yaml"), good).unwrap();
    std::fs::write(dir.0.join("bad.yaml"), "version: 2\ntasks: []\n").unwrap();
    let o = hm(&["plan", "check", "good.yaml"], &dir.0);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(out(&o), "a  Title of a\nb  Title of b  needs: a\n");
    let before = std::fs::read_dir(&dir.0).unwrap().count();
    let o = hm(&["plan", "check", "bad.yaml"], &dir.0);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("bad.yaml"));
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), before);
}

#[test]
fn check_refuses_a_dot_component_in_paths() {
    let dir = TempDir::new("plan-dot");
    let text = format!(
        "version: 1\ntasks:\n{}",
        task("a").replace("[a/b]", "[./src]")
    );
    std::fs::write(dir.0.join("p.yaml"), text).unwrap();
    let o = hm(&["plan", "check", "p.yaml"], &dir.0);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("paths"));
}

fn git(dir: &Path, args: &[&str]) {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    hm::git::clear_repo_env(&mut cmd);
    let o = cmd.output().unwrap();
    assert!(o.status.success(), "git {args:?}: {o:?}");
}

fn repo(dir: &TempDir) -> std::path::PathBuf {
    let repo = dir.0.join("repo");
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

#[test]
fn import_numbers_plans_and_copies_goal() {
    let dir = TempDir::new("plan-import");
    let repo = repo(&dir);
    let text = format!("version: 1\ngoal: goal.md\ntasks:\n{}", task("a"));
    std::fs::write(dir.0.join("plan.yaml"), &text).unwrap();
    std::fs::write(dir.0.join("goal.md"), "the goal\n").unwrap();
    let args = ["plan", "import", "../plan.yaml"];
    assert_eq!(out(&hm(&args, &repo)), "p1\n");
    assert_eq!(out(&hm(&args, &repo)), "p2\n");
    let plans = std::fs::canonicalize(repo.join(".git/hm/plans")).unwrap();
    for id in ["p1", "p2"] {
        let d = plans.join(id);
        assert_eq!(std::fs::read(d.join("plan.yaml")).unwrap(), text.as_bytes());
        assert_eq!(
            std::fs::read_to_string(d.join("goal.md")).unwrap(),
            "the goal\n"
        );
    }
    let stored = hm::plan::load_stored("p2", &repo).unwrap();
    assert_eq!(stored.tasks[0].key, "a");

    std::fs::remove_file(dir.0.join("goal.md")).unwrap();
    let o = hm(&args, &repo);
    assert!(!o.status.success());
    assert!(!plans.join("p3").exists());
}

#[test]
fn run_root_is_no_longer_an_option() {
    let dir = TempDir::new("plan-no-run-root");
    let repo = repo(&dir);
    std::fs::write(
        dir.0.join("plan.yaml"),
        format!("version: 1\ntasks:\n{}", task("a")),
    )
    .unwrap();
    for args in [
        vec!["plan", "import", "../plan.yaml", "--run-root", "x"],
        vec!["plan", "approve", "p1", "--run-root", "x"],
    ] {
        let o = hm(&args, &repo);
        assert!(!o.status.success());
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("--run-root is not an option"),
            "{o:?}"
        );
    }
}

#[test]
fn import_from_a_linked_worktree_continues_the_same_sequence() {
    let dir = TempDir::new("plan-import-wt");
    let repo = repo(&dir);
    let wt = dir.0.join("wt");
    git(
        &repo,
        &["worktree", "add", "-q", "-b", "other", wt.to_str().unwrap()],
    );
    let text = format!("version: 1\ntasks:\n{}", task("a"));
    std::fs::write(dir.0.join("plan.yaml"), &text).unwrap();
    let args = ["plan", "import", "../plan.yaml"];
    assert_eq!(out(&hm(&args, &repo)), "p1\n");
    assert_eq!(out(&hm(&args, &wt)), "p2\n");
    let plans = std::fs::canonicalize(repo.join(".git/hm/plans")).unwrap();
    for id in ["p1", "p2"] {
        assert_eq!(
            std::fs::read(plans.join(id).join("plan.yaml")).unwrap(),
            text.as_bytes()
        );
    }
    assert!(!wt.join(".git").is_dir());
    assert_eq!(
        hm::plan::load_stored("p1", &wt).unwrap().tasks[0].key,
        hm::plan::load_stored("p1", &repo).unwrap().tasks[0].key
    );
}

#[test]
fn max_tasks_comes_from_config() {
    let dir = TempDir::new("plan-max");
    std::fs::create_dir_all(dir.0.join(".hm")).unwrap();
    std::fs::write(
        dir.0.join(".hm/config.yaml"),
        "version: 1\ngate: g\nwork:\n  max_tasks: 1\n",
    )
    .unwrap();
    let text = format!("version: 1\ntasks:\n{}{}", task("a"), task("b"));
    std::fs::write(dir.0.join("plan.yaml"), text).unwrap();
    let o = hm(&["plan", "check", "plan.yaml"], &dir.0);
    assert!(!o.status.success());
    let o = hm(&["plan", "check", "plan.yaml", "--repo", "/"], &dir.0);
    assert!(o.status.success(), "{o:?}");
}

#[test]
fn a_new_plan_takes_the_lowest_free_number_and_leaves_no_dot_folder() {
    let dir = TempDir::new("plan-store");
    let repo = repo(&dir);
    let text = format!("version: 1\ntasks:\n{}", task("a"));
    std::fs::write(dir.0.join("plan.yaml"), &text).unwrap();
    let args = ["plan", "import", "../plan.yaml"];
    assert_eq!(out(&hm(&args, &repo)), "p1\n");
    assert_eq!(out(&hm(&args, &repo)), "p2\n");
    assert_eq!(out(&hm(&args, &repo)), "p3\n");
    let plans = std::fs::canonicalize(repo.join(".git/hm/plans")).unwrap();
    let mut names: Vec<String> = std::fs::read_dir(&plans)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["p1", "p2", "p3"]);
}

#[test]
fn queue_ignores_folders_that_are_not_plans() {
    let dir = TempDir::new("plan-queue-names");
    let repo = repo(&dir);
    let text = format!("version: 1\ntasks:\n{}", task("a"));
    std::fs::write(dir.0.join("plan.yaml"), &text).unwrap();
    assert_eq!(out(&hm(&["plan", "import", "../plan.yaml"], &repo)), "p1\n");
    let plans = std::fs::canonicalize(repo.join(".git/hm/plans")).unwrap();
    std::fs::create_dir(plans.join(".x")).unwrap();
    std::fs::create_dir(plans.join("notes")).unwrap();
    let o = hm(&["queue", "--json"], &repo);
    assert!(o.status.success(), "{o:?}");
    let text = out(&o);
    assert!(text.contains("p1"), "{text}");
    assert!(!text.contains(".x") && !text.contains("notes"), "{text}");
}

fn preview_json(dir: &TempDir, repo: &Path, plan: &str) -> serde_json::Value {
    let bare = dir.0.join("remote.git");
    git(&dir.0, &["init", "-q", "--bare", bare.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    let init = ["init", "--gate", "true", "--publish-repo", "org/repo"];
    let o = hm(&init, repo);
    assert!(o.status.success(), "{o:?}");
    std::fs::write(dir.0.join("plan.yaml"), plan).unwrap();
    std::fs::write(dir.0.join("goal.md"), "the goal\n").unwrap();
    assert_eq!(out(&hm(&["plan", "import", "../plan.yaml"], repo)), "p1\n");
    let o = hm(&["plan", "preview", "p1"], repo);
    assert!(o.status.success(), "{o:?}");
    serde_json::from_str(&out(&o)).unwrap()
}

#[test]
fn preview_lists_the_criteria_in_plan_order_and_only_when_there_are_some() {
    let dir = TempDir::new("plan-preview-criteria");
    let repo = repo(&dir);
    let plan = format!(
        "version: 1\ngoal: goal.md\ncriteria:\n  - id: C1\n    text: First\n    tasks: [a, b]\n  \
         - id: C2\n    text: Second\n    already: done before\ntasks:\n{}{}",
        task("a"),
        task("b")
    );
    let v = preview_json(&dir, &repo, &plan);
    assert_eq!(
        v["criteria"],
        serde_json::json!([
            {"id": "C1", "text": "First", "tasks": ["a", "b"]},
            {"id": "C2", "text": "Second", "already": "done before"},
        ])
    );

    let dir = TempDir::new("plan-preview-plain");
    let repo = self::repo(&dir);
    let plain = format!("version: 1\ngoal: goal.md\ntasks:\n{}", task("a"));
    let v = preview_json(&dir, &repo, &plain);
    assert!(v.get("criteria").is_none());
}

#[test]
fn base_branch_sets_the_destination_branch_and_the_approval_verifies() {
    let dir = TempDir::new("plan-base-branch");
    let repo = repo(&dir);
    let plan = format!(
        "version: 1\ngoal: goal.md\nbase_branch: poc-terminal\ntasks:\n{}",
        task("a")
    );
    let v = preview_json(&dir, &repo, &plan);
    assert_eq!(v["base_branch"], "poc-terminal");
    assert_eq!(v["destination"]["branch"], "poc-terminal");
    let o = hm(&["plan", "approve", "p1"], &repo);
    assert!(o.status.success(), "{o:?}");
    let approved = hm::approval::verify(&repo, "p1").unwrap();
    assert_eq!(approved.destination.branch, "poc-terminal");

    let dir = TempDir::new("plan-no-base-branch");
    let repo = self::repo(&dir);
    let plain = format!("version: 1\ngoal: goal.md\ntasks:\n{}", task("a"));
    let v = preview_json(&dir, &repo, &plain);
    assert!(v["base_branch"].is_null());
    let publish = hm::config::load(&repo).unwrap().unwrap().publish.unwrap();
    assert_eq!(v["destination"]["branch"], publish.branch);
}

fn stored(dir: &TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
    let repo = repo(dir);
    let text = format!("version: 1\ngoal: goal.md\ntasks:\n{}", task("a"));
    std::fs::write(dir.0.join("plan.yaml"), &text).unwrap();
    std::fs::write(dir.0.join("goal.md"), "the goal\n").unwrap();
    assert_eq!(out(&hm(&["plan", "import", "../plan.yaml"], &repo)), "p1\n");
    let folder = std::fs::canonicalize(repo.join(".git/hm/plans/p1")).unwrap();
    (repo, folder)
}

fn withdrawals(repo: &Path) -> i64 {
    let conn = hm::approval::open(repo).unwrap();
    conn.query_row("SELECT COUNT(*) FROM withdrawals", [], |r| r.get(0))
        .unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn dismiss_withdraws_a_stored_plan_twice_over_and_keeps_its_folder() {
    let dir = TempDir::new("plan-withdraw");
    let (repo, folder) = stored(&dir);
    std::fs::write(folder.join("review-k.json"), "x").unwrap();
    for _ in 0..2 {
        let o = hm(&["plan", "dismiss", "p1"], &repo);
        assert!(o.status.success(), "{o:?}");
        assert_eq!(out(&o), "dismissed p1\n");
    }
    assert_eq!(withdrawals(&repo), 1);
    for f in ["plan.yaml", "goal.md", "review-k.json"] {
        assert!(folder.join(f).is_file(), "{f}");
    }
    // Approval paths refuse, with no configuration at all, and the early
    // check leaves no new file beside the closed database.
    let db_dir = std::path::Path::new(&hm::approval::db_path(&repo).unwrap())
        .parent()
        .unwrap()
        .to_path_buf();
    let listing = || {
        let mut names: Vec<_> = std::fs::read_dir(&db_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = listing();
    let o = hm(&["plan", "approve", "p1"], &repo);
    assert_eq!(listing(), before);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("was withdrawn"), "{o:?}");
    let o = hm(&["plan", "preview", "p1"], &repo);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("was withdrawn"), "{o:?}");
    let o = hm(&["plan", "amend", "p1", "a", "--approve"], &repo);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("was withdrawn"), "{o:?}");
}

#[test]
fn dismiss_refuses_an_approved_plan_a_plan_with_tasks_and_a_missing_plan() {
    let dir = TempDir::new("plan-withdraw-refuse");
    let (repo, _) = stored(&dir);
    let conn = hm::approval::open(&repo).unwrap();
    conn.execute(
        "INSERT INTO approvals (plan_id, plan_hash, config_hash, destination, approved_at)
         VALUES ('p1', 'h', 'c', 'd', 1)",
        [],
    )
    .unwrap();
    let o = hm(&["plan", "dismiss", "p1"], &repo);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("p1 has an approval"), "{o:?}");
    conn.execute("DELETE FROM approvals", []).unwrap();
    conn.execute(
        "INSERT INTO tasks (plan_id, key, state) VALUES ('p1', 'a', 'planned')",
        [],
    )
    .unwrap();
    let o = hm(&["plan", "dismiss", "p1"], &repo);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        stderr(&o).contains("p1 has tasks in the work database"),
        "{o:?}"
    );
    let o = hm(&["plan", "dismiss", "p9"], &repo);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("no stored plan p9"), "{o:?}");
    assert_eq!(withdrawals(&repo), 0);
}

#[test]
fn dismiss_withdraws_despite_a_held_review_lock_and_an_unparsable_plan() {
    let dir = TempDir::new("plan-withdraw-lock");
    let (repo, folder) = stored(&dir);
    let _lock = hm::plan_review::ReviewLock::take(&folder, "k").unwrap();
    common::write_editable(folder.join("plan.yaml"), "not: [a plan");
    let o = hm(&["plan", "dismiss", "p1"], &repo);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(withdrawals(&repo), 1);
}

#[test]
fn check_refuses_criteria_that_differ_from_the_goal() {
    let dir = TempDir::new("plan-marked");
    let plan = format!(
        "version: 1\ngoal: goal.md\ncriteria_from: goal\ncriteria:\n  - id: C1\n    text: First\n    \
         tasks: [a]\ntasks:\n{}",
        task("a")
    );
    std::fs::write(dir.0.join("p.yaml"), plan).unwrap();
    std::fs::write(dir.0.join("goal.md"), "## Requirements\n\n1. First\n").unwrap();
    let o = hm(&["plan", "check", "p.yaml"], &dir.0);
    assert!(o.status.success(), "{o:?}");
    std::fs::write(dir.0.join("goal.md"), "## Requirements\n\n1. Edited\n").unwrap();
    let o = hm(&["plan", "check", "p.yaml"], &dir.0);
    assert!(!o.status.success());
    let e = String::from_utf8_lossy(&o.stderr);
    assert!(e.contains("p.yaml") && e.contains("criterion C1"), "{e}");
}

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

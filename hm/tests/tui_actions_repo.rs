//! The repository's own actions of the Belay window.

mod common;

use std::path::Path;
use std::process::Command;

use common::TempDir;
use hm::queue::Queue;
use hm::tui::actions::repo::{offered, prepare, supervisor_log};
use hm::tui::actions::{Action, Confirm, Kind, Prepared, Target};

fn queue(held: bool, supervisor_needed: bool) -> Queue {
    Queue {
        held,
        supervisor_needed,
        ..Queue::default()
    }
}

fn kinds(q: &Queue) -> Vec<Kind> {
    offered(q).into_iter().map(|a| a.kind).collect()
}

fn prepared(repo: &Path, kind: Kind) -> Prepared {
    let a = Action {
        kind,
        label: String::new(),
        target: Target::Repo,
        detail: String::new(),
    };
    let run = |_: &[String]| -> Result<String, String> { panic!("prepare runs nothing") };
    prepare(repo, &a, &run).unwrap().unwrap()
}

#[test]
fn offered_follows_held_and_supervisor_needed() {
    assert_eq!(kinds(&queue(false, false)), [Kind::Hold]);
    assert_eq!(kinds(&queue(true, false)), [Kind::Release]);
    assert_eq!(kinds(&queue(false, true)), [Kind::Hold, Kind::Supervise]);
    assert_eq!(kinds(&queue(true, true)), [Kind::Release, Kind::Supervise]);
    let all = offered(&queue(false, true));
    assert_eq!(all[0].label, "Hold starts");
    assert_eq!(all[1].label, "Start supervisor");
    assert!(all.iter().all(|a| a.target == Target::Repo));
}

#[test]
fn hold_and_release_prepare_their_args() {
    let repo = Path::new("/r/app");
    let hold = prepared(repo, Kind::Hold);
    assert_eq!(
        hold.args,
        ["hold", "--repo", "/r/app", "--expect-repo", "/r/app"]
    );
    assert_eq!(hold.confirm, Confirm::Yes);
    assert_eq!(
        hold.text,
        "Hold starts in the repository /r/app? No new task will start until you release."
    );
    let release = prepared(repo, Kind::Release);
    assert_eq!(
        release.args,
        ["release", "--repo", "/r/app", "--expect-repo", "/r/app"]
    );
    assert_eq!(release.confirm, Confirm::Yes);
    assert_eq!(
        release.text,
        "Release starts in the repository /r/app? Tasks may start again."
    );
}

#[test]
fn supervise_prepares_its_args_and_names_the_log() {
    let dir = TempDir::new("tui-supervise");
    let out = Command::new("git")
        .arg("init")
        .arg(&dir.0)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let p = prepared(&dir.0, Kind::Supervise);
    let repo = dir.0.display().to_string();
    assert_eq!(p.args, ["work", "--repo", repo.as_str(), "--watch"]);
    assert_eq!(p.confirm, Confirm::Yes);
    let log = supervisor_log(&dir.0).unwrap();
    assert_eq!(
        p.text,
        format!(
            "Start hm work --watch for {repo}? Its output goes to {}.",
            log.display()
        )
    );
}

#[test]
fn supervisor_log_is_under_the_git_hm_folder() {
    let dir = TempDir::new("tui-log");
    let out = Command::new("git")
        .arg("init")
        .arg(&dir.0)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let log = supervisor_log(&dir.0).unwrap();
    let git = std::fs::canonicalize(dir.0.join(".git")).unwrap();
    assert_eq!(log.file_name().unwrap(), "tui-supervisor.log");
    let hm = log.parent().unwrap();
    assert_eq!(hm.file_name().unwrap(), "hm");
    assert_eq!(std::fs::canonicalize(hm.parent().unwrap()).unwrap(), git);
}

//! The publish destination recorded by `hm run`, its use by `hm pr` and
//! `hm clean`, and `hm plan approve` with `approval::verify`. Through the
//! binary with scripted agents, local bare repositories and a fake `gh`.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::TempDir;
use hm::approval;
use hm::store::Store;
use hm::work;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

struct Setup {
    root: TempDir,
    repo: PathBuf,
    path: String,
}

impl Setup {
    /// A repository with signing off, scripted agents, a bare repository
    /// `remote.git` as `origin`, and a second one, `other.git`.
    fn new() -> Setup {
        let root = TempDir::new("publish");
        let repo = root.0.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        for name in ["remote.git", "other.git"] {
            git(
                &root.0,
                &["init", "-q", "--bare", root.0.join(name).to_str().unwrap()],
            );
        }
        git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                root.0.join("remote.git").to_str().unwrap(),
            ],
        );
        let bin = root.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        script(
            &bin.join("claude"),
            "echo work >> work.txt\ngit add work.txt\ngit commit -q -m work\n\
             printf '{\"type\":\"result\",\"session_id\":\"s1\",\"structured_output\":{\"summary\":\"done\"}}'\n",
        );
        script(
            &bin.join("codex"),
            "while [ $# -gt 0 ]; do\n  [ \"$1\" = -o ] && out=\"$2\"\n  shift\ndone\n\
             c=$(git rev-parse HEAD)\n\
             printf '{\"commit\":\"%s\",\"approach_sound\":true,\"summary\":\"s\",\"issues\":[]}' \
             \"$c\" > \"$out\"\n",
        );
        // Logs its arguments; `pr create` prints a URL, anything else a state.
        script(
            &root.0.join("gh"),
            "d=$(dirname \"$0\")\n{ printf '%s\\n' \"$@\"; echo ---; } >> \"$d/calls\"\n\
             if [ \"$1 $2\" = \"pr create\" ]; then echo https://example.test/pull/1\n\
             prev=; for a in \"$@\"; do [ \"$prev\" = --title ] && printf '%s' \"$a\" > \"$d/title\"; \
             [ \"$prev\" = --body-file ] && cat \"$a\" > \"$d/body\"; prev=$a; done\n\
             elif [ \"$1 $2\" = \"pr list\" ]; then echo '[]'\n\
             else [ -f \"$d/head\" ] || git rev-parse --verify -q refs/heads/hm/t1 > \"$d/head\"\n\
             echo \"{\\\"state\\\":\\\"MERGED\\\",\\\"headRefOid\\\":\\\"$(cat \"$d/head\")\\\"}\"; fi\n",
        );
        std::fs::write(root.0.join("task.md"), "# Do it\n\nDo the thing.").unwrap();
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Setup { root, repo, path }
    }

    fn p(&self, name: &str) -> PathBuf {
        self.root.0.join(name)
    }

    fn run_dir(&self) -> PathBuf {
        self.p("run")
    }

    fn hm(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hm"));
        cmd.env_remove("HERDR_ENV")
            .env_remove("HERDR_PANE_ID")
            .env_remove("HM_OSC7501")
            .env("PATH", &self.path)
            .env("HM_GH", self.p("gh"))
            .env("LC_ALL", "C")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .args(args);
        cmd
    }

    /// Write `.hm/config.yaml` with `hm init`, publishing to `org/repo`.
    fn init(&self, extra: &[&str]) {
        let o = self
            .hm(&["init", "--gate", "true", "--repo"])
            .arg(&self.repo)
            .args(extra)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    }

    fn init_publish(&self) {
        self.init(&["--publish-repo", "org/repo"]);
    }

    fn run(&self) -> Output {
        self.hm(&["run", "--id", "t1", "--repo"])
            .arg(&self.repo)
            .arg("--task")
            .arg(self.p("task.md"))
            .arg("--run-dir")
            .arg(self.run_dir())
            .output()
            .unwrap()
    }

    fn pr(&self, extra: &[&str]) -> Output {
        self.hm(&["pr", "--run-dir"])
            .arg(self.run_dir())
            .args(extra)
            .output()
            .unwrap()
    }

    fn clean(&self, extra: &[&str]) -> Output {
        self.hm(&["clean", "--run-dir"])
            .arg(self.run_dir())
            .args(extra)
            .output()
            .unwrap()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.p("calls")).unwrap_or_default()
    }

    fn refs(&self, bare: &str) -> String {
        git(&self.p(bare), &["for-each-ref", "--format=%(refname)"])
    }

    fn repoint(&self) {
        git(
            &self.repo,
            &[
                "remote",
                "set-url",
                "origin",
                self.p("other.git").to_str().unwrap(),
            ],
        );
    }

    fn run_json(&self) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(self.run_dir().join("run.json")).unwrap()).unwrap()
    }

    /// An approved thread t1 with the destination recorded.
    fn approved_thread(&self) {
        self.init_publish();
        let o = self.run();
        assert!(o.status.success(), "{o:?}");
    }

    fn cleaned(&self) -> bool {
        Store::open(self.run_dir().join("run.db"))
            .unwrap()
            .cleaned("t1")
            .unwrap()
            .is_some()
    }

    fn branch_exists(&self) -> bool {
        !git(&self.repo, &["branch", "--list", "hm/t1"]).is_empty()
    }

    fn plan_import(&self) -> String {
        let task = |key: &str| {
            format!(
                "  - key: {key}\n    title: Title of {key}\n    why: w\n    change: [c]\n    \
                 limits: [l]\n    done_when: [d]\n    paths: [a/b]\n"
            )
        };
        std::fs::write(
            self.p("plan.yaml"),
            format!("version: 1\ntasks:\n{}{}", task("a"), task("b")),
        )
        .unwrap();
        let o = self
            .hm(&["plan", "import", "plan.yaml", "--repo"])
            .arg(&self.repo)
            .current_dir(&self.root.0)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        out(&o).trim().to_string()
    }

    fn approve(&self, id: &str) -> Output {
        self.hm(&["plan", "approve", id, "--repo"])
            .arg(&self.repo)
            .output()
            .unwrap()
    }

    fn verify(&self, id: &str) -> anyhow::Result<approval::Approval> {
        approval::verify(&self.repo, id)
    }

    fn stored_plan(&self, id: &str) -> PathBuf {
        std::fs::canonicalize(self.repo.join(".git/hm/plans"))
            .unwrap()
            .join(id)
            .join("plan.yaml")
    }

    fn work_db(&self) -> PathBuf {
        self.repo.join(".git/hm/work.db")
    }
}

#[test]
fn run_records_the_resolved_destination() {
    let s = Setup::new();
    s.approved_thread();
    let remote = s.p("remote.git");
    assert_eq!(
        s.run_json()["publish"],
        serde_json::json!({
            "remote": "origin",
            "push_url": remote.to_str().unwrap(),
            "repo": "org/repo",
            "branch": "main",
        })
    );
}

#[test]
fn run_records_the_configured_scan_command_beside_publish() {
    let s = Setup::new();
    s.init_publish();
    let file = s.repo.join(".hm/config.yaml");
    let text = std::fs::read_to_string(&file).unwrap();
    let text = text.replace(
        "  repo: org/repo\n",
        "  repo: org/repo\n  scan: sh scan.sh --strict\n",
    );
    assert!(text.contains("scan: sh scan.sh"), "{text}");
    std::fs::write(&file, text).unwrap();
    let o = s.run();
    assert!(o.status.success(), "{o:?}");
    let run = s.run_json();
    assert_eq!(run["scan"], "sh scan.sh --strict");
    assert!(run["publish"].get("scan").is_none());
}

#[test]
fn run_without_a_scan_command_records_no_scan() {
    let s = Setup::new();
    s.approved_thread();
    assert!(s.run_json().get("scan").is_none());
}

#[test]
fn run_without_publish_records_none() {
    let s = Setup::new();
    s.init(&[]);
    let o = s.run();
    assert!(o.status.success(), "{o:?}");
    assert!(s.run_json().get("publish").is_none());
}

#[test]
fn run_with_an_unknown_remote_creates_nothing() {
    let s = Setup::new();
    s.init(&["--publish-repo", "org/repo", "--remote", "nope"]);
    let o = s.run();
    assert!(!o.status.success());
    assert!(err(&o).contains("nope"), "{}", err(&o));
    assert!(!s.branch_exists());
    assert!(!s.run_dir().join("run.json").exists());
}

#[test]
fn run_with_two_push_urls_creates_nothing() {
    let s = Setup::new();
    s.init_publish();
    for bare in ["remote.git", "other.git"] {
        git(
            &s.repo,
            &[
                "remote",
                "set-url",
                "--add",
                "--push",
                "origin",
                s.p(bare).to_str().unwrap(),
            ],
        );
    }
    let o = s.run();
    assert!(!o.status.success());
    assert!(err(&o).contains("more than one"), "{}", err(&o));
    assert!(!s.branch_exists());
    assert!(!s.run_dir().join("run.json").exists());
}

#[test]
fn pr_pushes_to_the_recorded_address_and_names_repo_and_base() {
    let s = Setup::new();
    s.approved_thread();
    let dry = s.pr(&["--dry-run"]);
    assert!(dry.status.success(), "{dry:?}");
    for want in ["org/repo", "main", s.p("remote.git").to_str().unwrap()] {
        assert!(out(&dry).contains(want), "{want} not in {}", out(&dry));
    }
    assert_eq!(s.refs("remote.git"), "");

    let o = s.pr(&[]);
    assert!(o.status.success(), "{o:?} {}", err(&o));
    assert_eq!(s.refs("remote.git"), "refs/heads/hm/t1");
    let calls = s.calls();
    for want in ["--repo\norg/repo", "--base\nmain"] {
        assert!(calls.contains(want), "{want} not in {calls}");
    }
}

#[test]
fn pr_refuses_when_the_remote_name_was_repointed() {
    let s = Setup::new();
    s.approved_thread();
    s.repoint();
    let o = s.pr(&[]);
    assert!(!o.status.success());
    let e = err(&o);
    assert!(
        e.contains(s.p("other.git").to_str().unwrap())
            && e.contains(s.p("remote.git").to_str().unwrap()),
        "{e}"
    );
    assert_eq!(s.refs("other.git"), "");
    assert_eq!(s.refs("remote.git"), "");
    assert_eq!(s.calls(), "");
}

#[test]
fn a_second_push_url_added_later_is_shown_in_the_refusal() {
    for clean in [false, true] {
        let s = Setup::new();
        s.approved_thread();
        if clean {
            assert!(s.pr(&[]).status.success());
        }
        // The first explicit push URL replaces the fetch URL as the push
        // address; the second makes two.
        for bare in ["remote.git", "other.git"] {
            git(
                &s.repo,
                &[
                    "remote",
                    "set-url",
                    "--add",
                    "--push",
                    "origin",
                    s.p(bare).to_str().unwrap(),
                ],
            );
        }
        let listed = git(&s.repo, &["remote", "get-url", "--push", "--all", "origin"]);
        assert_eq!(listed.lines().count(), 2, "{listed}");
        let o = if clean { s.clean(&[]) } else { s.pr(&[]) };
        assert!(!o.status.success());
        let e = err(&o);
        assert!(
            e.contains(s.p("other.git").to_str().unwrap())
                && e.contains(s.p("remote.git").to_str().unwrap()),
            "{e}"
        );
        assert_eq!(s.refs("other.git"), "");
        assert_eq!(s.refs("remote.git").is_empty(), !clean);
    }
}

#[test]
fn a_removed_remote_still_shows_the_recorded_address() {
    for clean in [false, true] {
        let s = Setup::new();
        s.approved_thread();
        if clean {
            assert!(s.pr(&[]).status.success());
        }
        git(&s.repo, &["remote", "rename", "origin", "elsewhere"]);
        let o = if clean { s.clean(&[]) } else { s.pr(&[]) };
        assert!(!o.status.success());
        assert!(
            err(&o).contains(s.p("remote.git").to_str().unwrap()),
            "{}",
            err(&o)
        );
    }
}

#[test]
fn pr_refuses_remote_repo_and_base_on_such_a_thread() {
    let s = Setup::new();
    s.approved_thread();
    for args in [
        ["--remote", "origin"],
        ["--repo", "a/b"],
        ["--base", "main"],
    ] {
        let o = s.pr(&args);
        assert!(!o.status.success(), "{args:?}");
        assert!(err(&o).contains(args[0]), "{}", err(&o));
    }
    assert_eq!(s.refs("remote.git"), "");
    assert_eq!(s.calls(), "");
}

#[test]
fn clean_after_a_repoint_is_not_recorded_and_keep_remote_finishes() {
    let s = Setup::new();
    s.approved_thread();
    assert!(s.pr(&[]).status.success());
    s.repoint();
    // Something on the new address that a delete would remove.
    git(
        &s.repo,
        &["push", "-q", s.p("other.git").to_str().unwrap(), "hm/t1"],
    );
    let before = s.refs("other.git");

    let o = s.clean(&[]);
    assert!(!o.status.success());
    assert!(err(&o).contains("--keep-remote"), "{}", err(&o));
    assert!(!s.cleaned());
    assert_eq!(s.refs("other.git"), before);
    assert_eq!(s.refs("remote.git"), "refs/heads/hm/t1");

    let o = s.clean(&["--keep-remote"]);
    assert!(o.status.success(), "{o:?} {}", err(&o));
    assert!(s.cleaned());
    assert_eq!(s.refs("other.git"), before);
}

#[test]
fn clean_deletes_at_the_recorded_address() {
    let s = Setup::new();
    s.approved_thread();
    assert!(s.pr(&[]).status.success());
    let o = s.clean(&[]);
    assert!(o.status.success(), "{o:?} {}", err(&o));
    assert_eq!(s.refs("remote.git"), "");
    assert!(s.cleaned());
}

/// A published thread whose pull request was merged at a commit R that GitHub
/// reports as the head and the remote branch was force-pushed to. R has the
/// tree of the approved commit (or of `main` when `same_tree` is false) and is
/// in the remote `main` when `in_main`. Returns (approved commit, R).
fn merged_at_rebased_head(s: &Setup, same_tree: bool, in_main: bool) -> (String, String) {
    s.approved_thread();
    assert!(s.pr(&[]).status.success());
    let approved = git(&s.repo, &["rev-parse", "hm/t1"]);
    let tree_of = if same_tree { approved.as_str() } else { "main" };
    let tree = git(&s.repo, &["rev-parse", &format!("{tree_of}^{{tree}}")]);
    // R sits on a parent that is not the approved commit; main gets a
    // separate `--no-ff` merge commit M of R, so R is in main but is not its tip.
    let main_tree = git(&s.repo, &["rev-parse", "main^{tree}"]);
    let other = git(
        &s.repo,
        &["commit-tree", &main_tree, "-p", "main", "-m", "other"],
    );
    let r = git(&s.repo, &["commit-tree", &tree, "-p", &other, "-m", "R"]);
    let merge = git(
        &s.repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            "main",
            "-p",
            &r,
            "-m",
            "merge R",
        ],
    );
    let remote = s.p("remote.git");
    let remote = remote.to_str().unwrap();
    let main = if in_main { merge.as_str() } else { "main" };
    git(
        &s.repo,
        &["push", "-q", remote, &format!("{main}:refs/heads/main")],
    );
    assert!(s.p("run").join("worktree").exists());
    git(
        &s.repo,
        &["push", "-q", "-f", remote, &format!("{r}:refs/heads/hm/t1")],
    );
    std::fs::write(s.p("head"), &r).unwrap();
    (approved, r)
}

#[test]
fn clean_accepts_a_merged_head_with_the_approved_tree() {
    let s = Setup::new();
    let (_, r) = merged_at_rebased_head(&s, true, true);
    let o = s.clean(&[]);
    assert!(o.status.success(), "{o:?} {}", err(&o));
    assert!(out(&o).contains(&format!("was merged at {r}, which is in main")));
    assert!(s.cleaned());
    assert!(!s.branch_exists());
    assert!(!s.p("run").join("worktree").exists());
    assert_eq!(s.refs("remote.git"), "refs/heads/main");
}

#[test]
fn clean_refuses_a_merged_head_with_another_tree_or_not_in_main() {
    for (same_tree, in_main) in [(false, true), (true, false)] {
        let s = Setup::new();
        merged_at_rebased_head(&s, same_tree, in_main);
        let o = s.clean(&[]);
        assert!(!o.status.success());
        assert!(err(&o).contains("not the approved commit"), "{}", err(&o));
        assert!(!s.cleaned());
        assert!(s.branch_exists());
        assert!(s.p("run").join("worktree").exists());
        assert!(s.refs("remote.git").contains("refs/heads/hm/t1"));
    }
}

#[test]
fn clean_refuses_a_merged_head_when_the_local_branch_is_past_the_approved_commit() {
    let s = Setup::new();
    let (approved, _) = merged_at_rebased_head(&s, true, true);
    let tree = git(&s.repo, &["rev-parse", "hm/t1^{tree}"]);
    let past = git(
        &s.repo,
        &["commit-tree", &tree, "-p", &approved, "-m", "more"],
    );
    git(&s.repo, &["update-ref", "refs/heads/hm/t1", &past]);
    let o = s.clean(&[]);
    assert!(!o.status.success());
    assert!(
        err(&o).contains("not the pull request commit"),
        "{}",
        err(&o)
    );
    assert!(!s.cleaned());
    assert!(s.branch_exists());
    assert!(s.p("run").join("worktree").exists());
    assert!(s.refs("remote.git").contains("refs/heads/hm/t1"));
}

/// Fetch address A (`remote.git`) differs from push address B (`other.git`).
fn split_addresses() -> Setup {
    let s = Setup::new();
    git(
        &s.repo,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            s.p("other.git").to_str().unwrap(),
        ],
    );
    s.approved_thread();
    s
}

#[test]
fn run_records_the_push_address_when_it_differs_from_the_fetch_address() {
    let s = split_addresses();
    assert_eq!(
        s.run_json()["publish"]["push_url"],
        s.p("other.git").to_str().unwrap()
    );
}

#[test]
fn pr_pushes_to_the_push_address_not_the_fetch_address() {
    let s = split_addresses();
    let o = s.pr(&[]);
    assert!(o.status.success(), "{o:?} {}", err(&o));
    assert_eq!(s.refs("other.git"), "refs/heads/hm/t1");
    assert_eq!(s.refs("remote.git"), "");
    assert_eq!(
        git(&s.p("other.git"), &["rev-parse", "refs/heads/hm/t1"]),
        git(&s.repo, &["rev-parse", "hm/t1"])
    );
}

#[test]
fn clean_deletes_from_the_push_address_not_the_fetch_address() {
    let s = split_addresses();
    assert!(s.pr(&[]).status.success());
    let o = s.clean(&[]);
    assert!(o.status.success(), "{o:?} {}", err(&o));
    assert_eq!(s.refs("other.git"), "");
    assert!(s.cleaned());
    assert!(!out(&o).contains("was already gone"), "{}", out(&o));
    assert!(!err(&o).contains("was already gone"), "{}", err(&o));
}

#[test]
fn approve_then_verify_and_each_change_is_named() {
    let s = Setup::new();
    s.init_publish();
    let id = s.plan_import();
    let o = s.approve(&id);
    assert!(o.status.success(), "{o:?} {}", err(&o));
    let printed = out(&o);
    for want in [
        id.as_str(),
        "2 tasks",
        "origin",
        s.p("remote.git").to_str().unwrap(),
        "org/repo",
        "main",
    ] {
        assert!(printed.contains(want), "{want} not in {printed}");
    }
    let approved = s.verify(&id).unwrap();
    assert_eq!(approved.plan_id, id);
    assert_eq!(approved.destination.repo, "org/repo");

    // The stored plan is edited.
    let plan = s.stored_plan(&id);
    let original = std::fs::read_to_string(&plan).unwrap();
    common::write_editable(&plan, original.replace("Title of a", "Another title"));
    let e = format!("{:#}", s.verify(&id).unwrap_err());
    assert!(e.contains("plan file"), "{e}");
    assert!(
        !e.contains("configuration") && !e.contains("destination"),
        "{e}"
    );
    assert!(s.approve(&id).status.success());
    s.verify(&id).unwrap();

    // The gate in the configuration changes.
    let cfg = s.repo.join(".hm/config.yaml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(
        text.contains("gate: 'true'") || text.contains("gate: true"),
        "{text}"
    );
    std::fs::write(
        &cfg,
        text.replace("gate: 'true'", "gate: 'false'")
            .replace("gate: true", "gate: false"),
    )
    .unwrap();
    let e = format!("{:#}", s.verify(&id).unwrap_err());
    assert!(e.contains("configuration"), "{e}");
    assert!(
        !e.contains("plan file") && !e.contains("destination"),
        "{e}"
    );
    assert!(s.approve(&id).status.success());
    s.verify(&id).unwrap();

    // The remote is re-pointed.
    s.repoint();
    let e = format!("{:#}", s.verify(&id).unwrap_err());
    assert!(e.contains("destination"), "{e}");
    assert!(e.contains(s.p("other.git").to_str().unwrap()), "{e}");
    assert!(
        !e.contains("plan file") && !e.contains("configuration"),
        "{e}"
    );
    assert!(s.approve(&id).status.success());
    s.verify(&id).unwrap();
}

#[test]
fn verify_names_the_configuration_when_a_lowered_task_limit_invalidates_the_plan() {
    let s = Setup::new();
    s.init_publish();
    let id = s.plan_import(); // two tasks
    assert!(s.approve(&id).status.success());
    s.verify(&id).unwrap();

    let cfg = s.repo.join(".hm/config.yaml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(text.contains("max_tasks: 8"), "{text}");
    std::fs::write(&cfg, text.replace("max_tasks: 8", "max_tasks: 1")).unwrap();
    let e = format!("{:#}", s.verify(&id).unwrap_err());
    assert!(e.contains("the configuration differs"), "{e}");
    assert!(e.contains("2 tasks, at most 1 allowed"), "{e}");
    assert!(!e.contains("plan file differs"), "{e}");
}

#[test]
fn verify_of_a_plan_never_approved_says_so() {
    let s = Setup::new();
    s.init_publish();
    let id = s.plan_import();
    let e = format!("{:#}", s.verify(&id).unwrap_err());
    assert!(e.contains("never approved"), "{e}");
}

#[test]
fn approve_without_publish_records_nothing() {
    let s = Setup::new();
    s.init(&[]);
    let id = s.plan_import();
    let o = s.approve(&id);
    assert!(!o.status.success());
    assert!(err(&o).contains("publish"), "{}", err(&o));
    assert!(!s.work_db().exists());
}

#[test]
fn approve_of_an_unknown_plan_records_nothing() {
    let s = Setup::new();
    s.init_publish();
    s.plan_import();
    for id in ["p9", "nonsense"] {
        let o = s.approve(id);
        assert!(!o.status.success(), "{id}");
    }
    assert!(!s.work_db().exists());
}

#[test]
fn approve_refuses_when_a_started_task_was_edited_or_removed() {
    let s = Setup::new();
    s.init_publish();
    let id = s.plan_import();
    assert!(s.approve(&id).status.success());
    let first = s.verify(&id).unwrap();

    // Start task a under that approval.
    let loaded = hm::plan::load_stored(&id, &s.repo).unwrap();
    let text = hm::plan::render(&loaded.tasks[0]);
    let mut conn = approval::open(&s.repo).unwrap();
    work::ensure_tasks(&mut conn, &id, &loaded).unwrap();
    let runs = s.p("runs");
    work::record_attempt(
        &mut conn,
        &work::NewAttempt {
            plan_id: &id,
            key: "a",
            approval_id: first.id,
            run_root: &runs,
            start_commit: "abc",
            task_text: &text,
            task_hash: &hm::plan::task_hash(&loaded.tasks[0]).unwrap(),
            config_text: "{}",
            publish_json: "{}",
            max_starts: 2,
            parent_key: None,
        },
    )
    .unwrap();
    let approvals = |conn: &rusqlite::Connection| -> i64 {
        conn.query_row("SELECT COUNT(*) FROM approvals", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(approvals(&conn), 1);

    let plan = s.stored_plan(&id);
    let original = std::fs::read_to_string(&plan).unwrap();

    // Edited: refused, and the previous approval stands.
    common::write_editable(&plan, original.replace("Title of a", "Another title"));
    let o = s.approve(&id);
    assert!(!o.status.success(), "{o:?}");
    assert!(err(&o).contains("has changed"), "{}", err(&o));
    assert_eq!(approvals(&conn), 1);
    assert_eq!(
        approval::latest(&s.repo, &id).unwrap().unwrap().id,
        first.id
    );

    // Removed: refused the same way.
    let a_at = original.find("  - key: a").unwrap();
    let b_at = original.find("  - key: b").unwrap();
    common::write_editable(&plan, format!("{}{}", &original[..a_at], &original[b_at..]));
    let o = s.approve(&id);
    assert!(!o.status.success(), "{o:?}");
    assert!(err(&o).contains("not in the plan"), "{}", err(&o));
    assert_eq!(approvals(&conn), 1);
    assert_eq!(
        approval::latest(&s.repo, &id).unwrap().unwrap().id,
        first.id
    );

    // Unchanged again: approved.
    common::write_editable(&plan, original);
    assert!(s.approve(&id).status.success());
    assert_eq!(approvals(&conn), 2);

    // A stored text unlike a fresh render, with a matching hash: unchanged.
    conn.execute("UPDATE attempts SET task_text = 'an older rendering'", [])
        .unwrap();
    assert!(s.approve(&id).status.success());
    assert_eq!(approvals(&conn), 3);

    // No stored hash (recorded before the column): unchanged, even if edited.
    conn.execute("UPDATE attempts SET task_hash = NULL", [])
        .unwrap();
    let original = std::fs::read_to_string(&plan).unwrap();
    common::write_editable(&plan, original.replace("Title of a", "Another title"));
    assert!(s.approve(&id).status.success());
    assert_eq!(approvals(&conn), 4);
}

fn preview_of(s: &Setup, id: &str) -> Output {
    s.hm(&["plan", "preview", id, "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap()
}

fn approve_expecting(s: &Setup, id: &str, v: &serde_json::Value) -> Output {
    s.hm(&[
        "plan",
        "approve",
        id,
        "--expect-plan",
        v["plan_hash"].as_str().unwrap(),
        "--expect-config",
        v["config_hash"].as_str().unwrap(),
        "--expect-destination",
        v["destination_hash"].as_str().unwrap(),
        "--repo",
    ])
    .arg(&s.repo)
    .output()
    .unwrap()
}

fn approval_rows(s: &Setup) -> i64 {
    if !s.work_db().exists() {
        return 0;
    }
    rusqlite::Connection::open(s.work_db())
        .unwrap()
        .query_row("SELECT COUNT(*) FROM approvals", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn preview_hashes_are_what_approve_records_and_tasks_are_rendered() {
    let s = Setup::new();
    s.init_publish();
    let id = s.plan_import();
    let o = preview_of(&s, &id);
    assert!(o.status.success(), "{}", err(&o));
    let v: serde_json::Value = serde_json::from_str(&out(&o)).unwrap();
    assert_eq!(v["version"], 1);
    assert_eq!(v["plan"], id.as_str());
    assert!(!s.work_db().exists());
    assert!(s.approve(&id).status.success());
    let a = s.verify(&id).unwrap();
    assert_eq!(v["plan_hash"], a.plan_hash.as_str());
    assert_eq!(v["config_hash"], a.config_hash.as_str());
    let stored: String = rusqlite::Connection::open(s.work_db())
        .unwrap()
        .query_row(
            "SELECT destination FROM approvals WHERE plan_id = ?1 ORDER BY id DESC LIMIT 1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        v["destination_hash"],
        hm::git::hash_bytes(&s.repo, stored.as_bytes())
            .unwrap()
            .as_str()
    );
    assert_eq!(
        v["destination_hash"],
        approval::destination_hash(&s.repo, &a.destination)
            .unwrap()
            .as_str()
    );
    assert_eq!(v["destination"]["repo"], "org/repo");
    assert!(v["config"].as_str().unwrap().contains("publish"));
    let tasks = v["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    for t in tasks {
        let key = t["key"].as_str().unwrap();
        let r = s
            .hm(&["plan", "render", &id, key, "--repo"])
            .arg(&s.repo)
            .output()
            .unwrap();
        assert!(r.status.success());
        assert_eq!(t["text"].as_str().unwrap(), out(&r));
        assert!(t["needs"].is_array() && t["title"].is_string());
    }
}

#[test]
fn approve_with_previewed_values_succeeds_and_stale_ones_are_refused() {
    let s = Setup::new();
    s.init_publish();
    let id = s.plan_import();
    let v: serde_json::Value = serde_json::from_str(&out(&preview_of(&s, &id))).unwrap();
    let o = s
        .hm(&["plan", "approve", &id, "--expect-config", "abc", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(err(&o).contains("config is"), "{}", err(&o));
    assert_eq!(approval_rows(&s), 0);
    let o = approve_expecting(&s, &id, &v);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(approval_rows(&s), 1);

    // The source is edited and imported again: a new plan id.
    let source = s.p("plan.yaml");
    let edited = std::fs::read_to_string(&source)
        .unwrap()
        .replace("Title of a", "Another title");
    std::fs::write(&source, edited).unwrap();
    let o = s
        .hm(&["plan", "import", "plan.yaml", "--repo"])
        .arg(&s.repo)
        .current_dir(&s.root.0)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let new_id = out(&o).trim().to_string();
    assert_ne!(new_id, id);
    let o = approve_expecting(&s, &new_id, &v);
    assert!(!o.status.success());
    assert!(err(&o).contains("plan is"), "{}", err(&o));
    assert!(err(&o).contains("nothing was changed"));
    assert_eq!(approval_rows(&s), 1);

    let cfg = s.repo.join(".hm/config.yaml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(
        &cfg,
        text.replace("gate: 'true'", "gate: 'false'")
            .replace("gate: true", "gate: false"),
    )
    .unwrap();
    let o = approve_expecting(&s, &id, &v);
    assert!(!o.status.success());
    assert!(err(&o).contains("config is"), "{}", err(&o));
    assert_eq!(approval_rows(&s), 1);
    std::fs::write(&cfg, text).unwrap();

    s.repoint();
    let o = approve_expecting(&s, &id, &v);
    assert!(!o.status.success());
    assert!(err(&o).contains("destination is"), "{}", err(&o));
    assert_eq!(approval_rows(&s), 1);
}

#[test]
fn preview_fails_without_json_for_a_bad_plan_or_no_publish() {
    let s = Setup::new();
    s.init_publish();
    let id = s.plan_import();
    common::write_editable(s.stored_plan(&id), "version: 2\ntasks: []\n");
    let o = preview_of(&s, &id);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(out(&o), "");

    let s = Setup::new();
    s.init(&[]);
    let id = s.plan_import();
    let o = preview_of(&s, &id);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(out(&o), "");
    assert!(err(&o).contains("publish"));
}

fn db_files(s: &Setup) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(s.work_db().parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn preview_of_an_existing_database_writes_nothing_even_from_an_old_schema() {
    let s = Setup::new();
    s.init_publish();
    let id = s.plan_import();
    assert!(s.approve(&id).status.success());
    // An attempts table from before `task_hash`.
    rusqlite::Connection::open(s.work_db())
        .unwrap()
        .execute_batch("ALTER TABLE attempts DROP COLUMN task_hash")
        .unwrap();
    let files = db_files(&s);
    let bytes = std::fs::read(s.work_db()).unwrap();
    let o = preview_of(&s, &id);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(db_files(&s), files);
    assert_eq!(std::fs::read(s.work_db()).unwrap(), bytes);
}

fn import_with(s: &Setup, goal: Option<&[u8]>, backlogs: [&str; 2]) -> String {
    let task = |key: &str, b: &str| {
        format!(
            "  - key: {key}\n    title: Title of {key}\n    why: w\n    change: [c]\n    \
             limits: [l]\n    done_when: [d]\n    paths: [a/b]\n{b}"
        )
    };
    let head = if goal.is_some() {
        "goal: goal.md\n"
    } else {
        ""
    };
    std::fs::write(
        s.p("plan.yaml"),
        format!(
            "version: 1\n{head}tasks:\n{}{}",
            task("a", backlogs[0]),
            task("b", backlogs[1])
        ),
    )
    .unwrap();
    if let Some(g) = goal {
        std::fs::write(s.p("goal.md"), g).unwrap();
    }
    let o = s
        .hm(&["plan", "import", "plan.yaml", "--repo"])
        .arg(&s.repo)
        .current_dir(&s.root.0)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    out(&o).trim().to_string()
}

fn preview_json(s: &Setup, id: &str) -> serde_json::Value {
    let o = preview_of(s, id);
    assert!(o.status.success(), "{}", err(&o));
    serde_json::from_str(&out(&o)).unwrap()
}

fn stored_goal(s: &Setup, id: &str) -> PathBuf {
    s.stored_plan(id).with_file_name("goal.md")
}

fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode()
}

#[test]
fn approval_removes_the_write_bits_of_the_stored_plan_and_goal() {
    let s = Setup::new();
    s.init_publish();
    let id = import_with(&s, Some(b"Do the thing.\n"), ["", ""]);
    // Unapproved: still writable.
    assert_ne!(mode(&s.stored_plan(&id)) & 0o200, 0);
    assert_ne!(mode(&stored_goal(&s, &id)) & 0o200, 0);
    let o = s.approve(&id);
    assert!(o.status.success(), "{o:?} {}", err(&o));
    assert_eq!(mode(&s.stored_plan(&id)) & 0o222, 0);
    assert_eq!(mode(&stored_goal(&s, &id)) & 0o222, 0);
    s.verify(&id).unwrap();
}

#[test]
fn preview_shows_the_goal_only_when_the_plan_declares_one() {
    let s = Setup::new();
    s.init_publish();
    let id = import_with(&s, Some(b"Do the thing.\n"), ["", ""]);
    assert_eq!(preview_json(&s, &id)["goal"], "Do the thing.\n");

    let id = import_with(&s, None, ["", ""]);
    common::write_editable(stored_goal(&s, &id), "stray");
    assert_eq!(preview_json(&s, &id)["goal"], serde_json::Value::Null);

    let id = import_with(&s, Some(b"fine"), ["", ""]);
    common::write_editable(stored_goal(&s, &id), [0x66, 0xff]);
    assert_eq!(preview_json(&s, &id)["goal"], serde_json::Value::Null);
    let id = import_with(&s, Some(b"fine"), ["", ""]);
    std::fs::remove_file(stored_goal(&s, &id)).unwrap();
    assert_eq!(preview_json(&s, &id)["goal"], serde_json::Value::Null);
}

#[test]
fn preview_lists_backlog_entries_from_the_goal_or_the_tasks() {
    use hm::backlog::{Backlog, Closing, Filer, NewEntry, Severity};
    let s = Setup::new();
    s.init_publish();
    let id = import_with(
        &s,
        Some(b"Goal\nBacklog: 1, 2, 3\n"),
        ["    backlog: [1, 3]\n", "    backlog: [1]\n"],
    );
    // No database: null title and open, and none is created.
    let v = preview_json(&s, &id);
    assert_eq!(
        v["backlog"],
        serde_json::json!([
            {"id": 1, "title": null, "open": null, "tasks": ["a", "b"]},
            {"id": 2, "title": null, "open": null, "tasks": []},
            {"id": 3, "title": null, "open": null, "tasks": ["a"]},
        ])
    );
    assert!(!s.repo.join(".git/hm/backlog.db").exists());

    let mut b = Backlog::open(&s.repo).unwrap();
    let new = |title: &str| NewEntry {
        title: title.to_string(),
        detail: String::new(),
        severity: Severity::Minor,
        filed_by: Filer::Reviewer,
        source_run: None,
        source_key: None,
        commit: None,
        created: 1,
    };
    b.file(&new("first")).unwrap();
    let closed = b.file(&new("second")).unwrap();
    b.close(closed, Closing::Done, None, 2).unwrap();
    drop(b);
    let v = preview_json(&s, &id);
    assert_eq!(
        v["backlog"],
        serde_json::json!([
            {"id": 1, "title": "first", "open": true, "tasks": ["a", "b"]},
            {"id": 2, "title": "second", "open": false, "tasks": []},
            {"id": 3, "title": null, "open": null, "tasks": ["a"]},
        ])
    );

    // A malformed Backlog: line falls back to the numbers the tasks name.
    let id = import_with(
        &s,
        Some(b"Goal\nBacklog: 1,2\n"),
        ["    backlog: [3, 1]\n", "    backlog: [1]\n"],
    );
    let ids: Vec<_> = preview_json(&s, &id)["backlog"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_u64().unwrap())
        .collect();
    assert_eq!(ids, [3, 1]);
}

#[test]
fn preview_shows_the_stored_review_for_the_current_key() {
    use hm::plan::goal_state;
    use hm::plan_review::{Finding, Outcome, Record, key, write_record};
    let s = Setup::new();
    s.init_publish();
    let id = import_with(&s, Some(b"Goal"), ["", ""]);
    assert_eq!(
        preview_json(&s, &id)["review"],
        serde_json::json!({"state": "none"})
    );
    let dir = s.stored_plan(&id).parent().unwrap().to_path_buf();
    let current_key = || {
        let bytes = std::fs::read(dir.join("plan.yaml")).unwrap();
        let plan = hm::plan::load_stored_bytes(&id, &s.repo).unwrap().0;
        key(&bytes, &goal_state(&plan, &dir)).unwrap()
    };
    let record = |outcome| Record {
        version: 1,
        key: current_key(),
        commit: Some("abc".into()),
        reviewed_at: 1,
        outcome,
    };
    let findings = vec![Finding {
        task: None,
        severity: hm::plan_review::Severity::Minor,
        text: "t".into(),
    }];
    write_record(&dir, &record(Outcome::Done { findings })).unwrap();
    let v = preview_json(&s, &id);
    assert_eq!(
        v["review"],
        serde_json::json!({
            "state": "done", "commit": "abc",
            "findings": [{"task": null, "severity": "minor", "text": "t"}],
        })
    );
    // Hashes of a preview with these members still approve.
    assert!(approve_expecting(&s, &id, &v).status.success());

    let reason = Outcome::DidNotRun { reason: "r".into() };
    write_record(&dir, &record(reason)).unwrap();
    assert_eq!(
        preview_json(&s, &id)["review"],
        serde_json::json!({"state": "did not run", "reason": "r"})
    );

    std::fs::write(dir.join(format!("review-{}.json", current_key())), "{").unwrap();
    assert_eq!(
        preview_json(&s, &id)["review"],
        serde_json::json!({
            "state": "did not run", "reason": "the review record cannot be read",
        })
    );

    let lock = hm::plan_review::ReviewLock::take(&dir, &current_key()).unwrap();
    assert_eq!(
        preview_json(&s, &id)["review"],
        serde_json::json!({"state": "running"})
    );
    drop(lock);

    common::write_editable(dir.join("goal.md"), "edited");
    assert_eq!(
        preview_json(&s, &id)["review"],
        serde_json::json!({"state": "none"})
    );
}

fn pr_preview(s: &Setup) -> serde_json::Value {
    let o = s.pr(&["--dry-run", "--json"]);
    assert!(o.status.success(), "{}", err(&o));
    serde_json::from_slice(&o.stdout).unwrap()
}

fn phase_of_t1(s: &Setup) -> hm::model::Phase {
    Store::open(s.run_dir().join("run.db"))
        .unwrap()
        .thread("t1")
        .unwrap()
        .phase
}

fn other_repo(s: &Setup) -> PathBuf {
    let other = s.p("other-repo");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q", "-b", "main"]);
    other
}

#[test]
fn pr_publishes_what_the_json_preview_showed() {
    let s = Setup::new();
    s.approved_thread();
    let v = pr_preview(&s);
    assert_eq!(v["version"], 1);
    assert_eq!(v["thread"], "t1");
    assert_eq!(v["commit"], git(&s.repo, &["rev-parse", "hm/t1"]).trim());
    assert_eq!(v["destination"]["repo"], "org/repo");
    assert_eq!(v["base"], serde_json::Value::Null);
    assert_eq!(v["scan"], serde_json::Value::Null);
    assert_eq!(v["url"], serde_json::Value::Null);
    assert_eq!(s.refs("remote.git"), "");
    assert_eq!(s.calls(), "");

    let o = s.pr(&[
        "--expect-repo",
        s.repo.to_str().unwrap(),
        "--expect-commit",
        v["commit"].as_str().unwrap(),
        "--expect-destination",
        v["destination_hash"].as_str().unwrap(),
        "--expect-text",
        v["text_hash"].as_str().unwrap(),
    ]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(s.refs("remote.git"), "refs/heads/hm/t1");
    assert_eq!(
        std::fs::read_to_string(s.p("title")).unwrap(),
        v["title"].as_str().unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(s.p("body")).unwrap(),
        v["body"].as_str().unwrap()
    );

    // A recorded pull request is reported, with its text.
    let again = pr_preview(&s);
    assert_eq!(again["url"], "https://example.test/pull/1");
    assert_eq!(again["text_hash"], v["text_hash"]);
    assert_eq!(again["title"], v["title"]);
}

#[test]
fn pr_refuses_a_stale_confirmation_and_changes_nothing() {
    let s = Setup::new();
    s.approved_thread();
    let marker = s.p("scan-ran");
    let mut cfg = s.run_json();
    cfg["scan"] = format!("touch {}", marker.display()).into();
    std::fs::write(
        s.run_dir().join("run.json"),
        serde_json::to_vec(&cfg).unwrap(),
    )
    .unwrap();
    let v = pr_preview(&s);
    assert!(v["scan"].is_string());
    let other = other_repo(&s);
    let good = |k: &str| v[k].as_str().unwrap().to_string();
    let wrong = "0".repeat(40);
    let cases = [
        (
            "--expect-commit",
            wrong.clone(),
            format!("commit is {}, not {wrong}", good("commit")),
        ),
        (
            "--expect-destination",
            wrong.clone(),
            format!("destination is {}, not {wrong}", good("destination_hash")),
        ),
        (
            "--expect-text",
            wrong.clone(),
            format!("text is {}, not {wrong}", good("text_hash")),
        ),
        (
            "--expect-repo",
            other.to_str().unwrap().to_string(),
            "repo is ".to_string(),
        ),
    ];
    for (opt, value, want) in cases {
        let o = s.pr(&[opt, &value]);
        assert_eq!(o.status.code(), Some(1), "{opt}");
        let e = err(&o);
        assert!(
            e.contains("the confirmation no longer matches: ") && e.contains(&want),
            "{opt}: {e}"
        );
        assert!(e.contains("; nothing was changed"), "{opt}: {e}");
        assert_eq!(s.refs("remote.git"), "", "{opt}");
        assert!(!marker.exists(), "{opt}");
        assert!(!s.run_dir().join("scan.log").exists(), "{opt}");
        assert_eq!(s.calls(), "", "{opt}");
        assert_eq!(phase_of_t1(&s), hm::model::Phase::Approved, "{opt}");
    }
}

#[test]
fn pr_refuses_expect_destination_without_a_recorded_destination() {
    let s = Setup::new();
    s.init(&[]);
    let o = s.run();
    assert!(o.status.success(), "{o:?}");
    assert!(s.run_json()["publish"].is_null());
    let v = pr_preview(&s);
    assert_eq!(v["destination"], serde_json::Value::Null);
    assert_eq!(v["destination_hash"], serde_json::Value::Null);
    // What `jq -r` makes of the preview's null.
    let o = s.pr(&["--expect-destination", "null"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        err(&o).contains(
            "the confirmation no longer matches: destination is null, not null; \
             nothing was changed"
        ),
        "{}",
        err(&o)
    );
    assert_eq!(s.refs("remote.git"), "");
    assert_eq!(s.calls(), "");
    let want = "0".repeat(40);
    let o = s.pr(&["--expect-destination", &want]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        err(&o).contains(&format!(
            "the confirmation no longer matches: destination is null, not {want}; \
             nothing was changed"
        )),
        "{}",
        err(&o)
    );
    assert_eq!(s.refs("remote.git"), "");
}

#[test]
fn json_without_dry_run_is_an_option_error() {
    let s = Setup::new();
    s.approved_thread();
    let o = s.pr(&["--json"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("--json"), "{}", err(&o));
    assert_eq!(s.refs("remote.git"), "");
    let o = s.clean(&["--json"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("--json"), "{}", err(&o));
}

#[test]
fn clean_with_another_repository_removes_nothing() {
    let s = Setup::new();
    s.approved_thread();
    let o = s.pr(&[]);
    assert!(o.status.success(), "{}", err(&o));
    let other = other_repo(&s);
    let o = s.clean(&["--expect-repo", other.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        err(&o).contains("the confirmation no longer matches: repo is "),
        "{}",
        err(&o)
    );
    assert!(!s.cleaned());
    assert!(s.branch_exists());
    assert!(s.run_dir().exists());
}

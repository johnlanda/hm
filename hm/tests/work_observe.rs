//! `hm work` observing pull requests: a fake `gh` says what each one looks
//! like, `hm pr` and `hm clean` are run by hand between `hm work` runs.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::TempDir;
use hm::approval;

const URL: &str = "https://github.com/org/repo/pull/1";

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

const CONFIG: &str = "version: 1\ngate: \"true\"\nthread:\n  rounds: 3\nwork:\n  max_parallel: 2\n\
                      publish:\n  repo: org/repo\n  remote: origin\n  branch: main\n";

/// Tasks `(key, needs)`, each with its own path.
fn plan_text(tasks: &[(&str, &str)]) -> String {
    let mut out = String::from("version: 1\ntasks:\n");
    for (key, needs) in tasks {
        out.push_str(&format!(
            "  - key: {key}\n    title: Title of {key}\n    why: w\n    change: [c]\n    \
             limits: [l]\n    done_when: [d]\n    paths: [p{key}]\n    needs: [{needs}]\n"
        ));
    }
    out
}

struct Setup {
    root: TempDir,
    repo: PathBuf,
    path: String,
    id: String,
    /// The branch the plan publishes to, checked out in `repo`.
    base: String,
}

struct Done {
    ok: bool,
    out: String,
    err: String,
}

impl Setup {
    /// A repository with a bare `origin`, scripted agents and a fake `gh`.
    /// The fake `gh` logs its calls in `calls`; `pr create` prints the URL in
    /// `create_url` (default `URL`); `pr view <url>` prints the file `view`
    /// and fails when there is none, or when the file `fail` exists.
    fn new() -> Setup {
        Setup::with_plan(&[("a", ""), ("b", "a")])
    }

    /// As `new`, with the builders of threads `-a-1` and `-c-1` waiting while
    /// the file `hold-a` or `hold-c` exists.
    fn with_plan(tasks: &[(&str, &str)]) -> Setup {
        Setup::with_config(tasks, CONFIG)
    }

    /// As `with_plan`, with the repository's configuration `config`, which
    /// the plan is approved under.
    fn with_config(tasks: &[(&str, &str)], config: &str) -> Setup {
        Setup::build(tasks, config, "")
    }

    /// As `with_config`; the first task also names the backlog entries `backlog`.
    fn build(tasks: &[(&str, &str)], config: &str, backlog: &str) -> Setup {
        Setup::build_on(tasks, config, backlog, "main")
    }

    /// As `build`, for a plan whose `base_branch` is `base`; when that is not
    /// `main`, it is a branch of the remote one commit ahead of `main`, and
    /// the repository stays on it.
    fn build_on(tasks: &[(&str, &str)], config: &str, backlog: &str, base: &str) -> Setup {
        let root = TempDir::new("observe");
        let repo = root.0.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let remote = root.0.join("remote.git");
        git(&root.0, &["init", "-q", "--bare", remote.to_str().unwrap()]);
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        if base != "main" {
            git(&repo, &["checkout", "-q", "-b", base]);
            std::fs::write(repo.join("base.txt"), "base\n").unwrap();
            git(&repo, &["add", "base.txt"]);
            git(&repo, &["commit", "-q", "-m", "base"]);
            git(&repo, &["push", "-q", "origin", base]);
        }
        std::fs::create_dir_all(repo.join(".hm")).unwrap();
        std::fs::write(repo.join(".hm/config.yaml"), config).unwrap();
        let bin = root.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let d = root.0.display();
        script(
            &bin.join("claude"),
            &format!(
                "t=$(basename \"$(dirname \"$PWD\")\")\necho \"$t\" >> {d}/starts\n\
                 f=none\ncase \"$t\" in *-a-1) f=hold-a;; *-a-2) f=hold-a2;; *-c-1) f=hold-c;; esac\n\
                 while [ -f {d}/$f ]; do sleep 0.1; done\n\
                 echo \"work $t\" >> work.txt\ngit add work.txt\ngit commit -q -m work\n\
                 printf '{{\"type\":\"result\",\"session_id\":\"s1\",\"structured_output\":{{\"summary\":\"done\"}}}}'\n"
            ),
        );
        script(
            &bin.join("codex"),
            &format!(
                "t=$(basename \"$(dirname \"$PWD\")\")\n\
                 while [ $# -gt 0 ]; do\n  [ \"$1\" = -o ] && out=\"$2\"\n  shift\ndone\n\
                 c=$(git rev-parse HEAD)\nissues='[]'\n\
                 case \"$t\" in *-a-1) [ -f {d}/stall-a ] && issues='[{{\"id\":\"i1\",\
                 \"severity\":\"blocking\",\"scope\":\"task\",\"summary\":\"bad\"}}]';; esac\n\
                 printf '{{\"commit\":\"%s\",\"approach_sound\":true,\"summary\":\"s\",\
                 \"issues\":%s}}' \"$c\" \"$issues\" > \"$out\"\n"
            ),
        );
        let gh = root.0.join("gh");
        script(
            &gh,
            "d=$(dirname \"$0\")\n\
             { printf 'cwd=%s\\n' \"$(pwd)\"; printf '%s\\n' \"$*\"; } >> \"$d/calls\"\n\
             case \"$1 $2\" in\n\
             \"pr create\") if [ -f \"$d/createfail\" ]; then echo boom >&2; exit 1; fi; \
             if [ -f \"$d/create_url\" ]; then cat \"$d/create_url\"; \
             else echo https://github.com/org/repo/pull/1; fi;;\n\
             \"pr view\") [ -f \"$d/fail\" ] && exit 1; [ -f \"$d/view\" ] || exit 1; cat \"$d/view\";;\n\
             \"pr list\") [ -f \"$d/listfail\" ] && exit 1; \
             if [ -f \"$d/list\" ]; then cat \"$d/list\"; else echo '[]'; fi;;\n\
             \"pr close\") [ -f \"$d/closefail\" ] && exit 1; \
             [ -f \"$d/closefail2\" ] && [ \"$(grep -c '^pr close' \"$d/calls\")\" -le 2 ] && exit 1; \
             exit 0;;\n\
             *) exit 9;;\nesac\n",
        );
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut s = Setup {
            root,
            repo,
            path,
            id: String::new(),
            base: base.to_string(),
        };
        let mut text = plan_text(tasks);
        if base != "main" {
            text = text.replacen(
                "version: 1\n",
                &format!("version: 1\nbase_branch: {base}\n"),
                1,
            );
        }
        if !backlog.is_empty() {
            text = text.replacen(
                "    needs: []\n",
                &format!("    needs: []\n    backlog: [{backlog}]\n"),
                1,
            );
        }
        std::fs::write(s.p("plan.yaml"), text).unwrap();
        let o = s
            .hm(&["plan", "import", "plan.yaml", "--repo"])
            .arg(&s.repo)
            .current_dir(&s.root.0)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        s.id = String::from_utf8_lossy(&o.stdout).trim().to_string();
        let o = s
            .hm(&["plan", "approve", &s.id, "--repo"])
            .arg(&s.repo)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        s
    }

    fn p(&self, name: &str) -> PathBuf {
        self.root.0.join(name)
    }

    fn hm(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hm"));
        cmd.env_remove("HERDR_ENV")
            .env_remove("HERDR_PANE_ID")
            .env_remove("HM_OSC7501")
            .env("PATH", &self.path)
            .env("HM_GH", self.p("gh"))
            .env("HM_WORK_POLL_SECS", "1")
            .env("LC_ALL", "C")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .args(args);
        cmd
    }

    fn work(&self) -> Done {
        let o = self
            .hm(&["work", &self.id, "--repo"])
            .arg(&self.repo)
            .arg("--run-root")
            .arg(self.p("runs"))
            .output()
            .unwrap();
        Done {
            ok: o.status.success(),
            out: String::from_utf8_lossy(&o.stdout).into(),
            err: String::from_utf8_lossy(&o.stderr).into(),
        }
    }

    /// `hm work` left running, its output discarded.
    fn spawn_work(&self) -> std::process::Child {
        self.hm(&["work", &self.id, "--repo"])
            .arg(&self.repo)
            .arg("--run-root")
            .arg(self.p("runs"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }

    fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !done() {
            assert!(std::time::Instant::now() < until, "{what}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    fn thread(&self, key: &str) -> String {
        format!("{}-{key}-1", self.id)
    }

    fn run_dir(&self, key: &str) -> PathBuf {
        self.p("runs").join(self.thread(key))
    }

    /// `hm pr` or `hm clean` on the thread of task `key`.
    fn by_hand(&self, command: &str, key: &str) -> Output {
        let o = self
            .hm(&[command, "--run-dir"])
            .arg(self.run_dir(key))
            .output()
            .unwrap();
        assert!(o.status.success(), "hm {command}: {o:?}");
        o
    }

    fn task(&self, key: &str) -> (String, Option<String>, Option<String>, Option<String>) {
        approval::open(&self.repo)
            .unwrap()
            .query_row(
                "SELECT state, reason, pr_url, merge_commit FROM tasks \
                 WHERE plan_id = ?1 AND key = ?2",
                [&self.id, key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
    }

    fn state(&self, key: &str) -> String {
        self.task(key).0
    }

    fn approved_commit(&self, key: &str) -> String {
        git(
            &self.repo,
            &["rev-parse", &format!("hm/{}", self.thread(key))],
        )
    }

    /// What `gh pr view` prints from now on.
    fn view(&self, state: &str, base: &str, head: &str, merge: Option<&str>) {
        self.view_mergeable(state, base, head, merge, None);
    }

    /// Like `view`, with the `mergeable` value GitHub reports.
    fn view_mergeable(
        &self,
        state: &str,
        base: &str,
        head: &str,
        merge: Option<&str>,
        mergeable: Option<&str>,
    ) {
        let merge = merge.map_or("null".to_string(), |m| format!("{{\"oid\":\"{m}\"}}"));
        let mergeable = mergeable.map_or(String::new(), |m| format!(",\"mergeable\":\"{m}\""));
        std::fs::write(
            self.p("view"),
            format!(
                "{{\"state\":\"{state}\",\"baseRefName\":\"{base}\",\"headRefOid\":\"{head}\",\
                 \"mergeCommit\":{merge}{mergeable}}}"
            ),
        )
        .unwrap();
    }

    /// The base the task's pull request is recorded as conflicting with.
    fn conflict(&self, key: &str) -> Option<String> {
        approval::open(&self.repo)
            .unwrap()
            .query_row(
                "SELECT conflict_base FROM tasks WHERE plan_id = ?1 AND key = ?2",
                [&self.id, key],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn started(&self) -> Vec<String> {
        std::fs::read_to_string(self.p("starts"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    /// `hm work`, then `hm pr` on task a: a is approved with its pull
    /// request recorded, and b waits.
    fn until_pr_is_opened(&self) {
        let w = self.work();
        assert!(w.ok, "{}", w.err);
        assert_eq!(
            w.out.lines().collect::<Vec<_>>(),
            ["a  approved", "b  planned  needs a, which is approved"]
        );
        let o = self.by_hand("pr", "a");
        assert_eq!(String::from_utf8_lossy(&o.stdout).lines().next(), Some(URL));
    }

    /// `hm cancel` on task a, which has an open pull request.
    fn cancel_a(&self) {
        let o = self
            .hm(&["cancel", &self.id, "a", "--repo"])
            .arg(&self.repo)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    }

    /// The `gh pr close` calls made so far.
    fn closes(&self) -> Vec<String> {
        std::fs::read_to_string(self.p("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("pr close "))
            .map(String::from)
            .collect()
    }

    /// Merge the pull request of task a on `origin` as a merge commit.
    fn merge_a(&self) -> String {
        git(
            &self.repo,
            &[
                "merge",
                "-q",
                "--no-ff",
                "-m",
                "merge a",
                &format!("hm/{}", self.thread("a")),
            ],
        );
        git(&self.repo, &["push", "-q", "origin", &self.base]);
        git(&self.repo, &["rev-parse", "HEAD"])
    }
}

#[test]
fn a_merged_pull_request_lets_the_dependent_task_start_from_its_merge_commit() {
    let s = Setup::new();
    s.until_pr_is_opened();
    // The lookup fails (the fake has nothing to say), yet the request that
    // `hm pr` recorded is stored; b does not start.
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(
        s.task("a"),
        ("pr_open".into(), None, Some(URL.into()), None)
    );
    assert!(s.started().len() == 1, "{:?}", s.started());

    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(
        s.task("a"),
        ("pr_open".into(), None, Some(URL.into()), None)
    );
    assert_eq!(s.started().len(), 1);
    assert!(
        w.out.contains("b  planned  needs a, which is pr_open"),
        "{}",
        w.out
    );

    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.task("a").0, "merged");
    assert_eq!(s.task("a").3.as_deref(), Some(merge.as_str()));
    assert_eq!(s.started(), [s.thread("a"), s.thread("b")]);
    assert_eq!(s.state("b"), "approved");
    let run_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(s.run_dir("b").join("run.json")).unwrap()).unwrap();
    let base = run_json["base_commit"].as_str().unwrap();
    assert_eq!(base, merge);
    // `gh` is called in the repository, for the recorded URL, with the fields.
    let calls = std::fs::read_to_string(s.p("calls")).unwrap();
    let repo = std::fs::canonicalize(&s.repo).unwrap();
    assert!(
        calls.contains(&format!(
            "cwd={}\npr view {URL} --json state,baseRefName,headRefOid,mergeCommit,mergeable\n",
            repo.display()
        )),
        "{calls}"
    );
}

#[test]
fn closed_without_a_merge_needs_a_person_and_reopening_returns_to_pr_open() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    s.view("CLOSED", "main", &head, None);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let (state, reason, url, merge) = s.task("a");
    assert_eq!(
        (state.as_str(), url.as_deref(), merge),
        ("needs_person", Some(URL), None)
    );
    assert!(reason.unwrap().contains("closed without a merge"));
    assert!(w.out.contains("a  needs_person  pull request"), "{}", w.out);
    assert_eq!(s.started().len(), 1);

    s.view("OPEN", "main", &head, None);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(
        s.task("a"),
        ("pr_open".into(), None, Some(URL.into()), None)
    );
}

#[test]
fn merged_with_another_head_needs_a_person() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let other = s.merge_a();
    s.view("MERGED", "main", &other, Some(&other));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let (state, reason, _, merge) = s.task("a");
    assert_eq!((state.as_str(), merge), ("needs_person", None));
    let reason = reason.unwrap();
    assert!(
        reason.contains(&format!(
            "merged with head {other}, not the approved commit {}",
            s.approved_commit("a")
        )),
        "{reason}"
    );
    assert_eq!(s.started().len(), 1);
}

#[test]
fn another_base_branch_needs_a_person_and_retargeting_back_returns_to_pr_open() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    s.view("OPEN", "release", &head, None);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let (state, reason, ..) = s.task("a");
    assert_eq!(state, "needs_person");
    assert!(reason.unwrap().contains("base branch is release, not main"));
    // Merged into another branch is no merge of this destination either.
    s.view("MERGED", "release", &head, Some(&head));
    s.work();
    let (state, reason, _, merge) = s.task("a");
    assert_eq!((state.as_str(), merge), ("needs_person", None));
    assert!(reason.unwrap().contains("base branch is release"));
    s.view("OPEN", "main", &head, None);
    s.work();
    assert_eq!(s.state("a"), "pr_open");
}

#[test]
fn a_pull_request_in_another_repository_needs_a_person() {
    let s = Setup::new();
    std::fs::write(s.p("create_url"), "https://github.com/other/repo/pull/1\n").unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let o = s.by_hand("pr", "a");
    assert!(String::from_utf8_lossy(&o.stdout).contains("other/repo"));
    let head = s.approved_commit("a");
    s.view("MERGED", "main", &head, Some(&head));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let (state, reason, url, merge) = s.task("a");
    assert_eq!((state.as_str(), merge), ("needs_person", None));
    assert_eq!(url.as_deref(), Some("https://github.com/other/repo/pull/1"));
    assert!(reason.unwrap().contains("not in repository org/repo"));
    assert_eq!(s.started().len(), 1);
}

#[test]
fn a_failing_gh_changes_nothing() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    s.work();
    let before = s.task("a");
    assert_eq!(before.0, "pr_open");
    // Merged on GitHub, but the lookup fails: the task stays as it was.
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    std::fs::write(s.p("fail"), "").unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.task("a"), before);
    assert_eq!(s.started().len(), 1);
    // Garbage and a missing merge commit are no answer either.
    std::fs::remove_file(s.p("fail")).unwrap();
    std::fs::write(s.p("view"), "not json").unwrap();
    s.work();
    assert_eq!(s.task("a"), before);
    s.view("MERGED", "main", &head, None);
    s.work();
    assert_eq!(s.task("a"), before);
    // The next pass that works moves it.
    s.view("MERGED", "main", &head, Some(&merge));
    s.work();
    assert_eq!(s.task("a").0, "merged");
}

#[test]
fn hm_pr_and_hm_clean_between_runs_are_observed_and_a_cleaned_thread_stays_merged() {
    let s = Setup::new();
    // Before `hm pr` there is nothing to look up.
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(!s.p("calls").exists());
    assert_eq!(s.task("a"), ("approved".into(), None, None, None));
    s.by_hand("pr", "a");
    let head = s.approved_commit("a");
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    // A person cleans the merged thread before `hm work` has seen the merge.
    s.by_hand("clean", "a");
    let branches = git(
        &s.repo,
        &["branch", "--list", &format!("hm/{}", s.thread("a"))],
    );
    assert!(branches.is_empty(), "{branches}");
    assert_eq!(s.state("a"), "pr_open");
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(
        s.task("a"),
        ("merged".into(), None, Some(URL.into()), Some(merge.clone()))
    );
    assert_eq!(s.started(), [s.thread("a"), s.thread("b")]);
    assert_eq!(s.state("b"), "approved");
    // The cleaned thread stays merged on the next run.
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(
        s.task("a"),
        ("merged".into(), None, Some(URL.into()), Some(merge))
    );
    assert_eq!(w.out.lines().next(), Some("a  merged"), "{}", w.out);
}

#[test]
fn the_reviewers_events_reach_its_log_file_while_codex_runs() {
    let s = Setup::with_plan(&[("a", "")]);
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/codex-exec-events.jsonl"
    );
    script(
        &s.p("bin").join("codex"),
        &format!(
            "FIXTURE=\"{fixture}\"\n\
             while [ $# -gt 0 ]; do\n  [ \"$1\" = -o ] && out=\"$2\"\n  shift\ndone\n\
             git rev-parse HEAD > \"{d}/reviewed\"\n\
             head -n 4 \"$FIXTURE\"\ntouch \"{d}/first4\"\nsleep 2\ntail -n +5 \"$FIXTURE\"\n\
             printf '{{\"commit\":\"%s\",\"approach_sound\":true,\"summary\":\"s\",\"issues\":[]}}' \
             \"$(git rev-parse HEAD)\" > \"$out\"\n",
            d = s.root.0.display()
        ),
    );
    let mut w = s.spawn_work();
    s.wait_until("codex did not print", || s.p("first4").exists());
    std::thread::sleep(std::time::Duration::from_millis(500));
    let commit = std::fs::read_to_string(s.p("reviewed")).unwrap();
    let path = s.run_dir("a").join("logs").join(format!(
        "verdict-round-1-{}.events.jsonl",
        &commit.trim()[..12]
    ));
    let whole = std::fs::read_to_string(fixture).unwrap();
    let first4: String = whole.split_inclusive('\n').take(4).collect();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), first4);
    assert!(w.wait().unwrap().success());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), whole);
    assert_eq!(s.state("a"), "approved");
}

#[test]
fn the_builders_events_reach_its_log_file_while_claude_runs() {
    let s = Setup::with_plan(&[("a", "")]);
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/claude-stream-events.jsonl"
    );
    let d = s.root.0.display();
    script(
        &s.p("bin").join("claude"),
        &format!(
            "head -n 6 \"{fixture}\"\ntouch \"{d}/first6\"\nsleep 2\ntail -n +7 \"{fixture}\"\n\
             echo work >> work.txt\ngit add work.txt\ngit commit -q -m work\n"
        ),
    );
    // The reviewer's prompt holds the summary the builder recorded.
    script(
        &s.p("bin").join("codex"),
        &format!(
            "for a; do p=\"$a\"; done\nprintf '%s' \"$p\" > \"{d}/prompt\"\n\
             while [ $# -gt 0 ]; do\n  [ \"$1\" = -o ] && out=\"$2\"\n  shift\ndone\n\
             printf '{{\"commit\":\"%s\",\"approach_sound\":true,\"summary\":\"s\",\"issues\":[]}}' \
             \"$(git rev-parse HEAD)\" > \"$out\"\n"
        ),
    );
    let mut w = s.spawn_work();
    s.wait_until("claude did not print", || s.p("first6").exists());
    std::thread::sleep(std::time::Duration::from_millis(500));
    let logs = s.run_dir("a").join("logs");
    let named = |suffix: &str| {
        let hit = std::fs::read_dir(&logs).unwrap().map(|e| e.unwrap().path());
        hit.filter(|p| p.to_string_lossy().ends_with(suffix))
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("builder-message-")
            })
            .unwrap()
    };
    let whole = std::fs::read_to_string(fixture).unwrap();
    let first6: String = whole.split_inclusive('\n').take(6).collect();
    let events = named(".events.jsonl");
    assert_eq!(std::fs::read_to_string(&events).unwrap(), first6);
    assert!(w.wait().unwrap().success());
    assert_eq!(std::fs::read_to_string(&events).unwrap(), whole);
    let result = std::fs::read_to_string(named(".json")).unwrap();
    assert_eq!(result.trim_end(), whole.lines().last().unwrap());
    assert!(
        std::fs::read_to_string(s.p("prompt"))
            .unwrap()
            .contains("Did it.")
    );
    assert_eq!(
        std::fs::read_to_string(s.run_dir("a").join("builder.session")).unwrap(),
        "s1"
    );
    assert_eq!(s.state("a"), "approved");
}

#[test]
fn a_merge_seen_while_an_unrelated_thread_runs_starts_the_dependent_at_the_next_poll() {
    let s = Setup::with_plan(&[("a", ""), ("b", "a"), ("c", "")]);
    std::fs::write(s.p("hold-c"), "").unwrap();
    let mut w = s.spawn_work();
    // a is approved while c keeps the supervisor alive.
    s.wait_until("a was not approved", || {
        let seen: Option<String> = approval::open(&s.repo)
            .and_then(|c| {
                Ok(c.query_row("SELECT state FROM tasks WHERE key = 'a'", [], |r| r.get(0))?)
            })
            .ok();
        seen.as_deref() == Some("approved") && s.started().len() == 2
    });
    s.by_hand("pr", "a");
    let head = s.approved_commit("a");
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    s.wait_until("b was not started", || s.started().contains(&s.thread("b")));
    assert!(w.try_wait().unwrap().is_none(), "exited with c running");
    std::fs::remove_file(s.p("hold-c")).unwrap();
    assert!(w.wait().unwrap().success());
    assert_eq!(s.task("a").3.as_deref(), Some(merge.as_str()));
    assert_eq!(s.state("b"), "approved");
    assert_eq!(s.state("c"), "approved");
}

#[test]
fn a_thread_that_finished_while_no_supervisor_ran_is_observed_in_the_same_run() {
    let s = Setup::new();
    std::fs::write(s.p("hold-a"), "").unwrap();
    let mut w = s.spawn_work();
    s.wait_until("a did not start", || !s.started().is_empty());
    w.kill().unwrap();
    w.wait().unwrap();
    std::fs::remove_file(s.p("hold-a")).unwrap();
    let log = s.run_dir("a").join("supervisor.log");
    s.wait_until("a did not finish", || {
        std::fs::read_to_string(&log).is_ok_and(|l| l.contains("outcome:"))
    });
    assert_eq!(s.state("a"), "running");
    s.by_hand("pr", "a");
    let head = s.approved_commit("a");
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    // One run reconciles a, sees the merge, and starts b.
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.task("a").0, "merged");
    assert_eq!(s.started(), [s.thread("a"), s.thread("b")]);
    assert_eq!(s.state("b"), "approved");
}

/// The task `key` as `hm queue --json` shows it.
fn queued(s: &Setup, key: &str) -> serde_json::Value {
    let o = s
        .hm(&["queue", "--json", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    v["plans"][0]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == key)
        .unwrap_or_else(|| panic!("no task {key} in {v}"))
        .clone()
}

fn lines(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn hm_pr_records_the_pull_request_on_its_task_and_a_second_run_does_not() {
    let s = Setup::new();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "approved");
    let o = s.by_hand("pr", "a");
    assert_eq!(
        lines(&o),
        [URL.to_string(), format!("hm: {} a is pr_open", s.id)]
    );
    let t = queued(&s, "a");
    assert_eq!(t["state"], "pr_open", "{t}");
    assert_eq!(t["pr_url"], URL, "{t}");
    // A second run finds the pull request and leaves the task as it is.
    let o = s.by_hand("pr", "a");
    assert_eq!(lines(&o), [URL]);
    assert_eq!(
        s.task("a"),
        ("pr_open".into(), None, Some(URL.into()), None)
    );
}

#[test]
fn hm_pr_dry_run_leaves_the_task_approved() {
    let s = Setup::new();
    assert!(s.work().ok);
    let o = s
        .hm(&["pr", "--dry-run", "--run-dir"])
        .arg(s.run_dir("a"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    assert_eq!(s.task("a"), ("approved".into(), None, None, None));
}

#[test]
fn a_cancelled_task_stays_cancelled_after_hm_pr() {
    let s = Setup::new();
    assert!(s.work().ok);
    let o = s
        .hm(&["cancel", &s.id, "a", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let o = s
        .hm(&["pr", "--run-dir"])
        .arg(s.run_dir("a"))
        .output()
        .unwrap();
    assert!(!o.status.success(), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stderr).contains("is cancelled; nothing was pushed"));
    assert_eq!(s.task("a"), ("cancelled".into(), None, None, None));
}

impl Setup {
    /// `hm pr` on task a, whatever it does.
    fn pr_a(&self) -> Output {
        self.hm(&["pr", "--run-dir"])
            .arg(self.run_dir("a"))
            .output()
            .unwrap()
    }
}

#[test]
fn a_refused_push_leaves_the_task_approved() {
    let s = Setup::new();
    assert!(s.work().ok);
    let hook = s.p("remote.git/hooks/pre-receive");
    script(&hook, "exit 1\n");
    let o = s.pr_a();
    assert!(!o.status.success(), "{o:?}");
    assert_eq!(s.task("a"), ("approved".into(), None, None, None));
}

#[test]
fn a_pull_request_that_fails_after_the_push_leaves_pushing_until_hm_pr_is_run_again() {
    let s = Setup::new();
    assert!(s.work().ok);
    std::fs::write(s.p("createfail"), "").unwrap();
    let o = s.pr_a();
    assert!(!o.status.success(), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains(
            "the branch was pushed but the pull request was not recorded; run hm pr again"
        ),
        "{err}"
    );
    assert_eq!(s.state("a"), "pushing");
    let o = s
        .hm(&["cancel", &s.id, "a", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(!o.status.success(), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stderr)
            .contains("task a is being pushed; run hm pr again to finish, then cancel")
    );
    assert_eq!(s.state("a"), "pushing");
    // A retry whose own push fails keeps the intent of the push already made.
    // The remote is made unavailable (the branch is already there, so a hook
    // would be skipped).
    std::fs::rename(s.p("remote.git"), s.p("remote.away")).unwrap();
    let o = s.pr_a();
    assert!(!o.status.success(), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("git push failed"),
        "{o:?}"
    );
    assert_eq!(s.state("a"), "pushing");
    let o = s
        .hm(&["cancel", &s.id, "a", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(!o.status.success(), "{o:?}");
    std::fs::rename(s.p("remote.away"), s.p("remote.git")).unwrap();
    std::fs::remove_file(s.p("createfail")).unwrap();
    let o = s.pr_a();
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        s.task("a"),
        ("pr_open".into(), None, Some(URL.into()), None)
    );
}

#[test]
fn a_pushing_task_whose_run_database_records_a_pull_request_becomes_pr_open() {
    let s = Setup::new();
    assert!(s.work().ok);
    s.by_hand("pr", "a");
    approval::open(&s.repo)
        .unwrap()
        .execute(
            "UPDATE tasks SET state = 'pushing', pr_url = NULL WHERE key = 'a'",
            [],
        )
        .unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "pr_open");
    assert_eq!(s.task("a").2.as_deref(), Some(URL));
}

impl Setup {
    /// `hm work --watch` with its output discarded.
    fn watch(&self) -> std::process::Command {
        let mut cmd = self.hm(&["work", &self.id, "--watch", "--repo"]);
        cmd.arg(&self.repo).arg("--run-root").arg(self.p("runs"));
        cmd
    }
}

#[test]
fn watch_keeps_running_until_the_pull_request_merges_and_starts_the_dependent() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    let mut w = s
        .watch()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert!(w.try_wait().unwrap().is_none(), "exited with a pr_open");
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !(s.state("a") == "merged" && s.started().contains(&s.thread("b"))) {
        assert!(std::time::Instant::now() < until, "merge not picked up");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    w.kill().unwrap();
    w.wait().unwrap();
}

#[test]
fn watch_exits_as_usual_when_every_task_needs_a_person() {
    let s = Setup::with_plan(&[("a", "")]);
    assert!(s.work().ok);
    s.by_hand("pr", "a");
    let head = s.approved_commit("a");
    s.view("CLOSED", "main", &head, None);
    let mut w = s
        .watch()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(st) = w.try_wait().unwrap() {
            break st;
        }
        if std::time::Instant::now() >= until {
            w.kill().unwrap();
            w.wait().unwrap();
            panic!("watch did not exit");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert!(status.success(), "{status:?}");
    let mut out = String::new();
    std::io::Read::read_to_string(&mut w.stdout.take().unwrap(), &mut out).unwrap();
    assert!(out.contains("a  needs_person"), "{out}");
}

#[test]
fn a_cancelling_task_with_an_open_pull_request_has_it_closed_and_is_cancelled() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    s.cancel_a();
    assert_eq!(s.state("a"), "cancelling");
    // A close that fails changes nothing and is tried again.
    std::fs::write(s.p("closefail"), "").unwrap();
    assert!(s.work().ok);
    assert_eq!(
        s.task("a"),
        ("cancelling".into(), None, Some(URL.into()), None)
    );
    let first = s.closes().len();
    assert!(first >= 1);
    assert!(s.work().ok);
    let failed = s.closes();
    assert!(failed.len() > first, "{failed:?}");
    assert!(failed.iter().all(|c| *c == format!("pr close {URL}")));
    assert_eq!(s.state("a"), "cancelling");
    std::fs::remove_file(s.p("closefail")).unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.closes().len(), failed.len() + 1);
    assert_eq!(
        s.task("a"),
        ("cancelled".into(), None, Some(URL.into()), None)
    );
    assert_eq!(s.started().len(), 1);
}

#[test]
fn a_cancelling_task_whose_pull_request_was_merged_is_merged_and_nothing_is_closed() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    s.cancel_a();
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(
        s.task("a"),
        ("merged".into(), None, Some(URL.into()), Some(merge))
    );
    assert!(s.closes().is_empty());
    assert_eq!(s.started(), [s.thread("a"), s.thread("b")]);
}

#[test]
fn a_cancelling_task_whose_pull_request_was_closed_is_cancelled() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    s.view("CLOSED", "main", &head, None);
    s.cancel_a();
    assert!(s.work().ok);
    assert_eq!(s.state("a"), "cancelled");
    assert!(s.closes().is_empty());
}

#[test]
fn a_cancelled_task_with_a_pull_request_is_only_changed_by_a_merge() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    s.cancel_a();
    assert!(s.work().ok);
    assert_eq!(s.state("a"), "cancelled");
    assert_eq!(s.closes().len(), 1);
    for state in ["OPEN", "CLOSED"] {
        s.view(state, "main", &head, None);
        assert!(s.work().ok);
        assert_eq!(s.state("a"), "cancelled", "{state}");
    }
    assert_eq!(s.closes().len(), 1);
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    assert!(s.work().ok);
    assert_eq!(
        s.task("a"),
        ("merged".into(), None, Some(URL.into()), Some(merge))
    );
}

#[test]
fn watch_stays_up_for_a_cancelling_task_and_exits_once_it_is_cancelled() {
    let s = Setup::with_plan(&[("a", "")]);
    assert!(s.work().ok);
    s.by_hand("pr", "a");
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    s.cancel_a();
    // The first two closes fail; later ones succeed.
    std::fs::write(s.p("closefail2"), "").unwrap();
    let mut w = s
        .watch()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while s.closes().is_empty() {
        assert!(std::time::Instant::now() < until, "no close was tried");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // After the first failure the watcher is still running.
    if let Some(st) = w.try_wait().unwrap() {
        panic!("watch exited after a failed close: {st:?}");
    }
    assert_eq!(s.state("a"), "cancelling");
    let status = loop {
        if let Some(st) = w.try_wait().unwrap() {
            break st;
        }
        if std::time::Instant::now() >= until {
            w.kill().unwrap();
            w.wait().unwrap();
            panic!("watch did not exit");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert!(status.success(), "{status:?}");
    assert_eq!(s.state("a"), "cancelled");
    assert_eq!(s.closes().len(), 3);
}

const AUTO: &str = "version: 1\ngate: \"true\"\nthread:\n  rounds: 3\nwork:\n  max_parallel: 2\n\
                    publish:\n  repo: org/repo\n  remote: origin\n  branch: main\n  auto: true\n";

impl Setup {
    /// The `gh pr create` calls made so far.
    fn creates(&self) -> usize {
        std::fs::read_to_string(self.p("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("pr create"))
            .count()
    }
}

#[test]
fn publish_auto_opens_the_request_in_one_run() {
    let s = Setup::with_config(&[("a", ""), ("b", "a")], AUTO);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(
        w.err
            .contains(&format!("hm work: a of {} is pr_open", s.id)),
        "{}",
        w.err
    );
    assert_eq!(
        s.task("a"),
        ("pr_open".into(), None, Some(URL.into()), None)
    );
    assert_eq!(s.creates(), 1);
}

#[test]
fn without_publish_auto_the_task_stays_approved() {
    let off = CONFIG.replace("branch: main\n", "branch: main\n  auto: false\n");
    let s = Setup::with_config(&[("a", ""), ("b", "a")], &off);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.task("a"), ("approved".into(), None, None, None));
    assert_eq!(s.creates(), 0);
}

#[test]
fn a_create_that_fails_after_the_push_is_finished_by_the_next_run() {
    let s = Setup::with_config(&[("a", "")], AUTO);
    std::fs::write(s.p("createfail"), "").unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "pushing");
    std::fs::remove_file(s.p("createfail")).unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(
        s.task("a"),
        ("pr_open".into(), None, Some(URL.into()), None)
    );
}

#[test]
fn a_failed_push_leaves_a_reason_and_is_not_tried_again() {
    let s = Setup::with_config(&[("a", "")], AUTO);
    let pushes = s.p("pushes");
    script(
        &s.p("remote.git/hooks/pre-receive"),
        &format!("echo x >> {}\nexit 1\n", pushes.display()),
    );
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let (state, reason, url, _) = s.task("a");
    assert_eq!((state.as_str(), url), ("approved", None));
    assert!(
        reason
            .as_deref()
            .unwrap_or("")
            .starts_with("publish failed:"),
        "{reason:?}"
    );
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "approved");
    assert_eq!(std::fs::read_to_string(&pushes).unwrap().lines().count(), 1);
    assert_eq!(s.creates(), 0);
}

#[test]
fn a_failed_push_reason_is_gits_whole_error_on_one_line() {
    let s = Setup::with_config(&[("a", "")], AUTO);
    let pushes = s.p("pushes");
    let bin = s.p("bin");
    script(
        &bin.join("git"),
        &format!(
            "for a in \"$@\"; do\n  if [ \"$a\" = push ]; then\n    echo x >> {}\n\
             printf 'fatal: Could not read from remote repository.\\n\\n\
             Please make sure you have the correct access rights\\nand the repository exists.\\n' >&2\n\
             exit 128\n  fi\ndone\n\
             PATH=${{PATH#\"{}:\"}}\nexec git \"$@\"\n",
            pushes.display(),
            bin.display()
        ),
    );
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let (state, reason, url, _) = s.task("a");
    assert_eq!((state.as_str(), url), ("approved", None));
    let reason = reason.unwrap_or_default();
    assert!(
        reason.contains(
            "Could not read from remote repository. Please make sure you have the correct \
             access rights and the repository exists."
        ),
        "{reason:?}"
    );
    assert!(!reason.contains('\n'), "{reason:?}");
    assert_eq!(std::fs::read_to_string(&pushes).unwrap().lines().count(), 1);
}

#[test]
fn publish_auto_skips_a_task_above_a_cancelled_one() {
    let s = stacked(true);
    s.view("OPEN", "main", &s.approved_commit("a"), None);
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "approved");
    let auto = AUTO.replace("max_parallel: 2\n", "max_parallel: 2\n  stack: true\n");
    let conn = approval::open(&s.repo).unwrap();
    conn.execute(
        "UPDATE attempts SET config_text = ?1 WHERE key = 'b'",
        [&auto],
    )
    .unwrap();
    // Cancelled with no pull request URL, which `observable` leaves out.
    conn.execute(
        "UPDATE tasks SET state = 'cancelled', pr_url = NULL WHERE key = 'a'",
        [],
    )
    .unwrap();
    drop(conn);
    std::fs::write(s.p("listfail"), "").unwrap();
    let before = s.creates();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.task("b").0, "approved");
    assert_eq!(s.task("b").1, None);
    assert_eq!(s.creates(), before);
}

/// `a` is cancelled with no pull request recorded; `b` is stacked on it,
/// `approved`; the fake `gh` answers `pr list` with `answer` (`None`: fails).
fn unpublished_below(answer: Option<&str>) -> (Setup, Done) {
    let s = stacked(true);
    s.view("OPEN", "main", &s.approved_commit("a"), None);
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "approved");
    approval::open(&s.repo)
        .unwrap()
        .execute(
            "UPDATE tasks SET state = 'cancelled', pr_url = NULL WHERE key = 'a'",
            [],
        )
        .unwrap();
    match answer {
        Some(a) => std::fs::write(s.p("list"), a).unwrap(),
        None => std::fs::write(s.p("listfail"), "").unwrap(),
    }
    // Only the calls of the run under test.
    std::fs::remove_file(s.p("calls")).unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    (s, w)
}

#[test]
fn a_task_built_on_a_cancelled_task_with_no_pull_request_is_dropped_when_none_is_open() {
    let (s, _) = unpublished_below(Some("[]"));
    assert_eq!(s.state("b"), "cancelled");
    let calls = std::fs::read_to_string(s.p("calls")).unwrap();
    let lists: Vec<&str> = calls
        .lines()
        .filter(|l| l.starts_with("pr list "))
        .collect();
    assert_eq!(lists.len(), 1, "{calls}");
    assert!(
        lists[0].ends_with(&format!(
            "--head hm/{} --state open --json url",
            s.thread("a")
        )),
        "{}",
        lists[0]
    );
}

#[test]
fn a_task_built_on_a_cancelled_task_is_kept_when_the_listing_is_not_empty_or_unreadable() {
    for answer in [
        Some("[{\"url\":\"https://github.com/org/repo/pull/9\"}]"),
        Some("{\"url\":\"u\"}"),
        Some("nonsense"),
        None,
    ] {
        let (s, _) = unpublished_below(answer);
        assert_eq!(s.state("b"), "approved", "{answer:?}");
    }
}

/// The attempts of task `key`: `(start_commit, parent_key)`.
fn attempts_of(s: &Setup, key: &str) -> Vec<(String, Option<String>)> {
    let conn = approval::open(&s.repo).unwrap();
    let mut stmt = conn
        .prepare("SELECT start_commit, parent_key FROM attempts WHERE plan_id = ?1 AND key = ?2")
        .unwrap();
    stmt.query_map([&s.id, key], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// `a` is `pr_open`-to-be with its pull request recorded; `b` needs it.
fn stacked(stack: bool) -> Setup {
    stacked_on(stack, "main")
}

fn stacked_on(stack: bool, base: &str) -> Setup {
    let config = CONFIG.replace(
        "max_parallel: 2\n",
        &format!("max_parallel: 2\n  stack: {stack}\n"),
    );
    let s = Setup::build_on(&[("a", ""), ("b", "a")], &config, "", base);
    s.until_pr_is_opened();
    s
}

#[test]
fn with_stacking_a_task_starts_on_the_open_pull_request_of_the_task_it_needs() {
    let s = stacked(true);
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(attempts_of(&s, "b"), [(head, Some("a".to_string()))]);
    assert_eq!(s.state("a"), "pr_open");
}

#[test]
fn a_parent_pull_request_that_is_not_open_at_its_approved_commit_leaves_the_task_planned() {
    let s = stacked(true);
    let head = s.approved_commit("a");
    let other = "0".repeat(40);
    for (state, h) in [("CLOSED", head.as_str()), ("OPEN", other.as_str())] {
        s.view(state, "main", h, None);
        let w = s.work();
        assert!(w.ok, "{}", w.err);
        assert!(attempts_of(&s, "b").is_empty(), "{state}");
        assert_eq!(s.state("b"), "planned");
    }
    s.view("OPEN", "main", &head, None);
    std::fs::write(s.p("fail"), "").unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(attempts_of(&s, "b").is_empty());
    assert_eq!(s.state("b"), "planned");
}

/// A stacked setup in which tasks `a` and `second` each have a pull request
/// (`pull/1` and `pull/2`) and the fake `gh` prints `view1` or `view2` for them.
fn two_pull_requests(tasks: &[(&str, &str)], second: &str) -> Setup {
    let config = CONFIG.replace("max_parallel: 2\n", "max_parallel: 2\n  stack: true\n");
    let s = Setup::with_config(tasks, &config);
    assert!(s.work().ok);
    script(
        &s.p("gh"),
        "d=$(dirname \"$0\")\n\
         case \"$1 $2\" in\n\
         \"pr create\") cat \"$d/create_url\";;\n\
         \"pr view\") case \"$3\" in */1) cat \"$d/view1\";; *) cat \"$d/view2\";; esac;;\n\
         *) exit 9;;\nesac\n",
    );
    std::fs::write(s.p("create_url"), "https://github.com/org/repo/pull/1\n").unwrap();
    s.by_hand("pr", "a");
    std::fs::write(s.p("create_url"), "https://github.com/org/repo/pull/2\n").unwrap();
    s.by_hand("pr", second);
    s
}

fn view_file(s: &Setup, file: &str, state: &str, head: &str, merge: Option<&str>) {
    s.view(state, &s.base, head, merge);
    std::fs::rename(s.p("view"), s.p(file)).unwrap();
}

/// Merge the branch of task `key` into `main` on `origin`.
fn merge(s: &Setup, key: &str) -> String {
    git(
        &s.repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge",
            &format!("hm/{}", s.thread(key)),
        ],
    );
    git(&s.repo, &["push", "-q", "origin", &s.base]);
    git(&s.repo, &["rev-parse", "HEAD"])
}

#[test]
fn a_sibling_merged_after_the_parent_branched_leaves_the_task_planned() {
    let s = two_pull_requests(&[("a", ""), ("c", ""), ("b", "a, c")], "c");
    let merged = merge(&s, "c");
    view_file(&s, "view1", "OPEN", &s.approved_commit("a"), None);
    view_file(
        &s,
        "view2",
        "MERGED",
        &s.approved_commit("c"),
        Some(&merged),
    );
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("c"), "merged");
    assert!(attempts_of(&s, "b").is_empty());
    assert_eq!(s.task("b"), ("planned".into(), None, None, None));
    assert!(w.err.contains("b stays planned"), "{}", w.err);
}

#[test]
fn a_waiting_stacked_task_does_not_hold_back_a_later_ready_task() {
    let s = two_pull_requests(&[("a", ""), ("b", "a"), ("e", ""), ("c", "e")], "e");
    let merged = merge(&s, "e");
    view_file(&s, "view1", "OPEN", &"0".repeat(40), None);
    view_file(
        &s,
        "view2",
        "MERGED",
        &s.approved_commit("e"),
        Some(&merged),
    );
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(attempts_of(&s, "b").is_empty());
    assert_eq!(attempts_of(&s, "c").len(), 1, "{}", w.err);
    // `hm queue` shows the waiting task as planned with no reason.
    assert_eq!(queued(&s, "b")["waits_on"], serde_json::Value::Null);
}

#[test]
fn a_multiline_gh_error_is_printed_on_one_line() {
    let s = stacked(true);
    script(
        &s.p("gh"),
        "case \"$1 $2\" in\n\"pr view\") printf 'first\\nsecond\\n' >&2; exit 1;; esac\nexit 9\n",
    );
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(
        w.err
            .lines()
            .any(|l| l.contains("b stays planned") && l.contains("first second")),
        "{}",
        w.err
    );
    assert!(attempts_of(&s, "b").is_empty());
}

#[test]
fn without_stacking_an_open_pull_request_starts_nothing() {
    let s = stacked(false);
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(attempts_of(&s, "b").is_empty());
    assert_eq!(s.state("b"), "planned");
}

/// `b` needs `a`; both have an open pull request (`pull/1`, `pull/2`).
fn both_open() -> Setup {
    both_open_on("main")
}

fn both_open_on(base: &str) -> Setup {
    let s = stacked_on(true, base);
    s.view("OPEN", base, &s.approved_commit("a"), None);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    script(
        &s.p("gh"),
        "d=$(dirname \"$0\")\n\
         case \"$1 $2\" in\n\
         \"pr create\") cat \"$d/create_url\";;\n\
         \"pr view\") case \"$3\" in */1) cat \"$d/view1\";; *) cat \"$d/view\";; esac;;\n\
         *) exit 9;;\nesac\n",
    );
    std::fs::write(s.p("create_url"), "https://github.com/org/repo/pull/2\n").unwrap();
    s.by_hand("pr", "b");
    view_file(&s, "view1", "OPEN", &s.approved_commit("a"), None);
    s
}

#[test]
fn a_stacked_pull_request_is_accepted_on_the_lower_branch_only_while_open() {
    let s = both_open();
    let head = s.approved_commit("b");
    let lower = format!("hm/{}", s.thread("a"));
    s.view("OPEN", &lower, &head, None);
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "pr_open");
    s.view("OPEN", "main", &head, None);
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "needs_person");
    s.view("OPEN", &lower, &head, None);
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "pr_open");
    s.view("MERGED", &lower, &head, Some(&head));
    assert!(s.work().ok);
    let (state, reason, _, merge) = s.task("b");
    assert_eq!((state.as_str(), merge), ("needs_person", None));
    assert!(
        reason
            .unwrap()
            .contains(&format!("base branch is {lower}, not main"))
    );
}

#[test]
fn a_conflicting_open_pull_request_stores_its_base_and_mergeable_clears_it() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    s.view_mergeable("OPEN", "main", &head, None, Some("CONFLICTING"));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "pr_open");
    assert_eq!(s.conflict("a").as_deref(), Some("main"));
    assert!(
        w.out.contains(&format!(
            "hm work: a of {}: its pull request conflicts with main",
            s.id
        )),
        "{}",
        w.out
    );
    // UNKNOWN, or no value at all, leaves what is stored.
    s.view_mergeable("OPEN", "main", &head, None, Some("UNKNOWN"));
    assert!(s.work().ok);
    assert_eq!(s.conflict("a").as_deref(), Some("main"));
    s.view("OPEN", "main", &head, None);
    assert!(s.work().ok);
    assert_eq!(s.conflict("a").as_deref(), Some("main"));
    s.view_mergeable("OPEN", "main", &head, None, Some("MERGEABLE"));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "pr_open");
    assert_eq!(s.conflict("a"), None);
    assert!(
        w.out.contains(&format!(
            "hm work: a of {}: its pull request no longer conflicts",
            s.id
        )),
        "{}",
        w.out
    );
}

#[test]
fn a_stacked_child_conflicting_with_its_unmerged_parent_branch_stores_that_branch() {
    let s = both_open();
    let head = s.approved_commit("b");
    let lower = format!("hm/{}", s.thread("a"));
    s.view_mergeable("OPEN", &lower, &head, None, Some("CONFLICTING"));
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "pr_open");
    assert_eq!(s.conflict("b"), Some(lower));
}

impl Setup {
    /// A fake `gh` that answers `pr view` like `two_views`, and `pr edit` with
    /// exit 1 while the file `editfail` exists. Every call goes to `calls`.
    fn editing_gh(&self) {
        script(
            &self.p("gh"),
            "d=$(dirname \"$0\")\n\
             printf '%s\\n' \"$*\" >> \"$d/calls\"\n\
             case \"$1 $2\" in\n\
             \"pr view\") [ -f \"$d/viewfail\" ] && exit 1; \
             case \"$3\" in */1) cat \"$d/view1\";; *) cat \"$d/view\";; esac;;\n\
             \"pr edit\") [ -f \"$d/editfail\" ] && exit 1; exit 0;;\n\
             *) exit 9;;\nesac\n",
        );
    }

    fn edit_calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.p("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("pr edit"))
            .map(str::to_string)
            .collect()
    }
}

/// `a` is merged into `main` (squashed, or with a merge commit) and the pull
/// request of `b` is still open on `hm/<a>`.
fn parent_merged_child_on_lower(squash: bool) -> Setup {
    let s = both_open();
    let head_a = s.approved_commit("a");
    if squash {
        let branch = format!("hm/{}", s.thread("a"));
        git(&s.repo, &["merge", "-q", "--squash", &branch]);
        git(&s.repo, &["commit", "-q", "-m", "squashed"]);
        git(&s.repo, &["push", "-q", "origin", "main"]);
    } else {
        merge(&s, "a");
    }
    view_file(&s, "view1", "MERGED", &head_a, Some(&head_a));
    let lower = format!("hm/{}", s.thread("a"));
    s.view("OPEN", &lower, &s.approved_commit("b"), None);
    s.editing_gh();
    s
}

#[test]
fn a_parent_merged_with_a_merge_commit_has_the_open_pull_request_retargeted() {
    let s = parent_merged_child_on_lower(false);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "merged");
    assert_eq!(s.state("b"), "pr_open");
    let url = "https://github.com/org/repo/pull/2";
    let calls = s.edit_calls();
    assert!(!calls.is_empty());
    assert!(
        calls
            .iter()
            .all(|c| *c == format!("pr edit {url} --base main"))
    );
    assert!(
        w.out
            .contains(&format!("hm work: b of {} now targets main", s.id))
    );
}

#[test]
fn a_merge_into_the_plans_base_branch_is_recorded_and_retargets_the_child_to_it() {
    let s = both_open_on("poc");
    let head_a = s.approved_commit("a");
    merge(&s, "a");
    view_file(&s, "view1", "MERGED", &head_a, Some(&head_a));
    let lower = format!("hm/{}", s.thread("a"));
    s.view("OPEN", &lower, &s.approved_commit("b"), None);
    s.editing_gh();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.task("a").0, "merged", "{:?}", s.task("a"));
    assert_eq!(s.state("b"), "pr_open");
    let url = "https://github.com/org/repo/pull/2";
    let calls = s.edit_calls();
    assert!(!calls.is_empty());
    assert!(
        calls
            .iter()
            .all(|c| *c == format!("pr edit {url} --base poc"))
    );
    assert!(
        w.out
            .contains(&format!("hm work: b of {} now targets poc", s.id)),
        "{}",
        w.out
    );
}

#[test]
fn a_failed_lookup_leaves_the_task_unchanged_and_the_retarget_comes_later() {
    let s = parent_merged_child_on_lower(false);
    std::fs::write(s.p("viewfail"), "").unwrap();
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "pr_open");
    assert!(s.edit_calls().is_empty());
    std::fs::remove_file(s.p("viewfail")).unwrap();
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "pr_open");
    assert!(!s.edit_calls().is_empty());
}

#[test]
fn a_retarget_that_fails_changes_nothing_and_is_tried_again() {
    let s = parent_merged_child_on_lower(false);
    std::fs::write(s.p("editfail"), "").unwrap();
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "pr_open");
    let first = s.edit_calls().len();
    assert!(first >= 1);
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "pr_open");
    assert!(s.edit_calls().len() > first);
}

#[test]
fn a_parent_merged_as_a_squash_commit_needs_a_person_and_nothing_is_retargeted() {
    let s = parent_merged_child_on_lower(true);
    let start = s.approved_commit("a");
    let want = format!(
        "started on a at {start}, which is not in main (squash or rebase?); \
         cancel it and plan it again"
    );
    for _ in 0..2 {
        assert!(s.work().ok);
        let (state, reason, ..) = s.task("b");
        assert_eq!(state, "needs_person");
        assert_eq!(reason.unwrap(), want);
        assert!(s.edit_calls().is_empty());
    }
}

#[test]
fn a_task_without_a_parent_is_checked_against_the_destination_in_every_state() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    s.view("OPEN", "hm/other", &head, None);
    s.work();
    assert_eq!(s.state("a"), "needs_person");
    s.view("OPEN", "main", &head, None);
    s.work();
    assert_eq!(s.state("a"), "pr_open");
    s.view("MERGED", "hm/other", &head, Some(&head));
    s.work();
    let (state, reason, _, merge) = s.task("a");
    assert_eq!((state.as_str(), merge), ("needs_person", None));
    assert!(
        reason
            .unwrap()
            .contains("base branch is hm/other, not main")
    );
}

impl Setup {
    /// Task `key` is `cancelled` in the work database, its pull request kept.
    fn cancelled_in_db(&self, key: &str) {
        approval::open(&self.repo)
            .unwrap()
            .execute(
                "UPDATE tasks SET state = 'cancelled' WHERE plan_id = ?1 AND key = ?2",
                [&self.id, key],
            )
            .unwrap();
    }

    /// A fake `gh` that answers `pr view` of pull request 1 from `view1`,
    /// any other from `view`, and `pr close` with success.
    fn two_views(&self) {
        script(
            &self.p("gh"),
            "d=$(dirname \"$0\")\n\
             printf '%s\\n' \"$*\" >> \"$d/calls\"\n\
             case \"$1 $2\" in\n\
             \"pr view\") [ -f \"$d/fail\" ] && exit 1; \
             case \"$3\" in */1) cat \"$d/view1\";; *) cat \"$d/view\";; esac;;\n\
             \"pr create\") cat \"$d/create_url\";;\n\
             \"pr close\") [ -f \"$d/closefail\" ] && exit 1; exit 0;;\n\
             *) exit 9;;\nesac\n",
        );
    }
}

/// `a` is cancelled with a pull request that `view1` shows as `state`; `b`
/// is stacked on it, `approved`.
fn stacked_on_cancelled(state: &str) -> Setup {
    let s = stacked(true);
    s.view("OPEN", "main", &s.approved_commit("a"), None);
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "approved");
    s.cancelled_in_db("a");
    s.two_views();
    view_file(&s, "view1", state, &s.approved_commit("a"), None);
    s
}

#[test]
fn a_task_built_on_a_cancelled_task_with_a_closed_pull_request_is_cancelled() {
    let s = stacked_on_cancelled("CLOSED");
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(
        w.err
            .contains("is cancelled: built on a, which is cancelled"),
        "{}",
        w.err
    );
    assert_eq!(s.state("b"), "cancelled");
}

#[test]
fn a_pr_open_task_built_on_a_cancelled_task_is_closed_then_cancelled() {
    let s = both_open();
    s.cancelled_in_db("a");
    s.two_views();
    let lower = format!("hm/{}", s.thread("a"));
    view_file(&s, "view1", "CLOSED", &s.approved_commit("a"), None);
    s.view("OPEN", &lower, &s.approved_commit("b"), None);
    std::fs::write(s.p("closefail"), "").unwrap();
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "cancelling");
    std::fs::remove_file(s.p("closefail")).unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("b"), "cancelled", "{}", w.err);
}

#[test]
fn a_supervisor_whose_last_pass_cancels_the_last_task_records_the_finish() {
    let s = stacked_on_cancelled("CLOSED");
    // The pull request of `a` shows open at the first look, which is the
    // startup one, and closed at the next, in the first pass.
    view_file(&s, "view1_open", "OPEN", &s.approved_commit("a"), None);
    script(
        &s.p("gh"),
        "d=$(dirname \"$0\")\n\
         printf '%s\\n' \"$*\" >> \"$d/calls\"\n\
         case \"$1 $2\" in\n\
         \"pr view\") n=$(grep -c '^pr view .* --json state$' \"$d/calls\"); \
         if [ \"$n\" -le 1 ]; then cat \"$d/view1_open\"; else cat \"$d/view1\"; fi;;\n\
         *) exit 9;;\nesac\n",
    );
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let calls = std::fs::read_to_string(s.p("calls")).unwrap();
    assert_eq!(s.state("b"), "cancelled", "{}\n{calls}", w.err);
    let conn = approval::open(&s.repo).unwrap();
    let got = hm::finish::read(&conn, &s.id).unwrap().unwrap();
    assert_eq!(got.kind, "no_merged");
}

#[test]
fn a_cancelling_task_has_an_open_pull_request_closed_whatever_its_base() {
    let s = Setup::new();
    s.until_pr_is_opened();
    s.view("OPEN", "elsewhere", &s.approved_commit("a"), None);
    s.cancel_a();
    std::fs::write(s.p("closefail"), "").unwrap();
    assert!(s.work().ok);
    assert_eq!(s.state("a"), "cancelling");
    assert!(!s.closes().is_empty());
    std::fs::remove_file(s.p("closefail")).unwrap();
    let before = s.closes().len();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.closes().len(), before + 1);
    assert_eq!(s.state("a"), "cancelled");
}

#[test]
fn a_cancelling_task_whose_pull_request_was_closed_on_another_base_is_cancelled() {
    let s = Setup::new();
    s.until_pr_is_opened();
    s.view("CLOSED", "elsewhere", &s.approved_commit("a"), None);
    s.cancel_a();
    assert!(s.work().ok);
    assert_eq!(s.state("a"), "cancelled");
    assert!(s.closes().is_empty());
}

#[test]
fn a_stacked_cancelling_task_whose_pull_request_was_closed_is_cancelled() {
    let s = stacked(true);
    s.view("CLOSED", "elsewhere", &s.approved_commit("a"), None);
    s.cancel_a();
    assert!(s.work().ok);
    assert_eq!(s.state("a"), "cancelled");
    assert!(s.closes().is_empty());
}

#[test]
fn a_stacked_cancelling_task_with_its_commit_in_the_destination_has_its_open_request_closed() {
    let s = stacked(true);
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    s.cancel_a();
    s.merge_a();
    assert!(s.work().ok);
    // The request is closed first. The fake `gh` goes on reporting it `OPEN`,
    // so the later look in the same run finds the commit in the destination.
    assert_eq!(s.closes().len(), 1);
    assert_eq!(s.state("a"), "merged");
}

#[test]
fn a_cancelling_task_merged_into_the_destination_is_merged_not_closed() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    s.view("OPEN", "elsewhere", &head, None);
    s.cancel_a();
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    assert!(s.work().ok);
    assert_eq!(s.state("a"), "merged");
    assert!(s.closes().is_empty());
}

#[test]
fn a_needs_person_task_built_on_a_cancelled_task_has_its_pull_request_closed() {
    let s = both_open();
    approval::open(&s.repo)
        .unwrap()
        .execute(
            "UPDATE tasks SET state = 'needs_person', reason = 'x' \
             WHERE plan_id = ?1 AND key = 'b'",
            [&s.id],
        )
        .unwrap();
    s.cancelled_in_db("a");
    s.two_views();
    view_file(&s, "view1", "CLOSED", &s.approved_commit("a"), None);
    s.view("OPEN", "main", &s.approved_commit("b"), None);
    assert!(s.work().ok);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("b"), "cancelled", "{}", w.err);
    assert!(
        s.closes().iter().any(|c| c.ends_with("/2")),
        "{:?}",
        s.closes()
    );
}

#[test]
fn a_chain_above_a_cancelled_task_is_cancelled_whole() {
    let config = CONFIG.replace("max_parallel: 2\n", "max_parallel: 2\n  stack: true\n");
    let s = Setup::with_config(&[("a", ""), ("b", "a"), ("c", "b")], &config);
    assert!(s.work().ok);
    s.by_hand("pr", "a");
    s.view("OPEN", "main", &s.approved_commit("a"), None);
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "approved");
    std::fs::write(s.p("create_url"), "https://github.com/org/repo/pull/2\n").unwrap();
    s.by_hand("pr", "b");
    s.two_views();
    view_file(&s, "view1", "OPEN", &s.approved_commit("a"), None);
    s.view("OPEN", &s.branch("a"), &s.approved_commit("b"), None);
    assert!(s.work().ok);
    assert_eq!(s.state("c"), "approved");
    s.cancelled_in_db("a");
    s.two_views();
    view_file(&s, "view1", "CLOSED", &s.approved_commit("a"), None);
    s.view("OPEN", &s.branch("a"), &s.approved_commit("b"), None);
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "cancelled");
    assert_eq!(s.state("c"), "cancelled");
}

#[test]
fn nothing_is_dropped_unless_every_cancelled_pull_request_is_closed() {
    let config = CONFIG.replace("max_parallel: 2\n", "max_parallel: 4\n  stack: true\n");
    let s = Setup::with_config(&[("a", ""), ("x", ""), ("b", "a"), ("y", "x")], &config);
    assert!(s.work().ok);
    s.by_hand("pr", "a");
    s.two_views();
    std::fs::write(s.p("create_url"), "https://github.com/org/repo/pull/2\n").unwrap();
    s.by_hand("pr", "x");
    view_file(&s, "view1", "OPEN", &s.approved_commit("a"), None);
    s.view("OPEN", "main", &s.approved_commit("x"), None);
    assert!(s.work().ok);
    assert_eq!(
        (s.state("b").as_str(), s.state("y").as_str()),
        ("approved", "approved")
    );
    s.cancelled_in_db("a");
    s.cancelled_in_db("x");
    view_file(&s, "view1", "CLOSED", &s.approved_commit("a"), None);
    s.view("OPEN", "main", &s.approved_commit("x"), None);
    assert!(s.work().ok);
    assert_eq!(
        (s.state("b").as_str(), s.state("y").as_str()),
        ("approved", "approved")
    );
    s.view("CLOSED", "main", &s.approved_commit("x"), None);
    assert!(s.work().ok);
    assert_eq!(
        (s.state("b").as_str(), s.state("y").as_str()),
        ("cancelled", "cancelled")
    );
}

#[test]
fn nothing_is_dropped_while_the_cancelled_pull_request_is_open_merged_or_unreadable() {
    let s = stacked_on_cancelled("OPEN");
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "approved");
    let head = s.approved_commit("a");
    let merge = s.merge_a();
    view_file(&s, "view1", "MERGED", &head, Some(&merge));
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "approved");
    assert_eq!(s.state("a"), "merged");
    // A failing `gh` changes nothing.
    let s = stacked_on_cancelled("CLOSED");
    std::fs::write(s.p("fail"), "").unwrap();
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "approved");
}

impl Setup {
    fn set_task(&self, key: &str, state: &str, merge_commit: &str) {
        approval::open(&self.repo)
            .unwrap()
            .execute(
                "UPDATE tasks SET state = ?3, merge_commit = NULLIF(?4, '') \
                 WHERE plan_id = ?1 AND key = ?2",
                [&self.id, key, state, merge_commit],
            )
            .unwrap();
    }

    /// Branch `new` is `base` with `other` merged into it.
    fn join(&self, new: &str, base: &str, other: &str) {
        git(&self.repo, &["checkout", "-q", "-b", new, base]);
        let args = ["merge", "-q", "--no-ff", "-s", "ours", "-m", "join", other];
        git(&self.repo, &args);
        git(&self.repo, &["checkout", "-q", "main"]);
    }

    /// Merge `branch` into `main` with a merge commit and push it.
    fn land(&self, branch: &str) -> String {
        git(
            &self.repo,
            &["merge", "-q", "--no-ff", "-m", "land", branch],
        );
        git(&self.repo, &["push", "-q", "origin", "main"]);
        git(&self.repo, &["rev-parse", "HEAD"])
    }

    fn pr_view(&self, n: u32, state: &str, base: &str, head: &str, merge: Option<&str>) {
        self.view(state, base, head, merge);
        std::fs::rename(self.p("view"), self.p(&format!("view{n}"))).unwrap();
    }

    fn branch(&self, key: &str) -> String {
        format!("hm/{}", self.thread(key))
    }
}

/// Stacked tasks `a`, `b` (on `a`) and `c` (on `b` if `chain`, else on `a`),
/// each with a pull request (`pull/1` to `pull/3`) that the fake `gh` reads
/// from `view1` to `view3`. All three are `pr_open`.
fn three_pull_requests(chain: bool) -> Setup {
    let config = CONFIG.replace("max_parallel: 2\n", "max_parallel: 2\n  stack: true\n");
    let c_needs = if chain { "b" } else { "a" };
    let s = Setup::with_config(&[("a", ""), ("b", "a"), ("c", c_needs)], &config);
    assert!(s.work().ok);
    script(
        &s.p("gh"),
        "d=$(dirname \"$0\")\n\
         case \"$1 $2\" in\n\
         \"pr create\") cat \"$d/create_url\";;\n\
         \"pr view\") case \"$3\" in */1) cat \"$d/view1\";; */2) cat \"$d/view2\";; \
         *) cat \"$d/view3\";; esac;;\n\
         *) exit 9;;\nesac\n",
    );
    let url = |n: u32| format!("https://github.com/org/repo/pull/{n}\n");
    let head = |k: &str| s.approved_commit(k);
    std::fs::write(s.p("create_url"), url(1)).unwrap();
    s.by_hand("pr", "a");
    s.pr_view(1, "OPEN", "main", &head("a"), None);
    assert!(s.work().ok);
    std::fs::write(s.p("create_url"), url(2)).unwrap();
    s.by_hand("pr", "b");
    s.pr_view(2, "OPEN", &s.branch("a"), &head("b"), None);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(attempts_of(&s, "c").len(), 1, "{}", w.err);
    std::fs::write(s.p("create_url"), url(3)).unwrap();
    s.by_hand("pr", "c");
    s.pr_view(2, "OPEN", &s.branch("a"), &head("b"), None);
    let below = if chain { "b" } else { "a" };
    s.pr_view(3, "OPEN", &s.branch(below), &head("c"), None);
    for k in ["a", "b", "c"] {
        assert_eq!(s.state(k), "pr_open", "{k}");
    }
    s
}

fn states(s: &Setup) -> Vec<String> {
    ["a", "b", "c"].iter().map(|k| s.state(k)).collect()
}

/// `c` needs `b` needs `a`; `a` is `pr_open` and `b` is started on it,
/// approved with its pull request (`pull/2`) recorded. `c` waits.
fn chain_with_b_open() -> Setup {
    let config = CONFIG.replace("max_parallel: 2\n", "max_parallel: 2\n  stack: true\n");
    let s = Setup::with_config(&[("a", ""), ("b", "a"), ("c", "b")], &config);
    assert!(s.work().ok);
    s.two_views();
    std::fs::write(s.p("create_url"), "https://github.com/org/repo/pull/1\n").unwrap();
    s.by_hand("pr", "a");
    view_file(&s, "view1", "OPEN", &s.approved_commit("a"), None);
    assert!(s.work().ok);
    assert_eq!(s.state("b"), "approved");
    std::fs::write(s.p("create_url"), "https://github.com/org/repo/pull/2\n").unwrap();
    s.by_hand("pr", "b");
    s
}

#[test]
fn a_task_starts_on_a_parent_that_is_itself_stacked() {
    let s = chain_with_b_open();
    assert_eq!(
        attempts_of(&s, "b"),
        [(s.approved_commit("a"), Some("a".to_string()))]
    );
    s.view("OPEN", &s.branch("a"), &s.approved_commit("b"), None);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("b"), "pr_open");
    assert_eq!(
        attempts_of(&s, "c"),
        [(s.approved_commit("b"), Some("b".to_string()))],
        "{}",
        w.err
    );
}

#[test]
fn a_parent_on_the_destination_while_its_own_parent_is_open_leaves_the_task_planned() {
    let s = chain_with_b_open();
    s.view("OPEN", "main", &s.approved_commit("b"), None);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(attempts_of(&s, "c").is_empty(), "{}", w.err);
    assert_eq!(s.state("c"), "planned");
}

#[test]
fn a_chain_is_merged_as_far_as_its_commits_are_in_the_destination() {
    // The branch of `b` goes into that of `a`, then `c`'s into `b`'s, then
    // `a`'s into the destination: `c` is not there.
    let s = three_pull_requests(true);
    let (a, b, c) = (s.branch("a"), s.branch("b"), s.branch("c"));
    s.join("ta", &a, &b);
    s.join("tb", &b, &c);
    let m = s.land("ta");
    // `b` went into `a`'s branch, so the head of `a`'s request moved on.
    let top = git(&s.repo, &["rev-parse", "ta"]);
    s.pr_view(1, "MERGED", "main", &top, Some(&m));
    // `c` went into `b`'s branch, so the head of `b`'s request moved on.
    let moved = git(&s.repo, &["rev-parse", "tb"]);
    s.pr_view(2, "MERGED", &a, &moved, Some(&m));
    s.pr_view(3, "MERGED", &b, &s.approved_commit("c"), Some(&m));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(states(&s), ["merged", "merged", "needs_person"]);
    assert_eq!(s.task("b").3, Some(s.approved_commit("b")));
    assert!(w.err.contains(&format!(
        "hm work: b of {} is merged: its commit is in main",
        s.id
    )));
}

#[test]
fn a_chain_merged_from_the_top_down_is_merged_throughout() {
    let s = three_pull_requests(true);
    let (a, b, c) = (s.branch("a"), s.branch("b"), s.branch("c"));
    s.join("tb", &b, &c);
    s.join("ta", &a, "tb");
    let m = s.land("ta");
    let top = git(&s.repo, &["rev-parse", "ta"]);
    s.pr_view(1, "MERGED", "main", &top, Some(&m));
    let moved = git(&s.repo, &["rev-parse", "tb"]);
    s.pr_view(2, "MERGED", &a, &moved, Some(&m));
    s.pr_view(3, "MERGED", &b, &s.approved_commit("c"), Some(&m));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(states(&s), ["merged", "merged", "merged"]);
}

#[test]
fn a_sibling_merged_into_the_lower_branch_is_not_merged_with_the_task_below() {
    let s = three_pull_requests(false);
    let (a, b, c) = (s.branch("a"), s.branch("b"), s.branch("c"));
    s.join("ta", &a, &c);
    let m = s.land(&b);
    // `c` went into `a`'s branch, so the head of `a`'s request moved on.
    let moved = git(&s.repo, &["rev-parse", "ta"]);
    s.pr_view(1, "OPEN", "main", &moved, None);
    s.pr_view(2, "MERGED", "main", &s.approved_commit("b"), Some(&m));
    s.pr_view(3, "MERGED", &a, &s.approved_commit("c"), Some(&m));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(states(&s), ["merged", "merged", "needs_person"]);
}

#[test]
fn a_closed_pull_request_whose_commit_landed_through_another_is_merged() {
    let s = two_pull_requests(&[("a", ""), ("b", ""), ("d", "a")], "b");
    s.join("tb", &s.branch("b"), &s.branch("a"));
    let m = s.land("tb");
    let a = s.approved_commit("a");
    view_file(&s, "view1", "CLOSED", &a, None);
    view_file(&s, "view2", "MERGED", &s.approved_commit("b"), Some(&m));
    assert!(attempts_of(&s, "d").is_empty());
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "merged");
    assert_eq!(s.task("a").3, Some(a));
    assert_eq!(attempts_of(&s, "d").len(), 1, "{}", w.err);
}

#[test]
fn a_merge_into_the_destination_without_the_commit_needs_a_person() {
    let s = stacked(true);
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    assert!(s.work().ok);
    git(&s.repo, &["merge", "-q", "--squash", &s.branch("a")]);
    git(&s.repo, &["commit", "-q", "-m", "squashed"]);
    git(&s.repo, &["push", "-q", "origin", "main"]);
    s.view("MERGED", "main", &head, Some(&head));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let (state, reason, ..) = s.task("a");
    assert_eq!(state, "needs_person");
    assert_eq!(
        reason.unwrap(),
        format!("pull request {URL} is merged but {head} is not in main (squash or rebase?)")
    );
}

/// Squashes the branch of task `key` onto the local `main`, without pushing,
/// and returns the squash commit.
fn squash_locally(s: &Setup, key: &str) -> String {
    git(&s.repo, &["merge", "-q", "--squash", &s.branch(key)]);
    git(&s.repo, &["commit", "-q", "-m", "squashed"]);
    git(&s.repo, &["rev-parse", "HEAD"])
}

/// Squashes the branch of task `key` into `main` on `origin`; returns the commit.
fn squash_into_main(s: &Setup, key: &str) -> String {
    let m = squash_locally(s, key);
    git(&s.repo, &["push", "-q", "origin", "main"]);
    m
}

#[test]
fn a_cancelled_task_whose_request_was_squashed_into_the_destination_is_merged() {
    let s = stacked(true);
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    assert!(s.work().ok);
    s.cancelled_in_db("a");
    let m = squash_into_main(&s, "a");
    s.view("MERGED", "main", &head, Some(&m));
    assert!(s.work().ok);
    let (state, reason, _, merge) = s.task("a");
    assert_eq!((state.as_str(), reason, merge), ("merged", None, Some(m)));
}

#[test]
fn a_cancelling_task_whose_request_was_squashed_is_merged() {
    let s = stacked(true);
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    assert!(s.work().ok);
    s.set_task("a", "cancelling", "");
    let m = squash_into_main(&s, "a");
    s.view("MERGED", "main", &head, Some(&m));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let (state, reason, _, merge) = s.task("a");
    assert_eq!((state.as_str(), reason, merge), ("merged", None, Some(m)));
}

#[test]
fn a_squash_recorded_as_merged_before_stays_merged() {
    let s = stacked(true);
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    assert!(s.work().ok);
    let squash = squash_into_main(&s, "a");
    s.set_task("a", "merged", &squash);
    s.view("MERGED", "main", &head, Some(&squash));
    assert!(s.work().ok);
    assert!(s.work().ok);
    let (state, reason, _, merge) = s.task("a");
    assert_eq!(
        (state.as_str(), reason, merge),
        ("merged", None, Some(squash))
    );
}

#[test]
fn a_task_needing_a_person_for_a_squash_becomes_merged() {
    let s = stacked(true);
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    assert!(s.work().ok);
    let m = squash_locally(&s, "a");
    // The merge commit is not in `main` on origin yet.
    s.view("MERGED", "main", &head, Some(&m));
    assert!(s.work().ok);
    needs_squash_reason(&s, &head);
    git(&s.repo, &["push", "-q", "origin", "main"]);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let (state, reason, _, merge) = s.task("a");
    assert_eq!((state.as_str(), reason, merge), ("merged", None, Some(m)));
}

#[test]
fn a_squashed_pull_request_says_where_it_was_squashed_into() {
    let s = stacked(true);
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    assert!(s.work().ok);
    let m = squash_into_main(&s, "a");
    s.view("MERGED", "main", &head, Some(&m));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let line = format!("is merged: its pull request was squashed into main as {m}");
    assert!(w.err.contains(&line), "{}", w.err);
}

#[test]
fn a_request_merged_into_another_branch_is_not_a_squash_merge() {
    let s = stacked(true);
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    assert!(s.work().ok);
    let m = squash_into_main(&s, "a");
    s.view("MERGED", "other", &head, Some(&m));
    assert!(s.work().ok);
    assert_ne!(s.state("a"), "merged");
}

#[test]
fn a_task_needing_a_squashed_task_starts_from_the_destination() {
    let s = stacked(true);
    let head = s.approved_commit("a");
    assert!(s.work().ok);
    assert!(attempts_of(&s, "b").is_empty());
    let m = squash_into_main(&s, "a");
    s.view("MERGED", "main", &head, Some(&m));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "merged", "{}", w.err);
    let attempts = attempts_of(&s, "b");
    assert_eq!(attempts.len(), 1, "{}", w.err);
    assert_eq!(attempts[0].0, git(&s.repo, &["rev-parse", "main"]));
}

#[test]
fn a_child_sorting_before_its_squashed_parent_gets_the_retarget_diagnostic() {
    let config = CONFIG.replace("max_parallel: 2\n", "max_parallel: 2\n  stack: true\n");
    let s = Setup::with_config(&[("b", ""), ("a", "b")], &config);
    assert!(s.work().ok);
    std::fs::write(s.p("create_url"), "https://github.com/org/repo/pull/1\n").unwrap();
    script(
        &s.p("gh"),
        "d=$(dirname \"$0\")\n\
         printf '%s\\n' \"$*\" >> \"$d/calls\"\n\
         case \"$1 $2\" in\n\
         \"pr create\") cat \"$d/create_url\";;\n\
         \"pr view\") case \"$3\" in */1) cat \"$d/view1\";; *) cat \"$d/view\";; esac;;\n\
         \"pr edit\") exit 0;;\n\
         *) exit 9;;\nesac\n",
    );
    s.by_hand("pr", "b");
    let head_b = s.approved_commit("b");
    view_file(&s, "view1", "OPEN", &head_b, None);
    assert!(s.work().ok);
    std::fs::write(s.p("create_url"), "https://github.com/org/repo/pull/2\n").unwrap();
    s.by_hand("pr", "a");
    let m = squash_into_main(&s, "b");
    view_file(&s, "view1", "MERGED", &head_b, Some(&m));
    s.view("OPEN", &s.branch("b"), &s.approved_commit("a"), None);
    assert!(s.work().ok);
    let (state_b, reason_b, _, merge_b) = s.task("b");
    assert_eq!(
        (state_b.as_str(), reason_b, merge_b),
        ("merged", None, Some(m))
    );
    let (state, reason, ..) = s.task("a");
    assert_eq!(state, "needs_person");
    let start = attempts_of(&s, "a")[0].0.clone();
    assert_eq!(
        reason.unwrap(),
        format!(
            "started on b at {start}, which is not in main (squash or rebase?); \
             cancel it and plan it again"
        )
    );
    assert!(s.edit_calls().is_empty(), "{:?}", s.edit_calls());
}

#[test]
fn a_request_in_another_repository_is_not_credited_with_the_commit() {
    let s = stacked(true);
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    assert!(s.work().ok);
    let m = s.land(&s.branch("a"));
    assert!(!m.is_empty());
    std::fs::write(s.p("create_url"), "https://github.com/other/repo/pull/1\n").unwrap();
    approval::open(&s.repo)
        .unwrap()
        .execute(
            "UPDATE tasks SET pr_url = 'https://github.com/other/repo/pull/1' \
             WHERE plan_id = ?1 AND key = 'a'",
            [&s.id],
        )
        .unwrap();
    assert!(s.work().ok);
    assert_eq!(s.state("a"), "needs_person");
}

#[test]
fn without_stacking_a_squashed_pull_request_is_merged_as_before() {
    let s = stacked(false);
    let head = s.approved_commit("a");
    git(&s.repo, &["merge", "-q", "--squash", &s.branch("a")]);
    git(&s.repo, &["commit", "-q", "-m", "squashed"]);
    git(&s.repo, &["push", "-q", "origin", "main"]);
    s.view("MERGED", "main", &head, Some(&head));
    assert!(s.work().ok);
    assert_eq!(s.state("a"), "merged");
}

/// `(worktree exists, local branch exists, remote branch exists, cleaned)` of task `key`.
fn left(s: &Setup, key: &str) -> (bool, bool, bool, bool) {
    let dir = s.run_dir(key);
    let run: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("run.json")).unwrap()).unwrap();
    let branch = format!("hm/{}", s.thread(key));
    let remote = git(&s.repo, &["ls-remote", "--heads", "origin", &branch]);
    let cleaned = hm::store::Store::open(dir.join("run.db"))
        .unwrap()
        .cleaned(&s.thread(key))
        .unwrap()
        .is_some();
    (
        Path::new(run["worktree"].as_str().unwrap()).exists(),
        !git(&s.repo, &["branch", "--list", &branch]).is_empty(),
        !remote.is_empty(),
        cleaned,
    )
}

/// The `gh pr view` and `gh pr list` calls made so far.
fn lookups(s: &Setup) -> Vec<String> {
    std::fs::read_to_string(s.p("calls"))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("pr view ") || l.starts_with("pr list "))
        .map(String::from)
        .collect()
}

/// Task a has an open pull request that is merged on the fake `gh`.
fn merged_a() -> Setup {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    s
}

#[test]
fn a_merged_task_is_cleaned_by_the_run_that_observes_it_and_not_again() {
    let s = merged_a();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "merged");
    assert_eq!(left(&s, "a"), (false, false, false, true));
    let said = format!("hm work: {} is cleaned", s.thread("a"));
    assert!(w.err.contains(&said), "{}", w.err);
    let before = lookups(&s).len();
    assert!(s.work().ok);
    let after = lookups(&s);
    assert!(
        after[before..]
            .iter()
            .all(|l| !l.contains("state,headRefOid") && !l.starts_with("pr list ")),
        "{after:?}"
    );
}

#[test]
fn a_lower_branch_with_an_open_pull_request_is_cleaned_on_a_later_run() {
    // Alone in its plan, so that nothing but the failing clean is left.
    let s = Setup::with_plan(&[("a", "")]);
    assert!(s.work().ok);
    s.by_hand("pr", "a");
    let head = s.approved_commit("a");
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    std::fs::write(
        s.p("list"),
        r#"[{"url":"https://github.com/org/repo/pull/2"}]"#,
    )
    .unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(left(&s, "a"), (true, true, true, false));
    let said = format!(
        "hm work: {} is not cleaned: hm: open pull requests target",
        s.thread("a")
    );
    assert_eq!(w.err.matches(&said).count(), 1, "{}", w.err);
    assert!(
        w.out.contains(&format!("not cleaned  {}", s.thread("a"))),
        "{}",
        w.out
    );
    let o = s
        .hm(&["work", &s.id, "--watch", "--repo"])
        .arg(&s.repo)
        .arg("--run-root")
        .arg(s.p("runs"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    assert_eq!(left(&s, "a"), (true, true, true, false));
    std::fs::write(s.p("list"), "[]").unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(left(&s, "a"), (false, false, false, true));
}

#[test]
fn a_failing_clean_is_attempted_on_every_pass_and_said_once() {
    let s = Setup::with_plan(&[("a", ""), ("c", "")]);
    std::fs::write(s.p("hold-c"), "").unwrap();
    let mut w = s
        .hm(&["work", &s.id, "--repo"])
        .arg(&s.repo)
        .arg("--run-root")
        .arg(s.p("runs"))
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(s.p("work.err")).unwrap())
        .spawn()
        .unwrap();
    s.wait_until("a was not approved", || {
        let seen: Option<String> = approval::open(&s.repo)
            .and_then(|c| {
                Ok(c.query_row("SELECT state FROM tasks WHERE key = 'a'", [], |r| r.get(0))?)
            })
            .ok();
        seen.as_deref() == Some("approved") && s.started().len() == 2
    });
    s.by_hand("pr", "a");
    let head = s.approved_commit("a");
    let merge = s.merge_a();
    // The blocking answer is in place before the merge can be seen.
    std::fs::write(
        s.p("list"),
        r#"[{"url":"https://github.com/org/repo/pull/2"}]"#,
    )
    .unwrap();
    s.view("MERGED", "main", &head, Some(&merge));
    let lists = || {
        lookups(&s)
            .iter()
            .filter(|l| l.starts_with("pr list ") && l.contains("--base"))
            .count()
    };
    s.wait_until("clean was not attempted twice", || lists() >= 2);
    std::fs::remove_file(s.p("hold-c")).unwrap();
    assert!(w.wait().unwrap().success());
    let err = std::fs::read_to_string(s.p("work.err")).unwrap();
    let said = format!("{} is not cleaned", s.thread("a"));
    assert_eq!(err.matches(&said).count(), 1, "{err}");
}

#[test]
fn a_run_folder_with_no_database_is_reported_as_not_cleaned() {
    let s = Setup::with_plan(&[("a", "")]);
    assert!(s.work().ok);
    let o = s
        .hm(&["cancel", &s.id, "a", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    for f in ["run.db", "run.db-wal", "run.db-shm"] {
        let _ = std::fs::remove_file(s.run_dir("a").join(f));
    }
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(w.err.contains("has no run.db"), "{}", w.err);
    assert!(
        w.out.contains(&format!("not cleaned  {}", s.thread("a"))),
        "{}",
        w.out
    );
}

#[test]
fn a_run_folder_that_names_another_thread_is_not_cleaned() {
    let s = Setup::with_plan(&[("a", "")]);
    assert!(s.work().ok);
    let o = s
        .hm(&["cancel", &s.id, "a", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let rj = s.run_dir("a").join("run.json");
    let text = std::fs::read_to_string(&rj).unwrap();
    std::fs::write(&rj, text.replace(&s.thread("a"), "other-thread-1")).unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(w.err.contains("does not belong to"), "{}", w.err);
    assert!(
        w.out.contains(&format!("not cleaned  {}", s.thread("a"))),
        "{}",
        w.out
    );
    let branch = format!("hm/{}", s.thread("a"));
    assert!(!git(&s.repo, &["branch", "--list", &branch]).is_empty());
}

#[test]
fn a_cancelled_task_with_no_pull_request_is_cleaned_and_one_with_a_pull_request_is_not() {
    let s = Setup::with_plan(&[("a", ""), ("c", "")]);
    assert!(s.work().ok);
    s.by_hand("pr", "a");
    let o = s
        .hm(&["cancel", &s.id, "c", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    s.cancel_a();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "cancelled");
    assert_eq!(s.state("c"), "cancelled");
    let c = left(&s, "c");
    assert_eq!((c.0, c.1, c.3), (false, false, true));
    assert_eq!(left(&s, "a"), (true, true, true, false));
}

impl Setup {
    /// A plan whose task a names backlog entries 1 and 2, both filed open.
    fn with_entries() -> Setup {
        let s = Setup::build(&[("a", "")], CONFIG, "1, 2");
        for t in ["one", "two"] {
            let o = s
                .hm(&["backlog", "add", "--title", t, "--repo"])
                .arg(&s.repo)
                .output()
                .unwrap();
            assert!(o.status.success(), "{o:?}");
        }
        s
    }

    fn entry(&self, id: &str) -> String {
        let o = self
            .hm(&["backlog", "show", "--id", id, "--repo"])
            .arg(&self.repo)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        String::from_utf8_lossy(&o.stdout).into()
    }
}

#[test]
fn a_merged_task_closes_the_open_backlog_entries_it_names_once() {
    let s = Setup::with_entries();
    assert!(s.work().ok);
    s.by_hand("pr", "a");
    let o = s
        .hm(&["backlog", "close", "--id", "2", "--dismiss", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let two = s.entry("2");
    let head = s.approved_commit("a");
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let line = format!("hm work: closed backlog entry 1 (a of {})", s.id);
    assert_eq!(
        w.out.matches("closed backlog entry").count(),
        1,
        "{}",
        w.out
    );
    assert!(w.out.contains(&line), "{}", w.out);
    let one = s.entry("1");
    assert!(one.contains("done"), "{one}");
    assert!(
        one.contains(&format!("Fixed by a of {}, merged as {URL}", s.id)),
        "{one}"
    );
    assert_eq!(s.entry("2"), two);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(!w.out.contains("closed backlog entry"), "{}", w.out);
}

#[test]
fn a_cancelled_task_leaves_its_backlog_entries_open() {
    let s = Setup::with_entries();
    assert!(s.work().ok);
    let o = s
        .hm(&["cancel", &s.id, "a", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(!w.out.contains("closed backlog entry"), "{}", w.out);
    assert!(s.entry("1").contains("open"));
    assert!(s.entry("2").contains("open"));
}

impl Setup {
    fn cont(&self, key: &str) -> Output {
        self.hm(&["continue", &self.id, key, "--repo"])
            .arg(&self.repo)
            .output()
            .unwrap()
    }

    /// Every row of the tasks and attempts tables.
    fn rows(&self) -> Vec<String> {
        let db = approval::open(&self.repo).unwrap();
        let mut out = Vec::new();
        for sql in [
            "SELECT key || state || IFNULL(reason, '-') || IFNULL(pr_url, '-') FROM tasks ORDER BY key",
            "SELECT thread_id || IFNULL(outcome, '-') || IFNULL(from_commit, '-') FROM attempts ORDER BY id",
        ] {
            let mut stmt = db.prepare(sql).unwrap();
            out.extend(
                stmt.query_map([], |r| r.get::<_, String>(0))
                    .unwrap()
                    .map(Result::unwrap),
            );
        }
        out
    }

    fn refused_continue(&self, key: &str, says: &str) {
        let before = self.rows();
        let o = self.cont(key);
        assert!(!o.status.success(), "{o:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.contains(says), "{err}");
        assert_eq!(self.rows(), before);
    }
}

#[test]
fn a_task_whose_publish_failed_cannot_be_continued() {
    let s = Setup::with_config(&[("a", "")], AUTO);
    script(&s.p("remote.git/hooks/pre-receive"), "exit 1\n");
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let (state, reason, ..) = s.task("a");
    assert_eq!(state, "approved");
    let reason = reason.unwrap();
    assert!(reason.starts_with("publish failed:"), "{reason}");
    s.refused_continue("a", "a is approved (publish failed:");
}

#[test]
fn a_task_whose_pull_request_is_on_another_base_cannot_be_continued() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    s.view("OPEN", "release", &head, None);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "needs_person");
    s.refused_continue("a", "a is needs_person (pull request");
}

/// `b` started on the open pull request of `a`, then stalled and was
/// continued. Returns `a`'s approved commit.
fn stacked_b_continued() -> (Setup, String) {
    let s = stacked(true);
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("b"), "approved");
    // b stalls after the fact: its attempt is stalled, its task with a person.
    let db = approval::open(&s.repo).unwrap();
    db.execute(
        "UPDATE attempts SET outcome = 'stalled', approved_commit = NULL WHERE key = 'b'",
        [],
    )
    .unwrap();
    db.execute(
        "UPDATE tasks SET state = 'needs_person', reason = 'stalled' WHERE key = 'b'",
        [],
    )
    .unwrap();
    let o = s.cont("b");
    assert!(o.status.success(), "{o:?}");
    (s, head)
}

#[test]
fn a_parent_merged_between_attempts_is_checked_like_any_merged_need() {
    let (s, head) = stacked_b_continued();
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "merged");
    let (state, reason, ..) = s.task("b");
    assert_eq!(state, "needs_person");
    let reason = reason.unwrap();
    assert!(
        reason.contains("does not contain") && reason.contains(&merge),
        "{reason}"
    );
    assert_eq!(attempts_of(&s, "b").len(), 1);
}

#[test]
fn a_continued_task_waits_for_its_open_parent_to_pass_the_start_rules_again() {
    let (s, head) = stacked_b_continued();
    // The parent's pull request cannot be looked at: the task stays planned
    // and no start is used.
    std::fs::write(s.p("fail"), "").unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(w.err.contains("b stays planned"), "{}", w.err);
    assert_eq!(attempts_of(&s, "b").len(), 1);
    assert_eq!(s.state("b"), "planned");
    // The parent is fine again: the second attempt keeps the base and parent.
    std::fs::remove_file(s.p("fail")).unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(
        attempts_of(&s, "b"),
        [
            (head.clone(), Some("a".to_string())),
            (head, Some("a".to_string()))
        ]
    );
    assert_eq!(s.state("b"), "approved");
}

/// `(worktree exists, local branch exists, cleaned)` of the thread `thread`.
fn left_of(s: &Setup, thread: &str) -> (bool, bool, bool) {
    let dir = s.p("runs").join(thread);
    let run: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("run.json")).unwrap()).unwrap();
    let cleaned = hm::store::Store::open(dir.join("run.db"))
        .unwrap()
        .cleaned(thread)
        .unwrap()
        .is_some();
    (
        Path::new(run["worktree"].as_str().unwrap()).exists(),
        !git(&s.repo, &["branch", "--list", &format!("hm/{thread}")]).is_empty(),
        cleaned,
    )
}

impl Setup {
    fn thread_n(&self, n: u32) -> String {
        format!("{}-a-{n}", self.id)
    }

    /// `hm continue` on task a.
    fn continue_a(&self) {
        let o = self
            .hm(&["continue", &self.id, "a", "--repo"])
            .arg(&self.repo)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    }

    /// Task a's first attempt stalls and is continued; the task is `planned`.
    fn stalled_and_continued(&self) {
        std::fs::write(self.p("stall-a"), "").unwrap();
        let w = self.work();
        assert!(w.ok, "{}", w.err);
        assert_eq!(self.state("a"), "needs_person");
        self.continue_a();
        std::fs::remove_file(self.p("stall-a")).unwrap();
        assert_eq!(self.state("a"), "planned");
    }

    /// The second attempt runs and is approved.
    fn second_attempt_approved(&self) {
        let w = self.work();
        assert!(w.ok, "{}", w.err);
        assert_eq!(self.state("a"), "approved");
    }

    fn pr_of_second(&self) {
        let o = self
            .hm(&["pr", "--run-dir"])
            .arg(self.p("runs").join(self.thread_n(2)))
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    }

    fn first_is_kept(&self) {
        let (tree, branch, cleaned) = left_of(self, &self.thread_n(1));
        assert!(tree && branch && !cleaned);
    }
}

#[test]
fn a_merged_task_has_every_attempt_cleaned() {
    let s = Setup::with_plan(&[("a", "")]);
    s.stalled_and_continued();
    s.second_attempt_approved();
    s.first_is_kept();
    s.pr_of_second();
    let second = format!("hm/{}", s.thread_n(2));
    let head = git(&s.repo, &["rev-parse", &second]);
    git(
        &s.repo,
        &["merge", "-q", "--no-ff", "-m", "merge a", &second],
    );
    git(&s.repo, &["push", "-q", "origin", "main"]);
    let merge = git(&s.repo, &["rev-parse", "HEAD"]);
    s.view("MERGED", "main", &head, Some(&merge));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "merged");
    for n in [1, 2] {
        assert_eq!(left_of(&s, &s.thread_n(n)), (false, false, true), "{n}");
    }
    assert!(!w.err.contains("not cleaned"), "{}", w.err);
}

#[test]
fn a_finally_cancelled_task_has_every_attempt_cleaned() {
    let s = Setup::with_plan(&[("a", "")]);
    s.stalled_and_continued();
    s.second_attempt_approved();
    let o = s
        .hm(&["cancel", &s.id, "a", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    assert_eq!(s.state("a"), "cancelled");
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    for n in [1, 2] {
        assert_eq!(left_of(&s, &s.thread_n(n)), (false, false, true), "{n}");
    }
    // Nothing is left to do on the next run.
    assert!(s.work().ok);
}

#[test]
fn an_earlier_attempt_is_kept_while_the_task_is_not_finished() {
    // planned after a continue
    let s = Setup::with_plan(&[("a", "")]);
    s.stalled_and_continued();
    let o = s.hm(&["hold", "--repo"]).arg(&s.repo).output().unwrap();
    assert!(o.status.success(), "{o:?}");
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "planned");
    s.first_is_kept();
    let o = s.hm(&["release", "--repo"]).arg(&s.repo).output().unwrap();
    assert!(o.status.success(), "{o:?}");

    // running
    std::fs::write(s.p("hold-a2"), "").unwrap();
    let mut child = s.spawn_work();
    s.wait_until("second attempt did not start", || {
        s.started().contains(&s.thread_n(2))
    });
    assert_eq!(s.state("a"), "running");
    s.first_is_kept();
    // While the second attempt is held, no cleanup pass may select the task.
    let conn = approval::open(&s.repo).unwrap();
    let owed = hm::work::cleanable(&conn, &s.id).unwrap();
    assert!(owed.iter().all(|c| c.key != "a"));
    std::fs::remove_file(s.p("hold-a2")).unwrap();
    assert!(child.wait().unwrap().success());

    // approved
    assert_eq!(s.state("a"), "approved");
    s.first_is_kept();

    // pr_open
    s.pr_of_second();
    let head = git(&s.repo, &["rev-parse", &format!("hm/{}", s.thread_n(2))]);
    s.view("OPEN", "main", &head, None);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "pr_open");
    s.first_is_kept();
}

#[test]
fn a_thread_approved_before_hm_work_sees_the_stop_is_held_for_hm_pr() {
    let s = Setup::with_config(&[("a", ""), ("b", "a")], AUTO);
    // Thread a is held before it commits; the supervisor goes away, and the
    // thread finishes alone.
    std::fs::write(s.p("hold-a"), "").unwrap();
    let mut child = s.spawn_work();
    s.wait_until("a did not start", || s.started().contains(&s.thread("a")));
    child.kill().unwrap();
    child.wait().unwrap();
    std::fs::remove_file(s.p("hold-a")).unwrap();
    let log = s.run_dir("a").join("supervisor.log");
    s.wait_until("a did not finish", || {
        std::fs::read_to_string(&log).is_ok_and(|l| l.contains("outcome:"))
    });
    // Still running as far as the work database knows: the stop arrives first.
    assert_eq!(s.state("a"), "running");
    let o = s
        .hm(&["stop", &s.id, "a", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");

    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let held = "stopped after approval: publish with hm pr";
    assert_eq!(
        s.task("a"),
        ("approved".into(), Some(held.into()), None, None)
    );
    // publish.auto is on and did not publish it.
    assert_eq!(s.creates(), 0);
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.creates(), 0);
    assert_eq!(s.state("a"), "approved");
    let queue = s.hm(&["queue", "--repo"]).arg(&s.repo).output().unwrap();
    assert!(
        String::from_utf8_lossy(&queue.stdout).contains(&format!("a  approved  {held}")),
        "{queue:?}"
    );

    // A person publishes it by hand, which clears the reason.
    let o = s.by_hand("pr", "a");
    assert_eq!(String::from_utf8_lossy(&o.stdout).lines().next(), Some(URL));
    assert_eq!(
        s.task("a"),
        ("pr_open".into(), None, Some(URL.into()), None)
    );
    assert_eq!(s.creates(), 1);
}

/// A stacked setup in which the pull requests of `prs` (`(key, below)`, in
/// order) are open and recorded as `pull/1`, `pull/2`, ...; the fake `gh`
/// prints `view<n>` for pull request `n`, and first runs the script `hook<n>`
/// when there is one.
fn open_requests(tasks: &[(&str, &str)], prs: &[(&str, &str)]) -> Setup {
    let config = CONFIG.replace("max_parallel: 2\n", "max_parallel: 2\n  stack: true\n");
    let s = Setup::with_config(tasks, &config);
    script(
        &s.p("gh"),
        "d=$(dirname \"$0\")\n\
         printf '%s\\n' \"$*\" >> \"$d/calls\"\n\
         case \"$1 $2\" in\n\
         \"pr create\") cat \"$d/create_url\";;\n\
         \"pr view\") n=${3##*/}; \
         if [ -f \"$d/hook$n\" ]; then sh \"$d/hook$n\"; rm \"$d/hook$n\"; fi; \
         cat \"$d/view$n\";;\n\
         *) exit 9;;\nesac\n",
    );
    for (i, (key, below)) in prs.iter().enumerate() {
        let w = s.work();
        assert!(w.ok, "{}", w.err);
        assert_eq!(s.state(key), "approved", "{}", w.err);
        let n = i + 1;
        std::fs::write(
            s.p("create_url"),
            format!("https://github.com/org/repo/pull/{n}\n"),
        )
        .unwrap();
        s.by_hand("pr", key);
        let base = if below.is_empty() {
            "main".to_string()
        } else {
            format!("hm/{}", s.thread(below))
        };
        s.view("OPEN", &base, &s.approved_commit(key), None);
        std::fs::rename(s.p("view"), s.p(&format!("view{n}"))).unwrap();
        assert_eq!(s.state(key), "pr_open");
    }
    s
}

impl Setup {
    /// Pull request `n` is reported `MERGED` on `base` with the approved
    /// commit of `key` as head and as merge commit.
    fn reported_merged(&self, n: usize, key: &str, base: &str) {
        let head = self.approved_commit(key);
        self.view("MERGED", base, &head, Some(&head));
        std::fs::rename(self.p("view"), self.p(&format!("view{n}"))).unwrap();
    }

    /// When `gh` is first asked for pull request `n`, it runs `command`.
    fn on_view(&self, n: usize, command: &str) {
        std::fs::write(self.p(&format!("hook{n}")), format!("{command}\n")).unwrap();
    }

    /// When `gh` is first asked for pull request `n`, `origin`'s `main`
    /// becomes the approved commit of `key`.
    fn push_on_view(&self, n: usize, key: &str) {
        self.on_view(
            n,
            &format!(
                "git -C {} push -q origin {}:refs/heads/main",
                self.repo.display(),
                self.approved_commit(key)
            ),
        );
    }

    /// `hm work`, and how many times it ran `git fetch`.
    fn work_counting_fetches(&self) -> (Done, usize) {
        let trace = self.p("trace");
        let o = self
            .hm(&["work", &self.id, "--repo"])
            .arg(&self.repo)
            .arg("--run-root")
            .arg(self.p("runs"))
            .env("GIT_TRACE", &trace)
            .output()
            .unwrap();
        let fetches = std::fs::read_to_string(&trace)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("built-in: git fetch"))
            .count();
        let done = Done {
            ok: o.status.success(),
            out: String::from_utf8_lossy(&o.stdout).into(),
            err: String::from_utf8_lossy(&o.stderr).into(),
        };
        (done, fetches)
    }

    /// The `gh pr view` calls for pull request `n`.
    fn views_of(&self, n: usize) -> usize {
        let want = format!("pr view https://github.com/org/repo/pull/{n} ");
        std::fs::read_to_string(self.p("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with(&want))
            .count()
    }

    /// The `gh pr view` calls `observe` makes for pull request `n`: the ones
    /// `hm clean` makes do not ask for the base branch.
    fn observe_views_of(&self, n: usize) -> usize {
        let want = format!("pr view https://github.com/org/repo/pull/{n} ");
        std::fs::read_to_string(self.p("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with(&want) && l.contains("baseRefName"))
            .count()
    }
}

#[test]
fn a_merge_that_reaches_the_destination_after_the_first_fetch_is_recorded_merged() {
    let s = open_requests(&[("a", ""), ("b", "")], &[("a", ""), ("b", "")]);
    s.push_on_view(2, "b");
    s.reported_merged(2, "b", "main");
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(!w.err.contains("needs a person"), "{}", w.err);
    let (state, reason, _, merge) = s.task("b");
    assert_eq!((state.as_str(), reason), ("merged", None));
    assert_eq!(merge, Some(s.approved_commit("b")));
    assert_eq!(s.state("a"), "pr_open");
}

#[test]
fn three_stacked_merged_pull_requests_are_all_recorded_merged_in_one_pass() {
    let s = open_requests(
        &[("a", ""), ("b", ""), ("c", "b"), ("d", "c")],
        &[("a", ""), ("b", ""), ("c", "b"), ("d", "c")],
    );
    let (b, c) = (s.thread("b"), s.thread("c"));
    s.push_on_view(2, "d");
    s.reported_merged(2, "b", "main");
    s.reported_merged(3, "c", &format!("hm/{b}"));
    s.reported_merged(4, "d", &format!("hm/{c}"));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(!w.err.contains("needs a person"), "{}", w.err);
    for key in ["b", "c", "d"] {
        let (state, reason, _, merge) = s.task(key);
        assert_eq!((state.as_str(), reason), ("merged", None), "{key}");
        assert_eq!(merge, Some(s.approved_commit(key)), "{key}");
    }
}

#[test]
fn a_squashed_pull_request_is_merged_after_one_extra_fetch() {
    let s = open_requests(&[("a", ""), ("b", "")], &[("a", ""), ("b", "")]);
    let head = s.approved_commit("b");
    let m = squash_locally(&s, "b");
    s.on_view(
        2,
        &format!(
            "git -C {} push -q origin HEAD:refs/heads/main",
            s.repo.display()
        ),
    );
    s.view("MERGED", "main", &head, Some(&m));
    std::fs::rename(s.p("view"), s.p("view2")).unwrap();
    let (w, fetches) = s.work_counting_fetches();
    assert!(w.ok, "{}", w.err);
    let (state, reason, _, merge) = s.task("b");
    assert_eq!((state.as_str(), reason, merge), ("merged", None, Some(m)));
    // Each pass fetches once, and once more for the merged request.
    assert_eq!(fetches, 2 * s.observe_views_of(2));
}

#[test]
fn a_failing_second_fetch_leaves_the_task_as_it_is() {
    let s = open_requests(&[("a", ""), ("b", "")], &[("a", ""), ("b", "")]);
    s.on_view(
        2,
        &format!(
            "mv {} {}",
            s.p("remote.git").display(),
            s.p("remote.gone").display()
        ),
    );
    s.reported_merged(2, "b", "main");
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.task("b").0, "pr_open");
    assert_eq!(s.task("b").1, None);
    assert!(!w.err.contains("b of"), "{}", w.err);
}

/// Tasks a (reported merged and recorded so by `hm work`, its thread not
/// cleaned) and b (pull request open).
fn merged_a_open_b() -> Setup {
    let s = open_requests(&[("a", ""), ("b", "")], &[("a", ""), ("b", "")]);
    s.push_on_view(1, "a");
    s.reported_merged(1, "a", "main");
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "merged");
    assert_eq!(s.state("b"), "pr_open");
    s
}

impl Setup {
    /// Record the thread of task `key` as cleaned, as a person would.
    fn clean_by_hand(&self, key: &str) {
        let o = self
            .hm(&["clean", "--keep-remote", "--run-dir"])
            .arg(self.run_dir(key))
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    }
}

#[test]
fn a_merged_task_whose_thread_is_cleaned_is_not_looked_up() {
    let s = merged_a_open_b();
    s.clean_by_hand("a");
    std::fs::remove_file(s.p("calls")).unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(s.views_of(2) >= 1);
    assert_eq!(s.views_of(1), 0);
    assert_eq!(s.state("a"), "merged");
}

#[test]
fn a_merged_task_whose_run_folder_was_deleted_is_not_looked_up() {
    let s = merged_a_open_b();
    std::fs::remove_dir_all(s.run_dir("a")).unwrap();
    std::fs::remove_file(s.p("calls")).unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(s.views_of(2) >= 1);
    assert_eq!(s.views_of(1), 0);
    assert_eq!(s.state("a"), "merged");
}

#[test]
fn a_merged_task_whose_thread_is_not_cleaned_is_still_looked_up() {
    let s = merged_a_open_b();
    std::fs::remove_file(s.p("calls")).unwrap();
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert!(s.views_of(1) >= 1);
    assert!(s.views_of(2) >= 1);
}

#[test]
fn a_cancelled_task_with_a_pull_request_is_looked_up_on_every_pass() {
    let s = open_requests(&[("a", ""), ("b", "")], &[("a", ""), ("b", "")]);
    s.cancel_a();
    s.view("CLOSED", "main", &s.approved_commit("a"), None);
    std::fs::rename(s.p("view"), s.p("view1")).unwrap();
    assert!(s.work().ok);
    assert_eq!(s.state("a"), "cancelled");
    std::fs::remove_file(s.p("calls")).unwrap();
    assert!(s.work().ok);
    assert!(s.views_of(1) >= 1);
}

// `hm work` with no plan id: what keeps `--watch` up and the exit status.

struct Exit {
    code: Option<i32>,
    out: String,
    err: String,
}

impl Setup {
    /// `hm work` with no plan id and `extra` options, left running, its output
    /// in `<tag>.out` and `<tag>.err`; `poll` is the poll interval in seconds.
    fn spawn_repo(&self, tag: &str, extra: &[&str], poll: &str) -> std::process::Child {
        self.hm(&["work", "--repo"])
            .arg(&self.repo)
            .arg("--run-root")
            .arg(self.p("runs"))
            .args(extra)
            .env("HM_WORK_POLL_SECS", poll)
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(self.p(&format!("{tag}.out"))).unwrap())
            .stderr(std::fs::File::create(self.p(&format!("{tag}.err"))).unwrap())
            .spawn()
            .unwrap()
    }

    /// Wait up to `secs` for `child` to exit; it is killed and the test fails
    /// if it does not.
    fn exit_of(&self, mut child: std::process::Child, tag: &str, secs: u64) -> Exit {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        let status = loop {
            if let Some(st) = child.try_wait().unwrap() {
                break st;
            }
            if std::time::Instant::now() >= until {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("hm work did not exit within {secs}s");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let read = |ext: &str| std::fs::read_to_string(self.p(&format!("{tag}.{ext}"))).unwrap();
        Exit {
            code: status.code(),
            out: read("out"),
            err: read("err"),
        }
    }

    /// `hm work` with no plan id until it exits.
    fn repo_work(&self, tag: &str, extra: &[&str]) -> Exit {
        let child = self.spawn_repo(tag, extra, "1");
        self.exit_of(child, tag, 60)
    }

    /// The text of `hm queue`.
    fn queue(&self) -> String {
        let o = self
            .hm(&["queue", "--repo"])
            .arg(&self.repo)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        String::from_utf8_lossy(&o.stdout).into()
    }

    /// Import and approve a plan of `tasks`; returns its id.
    fn another_plan(&self, tasks: &[(&str, &str)]) -> String {
        std::fs::write(self.p("plan2.yaml"), plan_text(tasks)).unwrap();
        let o = self
            .hm(&["plan", "import", "plan2.yaml", "--repo"])
            .arg(&self.repo)
            .current_dir(&self.root.0)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        let id = String::from_utf8_lossy(&o.stdout).trim().to_string();
        let o = self
            .hm(&["plan", "approve", &id, "--repo"])
            .arg(&self.repo)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        id
    }

    /// Where the stored text of plan `id` is.
    fn stored_plan(&self, id: &str) -> PathBuf {
        std::fs::canonicalize(self.repo.join(".git/hm/plans"))
            .unwrap()
            .join(id)
            .join("plan.yaml")
    }

    /// Task `a` approved, published and open on GitHub, as the only task.
    fn open_alone() -> (Setup, String) {
        let s = Setup::with_plan(&[("a", "")]);
        assert!(s.work().ok);
        s.by_hand("pr", "a");
        let head = s.approved_commit("a");
        s.view("OPEN", "main", &head, None);
        (s, head)
    }

    /// Stacked `a` and `b`, with `a`'s request open for the first two looks
    /// and closed after (while the file `later` exists); `view` is open.
    fn closed_parent() -> (Setup, String, String) {
        let config = CONFIG.replace("max_parallel: 2\n", "max_parallel: 2\n  stack: true\n");
        let s = Setup::with_config(&[("a", ""), ("b", "a")], &config);
        s.until_pr_is_opened();
        let head = s.approved_commit("a");
        // The two observations before the first pass see the request open; the
        // check before the stacked start sees it closed (when `later` exists).
        script(
            &s.p("gh"),
            "d=$(dirname \"$0\")\ncase \"$1 $2\" in\n\
             \"pr view\") n=$(( $(cat \"$d/n\" 2>/dev/null || echo 0) + 1 )); echo $n > \"$d/n\"; \
             if [ -f \"$d/later\" ] && [ $n -gt 2 ]; then cat \"$d/later\"; \
             else cat \"$d/view\"; fi;;\n\
             \"pr list\") echo '[]';;\n\
             *) exit 9;;\nesac\n",
        );
        s.view("CLOSED", "main", &head, None);
        std::fs::rename(s.p("view"), s.p("later")).unwrap();
        s.view("OPEN", "main", &head, None);
        let why = format!("pull request {URL} of a is not open at its approved commit");
        (s, head, why)
    }
}

#[test]
fn the_repository_supervisor_stays_up_for_an_open_request_until_it_is_merged_and_cleaned() {
    let (s, head) = Setup::open_alone();
    let mut w = s.spawn_repo("w", &["--watch"], "1");
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert!(w.try_wait().unwrap().is_none(), "exited with a pr_open");
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    let e = s.exit_of(w, "w", 30);
    assert_eq!(e.code, Some(0), "{}", e.err);
    assert_eq!(s.state("a"), "merged");
    let cleaned = format!("{} is cleaned", s.thread("a"));
    assert!(e.err.contains(&cleaned), "{}", e.err);
}

#[test]
fn an_invalid_live_configuration_does_not_stop_the_watch_of_an_open_request() {
    let (s, head) = Setup::open_alone();
    std::fs::write(s.repo.join(".hm/config.yaml"), "not: [valid").unwrap();
    let mut w = s.spawn_repo("w", &["--watch"], "1");
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert!(w.try_wait().unwrap().is_none(), "exited with a pr_open");
    let _ = head;
    let _ = w.kill();
    let _ = w.wait();
}

#[test]
fn without_publish_auto_an_approved_task_ends_the_watch_with_status_one_at_once() {
    let s = Setup::with_plan(&[("a", "")]);
    // A poll interval that the test would not outlast.
    let w = s.spawn_repo("w", &["--watch"], "600");
    let e = s.exit_of(w, "w", 30);
    assert_eq!(e.code, Some(1), "{}", e.err);
    assert_eq!(s.state("a"), "approved");
    assert!(e.out.contains("a  approved"), "{}", e.out);
}

#[test]
fn a_task_that_needs_a_person_ends_the_watch_with_status_one() {
    let s = Setup::with_plan(&[("a", "")]);
    std::fs::write(s.p("stall-a"), "").unwrap();
    let mut w = s.spawn_repo("w", &["--watch"], "1");
    std::thread::sleep(std::time::Duration::from_secs(4));
    // The stalled task is eligible for a proposal that no one has made, which
    // keeps the watch up.
    assert!(
        w.try_wait().unwrap().is_none(),
        "exited with a proposal owed"
    );
    // Without its branch the task is not eligible, and the watch ends.
    let branch = format!("refs/heads/hm/{}", s.thread("a"));
    git(&s.repo, &["update-ref", "-d", &branch]);
    let e = s.exit_of(w, "w", 30);
    assert_eq!(e.code, Some(1), "{}", e.err);
    assert_eq!(s.state("a"), "needs_person");
}

#[test]
fn held_starts_with_only_planned_tasks_end_the_watch_with_status_zero() {
    let s = Setup::with_plan(&[("a", ""), ("b", "a")]);
    let o = s.hm(&["hold", "--repo"]).arg(&s.repo).output().unwrap();
    assert!(o.status.success(), "{o:?}");
    let e = s.repo_work("w", &["--watch"]);
    assert_eq!(e.code, Some(0), "{}", e.err);
    assert!(s.started().is_empty());
    assert_eq!(s.state("a"), "planned");
}

#[test]
fn a_plan_edited_after_approval_starts_nothing_and_ends_the_watch_with_status_one() {
    let (s, head) = Setup::open_alone();
    let p2 = s.another_plan(&[("c", "")]);
    let stored = s.stored_plan(&p2);
    let text = std::fs::read_to_string(&stored).unwrap();
    common::write_editable(&stored, text + "# edited\n");
    let mut w = s.spawn_repo("w", &["--watch"], "1");
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert!(w.try_wait().unwrap().is_none(), "exited with a pr_open");
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    let e = s.exit_of(w, "w", 30);
    assert_eq!(e.code, Some(1), "{}", e.err);
    assert!(e.out.contains(&format!("{p2}  halted")), "{}", e.out);
    assert_eq!(s.started(), [s.thread("a")]);
}

#[test]
fn a_stacked_task_whose_parent_request_is_closed_keeps_its_reason_until_it_starts() {
    let (s, _, why) = Setup::closed_parent();
    // The open request keeps the watch up; the next observation sees it
    // closed, which sends `a` to a person and ends the watch with status 1.
    let e = s.repo_work("w", &["--watch"]);
    assert_eq!(e.code, Some(1), "{}", e.err);
    assert_eq!(s.state("a"), "needs_person");
    assert!(
        e.err.contains(&format!("b stays planned: {why}")),
        "{}",
        e.err
    );
    assert_eq!(s.task("b").0, "planned");
    assert_eq!(s.task("b").1.as_deref(), Some(why.as_str()));
    assert!(s.queue().contains(&why), "{}", s.queue());
    // The request is open again and the check passes on a later run: the task
    // starts and the reason is gone.
    std::fs::remove_file(s.p("later")).unwrap();
    let e = s.repo_work("w2", &[]);
    assert_eq!(e.code, Some(1), "{}", e.err);
    assert_eq!(s.started(), [s.thread("a"), s.thread("b")]);
    assert_eq!(s.task("b").0, "approved");
    assert_eq!(s.task("b").1, None);
}

#[test]
fn a_clean_that_fails_does_not_keep_the_watch_up_and_the_status_is_one() {
    let (s, head) = Setup::open_alone();
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    std::fs::write(s.run_dir("a").join("run.json"), "{}").unwrap();
    let w = s.spawn_repo("w", &["--watch"], "600");
    let e = s.exit_of(w, "w", 30);
    assert_eq!(e.code, Some(1), "{}", e.err);
    assert_eq!(s.state("a"), "merged");
    let line = format!("not cleaned  {}", s.thread("a"));
    assert!(e.out.contains(&line), "{}", e.out);
}

#[test]
fn a_merged_task_whose_run_folder_was_removed_does_not_keep_the_watch_up() {
    let (s, head) = Setup::open_alone();
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    std::fs::remove_dir_all(s.run_dir("a")).unwrap();
    let w = s.spawn_repo("w", &["--watch"], "600");
    let e = s.exit_of(w, "w", 30);
    assert_eq!(e.code, Some(0), "{}", e.err);
    assert_eq!(s.state("a"), "merged");
}

#[test]
fn a_plan_whose_destination_cannot_be_fetched_is_reported_halted_with_status_one() {
    let s = Setup::with_plan(&[("a", "")]);
    std::fs::rename(s.p("remote.git"), s.p("remote.gone")).unwrap();
    let e = s.repo_work("w", &[]);
    assert_eq!(e.code, Some(1), "{}", e.err);
    assert!(e.out.contains(&format!("{}  halted", s.id)), "{}", e.out);
    assert!(s.started().is_empty());
}

#[test]
fn a_stacked_task_with_a_stored_reason_that_leaves_the_plan_ends_the_watch_with_status_zero() {
    let (s, head, why) = Setup::closed_parent();
    let e = s.repo_work("w", &[]);
    assert_eq!(e.code, Some(1), "{}", e.err);
    assert_eq!(s.task("b").1.as_deref(), Some(why.as_str()));
    // `b` leaves the plan, which is approved again.
    common::write_editable(s.stored_plan(&s.id), plan_text(&[("a", "")]));
    let o = s
        .hm(&["plan", "approve", &s.id, "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    std::fs::remove_file(s.p("later")).unwrap();
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    let e = s.repo_work("w2", &["--watch"]);
    assert_eq!(e.code, Some(0), "{}", e.err);
    assert_eq!(s.state("a"), "merged");
    let cleaned = format!("{} is cleaned", s.thread("a"));
    assert!(e.err.contains(&cleaned), "{}", e.err);
}

impl Setup {
    /// The clean note stored for task `key`'s first attempt.
    fn clean_note(&self, key: &str) -> Option<String> {
        approval::open(&self.repo)
            .unwrap()
            .query_row(
                "SELECT clean_note FROM attempts WHERE plan_id = ?1 AND key = ?2",
                [&self.id, key],
                |r| r.get(0),
            )
            .unwrap()
    }
}

#[test]
fn a_failed_clean_of_a_merged_task_is_stored_and_cleared_by_a_later_clean() {
    let s = Setup::with_plan(&[("a", "")]);
    assert!(s.work().ok);
    s.by_hand("pr", "a");
    let head = s.approved_commit("a");
    let merge = s.merge_a();
    s.view("MERGED", "main", &head, Some(&merge));
    // `hm clean` refuses while it cannot list the open pull requests.
    std::fs::write(s.p("listfail"), "").unwrap();
    let e = s.repo_work("w", &[]);
    assert_eq!(e.code, Some(1), "{}", e.err);
    let note = s.clean_note("a").expect("a note is stored");
    assert!(!note.is_empty() && !note.contains('\n'), "{note}");
    let not_cleaned = format!("{} is not cleaned: {note}", s.thread("a"));
    assert!(e.err.contains(&not_cleaned), "{}", e.err);
    let line = format!("not cleaned  {}  {note}", s.thread("a"));
    assert!(e.out.contains(&line), "{}", e.out);
    std::fs::remove_file(s.p("listfail")).unwrap();
    let e = s.repo_work("w2", &[]);
    assert_eq!(e.code, Some(0), "{}", e.err);
    assert_eq!(s.clean_note("a"), None);
}

#[test]
fn a_cancelled_task_with_a_pull_request_gets_a_skipped_note_and_is_not_cleaned() {
    let s = Setup::new();
    s.until_pr_is_opened();
    let head = s.approved_commit("a");
    s.view("OPEN", "main", &head, None);
    s.cancel_a();
    assert!(s.work().ok);
    assert_eq!(s.state("a"), "cancelled");
    let want = format!(
        "skipped: pull request {URL} is recorded for this cancelled task; close it on GitHub, then clean up"
    );
    assert_eq!(s.clean_note("a").as_deref(), Some(want.as_str()));
    let branch = git(
        &s.repo,
        &["branch", "--list", &format!("hm/{}", s.thread("a"))],
    );
    assert!(!branch.is_empty(), "the branch is kept");
    let e = s.repo_work("w", &[]);
    assert_eq!(e.code, Some(1), "{}", e.err);
    assert_eq!(s.clean_note("a").as_deref(), Some(want.as_str()));
}

/// A rebased head R: the tree of `tree_of` on top of main's tip (not pushed).
fn rebased_head(s: &Setup, tree_of: &str) -> String {
    git(
        &s.repo,
        &[
            "commit-tree",
            &format!("{tree_of}^{{tree}}"),
            "-p",
            "main",
            "-m",
            "rebased",
        ],
    )
}

/// Task `a` is pr_open on `main`; returns its approved commit.
fn rebase_setup() -> (Setup, String) {
    let s = stacked(true);
    let a = s.approved_commit("a");
    s.view("OPEN", "main", &a, None);
    assert!(s.work().ok);
    (s, a)
}

fn merge_head(s: &Setup, r: &str) -> String {
    git(&s.repo, &["merge", "-q", "--no-ff", "-m", "merge", r]);
    git(&s.repo, &["push", "-q", "origin", "main"]);
    git(&s.repo, &["rev-parse", "HEAD"])
}

fn needs_squash_reason(s: &Setup, a: &str) {
    let (state, reason, ..) = s.task("a");
    assert_eq!(state, "needs_person");
    assert_eq!(
        reason.unwrap(),
        format!("pull request {URL} is merged but {a} is not in main (squash or rebase?)")
    );
}

#[test]
fn a_rebased_head_with_the_approved_tree_in_the_destination_is_merged() {
    let (s, a) = rebase_setup();
    let r = rebased_head(&s, &a);
    let m = merge_head(&s, &r);
    s.view("MERGED", "main", &r, Some(&m));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    let (state, reason, _, merge) = s.task("a");
    assert_eq!((state.as_str(), reason), ("merged", None));
    assert_eq!(merge.as_deref(), Some(m.as_str()));
    // A second pass leaves it as it is.
    assert!(s.work().ok);
    let (state, reason, _, merge) = s.task("a");
    assert_eq!((state.as_str(), reason), ("merged", None));
    assert_eq!(merge.as_deref(), Some(m.as_str()));
}

#[test]
fn a_changed_head_with_another_tree_merged_into_the_destination_needs_a_person() {
    let s = stacked(true);
    let a = s.approved_commit("a");
    assert!(s.work().ok);
    assert!(attempts_of(&s, "b").is_empty());
    let r = rebased_head(&s, "main");
    let m = merge_head(&s, &r);
    s.view("MERGED", "main", &r, Some(&m));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    needs_squash_reason(&s, &a);
    assert!(attempts_of(&s, "b").is_empty());
}

#[test]
fn a_changed_head_whose_request_was_squashed_into_the_destination_needs_a_person() {
    let (s, a) = rebase_setup();
    let r = rebased_head(&s, &a);
    let m = squash_into_main(&s, "a");
    s.view("MERGED", "main", &r, Some(&m));
    assert!(s.work().ok);
    needs_squash_reason(&s, &a);
}

#[test]
fn a_rebased_head_whose_merge_commit_is_not_in_the_destination_needs_a_person() {
    let (s, a) = rebase_setup();
    let r = rebased_head(&s, &a);
    let m = squash_locally(&s, "a");
    s.view("MERGED", "main", &r, Some(&m));
    assert!(s.work().ok);
    needs_squash_reason(&s, &a);
}

#[test]
fn a_task_left_needs_a_person_recovers_once_the_rebased_head_is_in_the_destination() {
    let (s, a) = rebase_setup();
    let r = rebased_head(&s, &a);
    s.view("MERGED", "main", &r, Some(&r));
    assert!(s.work().ok);
    needs_squash_reason(&s, &a);
    let m = merge_head(&s, &r);
    s.view("MERGED", "main", &r, Some(&m));
    assert!(s.work().ok);
    let (state, reason, _, merge) = s.task("a");
    assert_eq!((state.as_str(), reason), ("merged", None));
    assert_eq!(merge.as_deref(), Some(m.as_str()));
}

#[test]
fn a_needs_a_person_task_is_unchanged_while_the_destination_is_unreachable() {
    let (s, a) = rebase_setup();
    let r = rebased_head(&s, &a);
    s.view("MERGED", "main", &r, Some(&r));
    assert!(s.work().ok);
    let before = s.task("a");
    std::fs::rename(s.p("remote.git"), s.p("remote.away")).unwrap();
    assert!(s.work().ok);
    assert_eq!(s.task("a"), before);
    needs_squash_reason(&s, &a);
}

#[test]
fn not_cleaned_lines_follow_the_order_of_the_plan_tasks() {
    let s = Setup::with_plan(&[("b", ""), ("a", "")]);
    assert!(s.work().ok);
    for key in ["a", "b"] {
        let o = s
            .hm(&["cancel", &s.id, key, "--repo"])
            .arg(&s.repo)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        for f in ["run.db", "run.db-wal", "run.db-shm"] {
            let _ = std::fs::remove_file(s.run_dir(key).join(f));
        }
    }
    let o = s
        .hm(&["work", "--repo"])
        .arg(&s.repo)
        .arg("--run-root")
        .arg(s.p("runs"))
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    let at = |k: &str| {
        out.find(&format!("not cleaned  {}", s.thread(k)))
            .unwrap_or_else(|| panic!("{out}"))
    };
    assert!(at("b") < at("a"), "{out}");
}

#[test]
fn a_ready_entry_alone_leaves_repository_work_exiting_0() {
    let s = Setup::with_plan(&[("a", "")]);
    assert!(s.work().ok);
    s.by_hand("pr", "a");
    let head = s.approved_commit("a");
    s.view_mergeable("OPEN", "main", &head, None, Some("MERGEABLE"));
    let w = s.work();
    assert!(w.ok, "{}", w.err);
    assert_eq!(s.state("a"), "pr_open");
    let o = s
        .hm(&["queue", "--json", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let needs = v["needs_you"].as_array().unwrap();
    assert_eq!(needs.len(), 1, "{v}");
    assert_eq!(needs[0]["kind"], "ready", "{v}");
    let o = s
        .hm(&["work", "--repo"])
        .arg(&s.repo)
        .arg("--run-root")
        .arg(s.p("runs"))
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{o:?}");
}

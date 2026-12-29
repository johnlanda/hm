//! `hm work` through the binary, with scripted agents and a local bare
//! repository as the remote: the dispatch rules, the one-supervisor lock, and
//! restarts.

mod common;

use std::fs::File;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::TempDir;
use hm::{approval, work};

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

/// A configuration that publishes to `origin`.
fn config(max_parallel: u32, rounds: u32) -> String {
    format!(
        "version: 1\ngate: \"true\"\nthread:\n  rounds: {rounds}\nwork:\n  max_parallel: {max_parallel}\n\
         publish:\n  repo: org/repo\n  remote: origin\n  branch: main\n"
    )
}

/// A plan of tasks, each `(key, paths, needs)`.
fn plan_text(planned_at: Option<&str>, tasks: &[(&str, &str, &[&str])]) -> String {
    let mut out = String::from("version: 1\n");
    if let Some(p) = planned_at {
        out.push_str(&format!("planned_at: {p}\n"));
    }
    out.push_str("tasks:\n");
    for (key, path, needs) in tasks {
        out.push_str(&format!(
            "  - key: {key}\n    title: Title of {key}\n    why: w\n    change: [c]\n    \
             limits: [l]\n    done_when: [d]\n    paths: [{path}]\n    needs: [{}]\n",
            needs.join(", ")
        ));
    }
    out
}

struct Setup {
    root: TempDir,
    repo: PathBuf,
    path: String,
}

/// A running `hm work`, its output in files.
struct Work {
    child: Child,
    out: PathBuf,
    err: PathBuf,
}

struct Finished {
    ok: bool,
    code: Option<i32>,
    out: String,
    err: String,
}

impl Work {
    fn finish(mut self) -> Finished {
        let status = self.child.wait().unwrap();
        self.read(status.success(), status.code())
    }

    fn read(&self, ok: bool, code: Option<i32>) -> Finished {
        Finished {
            ok,
            code,
            out: std::fs::read_to_string(&self.out).unwrap_or_default(),
            err: std::fs::read_to_string(&self.err).unwrap_or_default(),
        }
    }
}

impl Setup {
    /// A repository pushed to the bare `remote.git` as `origin`, and scripted
    /// agents. The builder sleeps `sleep` seconds. A thread whose id contains
    /// `stall` gets a blocking review issue every round. Every builder start
    /// is logged in `starts`, with the number of threads between their
    /// builder's start and their review in `counts`.
    /// While the file `holdall` exists, every builder waits, whatever its id.
    fn new(config_text: &str, sleep: u32, stall: &str) -> Setup {
        let root = TempDir::new("work");
        let repo = root.0.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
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
        std::fs::create_dir_all(repo.join(".hm")).unwrap();
        std::fs::write(repo.join(".hm/config.yaml"), config_text).unwrap();
        let bin = root.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let d = root.0.display();
        script(
            &bin.join("claude"),
            &format!(
                "D={d}\n\
                 for a in \"$@\"; do\n  [ \"$a\" = --strict-mcp-config ] && {{ \
                 printf '{{\"session_id\":\"s\",\"result\":\"\",\"structured_output\":{{\"none\":\"no\"}}}}'; \
                 exit 0; }}\ndone\n\
                 t=$(basename \"$(dirname \"$PWD\")\")\nmkdir -p \"$D/live\"\n\
                 : > \"$D/live/$t\"\necho \"$t\" >> \"$D/starts\"\n\
                 git rev-parse HEAD > \"$D/head-$t\"\n\
                 ls \"$D/live\" | wc -l | tr -d ' ' >> \"$D/counts\"\n\
                 echo \"$(ls \"$D/live\" | tr '\\n' ' ')\" >> \"$D/together\"\n\
                 n=0; while [ -f \"$D/holdall\" ]; do n=$((n+1)); [ $n -gt 600 ] && {{ echo \"holdall was not removed within 60 s\" >&2; exit 1; }}; sleep 0.1; done\n\
                 [ -f \"$D/hold\" ] && case \"$t\" in *-a-1) while [ -f \"$D/hold\" ]; do sleep 0.1; done;; esac\n\
                 sleep {sleep}\n\
                 echo work >> work.txt\ngit add work.txt\n\
                 [ -f \"$D/protect\" ] && {{ mkdir -p .hm; echo x > .hm/x; git add .hm/x; }}\n\
                 [ -f \"$D/protect1\" ] && case \"$t\" in *-1) mkdir -p .hm; echo x > .hm/x; git add .hm/x;; esac\n\
                 git commit -q -m work\n\
                 [ -f \"$D/linger\" ] && while [ -f \"$D/linger\" ]; do sleep 0.1; done\n\
                 printf '{{\"type\":\"result\",\"session_id\":\"s1\",\"structured_output\":{{\"summary\":\"done\"}},\
                 \"modelUsage\":{{\"claude-sonnet-5-5\":{{\"inputTokens\":5,\"outputTokens\":6,\
                 \"costUSD\":0.5}}}}}}'\n"
            ),
        );
        script(
            &bin.join("codex"),
            &format!(
                "D={d}\nt=$(basename \"$(dirname \"$PWD\")\")\nrm -f \"$D/live/$t\"\n\
                 while [ $# -gt 0 ]; do\n  [ \"$1\" = -o ] && out=\"$2\"\n  shift\ndone\n\
                 c=$(git rev-parse HEAD)\nissues='[]'\nsound=true\n\
                 [ -f \"$D/unsound\" ] && sound=false\necho r >> \"$D/reviews\"\n\
                 case \"$t\" in *{stall}*) issues='[{{\"id\":\"i1\",\"severity\":\"blocking\",\
                 \"scope\":\"task\",\"summary\":\"bad\"}}]';; esac\n\
                 printf '{{\"commit\":\"%s\",\"approach_sound\":%s,\"summary\":\"s\",\"issues\":%s}}' \
                 \"$c\" \"$sound\" \"$issues\" > \"$out\"\n\
                 echo '{{\"type\":\"turn.completed\",\"usage\":{{\"input_tokens\":100,\
                 \"cached_input_tokens\":40,\"output_tokens\":7}}}}'\n"
            ),
        );
        // A `gh` that opens pull request 1 and 2 in turn and shows what the
        // file `view` holds.
        script(
            &root.0.join("gh"),
            "d=$(dirname \"$0\")\n\
             case \"$1 $2\" in\n\
             \"pr create\") echo \"$*\" >> \"$d/creates\"; n=$(($(cat \"$d/created\" 2>/dev/null || echo 0) + 1 )); \
             echo $n > \"$d/created\"; echo https://github.com/org/repo/pull/$n;;\n\
             \"pr view\") [ -f \"$d/view\" ] || exit 1; cat \"$d/view\";;\n\
             \"pr close\") echo \"$*\" >> \"$d/closed\"; exit 0;;\n\
             *) exit 9;;\nesac\n",
        );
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

    fn runs(&self) -> PathBuf {
        self.p("runs")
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

    /// Import a plan without approving it; returns its id.
    fn import(&self, text: &str) -> String {
        std::fs::write(self.p("plan.yaml"), text).unwrap();
        let o = self
            .hm(&["plan", "import", "plan.yaml", "--repo"])
            .arg(&self.repo)
            .current_dir(&self.root.0)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    fn approve(&self, id: &str) {
        let o = self
            .hm(&["plan", "approve", id, "--repo"])
            .arg(&self.repo)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    }

    /// Import and approve a plan; returns its id.
    fn plan(&self, text: &str) -> String {
        let id = self.import(text);
        self.approve(&id);
        id
    }

    /// `hm work` with no plan id and `extra` options, its output in files.
    fn spawn_repo(&self, tag: &str, extra: &[&str]) -> Work {
        self.spawn_repo_path(tag, extra, &self.path)
    }

    /// `spawn_repo` with `path` as the child's PATH.
    fn spawn_repo_path(&self, tag: &str, extra: &[&str], path: &str) -> Work {
        let out = self.p(&format!("{tag}.out"));
        let err = self.p(&format!("{tag}.err"));
        let child = self
            .hm(&["work", "--repo"])
            .env("PATH", path)
            .arg(&self.repo)
            .arg("--run-root")
            .arg(self.runs())
            .args(extra)
            .stdin(Stdio::null())
            .stdout(File::create(&out).unwrap())
            .stderr(File::create(&err).unwrap())
            .spawn()
            .unwrap();
        Work { child, out, err }
    }

    /// `hm work` with no plan id, until it exits.
    fn work_all(&self) -> Finished {
        self.spawn_repo("all", &[]).finish()
    }

    /// The text `hm work` records in its lock file.
    fn lock_holder(&self) -> String {
        std::fs::read_to_string(self.repo.join(".git/hm/work.lock")).unwrap()
    }

    fn spawn(&self, id: &str, tag: &str) -> Work {
        self.spawn_with(id, tag, &[])
    }

    fn spawn_with(&self, id: &str, tag: &str, extra: &[&str]) -> Work {
        self.spawn_with_path(id, tag, extra, &self.path)
    }

    /// `spawn_with` with `path` as the child's PATH.
    fn spawn_with_path(&self, id: &str, tag: &str, extra: &[&str], path: &str) -> Work {
        let out = self.p(&format!("{tag}.out"));
        let err = self.p(&format!("{tag}.err"));
        let child = self
            .hm(&["work", id, "--repo"])
            .env("PATH", path)
            .arg(&self.repo)
            .arg("--run-root")
            .arg(self.runs())
            .args(extra)
            .stdin(Stdio::null())
            .stdout(File::create(&out).unwrap())
            .stderr(File::create(&err).unwrap())
            .spawn()
            .unwrap();
        Work { child, out, err }
    }

    fn work(&self, id: &str) -> Finished {
        self.spawn(id, "work").finish()
    }

    fn lines(&self, name: &str) -> Vec<String> {
        std::fs::read_to_string(self.p(name))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    /// The most threads that were between a builder's start and their
    /// review at the time a builder started.
    fn max_running(&self) -> u32 {
        self.lines("counts")
            .iter()
            .map(|l| l.trim().parse().unwrap())
            .max()
            .unwrap_or(0)
    }

    fn db(&self) -> rusqlite::Connection {
        approval::open(&self.repo).unwrap()
    }

    /// `(state, reason)` of a task.
    fn task(&self, plan: &str, key: &str) -> (String, Option<String>) {
        self.db()
            .query_row(
                "SELECT state, reason FROM tasks WHERE plan_id = ?1 AND key = ?2",
                [plan, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    fn attempts(&self) -> i64 {
        self.db()
            .query_row("SELECT COUNT(*) FROM attempts", [], |r| r.get(0))
            .unwrap()
    }

    fn open_attempts(&self) -> usize {
        work::open_attempts(&self.db()).unwrap().len()
    }

    fn wait_for_starts(&self, n: usize) {
        let until = Instant::now() + Duration::from_secs(60);
        while self.lines("starts").len() < n {
            assert!(Instant::now() < until, "builders did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// An attempt recorded for task `key` of plan `id`, with no run folder.
    fn record(&self, id: &str, key: &str, start: &str) {
        let plan = hm::plan::load_stored(id, &self.repo).unwrap();
        let approval = approval::latest(&self.repo, id).unwrap().unwrap();
        let task = plan.tasks.iter().find(|t| t.key == key).unwrap();
        let cfg = hm::config::load(&self.repo).unwrap().unwrap();
        let mut conn = self.db();
        work::ensure_tasks(&mut conn, id, &plan).unwrap();
        work::record_attempt(
            &mut conn,
            &work::NewAttempt {
                plan_id: id,
                key,
                approval_id: approval.id,
                run_root: &self.runs(),
                start_commit: start,
                task_text: &hm::plan::render(task),
                task_hash: &hm::plan::task_hash(task).unwrap(),
                config_text: &cfg.render().unwrap(),
                publish_json: &serde_json::to_string(&approval.destination).unwrap(),
                max_starts: 2,
                parent_key: None,
            },
        )
        .unwrap();
    }
}

fn kill(mut w: Work) {
    w.child.kill().unwrap();
    w.child.wait().unwrap();
}

fn lines_of(f: &Finished) -> Vec<&str> {
    f.out.lines().collect()
}

#[test]
fn three_independent_tasks_run_two_at_a_time_and_all_are_approved() {
    let s = Setup::new(&config(2, 3), 1, "NEVER");
    let id = s.plan(&plan_text(
        None,
        &[("a", "pa", &[]), ("b", "pb", &[]), ("c", "pc", &[])],
    ));
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(lines_of(&f), ["a  approved", "b  approved", "c  approved"]);
    assert_eq!(s.max_running(), 2, "{:?}", s.lines("counts"));
    assert_eq!(s.lines("starts").len(), 3);
    // The recorded address is the one the child was started with.
    let run_json: serde_json::Value = serde_json::from_slice(
        &std::fs::read(s.runs().join(format!("{id}-a-1/run.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(
        run_json["publish"]["push_url"],
        s.p("remote.git").to_str().unwrap()
    );
    assert_eq!(s.open_attempts(), 0);
    for k in ["a", "b", "c"] {
        assert_eq!(s.task(&id, k).0, "approved");
    }
    // The inputs the child was started from are in its run folder.
    let dir = s.runs().join(format!("{id}-a-1"));
    assert!(
        std::fs::read_to_string(dir.join("task.md"))
            .unwrap()
            .starts_with("# Title of a")
    );
    assert!(
        std::fs::read_to_string(dir.join("config.yaml"))
            .unwrap()
            .contains("max_parallel: 2")
    );
    assert!(dir.join("supervisor.log").exists());
    // Each attempt's builder and reviewer runs left rows tied to it.
    for (role, model, input) in [("builder", "claude-sonnet-5-5", 5), ("reviewer", "", 60)] {
        let (n, m, i): (i64, Option<String>, Option<i64>) = s
            .db()
            .query_row(
                "SELECT COUNT(*), MIN(model), MIN(input_tokens) FROM usage
                 WHERE role = ?1 AND plan_id = ?2 AND task_key = 'a' AND attempt = 1
                   AND thread_id = ?3",
                rusqlite::params![role, id, format!("{id}-a-1")],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert!(n >= 1, "{role}");
        assert_eq!(m.unwrap_or_default(), model, "{role}");
        assert_eq!(i, Some(input), "{role}");
    }
}

#[test]
fn tasks_with_overlapping_paths_do_not_run_together() {
    let s = Setup::new(&config(4, 3), 1, "NEVER");
    let id = s.plan(&plan_text(
        None,
        &[
            ("a", "src", &[]),
            ("b", "src/x.rs", &[]),
            ("c", "other", &[]),
        ],
    ));
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    // b overlaps a, which is approved and not merged: it stays planned.
    assert_eq!(lines_of(&f), ["a  approved", "b  planned", "c  approved"]);
    assert_eq!(s.max_running(), 2, "{:?}", s.lines("counts"));
    assert_eq!(s.lines("starts").len(), 2);
    let together = s.lines("together");
    assert!(
        together
            .iter()
            .any(|l| l.contains("-a-") && l.contains("-c-"))
    );
    // Once a is merged, b starts.
    s.db()
        .execute(
            "UPDATE tasks SET state = 'merged' WHERE plan_id = ?1 AND key = 'a'",
            [&id],
        )
        .unwrap();
    let f = s.work(&id);
    assert!(f.code == Some(1) || f.ok, "{}", f.err);
    assert_eq!(s.task(&id, "b").0, "approved");
    assert_eq!(s.lines("starts").len(), 3);
}

#[test]
fn a_second_hm_work_exits_at_once() {
    let s = Setup::new(&config(2, 3), 3, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let first = s.spawn(&id, "first");
    s.wait_for_starts(1);
    let began = Instant::now();
    let second = s.work(&id);
    assert!(!second.ok);
    assert!(began.elapsed() < Duration::from_secs(2));
    assert!(second.err.contains("work.lock"), "{}", second.err);
    assert!(second.err.contains("pid"), "{}", second.err);
    // The first one is not disturbed.
    let f = first.finish();
    assert!(f.ok, "{}", f.err);
    assert_eq!(lines_of(&f), ["a  approved"]);
    assert_eq!(s.lines("starts").len(), 1);
}

#[test]
fn hm_work_starts_while_another_process_takes_and_releases_a_shared_lock() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let lock = s.repo.join(".git/hm/work.lock");
    std::fs::write(&lock, "").unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let looping = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            // As `hm queue` does: a shared lock, let go at once, again and again.
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(file) = File::open(&lock)
                    && file.try_lock_shared().is_ok()
                {
                    let _ = file.unlock();
                }
            }
        })
    };
    let f = s.work(&id);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    looping.join().unwrap();
    assert!(f.ok, "{}", f.err);
    assert_eq!(lines_of(&f), ["a  approved"]);
    assert_eq!(s.lines("starts").len(), 1);
}

/// The lock is released once a fake `git` shows that `hm work` has answered
/// its second `rev-parse --git-common-dir`, the one right before the first
/// try. Limits: hm leaves no trace of a failed try, so this cannot prove the
/// retry happened, only that the lock was held when the step was reached; and
/// the unlock must still land within the retry window of about 80 ms
/// (`LOCK_TRIES` x `LOCK_RETRY`), so a test thread that stalls longer than
/// that can still fail it.
#[test]
fn hm_work_retries_a_lock_that_is_held_for_a_moment() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let path = s.repo.join(".git/hm/work.lock");
    let held = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .unwrap();
    held.try_lock().unwrap();
    let found = Command::new("sh")
        .args(["-c", "command -v git"])
        .env("PATH", &s.path)
        .output()
        .unwrap();
    assert!(found.status.success(), "{found:?}");
    let real = String::from_utf8(found.stdout).unwrap().trim().to_string();
    assert!(Path::new(&real).is_absolute(), "git at {real:?}");
    let gitbin = s.p("gitbin");
    std::fs::create_dir(&gitbin).unwrap();
    let d = s.root.0.display();
    script(
        &gitbin.join("git"),
        &format!(
            "{real} \"$@\"\ns=$?\ncase \" $* \" in *\" rev-parse --git-common-dir \"*) echo x >> \"{d}/common-dir\";; esac\nexit $s\n"
        ),
    );
    let path_with_fake = format!("{}:{}", gitbin.display(), s.path);
    let work = s.spawn_with_path(&id, "retry", &[], &path_with_fake);
    let start = std::time::Instant::now();
    while s.lines("common-dir").len() < 2 {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "hm work did not reach the lock step within 60 s"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    held.unlock().unwrap();
    let f = work.finish();
    assert!(f.ok, "{}", f.err);
    assert_eq!(s.lines("starts").len(), 1);
}

#[test]
fn an_edited_plan_is_refused_before_any_thread_starts() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let stored = std::fs::canonicalize(s.repo.join(".git/hm/plans"))
        .unwrap()
        .join(&id)
        .join("plan.yaml");
    common::write_editable(
        &stored,
        plan_text(None, &[("a", "pa", &[]), ("b", "pb", &[])]),
    );
    let f = s.work(&id);
    assert!(!f.ok);
    assert!(f.err.contains("not as approved"), "{}", f.err);
    assert_eq!(s.attempts(), 0);
    assert!(s.lines("starts").is_empty());
    // No run folder was made for a thread.
    assert_eq!(std::fs::read_dir(s.runs()).map_or(0, |d| d.count()), 0);
    assert!(git(&s.repo, &["branch", "--list", "hm/*"]).is_empty());
}

/// Wait until the thread's run folder shows an outcome.
fn wait_for_outcome(s: &Setup, thread: &str) {
    let log = s.runs().join(format!("{thread}/supervisor.log"));
    let until = Instant::now() + Duration::from_secs(60);
    while !std::fs::read_to_string(&log).is_ok_and(|l| l.contains("outcome:")) {
        assert!(Instant::now() < until, "the thread did not finish");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn stored_plan(s: &Setup, id: &str) -> PathBuf {
    std::fs::canonicalize(s.repo.join(".git/hm/plans"))
        .unwrap()
        .join(id)
        .join("plan.yaml")
}

#[test]
fn a_plan_that_is_not_approved_at_start_changes_nothing_and_leaves_attempts_open() {
    let s = Setup::new(&config(2, 3), 2, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let first = s.spawn(&id, "first");
    s.wait_for_starts(1);
    kill(first);
    assert_eq!(s.open_attempts(), 1);
    let edited = plan_text(None, &[("a", "pa", &[]), ("b", "pb", &[])]);
    common::write_editable(stored_plan(&s, &id), &edited);
    let f = s.work(&id);
    assert!(!f.ok);
    assert!(f.err.contains("approved"), "{}", f.err);
    // Even once the child has finished, the attempt is not recorded.
    wait_for_outcome(&s, &format!("{id}-a-1"));
    let f = s.work(&id);
    assert!(!f.ok);
    assert_eq!(s.open_attempts(), 1);
    assert_eq!(s.attempts(), 1);
    assert_eq!(s.lines("starts").len(), 1);
    let o = s
        .hm(&["plan", "approve", &id, "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(s.open_attempts(), 0);
    assert_eq!(s.task(&id, "a").0, "approved");
    assert_eq!(lines_of(&f), ["a  approved", "b  approved"]);
}

#[test]
fn a_plan_edited_after_the_first_dispatch_stops_new_starts_but_outcomes_are_recorded() {
    let s = Setup::new(&config(2, 3), 2, "NEVER");
    let tasks: &[(&str, &str, &[&str])] = &[("a", "pa", &[]), ("b", "pb", &[]), ("c", "pc", &[])];
    let id = s.plan(&plan_text(None, tasks));
    // Thread a stays open until released; b finishes on its own.
    std::fs::write(s.p("hold"), "").unwrap();
    let mut w = s.spawn(&id, "first");
    s.wait_for_starts(2);
    let edited = plan_text(None, tasks) + "# edited\n";
    common::write_editable(stored_plan(&s, &id), edited);
    // b's outcome is recorded, which triggers the failing verification, while
    // a is still open.
    let until = Instant::now() + Duration::from_secs(60);
    while s.task(&id, "b").0 != "approved" {
        assert!(Instant::now() < until, "b was not recorded");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert!(w.child.try_wait().unwrap().is_none(), "exited with a open");
    assert_eq!(s.open_attempts(), 1);
    std::fs::remove_file(s.p("hold")).unwrap();
    let f = w.finish();
    assert!(!f.ok);
    assert!(f.err.contains("differs from the approved"), "{}", f.err);
    assert_eq!(s.task(&id, "a").0, "approved");
    assert_eq!(s.task(&id, "c").0, "planned");
    assert_eq!(s.open_attempts(), 0);
    assert_eq!(s.attempts(), 2);
    assert_eq!(s.lines("starts").len(), 2);
}

#[test]
fn a_failed_fetch_stops_new_starts_but_the_running_thread_is_recorded() {
    let s = Setup::new(&config(2, 3), 1, "NEVER");
    let tasks: &[(&str, &str, &[&str])] = &[("a", "pa", &[]), ("b", "pb", &[])];
    let id = s.plan(&plan_text(None, tasks));
    // a has an open, held attempt; the recorded push address no longer leads
    // anywhere when b's fetch runs.
    let start = git(&s.repo, &["rev-parse", "main"]);
    s.record(&id, "a", &start);
    std::fs::write(s.p("hold"), "").unwrap();
    std::fs::rename(s.p("remote.git"), s.p("gone.git")).unwrap();
    let mut w = s.spawn(&id, "first");
    s.wait_for_starts(1);
    let until = Instant::now() + Duration::from_secs(60);
    while !std::fs::read_to_string(&w.err).is_ok_and(|e| e.contains("no further task will start")) {
        assert!(Instant::now() < until, "no halt message");
        std::thread::sleep(Duration::from_millis(50));
    }
    // The run waits for a instead of exiting.
    std::thread::sleep(Duration::from_millis(1500));
    assert!(w.child.try_wait().unwrap().is_none(), "exited with a open");
    assert_eq!(s.open_attempts(), 1);
    std::fs::remove_file(s.p("hold")).unwrap();
    let f = w.finish();
    assert!(f.err.contains("no further task will start"), "{}", f.err);
    assert_eq!(s.task(&id, "a").0, "approved");
    assert_eq!(s.task(&id, "b").0, "planned");
    assert_eq!(s.attempts(), 1);
    assert_eq!(s.open_attempts(), 0);
    assert_eq!(s.lines("starts").len(), 1);
}

#[test]
fn a_plan_that_was_never_approved_leaves_no_work_database() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    std::fs::write(s.p("plan.yaml"), plan_text(None, &[("a", "pa", &[])])).unwrap();
    let o = s
        .hm(&["plan", "import", "plan.yaml", "--repo"])
        .arg(&s.repo)
        .current_dir(&s.root.0)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let id = String::from_utf8_lossy(&o.stdout).trim().to_string();
    let db = s.repo.join(".git/hm/work.db");
    assert!(!db.exists());
    let f = s.work(&id);
    assert!(!f.ok);
    assert!(f.err.contains("never approved"), "{}", f.err);
    assert!(!db.exists());
}

#[test]
fn a_withdrawn_plan_that_does_not_load_gives_no_halt_and_exit_zero() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.import(&plan_text(None, &[("a", "pa", &[])]));
    let o = s
        .hm(&["plan", "dismiss", &id, "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    common::write_editable(stored_plan(&s, &id), "not: [a plan");
    let f = s.work_all();
    assert_eq!(f.code, Some(0), "{}", f.err);
    assert!(f.out.is_empty(), "{}", f.out);
    assert!(!f.err.contains("does not load"), "{}", f.err);
    assert!(!f.err.contains("halt"), "{}", f.err);
}

#[test]
fn no_run_folder_is_made_when_the_attempt_is_refused() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let start = git(&s.repo, &["rev-parse", "main"]);
    // Both starts the task is allowed are used, and the task is planned.
    for _ in 0..2 {
        s.record(&id, "a", &start);
        let c = s.db();
        c.execute("UPDATE attempts SET outcome = 'stalled'", [])
            .unwrap();
        c.execute("UPDATE tasks SET state = 'planned'", []).unwrap();
    }
    // An existing run root with an old time: creating and removing a folder
    // in it would change that time.
    std::fs::create_dir_all(s.runs()).unwrap();
    let old = std::time::UNIX_EPOCH + Duration::from_secs(1000);
    File::open(s.runs()).unwrap().set_modified(old).unwrap();
    let f = s.work(&id);
    assert!(!f.ok);
    assert!(f.err.contains("starts"), "{}", f.err);
    assert_eq!(
        std::fs::metadata(s.runs()).unwrap().modified().unwrap(),
        old
    );
    assert!(!s.runs().join(format!("{id}-a-3")).exists());
    assert!(s.lines("starts").is_empty());
}

#[test]
fn a_run_folder_of_another_thread_is_not_adopted() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[]), ("b", "pb", &[])]));
    let start = git(&s.repo, &["rev-parse", "main"]);
    s.record(&id, "a", &start);
    let dir = s.runs().join(format!("{id}-a-1"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("run.json"),
        format!(
            "{{\"id\":\"{id}-a-1\",\"repo\":\"{}\",\"base_commit\":\"{}\"}}",
            s.p("elsewhere").display(),
            start
        ),
    )
    .unwrap();
    let f = s.work(&id);
    // The task goes to a person and the others continue.
    assert!(f.ok, "{}", f.err);
    assert!(f.err.contains("does not belong"), "{}", f.err);
    assert!(
        f.out
            .contains("a  needs_person  run folder cannot be adopted"),
        "{}",
        f.out
    );
    assert!(f.out.contains("b  approved"), "{}", f.out);
    assert_eq!(s.lines("starts"), [format!("{id}-b-1")]);
    assert_eq!(s.open_attempts(), 0);
}

#[test]
fn a_running_threads_paths_are_those_it_started_with() {
    let s = Setup::new(&config(4, 3), 3, "NEVER");
    let one = s.plan(&plan_text(None, &[("a", "src", &[])]));
    let first = s.spawn(&one, "first");
    s.wait_for_starts(1);
    kill(first);
    // A second plan, and an edit of the first plan's file.
    let two = s.plan(&plan_text(None, &[("b", "src/x.rs", &[])]));
    let stored = std::fs::canonicalize(s.repo.join(".git/hm/plans"))
        .unwrap()
        .join(&one)
        .join("plan.yaml");
    common::write_editable(&stored, plan_text(None, &[("a", "elsewhere", &[])]));
    let f = s.work(&two);
    assert!(!f.ok);
    assert!(f.err.contains("has changed since"), "{}", f.err);
    assert_eq!(s.lines("starts").len(), 1);
    // The detached child must finish before the fixture is removed.
    let log = s.runs().join(format!("{one}-a-1/supervisor.log"));
    let until = Instant::now() + Duration::from_secs(60);
    while !std::fs::read_to_string(&log).is_ok_and(|l| l.contains("outcome:")) {
        assert!(Instant::now() < until, "the thread did not finish");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Plan one's task `a` is started and held open (its supervisor is killed, its
/// thread goes on), `change` alters what is stored or edited, then `hm work`
/// on a second plan must pass the check of the open attempt and run `b`.
fn open_attempt_that_is_not_an_edit(change: impl FnOnce(&Setup, &str)) {
    let s = Setup::new(&config(4, 3), 0, "NEVER");
    let one = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    std::fs::write(s.p("hold"), "").unwrap();
    let first = s.spawn(&one, "first");
    s.wait_for_starts(1);
    kill(first);
    let two = s.plan(&plan_text(None, &[("b", "pb", &[])]));
    change(&s, &one);
    let w = s.spawn(&two, "second");
    // b starts only after the open attempt of plan one passed the check.
    s.wait_for_starts(2);
    std::fs::remove_file(s.p("hold")).unwrap();
    let f = w.finish();
    assert!(f.ok, "{}", f.err);
    assert!(!f.err.contains("has changed since"), "{}", f.err);
    assert_eq!(s.task(&two, "b").0, "approved");
    assert_eq!(s.task(&one, "a").0, "approved");
    assert_eq!(s.open_attempts(), 0);
}

#[test]
fn opening_a_database_without_task_hash_adds_it_and_keeps_the_attempts() {
    let s = Setup::new(&config(1, 1), 0, "NEVER");
    let dir = s.repo.join(".git/hm");
    std::fs::create_dir_all(&dir).unwrap();
    let legacy = rusqlite::Connection::open(dir.join("work.db")).unwrap();
    legacy
        .execute_batch(
            "CREATE TABLE attempts (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, plan_id TEXT NOT NULL,
                 key TEXT NOT NULL, number INTEGER NOT NULL,
                 thread_id TEXT NOT NULL UNIQUE, run_dir BLOB NOT NULL,
                 start_commit TEXT NOT NULL, task_text TEXT NOT NULL,
                 config_json TEXT NOT NULL, publish_json TEXT NOT NULL,
                 approval_id INTEGER NOT NULL,
                 outcome TEXT CHECK (outcome IN ('approved','stalled')),
                 approved_commit TEXT, created_at INTEGER NOT NULL,
                 UNIQUE (plan_id, key, number));
             INSERT INTO attempts (plan_id, key, number, thread_id, run_dir,
                 start_commit, task_text, config_json, publish_json, approval_id,
                 created_at)
             VALUES ('p1', 'a', 1, 'p1-a-1', x'2f72', 'abc', 'text', '{}', '{}', 1, 0);",
        )
        .unwrap();
    drop(legacy);
    let conn = s.db();
    let row: (String, Option<String>) = conn
        .query_row("SELECT thread_id, task_hash FROM attempts", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(row, ("p1-a-1".to_string(), None));
    let open = work::open_attempts(&conn).unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].task_hash, None);
}

#[test]
fn opening_a_database_with_config_json_renames_it_to_config_text() {
    let s = Setup::new(&config(1, 1), 0, "NEVER");
    let dir = s.repo.join(".git/hm");
    std::fs::create_dir_all(&dir).unwrap();
    let legacy = rusqlite::Connection::open(dir.join("work.db")).unwrap();
    legacy
        .execute_batch(
            "CREATE TABLE attempts (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, plan_id TEXT NOT NULL,
                 key TEXT NOT NULL, number INTEGER NOT NULL,
                 thread_id TEXT NOT NULL UNIQUE, run_dir BLOB NOT NULL,
                 start_commit TEXT NOT NULL, task_text TEXT NOT NULL,
                 config_json TEXT NOT NULL, publish_json TEXT NOT NULL,
                 approval_id INTEGER NOT NULL,
                 outcome TEXT CHECK (outcome IN ('approved','stalled')),
                 approved_commit TEXT, created_at INTEGER NOT NULL,
                 task_hash TEXT, UNIQUE (plan_id, key, number));
             INSERT INTO attempts (plan_id, key, number, thread_id, run_dir,
                 start_commit, task_text, config_json, publish_json, approval_id,
                 created_at)
             VALUES ('p1', 'a', 1, 'p1-a-1', x'2f72', 'abc', 'text',
                 'name: x\nk: [1, 2]\n', '{}', 1, 0);",
        )
        .unwrap();
    drop(legacy);
    let check = |conn: &rusqlite::Connection| {
        let text: String = conn
            .query_row("SELECT config_text FROM attempts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(text, "name: x\nk: [1, 2]\n");
        let old: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('attempts') WHERE name = 'config_json'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(old, 0);
        assert_eq!(work::open_attempts(conn).unwrap().len(), 1);
        assert_eq!(work::open_attempts(conn).unwrap()[0].config_text, text);
    };
    check(&s.db());
    check(&s.db());
}

#[test]
fn a_different_stored_text_with_the_same_task_hash_is_not_an_edit() {
    open_attempt_that_is_not_an_edit(|s, _| {
        s.db()
            .execute("UPDATE attempts SET task_text = 'an older rendering'", [])
            .unwrap();
    });
}

#[test]
fn an_attempt_with_no_task_hash_is_not_an_edit() {
    open_attempt_that_is_not_an_edit(|s, one| {
        common::write_editable(
            stored_plan(s, one),
            plan_text(None, &[("a", "elsewhere", &[])]),
        );
        s.db()
            .execute("UPDATE attempts SET task_hash = NULL", [])
            .unwrap();
    });
}

#[test]
fn an_attempt_of_another_plan_is_left_open_when_the_selected_plan_is_not_approved() {
    let s = Setup::new(&config(4, 3), 1, "NEVER");
    let one = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let start = git(&s.repo, &["rev-parse", "main"]);
    s.record(&one, "a", &start);
    let two = s.plan(&plan_text(None, &[("b", "pb", &[])]));
    let stored = std::fs::canonicalize(s.repo.join(".git/hm/plans"))
        .unwrap()
        .join(&two)
        .join("plan.yaml");
    common::write_editable(&stored, plan_text(None, &[("b", "other", &[])]));
    let f = s.work(&two);
    // Plan two is refused first: plan one's attempt stays open, not started.
    assert!(!f.ok);
    assert!(f.err.contains("approved"), "{}", f.err);
    assert_eq!(s.open_attempts(), 1);
    assert!(s.lines("starts").is_empty());
}

#[test]
fn a_stalled_thread_leaves_its_task_with_a_person_and_the_others_continue() {
    let s = Setup::new(&config(2, 1), 0, "-b-");
    let id = s.plan(&plan_text(
        None,
        &[("a", "pa", &[]), ("b", "pb", &[]), ("c", "pc", &[])],
    ));
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(
        lines_of(&f),
        ["a  approved", "b  needs_person  stalled", "c  approved"]
    );
    assert_eq!(
        s.task(&id, "b"),
        ("needs_person".into(), Some("stalled".into()))
    );
    assert_eq!(s.open_attempts(), 0);
}

fn queue_out(s: &Setup, json: bool) -> String {
    let mut cmd = s.hm(&["queue", "--repo"]);
    cmd.arg(&s.repo);
    if json {
        cmd.arg("--json");
    }
    let o = cmd.output().unwrap();
    assert!(o.status.success(), "{o:?}");
    String::from_utf8_lossy(&o.stdout).to_string()
}

#[test]
fn an_unsound_verdict_sends_the_task_to_a_person() {
    let s = Setup::new(&config(1, 3), 0, "-a-1");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    std::fs::write(s.p("unsound"), "").unwrap();
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    let reason = "reviewer found the approach unsound";
    assert_eq!(
        s.task(&id, "a"),
        ("needs_person".into(), Some(reason.into()))
    );
    assert_eq!(s.lines("reviews").len(), 1);
    let outcome: String = s
        .db()
        .query_row("SELECT outcome FROM attempts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(outcome, "stalled");
    let text = queue_out(&s, false);
    assert!(
        text.contains(&format!("a  needs_person  {reason}  blocking per round: 1")),
        "{text}"
    );
    assert!(
        text.contains(&format!("a of {id} needs you: {reason}")),
        "{text}"
    );
    let v: serde_json::Value = serde_json::from_str(&queue_out(&s, true)).unwrap();
    let task = &v["plans"][0]["tasks"][0];
    assert_eq!(task["reason"], reason);
    assert_eq!(task["actions"], serde_json::json!(["cancel", "continue"]));
    let entry = v["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == format!("needs_person:{id}:a"))
        .unwrap();
    assert_eq!(entry["kind"], "needs_person");
    assert_eq!(entry["actions"], serde_json::json!(["cancel", "continue"]));
}

#[test]
fn an_unsound_task_can_be_continued() {
    let s = Setup::new(&config(1, 3), 0, "-a-1");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    std::fs::write(s.p("unsound"), "").unwrap();
    assert!(s.work(&id).ok);
    std::fs::remove_file(s.p("unsound")).unwrap();
    let o = s.cont(&id, "a");
    assert!(o.status.success(), "{o:?}");
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(s.task(&id, "a"), ("approved".into(), None));
}

#[test]
fn a_thread_approved_with_a_change_to_dot_hm_goes_to_a_person() {
    let s = Setup::new(&config(1, 1), 0, "-none-");
    std::fs::write(s.p("protect"), "").unwrap();
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    let why = "approved commit changes protected paths: .hm/x";
    assert_eq!(s.task(&id, "a"), ("needs_person".into(), Some(why.into())));
    assert!(
        f.err.contains(&format!("hm work: {id}-a-1: {why}")),
        "{}",
        f.err
    );
    let outcome: Option<String> = s
        .db()
        .query_row("SELECT outcome FROM attempts", [], |r| r.get(0))
        .unwrap();
    assert_ne!(outcome.as_deref(), Some("approved"));
    assert_eq!(s.open_attempts(), 0);
}

#[test]
fn tasks_waiting_on_an_unmerged_task_are_listed_and_the_exit_is_zero() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[]), ("b", "pb", &["a"])]));
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(
        lines_of(&f),
        ["a  approved", "b  planned  needs a, which is approved"]
    );
    assert_eq!(s.lines("starts").len(), 1);
}

#[test]
fn a_task_whose_plan_commit_is_not_behind_the_remote_goes_to_a_person() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    // A commit that the remote's branch does not contain.
    git(
        &s.repo,
        &["commit", "-q", "--allow-empty", "-m", "unpushed"],
    );
    let planned = git(&s.repo, &["rev-parse", "HEAD"]);
    let id = s.plan(&plan_text(
        Some(&planned),
        &[("a", "pa", &[]), ("b", "pb", &[])],
    ));
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert!(
        f.out.contains("a  needs_person  the start commit"),
        "{}",
        f.out
    );
    assert!(
        f.out.contains("does not descend from planned_at"),
        "{}",
        f.out
    );
    assert_eq!(s.attempts(), 0);
    assert!(s.lines("starts").is_empty());
}

#[test]
fn an_existing_branch_or_a_closed_backlog_entry_sends_the_task_to_a_person() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    git(&s.repo, &["branch", "hm/p1-a-1"]);
    let o = s
        .hm(&["backlog", "add", "--title", "t", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let o = s
        .hm(&["backlog", "close", "--id", "1", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let mut text = plan_text(None, &[("a", "pa", &[]), ("b", "pb", &[])]);
    text.push_str("    backlog: [1]\n");
    let id = s.plan(&text);
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(
        lines_of(&f),
        [
            "a  needs_person  branch hm/p1-a-1 already exists",
            "b  needs_person  backlog entry 1 is not open"
        ]
    );
    assert!(s.lines("starts").is_empty());
}

#[test]
fn a_killed_supervisor_leaves_threads_that_the_next_one_waits_for() {
    let s = Setup::new(&config(2, 3), 3, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[]), ("b", "pb", &[])]));
    let first = s.spawn(&id, "first");
    s.wait_for_starts(2);
    kill(first);
    assert_eq!(s.open_attempts(), 2);
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(lines_of(&f), ["a  approved", "b  approved"]);
    // Each thread's builder ran once: the threads were not started again.
    assert_eq!(s.lines("starts").len(), 2, "{:?}", s.lines("starts"));
    assert_eq!(s.open_attempts(), 0);
}

#[test]
fn an_attempt_recorded_with_no_run_folder_is_started() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let start = git(&s.repo, &["rev-parse", "main"]);
    s.record(&id, "a", &start);
    assert!(!s.runs().exists());
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(lines_of(&f), ["a  approved"]);
    assert_eq!(s.lines("starts"), [format!("{id}-a-1")]);
    assert_eq!(s.attempts(), 1);
}

#[test]
fn an_attempt_whose_child_keeps_failing_ends_with_a_person() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[]), ("b", "pb", &[])]));
    // A start commit that does not exist, so `hm run` fails every time.
    s.record(&id, "a", &"0".repeat(40));
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(
        lines_of(&f),
        ["a  needs_person  could not be started", "b  approved"]
    );
    let outcome: String = s
        .db()
        .query_row(
            "SELECT outcome FROM attempts WHERE thread_id = ?1",
            [format!("{id}-a-1")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(outcome, "stalled");
    // Started twice, no more: the log holds one failure per start.
    let log = std::fs::read_to_string(s.runs().join(format!("{id}-a-1/supervisor.log"))).unwrap();
    assert_eq!(log.matches("is not a commit").count(), 2, "{log}");
}

#[test]
fn run_takes_a_configuration_file_and_a_push_address() {
    let s = Setup::new("version: 1\ngate: \"false\"\n", 0, "NEVER");
    std::fs::write(s.p("task.md"), "# Do it\n\nDo the thing.").unwrap();
    std::fs::write(s.p("other.yaml"), config(1, 3)).unwrap();
    let run = |extra: &[&str], dir: &str| {
        s.hm(&["run", "--id", dir, "--repo"])
            .arg(&s.repo)
            .arg("--task")
            .arg(s.p("task.md"))
            .arg("--run-dir")
            .arg(s.p(dir))
            .args(extra)
            .output()
            .unwrap()
    };
    // The repository's file has no publish: an address has nothing to go in.
    let o = run(&["--push-url", "/elsewhere.git"], "r0");
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--push-url"));
    assert!(!s.p("r0").join("run.json").exists());
    let other = s.p("other.yaml");
    let o = run(
        &[
            "--config",
            other.to_str().unwrap(),
            "--push-url",
            "/elsewhere.git",
        ],
        "r1",
    );
    assert!(o.status.success(), "{o:?}");
    let run_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(s.p("r1/run.json")).unwrap()).unwrap();
    // The file's gate ("true") ran, not the repository's ("false"); the
    // address is the one given, not the remote's.
    assert_eq!(run_json["gate"], "true");
    assert_eq!(
        run_json["publish"],
        serde_json::json!({"remote": "origin", "push_url": "/elsewhere.git",
                           "repo": "org/repo", "branch": "main"})
    );
    let o = run(&["--config", "/nonexistent.yaml"], "r2");
    assert!(!o.status.success());
}

#[test]
fn run_takes_the_branch_of_the_publish_destination() {
    let s = Setup::new(&config(1, 3), 0, "NEVER");
    std::fs::write(s.p("task.md"), "# Do it\n\nDo the thing.").unwrap();
    std::fs::write(s.p("nopub.yaml"), "version: 1\ngate: \"true\"\n").unwrap();
    let run = |extra: &[&str], dir: &str| {
        s.hm(&["run", "--id", dir, "--repo"])
            .arg(&s.repo)
            .arg("--task")
            .arg(s.p("task.md"))
            .arg("--run-dir")
            .arg(s.p(dir))
            .args(extra)
            .output()
            .unwrap()
    };
    let o = run(&["--publish-branch", "poc"], "r0");
    assert!(o.status.success(), "{o:?}");
    let run_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(s.p("r0/run.json")).unwrap()).unwrap();
    assert_eq!(run_json["publish"]["branch"], "poc");
    assert_eq!(run_json["publish"]["repo"], "org/repo");
    let o = run(&["--publish-branch", "HEAD"], "r1");
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--publish-branch"));
    assert!(!s.p("r1").join("run.json").exists());
    let nopub = s.p("nopub.yaml");
    let o = run(
        &[
            "--config",
            nopub.to_str().unwrap(),
            "--publish-branch",
            "poc",
        ],
        "r2",
    );
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--publish-branch"));
    assert!(!s.p("r2").join("run.json").exists());
}

#[test]
fn a_plan_with_a_base_branch_starts_at_its_tip_and_opens_the_pull_request_against_it() {
    let s = Setup::new(&config(1, 3), 0, "NEVER");
    git(&s.repo, &["checkout", "-q", "-b", "poc"]);
    std::fs::write(s.repo.join("poc.txt"), "poc\n").unwrap();
    git(&s.repo, &["add", "poc.txt"]);
    git(&s.repo, &["commit", "-q", "-m", "poc"]);
    git(&s.repo, &["push", "-q", "origin", "poc"]);
    git(&s.repo, &["checkout", "-q", "main"]);
    let poc = git(&s.repo, &["rev-parse", "poc"]);
    assert_ne!(poc, git(&s.repo, &["rev-parse", "main"]));
    let text = plan_text(None, &[("a", "pa", &[])]).replacen(
        "version: 1\n",
        "version: 1\nbase_branch: poc\n",
        1,
    );
    let id = s.plan(&text);
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(lines_of(&f), ["a  approved"]);
    let thread = format!("{id}-a-1");
    assert_eq!(
        std::fs::read_to_string(s.p(&format!("head-{thread}")))
            .unwrap()
            .trim(),
        poc
    );
    let o = s
        .hm(&["pr", "--run-dir"])
        .arg(s.runs().join(&thread))
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let creates = std::fs::read_to_string(s.p("creates")).unwrap();
    assert!(creates.contains("--base poc"), "{creates}");
}

#[test]
fn a_hold_starts_nothing_and_a_release_lets_the_same_command_start_it() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let run = |cmd: &str| {
        let o = s.hm(&[cmd, "--repo"]).arg(&s.repo).output().unwrap();
        assert!(o.status.success(), "{o:?}");
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    assert_eq!(run("hold"), "starts are held\n");
    assert_eq!(run("hold"), "starts are held\n");
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(lines_of(&f), ["a  planned  starts are held"]);
    assert_eq!(
        f.err
            .matches("hm work: starts are held; no task will start")
            .count(),
        1,
        "{}",
        f.err
    );
    assert!(s.lines("starts").is_empty());
    assert_eq!(s.attempts(), 0);
    assert_eq!(s.task(&id, "a").0, "planned");
    assert_eq!(run("release"), "starts are released\n");
    assert_eq!(run("release"), "starts are released\n");
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(lines_of(&f), ["a  approved"]);
    assert_eq!(s.lines("starts").len(), 1);
}

impl Setup {
    fn cont(&self, id: &str, key: &str) -> std::process::Output {
        self.hm(&["continue", id, key, "--repo"])
            .arg(&self.repo)
            .output()
            .unwrap()
    }

    /// `(start_commit, parent_key, from_commit)` of attempt `n` of `key`.
    fn attempt_row(&self, key: &str, n: i64) -> (String, Option<String>, Option<String>) {
        self.db()
            .query_row(
                "SELECT start_commit, parent_key, from_commit FROM attempts
                 WHERE key = ?1 AND number = ?2",
                rusqlite::params![key, n],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }

    fn run_json(&self, thread: &str) -> serde_json::Value {
        let text = std::fs::read_to_string(self.runs().join(thread).join("run.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// A stalled first attempt of `key` started at a commit `x` that is not
    /// on the remote, with parent `parent`; its branch holds one commit on
    /// `x` when `branch` is `Built`, a commit that is not built on `x` when
    /// `Unrelated`, and does not exist when `Missing`. Returns `(x, tip)`.
    fn stalled_attempt(
        &self,
        id: &str,
        key: &str,
        parent: Option<&str>,
        branch: Branch,
    ) -> (String, String) {
        let main = git(&self.repo, &["rev-parse", "main"]);
        let tree = git(&self.repo, &["rev-parse", "main^{tree}"]);
        let x = git(&self.repo, &["commit-tree", &tree, "-p", &main, "-m", "x"]);
        let plan = hm::plan::load_stored(id, &self.repo).unwrap();
        let approval = approval::latest(&self.repo, id).unwrap().unwrap();
        let task = plan.tasks.iter().find(|t| t.key == key).unwrap();
        let cfg = hm::config::load(&self.repo).unwrap().unwrap();
        let mut conn = self.db();
        work::ensure_tasks(&mut conn, id, &plan).unwrap();
        let at = work::record_attempt(
            &mut conn,
            &work::NewAttempt {
                plan_id: id,
                key,
                approval_id: approval.id,
                run_root: &self.runs(),
                start_commit: &x,
                task_text: &hm::plan::render(task),
                task_hash: &hm::plan::task_hash(task).unwrap(),
                config_text: &cfg.render().unwrap(),
                publish_json: &serde_json::to_string(&approval.destination).unwrap(),
                max_starts: 2,
                parent_key: parent,
            },
        )
        .unwrap();
        work::finish_attempt(&mut conn, &at.thread_id, work::Outcome::Stalled, None, None).unwrap();
        let tip = match branch {
            Branch::Built => git(&self.repo, &["commit-tree", &tree, "-p", &x, "-m", "y"]),
            Branch::Unrelated | Branch::Missing => main,
        };
        if !matches!(branch, Branch::Missing) {
            git(
                &self.repo,
                &["branch", &format!("hm/{}", at.thread_id), &tip],
            );
        }
        (x, tip)
    }
}

#[derive(Clone, Copy)]
enum Branch {
    Built,
    Unrelated,
    Missing,
}

#[test]
fn a_stalled_task_is_continued_on_its_kept_commit_and_approved() {
    let s = Setup::new(&config(1, 1), 0, "-a-1");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(
        s.task(&id, "a"),
        ("needs_person".into(), Some("stalled".into()))
    );
    let first = git(&s.repo, &["rev-parse", &format!("hm/{id}-a-1")]);
    let base = s.attempt_row("a", 1).0;
    let o = s.cont(&id, "a");
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        format!("a of {id} will continue from {id}-a-1\n")
    );
    assert_eq!(s.task(&id, "a"), ("planned".into(), None));
    assert_eq!(s.attempts(), 1);
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(lines_of(&f), ["a  approved"]);
    assert_eq!(
        s.lines("starts"),
        [format!("{id}-a-1"), format!("{id}-a-2")]
    );
    // The second thread began at the first one's last commit, based on the
    // first attempt's start commit.
    let head = std::fs::read_to_string(s.p(&format!("head-{id}-a-2"))).unwrap();
    assert_eq!(head.trim(), first);
    assert_eq!(s.run_json(&format!("{id}-a-2"))["base_commit"], base);
    assert_eq!(s.attempt_row("a", 2), (base, None, Some(first.clone())));
    let approved: String = s
        .db()
        .query_row(
            "SELECT approved_commit FROM attempts WHERE number = 2",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_ne!(approved, first);
    git(&s.repo, &["merge-base", "--is-ancestor", &first, &approved]);
    assert_eq!(s.task(&id, "a"), ("approved".into(), None));
}

#[test]
fn a_protected_path_touched_by_a_kept_commit_still_refuses_the_continued_task() {
    let s = Setup::new(&config(1, 1), 0, "-a-1");
    std::fs::write(s.p("protect1"), "").unwrap();
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(s.task(&id, "a").1.as_deref(), Some("stalled"));
    let o = s.cont(&id, "a");
    assert!(o.status.success(), "{o:?}");
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    let why = "approved commit changes protected paths: .hm/x";
    assert_eq!(s.task(&id, "a"), ("needs_person".into(), Some(why.into())));
    assert!(
        f.err.contains(&format!("hm work: {id}-a-2: {why}")),
        "{}",
        f.err
    );
}

#[test]
fn a_continued_stacked_task_keeps_its_parent_and_start_commit() {
    let s = Setup::new(&config(1, 1), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("b", "pb", &[])]));
    let (x, tip) = s.stalled_attempt(&id, "b", Some("a"), Branch::Built);
    let o = s.cont(&id, "b");
    assert!(o.status.success(), "{o:?}");
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(lines_of(&f), ["b  approved"]);
    assert_eq!(
        s.attempt_row("b", 2),
        (x.clone(), Some("a".into()), Some(tip.clone()))
    );
    assert_eq!(s.run_json(&format!("{id}-b-2"))["base_commit"], x);
    let head = std::fs::read_to_string(s.p(&format!("head-{id}-b-2"))).unwrap();
    assert_eq!(head.trim(), tip);
}

#[test]
fn work_that_cannot_be_found_or_is_not_built_on_the_start_commit_goes_to_a_person() {
    for (branch, why) in [
        (Branch::Missing, "branch hm/p1-b-1 does not exist"),
        (Branch::Unrelated, "is not built on"),
    ] {
        let s = Setup::new(&config(1, 1), 0, "NEVER");
        let id = s.plan(&plan_text(None, &[("b", "pb", &[])]));
        s.stalled_attempt(&id, "b", None, branch);
        let o = s.cont(&id, "b");
        assert!(o.status.success(), "{o:?}");
        let f = s.work(&id);
        assert!(f.ok, "{}", f.err);
        let (state, reason) = s.task(&id, "b");
        assert_eq!(state, "needs_person");
        let reason = reason.unwrap();
        let head = format!("the work of {id}-b-1 cannot be continued: ");
        assert!(
            reason.starts_with(&head) && reason.contains(why),
            "{reason}"
        );
        assert_eq!(s.attempts(), 1);
        assert!(s.lines("starts").is_empty());
        assert!(!s.runs().join(format!("{id}-b-2")).exists());
    }
}

impl Setup {
    /// Every row of the tasks and attempts tables.
    fn rows(&self) -> Vec<String> {
        let db = self.db();
        let mut out = Vec::new();
        for sql in [
            "SELECT plan_id || key || state || IFNULL(reason, '-') FROM tasks ORDER BY plan_id, key",
            "SELECT thread_id || IFNULL(outcome, '-') || IFNULL(from_commit, '-') || start_commit \
             FROM attempts ORDER BY id",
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
}

#[test]
fn continue_refuses_a_plan_whose_configuration_changed_since_approval_and_changes_nothing() {
    let s = Setup::new(&config(1, 1), 0, "-a-1");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(s.task(&id, "a").1.as_deref(), Some("stalled"));
    // The approval is still the newest, but the configuration is not the
    // approved one.
    std::fs::write(s.repo.join(".hm/config.yaml"), config(2, 1)).unwrap();
    let before = s.rows();
    let o = s.cont(&id, "a");
    assert!(!o.status.success(), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("configuration differs"),
        "{o:?}"
    );
    assert_eq!(s.rows(), before);
}

#[test]
fn continue_before_the_first_work_refuses_and_writes_no_task_row() {
    let s = Setup::new(&config(1, 1), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let o = s.cont(&id, "a");
    assert!(!o.status.success(), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("a is planned, which cannot be continued"),
        "{o:?}"
    );
    assert!(s.rows().is_empty(), "{:?}", s.rows());
}

#[test]
fn a_second_stall_leaves_continue_refusing_with_the_starts_message() {
    let s = Setup::new(&config(1, 1), 0, "-a-");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    let o = s.cont(&id, "a");
    assert!(o.status.success(), "{o:?}");
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(
        s.task(&id, "a"),
        ("needs_person".into(), Some("stalled".into()))
    );
    assert_eq!(s.attempts(), 2);
    let o = s.cont(&id, "a");
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("a has used its 2 starts"),
        "{o:?}"
    );
    assert_eq!(
        s.task(&id, "a"),
        ("needs_person".into(), Some("stalled".into()))
    );
    assert_eq!(s.attempts(), 2);
}

impl Setup {
    fn stop(&self, id: &str, key: &str) -> std::process::Output {
        self.hm(&["stop", id, key, "--repo"])
            .arg(&self.repo)
            .output()
            .unwrap()
    }
}

#[test]
fn a_stopped_thread_exits_keeps_its_commit_and_is_continued_from_it() {
    let s = Setup::new(&config(1, 3), 0, "NEVER");
    // The builder commits, then waits for the file to go.
    std::fs::write(s.p("linger"), "").unwrap();
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let w = s.spawn(&id, "work");
    s.wait_for_starts(1);
    let thread = format!("{id}-a-1");
    let branch = format!("hm/{thread}");
    let base = s.attempt_row("a", 1).0;
    let until = Instant::now() + Duration::from_secs(60);
    let kept = loop {
        let head = git(&s.repo, &["rev-parse", &branch]);
        if head != base {
            break head;
        }
        assert!(Instant::now() < until, "the builder did not commit");
        std::thread::sleep(Duration::from_millis(50));
    };

    let o = s.stop(&id, "a");
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        format!("a of {id} will stop\n")
    );
    let stop_file = s.runs().join(&thread).join("stop");
    assert_eq!(std::fs::metadata(&stop_file).unwrap().len(), 0);

    // The hm run process ends within a few seconds, saying why.
    let began = Instant::now();
    let log = s.runs().join(&thread).join("supervisor.log");
    while !std::fs::read_to_string(&log)
        .is_ok_and(|l| l.contains("hm: stopped at a person's request"))
    {
        assert!(began.elapsed() < Duration::from_secs(10), "did not stop");
        std::thread::sleep(Duration::from_millis(50));
    }

    // The next pass does not resume it.
    let f = w.finish();
    assert!(f.ok, "{}", f.err);
    assert!(
        f.err.contains(&format!("hm work: {thread} is stopped")),
        "{}",
        f.err
    );
    assert_eq!(
        s.task(&id, "a"),
        ("needs_person".into(), Some("stopped".into()))
    );
    assert_eq!(s.lines("starts"), std::slice::from_ref(&thread));
    assert_eq!(s.open_attempts(), 0);
    assert_eq!(s.attempts(), 1);
    assert!(!f.err.contains("resuming"), "{}", f.err);
    assert_eq!(git(&s.repo, &["rev-parse", &branch]), kept);
    // A task that is no longer running cannot be stopped.
    let o = s.stop(&id, "a");
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("a is needs_person, not running"),
        "{o:?}"
    );

    // Continue starts the next attempt at the kept commit.
    std::fs::remove_file(s.p("linger")).unwrap();
    let o = s.cont(&id, "a");
    assert!(o.status.success(), "{o:?}");
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    assert_eq!(lines_of(&f), ["a  approved"]);
    let head = std::fs::read_to_string(s.p(&format!("head-{id}-a-2"))).unwrap();
    assert_eq!(head.trim(), kept);
    assert_eq!(s.attempt_row("a", 2).2, Some(kept));
}

#[test]
fn queue_shows_a_running_task_with_a_stop_request_and_stop_refuses_other_states() {
    let s = Setup::new(&config(1, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[]), ("b", "pb", &[])]));
    let o = s.stop(&id, "a");
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("a is planned, not running"),
        "{o:?}"
    );
    let main = git(&s.repo, &["rev-parse", "main"]);
    s.record(&id, "a", &main);
    std::fs::create_dir_all(s.runs().join(format!("{id}-a-1"))).unwrap();
    let queue = || {
        let o = s.hm(&["queue", "--repo"]).arg(&s.repo).output().unwrap();
        assert!(o.status.success(), "{o:?}");
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    assert!(queue().contains("  a  running\n"), "{}", queue());
    let o = s.stop(&id, "a");
    assert!(o.status.success(), "{o:?}");
    assert!(
        queue().contains("  a  running  stop requested\n"),
        "{}",
        queue()
    );
    assert!(queue().contains("  b  planned\n"), "{}", queue());
    // Nothing else changed.
    assert_eq!(s.task(&id, "a"), ("running".into(), None));
    // A plan edited meanwhile does not hide the running task.
    common::write_editable(
        stored_plan(&s, &id),
        plan_text(None, &[("z", "pa", &[]), ("b", "pb", &[])]),
    );
    let o = s.stop(&id, "a");
    assert!(o.status.success(), "{o:?}");
}

#[test]
fn a_refused_stop_creates_no_work_database() {
    let s = Setup::new(&config(1, 3), 0, "NEVER");
    std::fs::write(s.p("plan.yaml"), plan_text(None, &[("a", "pa", &[])])).unwrap();
    let o = s
        .hm(&["plan", "import", "plan.yaml", "--repo"])
        .arg(&s.repo)
        .current_dir(&s.root.0)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let id = String::from_utf8_lossy(&o.stdout).trim().to_string();
    let db = approval::db_path(&s.repo).unwrap();
    assert!(!db.exists());
    let o = s.stop(&id, "a");
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("a is planned, not running"),
        "{o:?}"
    );
    assert!(!db.exists());
}

#[test]
fn resume_refuses_a_run_folder_that_has_a_stop_file() {
    let s = Setup::new(&config(1, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let f = s.work(&id);
    assert!(f.ok, "{}", f.err);
    let dir = s.runs().join(format!("{id}-a-1"));
    std::fs::write(dir.join("stop"), "").unwrap();
    let o = s.hm(&["resume", "--run-dir"]).arg(&dir).output().unwrap();
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("stop request"),
        "{o:?}"
    );
}

// ---- `hm work` with no plan id: every approved plan of the repository ----

/// `hm work` output of plans: for each `(plan, [task lines])`, the plan line
/// and its tasks indented.
fn plan_lines(plans: &[(&str, &str, &[&str])]) -> Vec<String> {
    let mut out = Vec::new();
    for (id, state, tasks) in plans {
        out.push(format!("{id}  {state}"));
        out.extend(tasks.iter().map(|t| format!("  {t}")));
    }
    out
}

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn every_approved_plan_gets_a_thread_in_one_run_and_the_lock_says_repository() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let p2 = s.plan(&plan_text(None, &[("b", "pb", &[])]));
    // Holdall keeps each builder live until both start, in any order, so the
    // result does not depend on the builder's sleep.
    std::fs::write(s.p("holdall"), "").unwrap();
    let w = s.spawn_repo("all", &[]);
    let pid = w.child.id();
    s.wait_for_starts(2);
    #[rustfmt::skip]
    wait_for("both builders did not record who was live within 60 s", || s.lines("together").len() >= 2);
    std::fs::remove_file(s.p("holdall")).unwrap();
    let f = w.finish();
    // The tasks wait for a person to publish them.
    assert_eq!(f.code, Some(1), "{}", f.err);
    assert_eq!(
        lines_of(&f),
        plan_lines(&[
            (&p1, "approved", &["a  approved"]),
            (&p2, "approved", &["b  approved"]),
        ])
    );
    assert_eq!(s.lock_holder().trim(), format!("pid {pid} repository"));
    assert_eq!(s.max_running(), 2, "{:?}", s.lines("counts"));
    assert_eq!(s.lines("starts").len(), 2);
    assert_eq!(s.task(&p1, "a").0, "approved");
    assert_eq!(s.task(&p2, "b").0, "approved");
}

#[test]
fn the_plan_approved_first_starts_first() {
    let s = Setup::new(&config(1, 3), 0, "NEVER");
    let p1 = s.plan_unapproved(&[("a", "pa")]);
    let p2 = s.plan_unapproved(&[("b", "pb")]);
    s.approve(&p2);
    s.approve(&p1);
    let f = s.work_all();
    assert_eq!(f.code, Some(1), "{}", f.err);
    assert_eq!(
        s.lines("starts"),
        [format!("{p2}-b-1"), format!("{p1}-a-1")]
    );
    assert_eq!(
        lines_of(&f),
        plan_lines(&[
            (&p1, "approved", &["a  approved"]),
            (&p2, "approved", &["b  approved"]),
        ])
    );
}

#[test]
fn a_task_overlapping_an_open_attempt_waits_and_a_disjoint_one_after_it_starts() {
    let s = Setup::new(&config(3, 3), 0, "NEVER");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let p2 = s.plan(&plan_text(None, &[("b", "pa/x", &[]), ("c", "pc", &[])]));
    let (a, b, c) = (
        format!("{p1}-a-1"),
        format!("{p2}-b-1"),
        format!("{p2}-c-1"),
    );
    // Holdall keeps each builder live until both start, in any order, so the
    // result does not depend on the builder's sleep.
    std::fs::write(s.p("holdall"), "").unwrap();
    let w = s.spawn_repo("all", &[]);
    s.wait_for_starts(2);
    let early = s.lines("starts");
    assert_eq!(early.len(), 2, "{early:?}");
    assert!(!early.iter().any(|l| l.contains(&b)), "{early:?}");
    #[rustfmt::skip]
    wait_for("both builders did not record who was live within 60 s", || s.lines("together").len() >= 2);
    std::fs::remove_file(s.p("holdall")).unwrap();
    let f = w.finish();
    assert_eq!(f.code, Some(1), "{}", f.err);
    let starts = s.lines("starts");
    let together = s.lines("together");
    // c ran beside a (some line lists both); b stays planned while a is
    // approved and not merged.
    assert_eq!(starts.len(), 2, "{starts:?}");
    assert!(starts.iter().any(|l| l.contains(&c)), "{starts:?}");
    #[rustfmt::skip]
    assert!(together.iter().any(|l| l.contains(&a) && l.contains(&c)), "{together:?}");
    assert_eq!(
        lines_of(&f),
        plan_lines(&[
            (&p1, "approved", &["a  approved"]),
            (&p2, "approved", &["b  planned", "c  approved"]),
        ])
    );
    assert_eq!(s.task(&p1, "a").0, "approved");
    assert_eq!(s.task(&p2, "b").0, "planned");
    assert_eq!(s.task(&p2, "c").0, "approved");
    // Cancelled, a no longer holds: b starts.
    s.db()
        .execute(
            "UPDATE tasks SET state = 'cancelled' WHERE plan_id = ?1 AND key = 'a'",
            [&p1],
        )
        .unwrap();
    let again = s.work_all();
    assert!(again.code == Some(1) || again.ok, "{}", again.err);
    assert_eq!(s.task(&p2, "b").0, "approved");
    assert_eq!(s.lines("starts").len(), 3);
}

#[test]
fn an_approved_task_holds_a_file_it_changed_outside_its_declared_paths() {
    let s = Setup::new(&config(3, 3), 1, "NEVER");
    // The builder always adds work.txt, which `a` does not declare.
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let f = s.work_all();
    assert_eq!(f.code, Some(1), "{}", f.err);
    assert_eq!(s.task(&p1, "a").0, "approved");
    let p2 = s.plan(&plan_text(None, &[("b", "work.txt", &[])]));
    let again = s.work_all();
    assert!(again.code == Some(1) || again.ok, "{}", again.err);
    assert_eq!(s.task(&p2, "b").0, "planned", "{}", again.err);
    let stored: String = s
        .db()
        .query_row(
            "SELECT changed_paths FROM attempts WHERE plan_id = ?1",
            [&p1],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, r#"["work.txt"]"#);
}

#[test]
fn unreadable_commits_leave_the_declared_paths_and_say_so_once() {
    let s = Setup::new(&config(3, 3), 1, "NEVER");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    assert_eq!(s.work_all().code, Some(1));
    s.db()
        .execute(
            "UPDATE attempts SET changed_paths = NULL, start_commit = 'nothere'",
            [],
        )
        .unwrap();
    // `c` declares what `a` declares and must still be held; `b` declares
    // only the file `a` changed, which is not known now.
    let p2 = s.plan(&plan_text(
        None,
        &[("c", "pa", &[]), ("b", "work.txt", &[])],
    ));
    let f = s.work_all();
    assert!(f.code == Some(1) || f.ok, "{}", f.err);
    assert_eq!(s.task(&p2, "b").0, "approved", "{}", f.err);
    assert_eq!(s.task(&p2, "c").0, "planned", "{}", f.err);
    let line = format!("hm work: {p1}/a: cannot read the files it changed: ");
    assert_eq!(f.err.matches(&line).count(), 1, "{}", f.err);
    assert!(f.err.contains("; its declared paths are used"), "{}", f.err);
}

#[test]
fn held_starts_start_nothing_in_any_plan_and_the_report_lists_both() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let p2 = s.plan(&plan_text(None, &[("b", "pb", &[])]));
    let o = s.hm(&["hold", "--repo"]).arg(&s.repo).output().unwrap();
    assert!(o.status.success(), "{o:?}");
    let f = s.work_all();
    assert!(f.ok, "{}", f.err);
    assert_eq!(
        lines_of(&f),
        plan_lines(&[
            (&p1, "approved", &["a  planned  starts are held"]),
            (&p2, "approved", &["b  planned  starts are held"]),
        ])
    );
    assert!(s.lines("starts").is_empty());
    assert_eq!(s.attempts(), 0);
}

#[test]
fn an_edited_plan_is_halted_alone_and_a_new_approval_is_picked_up() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let tasks1: &[(&str, &str, &[&str])] = &[("a", "pa", &[])];
    let p1 = s.plan(&plan_text(None, tasks1));
    let p2 = s.plan(&plan_text(None, &[("b", "pb", &[])]));
    common::write_editable(stored_plan(&s, &p1), plan_text(None, tasks1) + "# edited\n");
    let f = s.work_all();
    assert_eq!(f.code, Some(1), "{}", f.err);
    let why = format!("{p1} is not as approved: the plan file differs from the approved one");
    let mut expected = vec![format!("{p1}  halted  {why}")];
    expected.extend(plan_lines(&[(&p2, "approved", &["b  approved"])]));
    assert_eq!(lines_of(&f), expected);
    assert_eq!(
        f.err
            .matches(&format!("hm work: {p1} is halted: {why}\n"))
            .count(),
        1,
        "{}",
        f.err
    );
    assert_eq!(s.lines("starts"), [format!("{p2}-b-1")]);
    s.approve(&p1);
    let f = s.work_all();
    assert_eq!(f.code, Some(1), "{}", f.err);
    assert_eq!(
        lines_of(&f),
        plan_lines(&[
            (&p1, "approved", &["a  approved"]),
            (&p2, "approved", &["b  approved"]),
        ])
    );
    assert_eq!(
        s.lines("starts"),
        [format!("{p2}-b-1"), format!("{p1}-a-1")]
    );
}

#[test]
fn a_finished_plan_is_never_halted_whatever_its_approval() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let tasks1: &[(&str, &str, &[&str])] = &[("a", "pa", &[])];
    let p1 = s.plan(&plan_text(None, tasks1));
    let p2 = s.plan(&plan_text(None, &[("b", "pb", &[])]));
    let plan = hm::plan::load_stored(&p1, &s.repo).unwrap();
    let mut conn = s.db();
    work::ensure_tasks(&mut conn, &p1, &plan).unwrap();
    conn.execute(
        "UPDATE tasks SET state = 'merged' WHERE plan_id = ?1",
        [&p1],
    )
    .unwrap();
    drop(conn);
    common::write_editable(stored_plan(&s, &p1), plan_text(None, tasks1) + "# edited\n");
    let f = s.work_all();
    assert_eq!(f.code, Some(1), "{}", f.err);
    assert_eq!(
        lines_of(&f),
        plan_lines(&[(&p2, "approved", &["b  approved"])])
    );
    assert!(!f.err.contains("halted"), "{}", f.err);
    assert_eq!(s.lines("starts"), [format!("{p2}-b-1")]);
}

/// A repository with a finished approved plan and a second plan, imported.
fn finished_and_second(s: &Setup) -> (String, String) {
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let plan = hm::plan::load_stored(&p1, &s.repo).unwrap();
    let mut conn = s.db();
    work::ensure_tasks(&mut conn, &p1, &plan).unwrap();
    conn.execute(
        "UPDATE tasks SET state = 'merged' WHERE plan_id = ?1",
        [&p1],
    )
    .unwrap();
    drop(conn);
    let p2 = s.import(&plan_text(None, &[("b", "pb", &[])]));
    (p1, p2)
}

#[test]
fn a_plan_never_approved_is_reported_but_does_not_make_the_status_one() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let (_, p2) = finished_and_second(&s);
    let f = s.work_all();
    assert_eq!(f.code, Some(0), "{}", f.err);
    assert_eq!(
        lines_of(&f),
        [format!(
            "{p2}  halted  {p2} was never approved; run `hm plan approve {p2}`"
        )]
    );
}

#[test]
fn a_plan_approved_and_then_edited_still_makes_the_status_one() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let (_, p2) = finished_and_second(&s);
    s.approve(&p2);
    common::write_editable(
        stored_plan(&s, &p2),
        plan_text(None, &[("b", "pb", &[])]) + "# edited\n",
    );
    let f = s.work_all();
    assert_eq!(f.code, Some(1), "{}", f.err);
    assert!(
        lines_of(&f)[0].starts_with(&format!("{p2}  halted  ")),
        "{}",
        f.out
    );
}

#[test]
fn an_open_attempt_whose_plan_does_not_load_blocks_every_start_and_is_still_recorded() {
    let s = Setup::new(&config(3, 3), 0, "NEVER");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let p2 = s.plan(&plan_text(None, &[("b", "pb", &[])]));
    let start = git(&s.repo, &["rev-parse", "main"]);
    s.record(&p1, "a", &start);
    common::write_editable(stored_plan(&s, &p1), "tasks: [");
    // The thread of a stays open until released.
    std::fs::write(s.p("hold"), "").unwrap();
    let mut w = s.spawn_repo("all", &[]);
    s.wait_for_starts(1);
    wait_for("no message", || {
        std::fs::read_to_string(&w.err).is_ok_and(|e| e.contains("nothing starts while"))
    });
    std::thread::sleep(Duration::from_millis(2500));
    assert!(w.child.try_wait().unwrap().is_none(), "exited with a open");
    assert_eq!(s.lines("starts"), [format!("{p1}-a-1")]);
    assert_ne!(s.task_state(&p2, "b"), "approved");
    std::fs::remove_file(s.p("hold")).unwrap();
    let f = w.finish();
    assert_eq!(f.code, Some(1), "{}", f.err);
    // Said once, though several passes ran while it was open.
    assert_eq!(
        f.err
            .matches(&format!("hm work: nothing starts while {p1}-a-1 is open: "))
            .count(),
        1,
        "{}",
        f.err
    );
    // The outcome was recorded; a is approved and not merged, so it still
    // holds its paths, which cannot be read, and nothing else starts.
    assert_eq!(s.task(&p1, "a").0, "approved");
    assert_eq!(s.open_attempts(), 0);
    assert_eq!(s.lines("starts"), [format!("{p1}-a-1")]);
    assert_ne!(s.task_state(&p2, "b"), "approved");
    assert!(
        f.err.contains(&format!(
            "hm work: nothing starts while {p1}-a-1 is unmerged: "
        )),
        "{}",
        f.err
    );
    let out = lines_of(&f);
    assert!(out[0].starts_with(&format!("{p1}  halted  ")), "{out:?}");
    assert_eq!(out[1], "  a  approved");
}

#[test]
fn with_no_work_database_nothing_is_created_and_the_exit_status_is_one() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let f = s.work_all();
    assert_eq!(f.code, Some(1));
    assert!(
        f.err
            .contains("hm work: nothing is approved in this repository\n"),
        "{}",
        f.err
    );
    assert!(f.out.is_empty());
    assert!(!approval::db_path(&s.repo).unwrap().exists());
    assert!(!s.repo.join(".git/hm").exists());
}

#[test]
fn an_unreadable_open_attempt_is_said_with_no_other_plan_and_under_a_hold() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let start = git(&s.repo, &["rev-parse", "main"]);
    s.record(&p1, "a", &start);
    common::write_editable(stored_plan(&s, &p1), "tasks: [");
    let o = s.hm(&["hold", "--repo"]).arg(&s.repo).output().unwrap();
    assert!(o.status.success(), "{o:?}");
    std::fs::write(s.p("hold"), "").unwrap();
    let mut w = s.spawn_repo("all", &[]);
    s.wait_for_starts(1);
    wait_for("no message", || {
        std::fs::read_to_string(&w.err).is_ok_and(|e| e.contains("nothing starts while"))
    });
    std::fs::remove_file(s.p("hold")).unwrap();
    let _ = w.child.wait();
}

#[test]
fn an_unreadable_open_attempt_is_said_even_when_no_slot_is_free() {
    let s = Setup::new(&config(1, 3), 0, "NEVER");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let _p2 = s.plan(&plan_text(None, &[("b", "pb", &[])]));
    let start = git(&s.repo, &["rev-parse", "main"]);
    s.record(&p1, "a", &start);
    common::write_editable(stored_plan(&s, &p1), "tasks: [");
    std::fs::write(s.p("hold"), "").unwrap();
    let mut w = s.spawn_repo("all", &[]);
    s.wait_for_starts(1);
    wait_for("no message", || {
        std::fs::read_to_string(&w.err).is_ok_and(|e| e.contains("nothing starts while"))
    });
    std::fs::remove_file(s.p("hold")).unwrap();
    let _ = w.child.wait();
}

#[test]
fn a_plan_approved_while_watching_is_started_without_a_restart() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let f = s.work_all();
    assert_eq!(f.code, Some(1), "{}", f.err);
    // The fake `gh` opens the pull request, which stays open.
    let o = s
        .hm(&["pr", "--run-dir"])
        .arg(s.runs().join(format!("{p1}-a-1")))
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    assert_eq!(s.task(&p1, "a").0, "pr_open");
    let mut w = s.spawn_repo("watch", &["--watch"]);
    wait_for("no lock", || s.lock_holder().contains("repository"));
    std::thread::sleep(Duration::from_millis(2500));
    assert!(w.child.try_wait().unwrap().is_none(), "left with a pr_open");
    let p2 = s.plan(&plan_text(None, &[("b", "pb", &[])]));
    wait_for("b did not start", || s.task_state(&p2, "b") == "approved");
    assert!(w.child.try_wait().unwrap().is_none());
    assert_eq!(s.lines("starts").last(), Some(&format!("{p2}-b-1")));
    kill(w);
}

#[test]
fn hm_pr_by_hand_raises_the_wake_counter_once() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let f = s.work_all();
    assert_eq!(f.code, Some(1), "{}", f.err);
    let before = s.wake();
    let o = s
        .hm(&["pr", "--run-dir"])
        .arg(s.runs().join(format!("{p1}-a-1")))
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    assert_eq!(s.task(&p1, "a").0, "pr_open");
    assert_eq!(s.wake(), before + 1);
}

impl Setup {
    /// Import a plan of `(key, path)` tasks without approving it.
    fn plan_unapproved(&self, tasks: &[(&str, &str)]) -> String {
        let tasks: Vec<(&str, &str, &[&str])> =
            tasks.iter().map(|(k, p)| (*k, *p, &[][..])).collect();
        self.import(&plan_text(None, &tasks))
    }

    fn task_state(&self, plan: &str, key: &str) -> String {
        self.db()
            .query_row(
                "SELECT state FROM tasks WHERE plan_id = ?1 AND key = ?2",
                [plan, key],
                |r| r.get(0),
            )
            .unwrap_or_default()
    }
}

impl Setup {
    fn supervisor_record(&self) -> Option<work::SupervisorRecord> {
        work::read_supervisor(&self.db()).unwrap()
    }

    fn wake(&self) -> i64 {
        work::wake_count(&self.db()).unwrap()
    }

    fn wait_for_err(&self, w: &Work, text: &str) {
        wait_for(text, || {
            std::fs::read_to_string(&w.err).is_ok_and(|e| e.contains(text))
        });
    }
}

#[test]
fn a_second_supervisor_waits_for_one_that_is_leaving_and_starts_the_plan_approved_meanwhile() {
    let s = Setup::new(&config(2, 3), 2, "NEVER");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let first = s.spawn_repo("first", &[]);
    s.wait_for_starts(1);
    let second = s.spawn_repo("second", &[]);
    s.wait_for_err(
        &second,
        &format!("hm work: waiting for pid {} to exit", first.child.id()),
    );
    // The second is paused while it waits, so it cannot take the lock and
    // finish before the plan is approved; the first leaves, and only then is
    // the plan approved, so the first cannot be the one to start it.
    let signal = |sig: &str| {
        let o = Command::new("kill")
            .args([sig, &second.child.id().to_string()])
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    };
    signal("-STOP");
    let first_pid = first.child.id();
    assert_eq!(first.finish().code, Some(1));
    let r = s.supervisor_record().unwrap();
    assert_eq!((r.pid, r.leaving), (first_pid, true));
    let p2 = s.plan(&plan_text(None, &[("b", "pb", &[])]));
    signal("-CONT");
    let f = second.finish();
    assert_eq!(f.code, Some(1), "{}", f.err);
    assert_eq!(s.task(&p1, "a").0, "approved");
    assert_eq!(s.task(&p2, "b").0, "approved");
    assert_eq!(
        s.lines("starts"),
        [format!("{p1}-a-1"), format!("{p2}-b-1")]
    );
    assert_eq!(s.wake(), 2);
}

#[test]
fn a_second_supervisor_is_refused_at_once_by_a_watching_one() {
    let s = Setup::new(&config(2, 3), 5, "NEVER");
    s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let first = s.spawn_repo("first", &["--watch"]);
    s.wait_for_starts(1);
    let f = s.spawn_repo("second", &[]).finish();
    assert_eq!(f.code, Some(1));
    assert!(f.err.contains("another hm work holds"), "{}", f.err);
    assert!(!f.err.contains("waiting"), "{}", f.err);
    kill(first);
}

#[test]
fn a_second_supervisor_is_refused_by_one_serving_a_single_plan() {
    // Kept by name: the second now waits behind the single-plan holder, then
    // takes the lock and serves the repository.
    let s = Setup::new(&config(2, 3), 3, "NEVER");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let first = s.spawn(&p1, "first");
    s.wait_for_starts(1);
    let second = s.spawn_repo("second", &[]);
    s.wait_for_err(
        &second,
        &format!("hm work: waiting for pid {} to exit", first.child.id()),
    );
    let p2 = s.plan(&plan_text(None, &[("b", "pb", &[])]));
    let f = first.finish();
    assert!(f.ok, "{}", f.err);
    let f = second.finish();
    assert_eq!(f.code, Some(1), "{}", f.err);
    assert!(!f.err.contains("another hm work"), "{}", f.err);
    assert_eq!(s.task(&p1, "a").0, "approved");
    assert_eq!(s.task(&p2, "b").0, "approved");
    assert_eq!(
        s.lines("starts"),
        [format!("{p1}-a-1"), format!("{p2}-b-1")]
    );
}

impl Setup {
    /// A single-plan holder that cannot close a request: task `b` of plan p2
    /// is `pr_open` and is cancelled while the holder of p1 is paused; a
    /// repository `hm work` waits behind it and takes over when the holder is
    /// killed without another pass.
    fn single_plan_hand_over(&self, holder_args: &[&str]) {
        let p2 = self.plan(&plan_text(None, &[("b", "pb", &[])]));
        let f = self.work_all();
        assert_eq!(f.code, Some(1), "{}", f.err);
        let o = self
            .hm(&["pr", "--run-dir"])
            .arg(self.runs().join(format!("{p2}-b-1")))
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        let head = git(&self.repo, &["rev-parse", &format!("hm/{p2}-b-1")]);
        std::fs::write(
            self.p("view"),
            format!(
                "{{\"state\":\"OPEN\",\"baseRefName\":\"main\",\"headRefOid\":\"{head}\",\
                 \"mergeCommit\":null}}"
            ),
        )
        .unwrap();
        // The holder's builder is held, so the holder stays up.
        std::fs::write(self.p("hold"), "").unwrap();
        let p1 = self.plan(&plan_text(None, &[("a", "pa", &[])]));
        let holder = self.spawn_with(&p1, "holder", holder_args);
        self.wait_for_starts(2);
        let r = self.supervisor_record().unwrap();
        assert_eq!(
            (r.pid, r.scope.as_str(), r.watch),
            (holder.child.id(), p1.as_str(), !holder_args.is_empty())
        );
        let o = Command::new("kill")
            .args(["-STOP", &holder.child.id().to_string()])
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        let o = self
            .hm(&["cancel", &p2, "b", "--repo"])
            .arg(&self.repo)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        let waiter = self.spawn_repo("waiter", &[]);
        self.wait_for_err(
            &waiter,
            &format!("hm work: waiting for pid {} to exit", holder.child.id()),
        );
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(self.task(&p2, "b").0, "cancelling");
        assert!(!self.p("closed").exists());
        // The holder ends without a pass; its builder is let go.
        kill(holder);
        std::fs::remove_file(self.p("hold")).unwrap();
        let f = waiter.finish();
        assert_eq!(f.code, Some(1), "{}", f.err);
        assert_eq!(self.task(&p2, "b").0, "cancelled");
        assert_eq!(
            self.lines("closed"),
            ["pr close https://github.com/org/repo/pull/1"]
        );
        assert_eq!(self.task(&p1, "a").0, "approved");
    }
}

#[test]
fn a_repository_supervisor_behind_a_single_plan_one_closes_the_request_it_left() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    s.single_plan_hand_over(&[]);
}

#[test]
fn a_repository_supervisor_behind_a_watching_single_plan_one_closes_it_too() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    s.single_plan_hand_over(&["--watch"]);
}

#[test]
fn a_record_of_a_process_that_is_not_running_is_not_a_supervisor() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let mut gone = Command::new("true").spawn().unwrap();
    let dead = gone.id();
    gone.wait().unwrap();
    work::write_supervisor(&mut s.db(), dead, "repository", true, None).unwrap();
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(s.repo.join(".git/hm/work.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    std::io::Write::write_all(&mut &lock, format!("pid {dead} repository\n").as_bytes()).unwrap();
    let o = s
        .hm(&["queue", "--json", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["supervisor"], serde_json::Value::Null);
    // A `kill` that notes it was called, first on the child's PATH.
    let wrapper = s.p("killbin");
    std::fs::create_dir_all(&wrapper).unwrap();
    script(
        &wrapper.join("kill"),
        &format!("echo x >> {}\nkill \"$@\"\n", s.p("probed").display()),
    );
    let path = format!("{}:{}", wrapper.display(), s.path);
    let mut waiter = s.spawn_repo_path("waiter", &[], &path);
    wait_for("the record was not probed", || s.p("probed").exists());
    std::thread::sleep(Duration::from_millis(300));
    assert!(waiter.child.try_wait().unwrap().is_none(), "gave up");
    drop(lock);
    let f = waiter.finish();
    assert_eq!(f.code, Some(1), "{}", f.err);
    assert!(!f.err.contains("another hm work"), "{}", f.err);
    assert_eq!(s.task(&p1, "a").0, "approved");
}

#[test]
fn a_third_supervisor_is_refused_while_one_waits() {
    let s = Setup::new(&config(2, 3), 2, "NEVER");
    s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let first = s.spawn_repo("first", &[]);
    s.wait_for_starts(1);
    let second = s.spawn_repo("second", &[]);
    s.wait_for_err(&second, "waiting for pid");
    let f = s.spawn_repo("third", &[]).finish();
    assert_eq!(f.code, Some(1));
    assert!(
        f.err.contains("another hm work is already waiting"),
        "{}",
        f.err
    );
    first.finish();
    second.finish();
}

#[test]
fn a_repository_supervisor_that_has_exited_left_its_record_leaving() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let w = s.spawn_repo("all", &[]);
    let pid = w.child.id();
    w.finish();
    let r = s.supervisor_record().unwrap();
    assert_eq!(
        (r.scope.as_str(), r.leaving, r.watch, r.pid),
        ("repository", true, false, pid)
    );
}

#[test]
fn approving_raises_the_wake_counter_and_a_refused_approval_does_not() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    assert_eq!(s.wake(), 0);
    let id = s.import(&plan_text(None, &[("a", "pa", &[])]));
    assert_eq!(s.wake(), 0);
    s.approve(&id);
    assert_eq!(s.wake(), 1);
    let o = s
        .hm(&["plan", "approve", "p99", "--repo"])
        .arg(&s.repo)
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert_eq!(s.wake(), 1);
}

impl Setup {
    /// Plan `p1` (one task `a`, paths `pa`) as it is between the two steps
    /// of an amendment approval: the newest approval is of the amended
    /// bytes, the stored file has the old bytes, the amendment is not
    /// installed.
    fn between_amendment_steps(&self, p1: &str) {
        self.stalled_attempt(p1, "a", None, Branch::Built);
        let stall = hm::proposal::resolve(&self.repo, p1, "a").unwrap();
        let text = r#"{"task":{"title":"Better title","why":"w","change":["c"],"limits":["l"],"done_when":["d"],"paths":["pa"]}}"#;
        let hm::amend::Answer::Amended(new) =
            hm::amend::answer(&stall.plan_bytes, "a", text, 12).unwrap()
        else {
            panic!("the answer was not taken");
        };
        let record = hm::amend::Record {
            version: 1,
            key: stall.key.clone(),
            plan: String::from_utf8(stall.plan_bytes.clone()).unwrap(),
            approval: stall.approval,
            task: "a".into(),
            attempt: stall.attempt,
            commit: stall.commit.clone(),
            made_at: 0,
            outcome: hm::amend::Outcome::Reworded {
                amended_plan: String::from_utf8(new).unwrap(),
            },
        };
        let dir = hm::plan::stored_dir(&self.repo, p1).unwrap();
        hm::amend::write_record(&dir, &record).unwrap();
        let o = self
            .hm(&["plan", "amend", p1, "a", "--approve", "--repo"])
            .arg(&self.repo)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        common::write_editable(dir.join("plan.yaml"), &stall.plan_bytes);
        self.db()
            .execute("UPDATE amendments SET installed = 0", [])
            .unwrap();
    }

    fn attempt_two_of_a(&self) -> bool {
        self.db()
            .query_row(
                "SELECT COUNT(*) FROM attempts WHERE key = 'a' AND number = 2",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            > 0
    }
}

#[test]
fn a_supervisor_halts_a_plan_between_the_steps_of_an_amendment_and_serves_it_after_the_install() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    // `p2` keeps the supervisor serving without using a builder slot.
    let p2 = s.plan(&plan_text(None, &[("b", "pb", &[])]));
    let f = s.work_all();
    assert_eq!(f.code, Some(1), "{}", f.err);
    let o = s
        .hm(&["pr", "--run-dir"])
        .arg(s.runs().join(format!("{p2}-b-1")))
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    assert_eq!(s.task(&p2, "b").0, "pr_open");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    s.between_amendment_steps(&p1);
    let mut w = s.spawn_repo("halt", &["--watch"]);
    s.wait_for_err(&w, &format!("{p1} is halted:"));
    std::thread::sleep(Duration::from_millis(2500));
    assert!(w.child.try_wait().unwrap().is_none(), "left");
    assert!(!s.attempt_two_of_a(), "a started while halted");
    assert!(hm::amend_approve::install(&s.repo, &p1, "a").unwrap());
    let until = Instant::now() + Duration::from_secs(10);
    while !s.attempt_two_of_a() {
        assert!(Instant::now() < until, "attempt 2 of a was not recorded");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(w.child.try_wait().unwrap().is_none());
    kill(w);
}

#[test]
fn hm_work_refuses_a_plan_between_the_steps_of_an_amendment_before_its_first_pass() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let p1 = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    s.between_amendment_steps(&p1);
    let f = s.work(&p1);
    assert!(!f.ok, "{}", f.err);
    assert!(
        f.err.contains(&format!("{p1} is not as approved")),
        "{}",
        f.err
    );
    assert!(!s.attempt_two_of_a());
}

impl Setup {
    /// `(action, plan_id, key)` of the `actions` rows, oldest first, leaving
    /// out the `plan_approve` rows that setting a plan up makes.
    fn actions(&self) -> Vec<(String, Option<String>, Option<String>)> {
        let db = self.db();
        let mut stmt = db
            .prepare(
                "SELECT action, plan_id, key FROM actions
                 WHERE action != 'plan_approve' ORDER BY id",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// A plan whose one task `a` was built and approved: its id and run folder.
    fn approved_run(&self) -> (String, PathBuf) {
        let id = self.plan(&plan_text(None, &[("a", "pa", &[])]));
        let f = self.work_all();
        assert_eq!(f.code, Some(1), "{}", f.err);
        let dir = self.runs().join(format!("{id}-a-1"));
        (id, dir)
    }
}

#[test]
fn hold_then_release_and_stop_each_add_a_timed_row() {
    let s = Setup::new(&config(1, 3), 0, "NEVER");
    for cmd in ["hold", "release"] {
        let o = s.hm(&[cmd, "--repo"]).arg(&s.repo).output().unwrap();
        assert!(o.status.success(), "{o:?}");
    }
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    s.record(&id, "a", &git(&s.repo, &["rev-parse", "HEAD"]));
    std::fs::create_dir_all(s.runs().join(format!("{id}-a-1"))).unwrap();
    let o = s.stop(&id, "a");
    assert!(o.status.success(), "{o:?}");
    let row = |a: &str, p: Option<&str>, k: Option<&str>| {
        (a.to_string(), p.map(String::from), k.map(String::from))
    };
    assert_eq!(
        s.actions(),
        vec![
            row("hold", None, None),
            row("release", None, None),
            row("stop", Some(&id), Some("a")),
        ]
    );
}

#[test]
fn a_refused_command_records_nothing() {
    let s = Setup::new(&config(1, 3), 0, "NEVER");
    let o = s.stop("nosuchplan", "a");
    assert!(!o.status.success());
    assert!(s.actions().is_empty());
}

#[test]
fn hm_pr_records_a_row_unless_dry_run_or_started_by_the_supervisor() {
    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let (id, dir) = s.approved_run();
    let pr = |extra: &[&str], supervisor: bool| {
        let mut cmd = s.hm(&["pr", "--run-dir"]);
        cmd.arg(&dir).args(extra);
        if supervisor {
            cmd.env("HM_SUPERVISOR", "1");
        }
        let o = cmd.output().unwrap();
        assert!(o.status.success(), "{o:?}");
    };
    pr(&["--dry-run"], false);
    assert!(s.actions().is_empty());
    pr(&[], true);
    assert_eq!(s.task(&id, "a").0, "pr_open");
    assert!(s.actions().is_empty());

    let s = Setup::new(&config(2, 3), 0, "NEVER");
    let (id, dir) = s.approved_run();
    let o = s.hm(&["pr", "--run-dir"]).arg(&dir).output().unwrap();
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        s.actions(),
        vec![("pr".into(), Some(id), Some("a".to_string()))]
    );
}

impl Setup {
    /// Put a `git` first on PATH that, when the supervisor runs its fetch and
    /// the file `race` exists, runs that file once first. Returns the file.
    fn racing_git(&mut self) -> PathBuf {
        let real = std::env::var("PATH")
            .unwrap_or_default()
            .split(':')
            .map(|d| Path::new(d).join("git"))
            .find(|p| p.is_file())
            .expect("git on PATH");
        let bin = self.p("race-bin");
        std::fs::create_dir_all(&bin).unwrap();
        let d = self.root.0.display();
        script(
            &bin.join("git"),
            &format!(
                "D={d}\nif [ \"$3\" = fetch ] && [ -f \"$D/race\" ]; then\n  \
                 mv \"$D/race\" \"$D/race.ran\"\n  sh \"$D/race.ran\"\nfi\nexec {} \"$@\"\n",
                real.display()
            ),
        );
        self.path = format!("{}:{}", bin.display(), self.path);
        self.p("race")
    }

    /// What the race does: `hm args... --repo <repo>`.
    fn race_hm(&self, race: &Path, args: &str) {
        std::fs::write(
            race,
            format!(
                "{} {args} --repo {} >> {} 2>&1 && touch {}\n",
                env!("CARGO_BIN_EXE_hm"),
                self.repo.display(),
                self.p("race.log").display(),
                self.p("race.ok").display()
            ),
        )
        .unwrap();
    }

    fn raced(&self) -> bool {
        self.p("race.ran").exists() && self.p("race.ok").exists()
    }

    fn newest_approval(&self, id: &str) -> i64 {
        self.db()
            .query_row(
                "SELECT MAX(id) FROM approvals WHERE plan_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap()
    }
}

fn not_started_lines(f: &Finished, id: &str) -> usize {
    f.err
        .lines()
        .filter(|l| l.starts_with(&format!("hm work: a of {id} was not started: ")))
        .count()
}

fn no_error_line(f: &Finished) {
    assert!(!f.err.lines().any(|l| l.starts_with("Error")), "{}", f.err);
}

#[test]
fn a_cancel_during_the_start_leaves_the_task_cancelled_and_the_run_ends_normally() {
    let mut s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let race = s.racing_git();
    s.race_hm(&race, &format!("cancel {id} a"));
    let f = s.work(&id);
    assert!(s.raced(), "{}", f.err);
    no_error_line(&f);
    assert_eq!(f.code, Some(0), "{}", f.err);
    assert_eq!(lines_of(&f), ["a  cancelled"], "{}", f.err);
    assert_eq!(not_started_lines(&f, &id), 1, "{}", f.err);
    assert_eq!(s.attempts(), 0);
    assert_eq!(s.task(&id, "a").0, "cancelled");
}

#[test]
fn a_new_approval_during_the_start_skips_it_and_a_later_pass_starts_it() {
    let mut s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let race = s.racing_git();
    s.race_hm(&race, &format!("plan approve {id}"));
    let f = s.work_all();
    assert!(s.raced(), "{}", f.err);
    no_error_line(&f);
    assert_eq!(f.code, Some(1), "{}", f.err);
    assert_eq!(
        lines_of(&f),
        plan_lines(&[(&id, "approved", &["a  approved"])]),
        "{}",
        f.err
    );
    assert_eq!(not_started_lines(&f, &id), 1, "{}", f.err);
    assert_eq!(s.attempts(), 1);
    let approval: i64 = s
        .db()
        .query_row(
            "SELECT approval_id FROM attempts WHERE key = 'a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(approval, s.newest_approval(&id));
}

#[test]
fn a_cancel_during_a_refused_start_is_not_overwritten_and_says_nothing_of_a_person() {
    let mut s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let folder = s.runs().join(format!("{id}-a-1"));
    std::fs::create_dir_all(&folder).unwrap();
    let race = s.racing_git();
    s.race_hm(&race, &format!("cancel {id} a"));
    let f = s.work_all();
    assert!(s.raced(), "{}", f.err);
    no_error_line(&f);
    assert_eq!(f.code, Some(0), "{}", f.err);
    assert_eq!(lines_of(&f), Vec::<&str>::new(), "{}", f.err);
    assert!(!f.err.contains("needs a person"), "{}", f.err);
    assert_eq!(not_started_lines(&f, &id), 1, "{}", f.err);
    let (state, reason) = s.task(&id, "a");
    assert_eq!(state, "cancelled");
    assert!(!reason.unwrap_or_default().contains("already exists"));
    assert_eq!(s.attempts(), 0);
}

#[test]
fn a_new_approval_during_a_refused_start_is_refused_again_by_a_later_pass() {
    let mut s = Setup::new(&config(2, 3), 0, "NEVER");
    let id = s.plan(&plan_text(None, &[("a", "pa", &[])]));
    let folder = s.runs().join(format!("{id}-a-1"));
    std::fs::create_dir_all(&folder).unwrap();
    let race = s.racing_git();
    s.race_hm(&race, &format!("plan approve {id}"));
    let f = s.work_all();
    assert!(s.raced(), "{}", f.err);
    no_error_line(&f);
    assert_eq!(f.code, Some(1), "{}", f.err);
    let why = format!(
        "a  needs_person  run folder {} already exists",
        folder.canonicalize().unwrap().display()
    );
    assert_eq!(
        lines_of(&f),
        plan_lines(&[(&id, "approved", &[why.as_str()])]),
        "{}",
        f.err
    );
    assert_eq!(not_started_lines(&f, &id), 1, "{}", f.err);
    assert_eq!(s.attempts(), 0);
    assert!(folder.exists());
}

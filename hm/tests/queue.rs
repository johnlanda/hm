//! `hm queue`, `hm cancel` and `hm plan render` through the binary, on a work
//! database that holds a task in each state.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::TempDir;
use hm::model::{Kind, Phase, Reply, ThreadConfig};
use hm::store::Store;
use hm::work::{self, NewAttempt, Outcome};
use hm::{approval, plan};
use serde_json::{Value, json};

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

/// A plan of tasks, each `(key, needs)`; a task's path is `p<key>`.
fn plan_text(tasks: &[(&str, &[&str])]) -> String {
    let mut out = String::from("version: 1\ntasks:\n");
    for (key, needs) in tasks {
        out.push_str(&format!(
            "  - key: {key}\n    title: Title of {key}\n    why: w\n    change: [c]\n    \
             limits: [l]\n    done_when: [d]\n    paths: [p{key}]\n    needs: [{}]\n",
            needs.join(", ")
        ));
    }
    out
}

struct Fx {
    root: TempDir,
    repo: PathBuf,
}

impl Fx {
    fn new() -> Fx {
        let root = TempDir::new("queue");
        let repo = root.0.join("repo");
        std::fs::create_dir_all(repo.join(".hm")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        git(&repo, &["remote", "add", "origin", "/nowhere/remote.git"]);
        std::fs::write(
            repo.join(".hm/config.yaml"),
            "version: 1\ngate: \"true\"\nwork:\n  max_tasks: 12\n\
             publish:\n  repo: org/repo\n  remote: origin\n  branch: main\n",
        )
        .unwrap();
        Fx { root, repo }
    }

    fn runs(&self) -> PathBuf {
        self.root.0.join("runs")
    }

    fn hm(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hm"));
        cmd.env("LC_ALL", "C")
            .args(args)
            .arg("--repo")
            .arg(&self.repo);
        cmd
    }

    fn ok(&self, args: &[&str]) -> String {
        let o = self.hm(args).output().unwrap();
        assert!(o.status.success(), "{o:?}");
        String::from_utf8(o.stdout).unwrap()
    }

    /// Store a plan; returns its id.
    fn import(&self, text: &str) -> String {
        let file = self.root.0.join("plan.yaml");
        std::fs::write(&file, text).unwrap();
        self.ok(&["plan", "import", file.to_str().unwrap()])
            .trim()
            .to_string()
    }

    fn db(&self) -> rusqlite::Connection {
        approval::open(&self.repo).unwrap()
    }

    fn set(&self, plan: &str, key: &str, state: &str, reason: Option<&str>, url: Option<&str>) {
        self.db()
            .execute(
                "UPDATE tasks SET state = ?3, reason = ?4, pr_url = ?5
                 WHERE plan_id = ?1 AND key = ?2",
                rusqlite::params![plan, key, state, reason, url],
            )
            .unwrap();
    }

    fn state(&self, plan: &str, key: &str) -> (String, Option<String>) {
        self.db()
            .query_row(
                "SELECT state, reason FROM tasks WHERE plan_id = ?1 AND key = ?2",
                [plan, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    fn record(&self, plan_id: &str, key: &str) {
        let plan = plan::load_stored(plan_id, &self.repo).unwrap();
        let approval = approval::latest(&self.repo, plan_id).unwrap().unwrap();
        let task = plan.tasks.iter().find(|t| t.key == key).unwrap();
        let mut conn = self.db();
        work::record_attempt(
            &mut conn,
            &NewAttempt {
                plan_id,
                key,
                approval_id: approval.id,
                run_root: &self.runs(),
                start_commit: "abc",
                task_text: &plan::render(task),
                task_hash: &plan::task_hash(task).unwrap(),
                config_text: "{}",
                publish_json: "{}",
                max_starts: 2,
                parent_key: None,
            },
        )
        .unwrap();
    }

    /// A run database for thread `p1-c-1` that was reviewed in two rounds.
    fn reviewed_thread(&self) {
        let dir = self.runs().join("p1-c-1");
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = Store::open(dir.join("run.db")).unwrap();
        let task = store
            .create_thread(
                &ThreadConfig {
                    id: "p1-c-1".into(),
                    builder: "builder".into(),
                    reviewer: "reviewer".into(),
                    task: "t".into(),
                    deadline: 1 << 40,
                    max_rounds: 2,
                    max_gate_fails: 2,
                    max_claims: 2,
                },
                0,
            )
            .unwrap();
        let issue = |id: &str, severity: &str, scope: Option<&str>| {
            let mut v = json!({"id": id, "severity": severity, "summary": "s"});
            if let Some(scope) = scope {
                v["scope"] = json!(scope);
            }
            v
        };
        // Round 1: two blocking issues in the task (one with no scope, which
        // counts as the task), a minor one, and a blocking one outside it.
        // Round 2: one blocking issue.
        let verdicts = [
            vec![
                issue("i1", "blocking", Some("task")),
                issue("i2", "blocking", None),
                issue("i3", "minor", Some("task")),
                issue("i4", "blocking", Some("outside")),
            ],
            vec![
                issue("i1", "blocking", Some("task")),
                issue("i5", "minor", Some("task")),
            ],
        ];
        // The store's own steps: round 1 goes back to the builder as
        // feedback; round 2 is the cap, so its verdict is the stall's notice.
        let tid = "p1-c-1";
        let reply =
            |from: &str, re: i64, gen_: i64, kind: Kind, commit: &str, body: String| Reply {
                from: from.into(),
                in_reply_to: re,
                claim_gen: gen_,
                kind,
                commit: commit.into(),
                body,
            };
        let step = |store: &mut Store, msg: i64, r: &dyn Fn(i64) -> Reply| {
            let g = store.claim(tid, msg, "worker", 1, 100).unwrap().unwrap();
            assert_eq!(store.submit(tid, &r(g), 1, true).unwrap(), Ok(()));
        };
        step(&mut store, task, &|g| {
            reply("builder", task, g, Kind::ReviewRequest, "c1", "b".into())
        });
        for (n, issues) in verdicts.iter().enumerate() {
            let commit = format!("c{}", n + 1);
            assert_eq!(
                store
                    .gate_result(tid, n as i64 + 1, true, "out", 1)
                    .unwrap(),
                Ok(())
            );
            let rr = store.outstanding(tid).unwrap().unwrap().id;
            let body = json!({"verdict": "feedback", "commit": commit, "approach_sound": true,
                              "issues": issues, "summary": "s"})
            .to_string();
            step(&mut store, rr, &|g| {
                reply(
                    "reviewer",
                    rr,
                    g,
                    Kind::ReviewFeedback,
                    &commit,
                    body.clone(),
                )
            });
            if n == 0 {
                let fb = store.outstanding(tid).unwrap().unwrap().id;
                step(&mut store, fb, &|g| {
                    reply("builder", fb, g, Kind::ReviewRequest, "c2", "b".into())
                });
            }
        }
        assert_eq!(store.thread(tid).unwrap().phase, Phase::Stalled);
    }

    /// Three plans: p1, approved, with a task in each state; p2, stored but
    /// not approved; p3, approved and edited since.
    fn scenario(&self) {
        let keys = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
        let needs: [&[&str]; 9] = [&[], &[], &[], &["c"], &[], &["e"], &[], &[], &[]];
        let tasks: Vec<(&str, &[&str])> = keys.into_iter().zip(needs).collect();
        let p1 = self.import(&plan_text(&tasks));
        assert_eq!(p1, "p1");
        self.import(&plan_text(&[("x", &[]), ("y", &["x"])]));
        let p3 = self.import(&plan_text(&[("k", &[])]));
        self.ok(&["plan", "approve", "p1"]);
        self.ok(&["plan", "approve", &p3]);
        let mut conn = self.db();
        // p2 was only imported: it has no rows, and still shows.
        for id in [&p1, &p3] {
            let plan = plan::load_stored(id, &self.repo).unwrap();
            work::ensure_tasks(&mut conn, id, &plan).unwrap();
        }
        drop(conn);
        self.record("p1", "c");
        self.record("p1", "h");
        work::finish_attempt(&mut self.db(), "p1-c-1", Outcome::Stalled, None, None).unwrap();
        self.reviewed_thread();
        self.set(
            "p1",
            "a",
            "merged",
            None,
            Some("https://github.com/org/repo/pull/1"),
        );
        self.set(
            "p1",
            "b",
            "pr_open",
            None,
            Some("https://github.com/org/repo/pull/2"),
        );
        self.set("p1", "g", "cancelled", None, None);
        self.set("p1", "i", "approved", None, None);
        let stored = self.repo.join(".git/hm/plans/p3/plan.yaml");
        let mut text = std::fs::read_to_string(&stored).unwrap();
        text.push_str("# edited\n");
        common::write_editable(stored, text);
    }
}

const QUEUE: &str = "\
Needs you:
  c of p1 needs you: stalled
  i of p1 is approved and not published: publish.auto is not true
  ready to merge: b of p1; merge https://github.com/org/repo/pull/2 first
  p2 is waiting for your approval
  p3 is halted: changed
supervisor needed: run hm work --watch
p1  approved
  a  merged  https://github.com/org/repo/pull/1
  b  pr_open  https://github.com/org/repo/pull/2
  c  needs_person  stalled  blocking per round: 2, 1
  d  planned  needs c, which is needs_person
  e  planned
  f  planned  starts after e is merged: needs it
  g  cancelled
  h  running
  i  approved
p2  waiting for approval  not reviewed  review 0 of 3
  x  planned
    forecast: starts at once
  y  planned  starts after x is merged: needs it
    forecast: starts after x is merged: needs it
p3  CHANGED since it was approved: it will not run  not reviewed
  k  planned
    forecast: starts at once
";

#[test]
fn queue_shows_every_task_and_marks_plans_that_do_not_run() {
    let fx = Fx::new();
    fx.scenario();
    assert_eq!(fx.ok(&["queue"]), QUEUE);
}

#[test]
fn queue_json_has_exactly_the_fields_and_the_expected_values() {
    let fx = Fx::new();
    fx.scenario();
    let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    let keys = |v: &Value| -> Vec<String> {
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    assert_eq!(
        keys(&v),
        [
            "actions",
            "held",
            "needs_you",
            "planning",
            "plans",
            "ready",
            "supervisor",
            "supervisor_needed",
            "supervisor_waiting",
            "version"
        ]
    );
    assert_eq!(v["version"], 2);
    assert_eq!(v["held"], false);
    assert_eq!(v["supervisor"], Value::Null);
    assert_eq!(v["supervisor_waiting"], false);
    let plans = v["plans"].as_array().unwrap();
    let ids: Vec<_> = plans.iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["p1", "p2", "p3"]);
    let approvals: Vec<_> = plans
        .iter()
        .map(|p| p["approval"].as_str().unwrap())
        .collect();
    assert_eq!(approvals, ["approved", "not_approved", "changed"]);
    for p in plans {
        assert_eq!(
            keys(p),
            [
                "acceptance",
                "actions",
                "approval",
                "approval_id",
                "approved_at",
                "finish",
                "finished",
                "goal_first_line",
                "halted",
                "id",
                "review",
                "review_dir",
                "reviews",
                "tasks"
            ]
        );
        for t in p["tasks"].as_array().unwrap() {
            assert_eq!(
                keys(t),
                [
                    "actions",
                    "attempt",
                    "blocking_per_round",
                    "cleaned",
                    "cleanup",
                    "conflicts_with",
                    "forecast",
                    "key",
                    "needs",
                    "parent",
                    "pr_url",
                    "proposal",
                    "reason",
                    "run_dir",
                    "starts_allowed",
                    "starts_used",
                    "state",
                    "thread",
                    "title",
                    "waits_for",
                    "waits_on"
                ]
            );
        }
    }
    let tasks = plans[0]["tasks"].as_array().unwrap();
    let run_dir = |t: &str| {
        std::path::absolute(fx.runs())
            .unwrap()
            .join(t)
            .to_string_lossy()
            .into_owned()
    };
    assert_eq!(
        tasks[2],
        json!({"key": "c", "title": "Title of c", "state": "needs_person",
               "waits_on": "stalled", "waits_for": null, "forecast": null, "conflicts_with": null, "pr_url": null, "thread": "p1-c-1",
               "run_dir": run_dir("p1-c-1"), "blocking_per_round": [2, 1], "cleaned": null,
               "reason": "stalled", "parent": null, "needs": [], "attempt": 1, "starts_used": 1,
               "starts_allowed": 2, "cleanup": [], "actions": ["cancel", "continue"], "proposal": null})
    );
    assert_eq!(
        tasks[0],
        json!({"key": "a", "title": "Title of a", "state": "merged",
               "waits_on": "https://github.com/org/repo/pull/1", "waits_for": null, "forecast": null, "conflicts_with": null,
               "pr_url": "https://github.com/org/repo/pull/1", "thread": null,
               "run_dir": null, "blocking_per_round": null, "cleaned": null,
               "reason": null, "parent": null, "needs": [], "attempt": null, "starts_used": 0,
               "starts_allowed": 2, "cleanup": [], "actions": [], "proposal": null})
    );
    // Only an approved plan has a limit of starts to report.
    assert_eq!(plans[1]["tasks"][0]["starts_allowed"], Value::Null);
    assert_eq!(plans[2]["tasks"][0]["starts_allowed"], Value::Null);
    // A running task has a thread and a folder but no verdicts to count.
    assert_eq!(tasks[7]["thread"], "p1-h-1");
    assert_eq!(tasks[7]["run_dir"], run_dir("p1-h-1"));
    assert_eq!(tasks[7]["blocking_per_round"], Value::Null);
    // A planned task waits on a needed task that is not merged; with no
    // needs it waits on nothing.
    assert_eq!(tasks[3]["waits_on"], "needs c, which is needs_person");
    assert_eq!(tasks[4]["waits_on"], Value::Null);
    assert_eq!(tasks[5]["waits_on"], "starts after e is merged: needs it");
}

#[test]
fn a_planned_task_waits_on_a_running_need() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[]), ("b", &["a"])]);
    fx.ok(&["plan", "approve", &id]);
    work::ensure_tasks(
        &mut fx.db(),
        &id,
        &plan::load_stored(&id, &fx.repo).unwrap(),
    )
    .unwrap();
    fx.record(&id, "a");
    let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    let tasks = v["plans"][0]["tasks"].as_array().unwrap();
    assert_eq!(tasks[0]["waits_on"], Value::Null);
    assert_eq!(tasks[1]["waits_on"], "starts after a is merged: needs it");
}

#[test]
fn a_planned_task_waits_on_a_pr_open_task_of_another_plan_that_overlaps() {
    let fx = Fx::new();
    // Both plans have a task `a` with the path `pa`.
    let p1 = imported(&fx, &[("a", &[])]);
    let p2 = imported(&fx, &[("a", &[]), ("b", &[])]);
    for id in [&p1, &p2] {
        fx.ok(&["plan", "approve", id]);
        work::ensure_tasks(&mut fx.db(), id, &plan::load_stored(id, &fx.repo).unwrap()).unwrap();
    }
    fx.record(&p1, "a");
    // The waits of p2's `a` and `b` while p1's `a` is in `state`.
    let waits = |state: &str| {
        let url = (state == "pr_open").then_some("https://github.com/org/repo/pull/1");
        fx.set(&p1, "a", state, None, url);
        let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
        let plans = v["plans"].as_array().unwrap();
        let tasks = plans.iter().find(|p| p["id"] == p2.as_str()).unwrap()["tasks"]
            .as_array()
            .unwrap();
        assert_eq!(tasks[1]["waits_on"], Value::Null, "{state}");
        (tasks[0]["waits_on"].clone(), tasks[0]["waits_for"].clone())
    };
    let held = json!(format!(
        "starts after {p1}/a is merged: it changes the same files"
    ));
    for state in ["running", "approved", "pushing"] {
        let (on, for_) = waits(state);
        assert_eq!(on, held, "{state}");
        assert_eq!(
            for_,
            json!({"plan": p1, "key": "a", "pr_url": null, "until": "merged"}),
            "{state}"
        );
    }
    let (on, for_) = waits("pr_open");
    assert_eq!(
        on,
        json!("starts after #1 is merged: p1/a changes the same files")
    );
    assert_eq!(
        for_,
        json!({"plan": p1, "key": "a", "pr_url": "https://github.com/org/repo/pull/1",
               "until": "merged"})
    );
    for state in ["needs_person", "cancelling", "merged", "cancelled"] {
        assert_eq!(waits(state), (Value::Null, Value::Null), "{state}");
    }
}

/// The `cleaned` field of task `key` of p1.
fn cleaned_of(fx: &Fx, key: &str) -> Value {
    let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    let tasks = v["plans"][0]["tasks"].as_array().unwrap();
    tasks.iter().find(|t| t["key"] == key).unwrap()["cleaned"].clone()
}

/// Record thread `p1-c-1` as cleaned in its run database.
fn clean_c(fx: &Fx) {
    let mut store = Store::open(fx.runs().join("p1-c-1/run.db")).unwrap();
    store.record_cleaned("p1-c-1", 5).unwrap();
}

#[test]
fn a_merged_task_reports_whether_its_thread_was_cleaned() {
    let fx = Fx::new();
    fx.scenario();
    fx.set("p1", "c", "merged", None, None);
    assert_eq!(cleaned_of(&fx, "c"), json!(false));
    clean_c(&fx);
    assert_eq!(cleaned_of(&fx, "c"), json!(true));
}

#[test]
fn a_merged_task_whose_run_folder_is_gone_reports_null() {
    let fx = Fx::new();
    fx.scenario();
    // Thread p1-h-1 has no run folder.
    fx.set("p1", "h", "merged", None, None);
    assert_eq!(cleaned_of(&fx, "h"), Value::Null);
}

#[test]
fn only_a_merged_task_reports_cleaned() {
    let fx = Fx::new();
    fx.scenario();
    clean_c(&fx);
    fx.set("p1", "c", "approved", None, None);
    assert_eq!(cleaned_of(&fx, "c"), Value::Null);
    // A planned task has no attempt.
    assert_eq!(cleaned_of(&fx, "d"), Value::Null);
}

#[test]
fn queue_with_no_work_database_says_so_and_creates_nothing() {
    let fx = Fx::new();
    assert_eq!(fx.ok(&["queue"]), "No plans.\n");
    assert!(!fx.repo.join(".git/hm/work.db").exists());
    let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    assert_eq!(
        v,
        json!({"version": 2, "held": false, "actions": ["hold"], "supervisor": null,
               "supervisor_waiting": false,
               "supervisor_needed": false, "needs_you": [], "ready": [], "planning": [], "plans": []})
    );
}

#[test]
fn a_queue_with_no_ready_group_prints_an_empty_ready_list() {
    let fx = Fx::new();
    let v = queue_json(&fx);
    assert_eq!(v["ready"], json!([]));
    assert!(v.as_object().unwrap().contains_key("ready"));
}

#[test]
fn cancel_of_a_running_task_is_refused() {
    let fx = Fx::new();
    fx.scenario();
    let o = fx.hm(&["cancel", "p1", "h"]).output().unwrap();
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("running"),
        "{o:?}"
    );
    assert_eq!(fx.state("p1", "h").0, "running");
    let o = fx.hm(&["cancel", "p1", "nope"]).output().unwrap();
    assert!(!o.status.success());
}

#[test]
fn cancel_of_a_merged_task_is_refused() {
    let fx = Fx::new();
    fx.scenario();
    let o = fx.hm(&["cancel", "p1", "a"]).output().unwrap();
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("task a is merged; it cannot be cancelled"),
        "{o:?}"
    );
    assert_eq!(fx.state("p1", "a").0, "merged");
}

#[test]
fn cancel_of_a_pr_open_task_is_a_request_and_shows_as_cancelling() {
    let fx = Fx::new();
    fx.scenario();
    let url = "https://github.com/org/repo/pull/2";
    assert_eq!(
        fx.ok(&["cancel", "p1", "b"]),
        format!("Cancel of b of p1 requested (it was pr_open); hm work closes {url} first.\n")
    );
    assert_eq!(fx.state("p1", "b").0, "cancelling");
    let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    let b = &v["plans"][0]["tasks"][1];
    assert_eq!(b["key"], "b");
    assert_eq!(b["state"], "cancelling");
    assert_eq!(b["waits_on"], url);
    assert_eq!(b["pr_url"], url);
    let o = fx.hm(&["cancel", "p1", "b"]).output().unwrap();
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("task b is already being cancelled"),
        "{o:?}"
    );
}

#[test]
fn cancel_of_a_planned_task_leaves_its_dependents_planned_and_derives_why() {
    let fx = Fx::new();
    fx.scenario();
    assert_eq!(
        fx.ok(&["cancel", "p1", "e"]),
        "Cancelled e of p1 (it was planned).\n\
         f cannot start: needs e, which is cancelled\n"
    );
    assert_eq!(fx.state("p1", "e"), ("cancelled".into(), None));
    assert_eq!(fx.state("p1", "f"), ("planned".into(), None));
    let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    let f = &v["plans"][0]["tasks"][5];
    assert_eq!(f["key"], "f");
    assert_eq!(f["state"], "planned");
    assert_eq!(f["waits_on"], "needs e, which is cancelled");
    let queue = fx.ok(&["queue"]);
    assert!(queue.contains("  e  cancelled\n"), "{queue}");
    assert!(
        queue.contains("  f  planned  needs e, which is cancelled\n"),
        "{queue}"
    );
}

/// What the unit test of `plan::render` expects for the same task.
const RENDERED: &str = "# Report thread status to the terminal with OSC 7501\n\n\
     Herdr Core shows what a program is doing only when the program prints\n\
     an OSC 7501 report. hm prints none.\n\n\
     ## Change\n\n- Add hm/src/osc7501.rs with a pure function that builds one report.\n\n\
     ## Limits\n\n- No new dependency.\n\n\
     ## Done when\n\n- sh hm/gate.sh passes.\n\n\
     ## Files this task expects to touch\n\n- hm/src/osc7501.rs\n";

#[test]
fn plan_render_prints_the_text_a_builder_receives() {
    let fx = Fx::new();
    let text = "\
version: 1
tasks:
  - key: osc7501
    title: Report thread status to the terminal with OSC 7501
    why: |
      Herdr Core shows what a program is doing only when the program prints
      an OSC 7501 report. hm prints none.
    change:
      - Add hm/src/osc7501.rs with a pure function that builds one report.
    limits:
      - No new dependency.
    done_when:
      - sh hm/gate.sh passes.
    paths:
      - hm/src/osc7501.rs
    needs: []
";
    let id = fx.import(text);
    assert_eq!(fx.ok(&["plan", "render", &id, "osc7501"]), RENDERED);
    let file = fx.root.0.join("plan.yaml");
    let by_file = fx.ok(&["plan", "render", file.to_str().unwrap(), "osc7501"]);
    assert_eq!(by_file, RENDERED);
    let o = fx.hm(&["plan", "render", &id, "nope"]).output().unwrap();
    assert!(!o.status.success());
}

/// A plan stored with `hm plan import` and nothing else.
fn imported(fx: &Fx, tasks: &[(&str, &[&str])]) -> String {
    fx.import(&plan_text(tasks))
}

#[test]
fn an_imported_plan_is_queued_and_can_be_cancelled_before_any_approval() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[]), ("b", &["a"])]);
    assert_eq!(
        fx.ok(&["queue"]),
        format!(
            "Needs you:\n  {id} is waiting for your approval\n\
             {id}  waiting for approval  not reviewed  review 0 of 3\n  a  planned\n    forecast: starts at once\n  \
             b  planned  starts after a is merged: needs it\n    \
             forecast: starts after a is merged: needs it\n"
        )
    );
    assert_eq!(
        fx.ok(&["cancel", &id, "a"]),
        "Cancelled a of p1 (it was planned).\nb cannot start: needs a, which is cancelled\n"
    );
    assert_eq!(fx.state(&id, "a").0, "cancelled");
}

#[test]
fn a_moved_or_removed_publish_remote_changes_the_approval() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    fx.ok(&["plan", "approve", &id]);
    assert_eq!(
        fx.ok(&["queue"]),
        "supervisor needed: run hm work --watch\np1  approved\n  a  planned\n"
    );
    git(
        &fx.repo,
        &["remote", "set-url", "origin", "/elsewhere/remote.git"],
    );
    let changed = "Needs you:\n  p1 is halted: changed\np1  CHANGED";
    assert!(fx.ok(&["queue"]).starts_with(changed));
    git(
        &fx.repo,
        &["remote", "set-url", "origin", "/nowhere/remote.git"],
    );
    assert!(fx.ok(&["queue"]).contains("\np1  approved"));
    git(&fx.repo, &["remote", "remove", "origin"]);
    assert!(fx.ok(&["queue"]).starts_with(changed));
}

#[test]
fn only_the_current_tasks_of_a_reapproved_plan_are_queued() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[]), ("b", &[])]);
    fx.ok(&["plan", "approve", &id]);
    fx.ok(&["cancel", &id, "b"]);
    let stored = fx.repo.join(".git/hm/plans/p1/plan.yaml");
    common::write_editable(&stored, plan_text(&[("a", &[])]));
    fx.ok(&["plan", "approve", &id]);
    // The cancelled row of `b` is not in the plan now: listed after its tasks.
    assert_eq!(
        fx.ok(&["queue"]),
        "supervisor needed: run hm work --watch\np1  approved\n  a  planned\n  b  cancelled\n"
    );
    let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    let tasks = v["plans"][0]["tasks"].as_array().unwrap();
    assert_eq!(tasks[0]["title"], "Title of a");
    assert_eq!(tasks[1]["title"], Value::Null);
}

#[test]
fn a_plan_that_does_not_load_is_listed_from_the_database_and_cannot_be_cancelled() {
    let fx = Fx::new();
    let id = imported(&fx, &[("b", &[]), ("a", &[])]);
    fx.ok(&["plan", "approve", &id]);
    work::ensure_tasks(
        &mut fx.db(),
        &id,
        &plan::load_stored(&id, &fx.repo).unwrap(),
    )
    .unwrap();
    std::fs::write(
        fx.repo.join(".hm/config.yaml"),
        "version: 1\ngate: \"true\"\nwork:\n  max_tasks: 1\n\
         publish:\n  repo: org/repo\n  remote: origin\n  branch: main\n",
    )
    .unwrap();
    // In key order, with no titles and the load error on the first line.
    let text = fx.ok(&["queue"]);
    let head = "Needs you:\n  p1 is halted: does not load\np1  the plan does not load: ";
    assert!(text.starts_with(head), "{text}");
    assert!(text.ends_with("\n  a  planned\n  b  planned\n"), "{text}");
    let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    assert_eq!(v["plans"][0]["approval"], "changed");
    let tasks = v["plans"][0]["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    assert!(tasks.iter().all(|t| t["title"].is_null()));
    assert_eq!(tasks[0]["key"], "a");
    let o = fx.hm(&["cancel", &id, "a"]).output().unwrap();
    assert!(!o.status.success());
    assert_eq!(fx.state(&id, "a").0, "planned");
}

#[test]
fn a_task_lists_the_keys_it_needs_in_plan_order() {
    let fx = Fx::new();
    imported(&fx, &[("a", &[]), ("b", &["a"])]);
    let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    let tasks = v["plans"][0]["tasks"].as_array().unwrap();
    assert_eq!(tasks[0]["key"], "a");
    assert_eq!(tasks[0]["needs"], json!([]));
    assert_eq!(tasks[1]["key"], "b");
    assert_eq!(tasks[1]["needs"], json!(["a"]));
}

#[test]
fn a_plan_that_does_not_load_gives_no_needs() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[]), ("b", &["a"])]);
    fx.ok(&["plan", "approve", &id]);
    work::ensure_tasks(
        &mut fx.db(),
        &id,
        &plan::load_stored(&id, &fx.repo).unwrap(),
    )
    .unwrap();
    std::fs::write(
        fx.repo.join(".hm/config.yaml"),
        "version: 1\ngate: \"true\"\nwork:\n  max_tasks: 1\n\
         publish:\n  repo: org/repo\n  remote: origin\n  branch: main\n",
    )
    .unwrap();
    let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    assert_eq!(v["plans"][0]["approval"], "changed");
    let tasks = v["plans"][0]["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    assert!(tasks.iter().all(|t| t["needs"] == json!([])));
}

#[test]
fn a_plan_that_does_not_load_is_changed_even_if_never_approved() {
    let fx = Fx::new();
    imported(&fx, &[("a", &[]), ("b", &[])]);
    std::fs::write(
        fx.repo.join(".hm/config.yaml"),
        "version: 1\ngate: \"true\"\nwork:\n  max_tasks: 1\n\
         publish:\n  repo: org/repo\n  remote: origin\n  branch: main\n",
    )
    .unwrap();
    let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    assert_eq!(v["plans"][0]["approval"], "changed");
    // The text does not claim an approval that never happened.
    let text = fx.ok(&["queue"]);
    let head = "Needs you:\n  p1 is halted: does not load\np1  the plan does not load: ";
    assert!(text.starts_with(head), "{text}");
    assert!(!text.contains("approved"), "{text}");
}

#[test]
fn what_a_task_waits_on_does_not_depend_on_the_plan() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[]), ("b", &[])]);
    fx.ok(&["plan", "approve", &id]);
    let stored = fx.repo.join(".git/hm/plans/p1/plan.yaml");
    common::write_editable(&stored, plan_text(&[("a", &[]), ("b", &["a"])]));
    assert!(fx.ok(&["queue"]).ends_with(
        "  a  planned\n    forecast: starts at once\n  b  planned  starts after a is merged: needs it\n    forecast: starts after a is merged: needs it\n"
    ));
}

#[test]
fn queue_reads_a_database_in_a_folder_that_cannot_be_written() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    fx.ok(&["plan", "approve", &id]);
    let plan = plan::load_stored(&id, &fx.repo).unwrap();
    work::ensure_tasks(&mut fx.db(), &id, &plan).unwrap();
    // A state only the database knows.
    fx.set(&id, "a", "cancelled", None, None);
    let dir = fx.repo.join(".git/hm");
    let set = |mode| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    set(0o555);
    let o = fx.hm(&["queue"]).output().unwrap();
    set(0o755);
    assert!(o.status.success(), "{o:?}");
    assert!(
        String::from_utf8(o.stdout)
            .unwrap()
            .contains("  a  cancelled\n")
    );
}

#[test]
fn a_database_from_before_the_task_tables_still_lists_plans() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    let conn = rusqlite::Connection::open(fx.repo.join(".git/hm/work.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE approvals (id INTEGER PRIMARY KEY AUTOINCREMENT, plan_id TEXT NOT NULL,
         plan_hash TEXT NOT NULL, config_hash TEXT NOT NULL, destination TEXT NOT NULL,
         approved_at INTEGER NOT NULL);",
    )
    .unwrap();
    drop(conn);
    assert_eq!(
        fx.ok(&["queue"]),
        format!(
            "Needs you:\n  {id} is waiting for your approval\n{id}  waiting for approval  not reviewed  review 0 of 3\n  a  planned\n    forecast: starts at once\n"
        )
    );
}

#[test]
fn json_belongs_to_queue_alone() {
    let fx = Fx::new();
    let o = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["pr", "--run-dir", "/nonexistent", "--json"])
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("--json"),
        "{o:?}"
    );
    let o = fx.hm(&["cancel", "p1", "a", "--json"]).output().unwrap();
    assert!(!o.status.success());
}

#[test]
fn plan_render_takes_a_file_name_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let fx = Fx::new();
    let file = fx
        .root
        .0
        .join(std::ffi::OsStr::from_bytes(b"plan-\xff.yaml"));
    // Some file systems (APFS) refuse such a name; there is nothing to test.
    if std::fs::write(&file, plan_text(&[("a", &[])])).is_err() {
        return;
    }
    let o = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["plan", "render"])
        .arg(&file)
        .arg("a")
        .arg("--repo")
        .arg(&fx.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stdout).starts_with("# Title of a\n"));
}

#[test]
fn a_renamed_task_is_listed_twice() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    fx.ok(&["plan", "approve", &id]);
    let plan = plan::load_stored(&id, &fx.repo).unwrap();
    work::ensure_tasks(&mut fx.db(), &id, &plan).unwrap();
    fx.record(&id, "a");
    let stored = fx.repo.join(".git/hm/plans/p1/plan.yaml");
    common::write_editable(&stored, plan_text(&[("renamed", &[])]));
    let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    let tasks = v["plans"][0]["tasks"].as_array().unwrap();
    let find = |k: &str| tasks.iter().find(|t| t["key"] == k).unwrap();
    let keys: Vec<_> = tasks.iter().map(|t| t["key"].as_str().unwrap()).collect();
    assert_eq!(keys, ["renamed", "a"]);
    assert_eq!(find("renamed")["state"], "planned");
    assert_eq!(find("renamed")["title"], "Title of renamed");
    assert_eq!(find("a")["title"], Value::Null);
    assert_eq!(find("a")["state"], "running");
    assert_eq!(find("a")["thread"], "p1-a-1");
    assert!(find("a")["run_dir"].is_string());
}

#[test]
fn queue_says_starts_are_held_only_while_they_are() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    fx.ok(&["plan", "approve", &id]);
    let before = fx.ok(&["queue"]);
    assert!(!before.contains("starts are held"), "{before}");
    assert_eq!(fx.ok(&["hold"]), "starts are held\n");
    let held = fx.ok(&["queue"]);
    assert_eq!(held.lines().next(), Some("starts are held"));
    assert_eq!(held.lines().nth(1), Some("p1  approved"));
    // The JSON form says so too.
    let v: Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    assert_eq!(v["held"], true);
    assert_eq!(fx.ok(&["release"]), "starts are released\n");
    assert_eq!(fx.ok(&["queue"]), before);
}

// ------------------------------------------------------- confirmed values

const NO_MATCH: &str = "the confirmation no longer matches";

#[test]
fn cancel_checks_the_confirmed_attempt() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[]), ("b", &[])]);
    let o = fx
        .hm(&["cancel", &id, "a", "--expect-attempt", "1"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains(&format!(
            "{NO_MATCH}: attempt is 0, not 1; nothing was changed"
        )),
        "{o:?}"
    );
    // Nothing was written: no database was made, so no rows of a plan that
    // was never run either.
    assert!(!fx.repo.join(".git/hm/work.db").exists());
    for cmd in ["stop", "continue"] {
        let o = fx
            .hm(&[cmd, &id, "a", "--expect-attempt", "1"])
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        assert!(
            String::from_utf8_lossy(&o.stderr).contains(&format!(
                "{NO_MATCH}: attempt is 0, not 1; nothing was changed"
            )),
            "{cmd}: {o:?}"
        );
    }
    assert!(!fx.repo.join(".git/hm/work.db").exists());
    let rows: i64 = fx
        .db()
        .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
    assert_eq!(
        fx.ok(&["cancel", &id, "a", "--expect-attempt", "0"]),
        "Cancelled a of p1 (it was planned).\n"
    );
    assert_eq!(fx.state(&id, "a").0, "cancelled");
    // A value that is not a number is an option error.
    let o = fx
        .hm(&["cancel", &id, "b", "--expect-attempt", "x"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&o.stderr).contains(NO_MATCH));
    // A command that takes no task options refuses them.
    let o = fx.hm(&["hold", "--expect-attempt", "0"]).output().unwrap();
    assert_eq!(o.status.code(), Some(1));
}

#[test]
fn hold_of_another_repository_is_refused_and_a_linked_worktree_is_accepted() {
    let fx = Fx::new();
    let other = TempDir::new("queue-other");
    git(&other.0, &["init", "-q", "-b", "main"]);
    let o = fx
        .hm(&["hold", "--expect-repo", other.0.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let canon = |p: PathBuf| std::fs::canonicalize(p.join(".git")).unwrap();
    assert!(
        String::from_utf8_lossy(&o.stderr).contains(&format!(
            "{NO_MATCH}: repo is {}, not {}; nothing was changed",
            canon(fx.repo.clone()).display(),
            canon(other.0.clone()).display()
        )),
        "{o:?}"
    );
    assert_eq!(queue_json(&fx)["held"], false);
    let linked = fx.root.0.join("linked");
    git(
        &fx.repo,
        &[
            "worktree",
            "add",
            "-q",
            linked.to_str().unwrap(),
            "-b",
            "side",
        ],
    );
    assert_eq!(
        fx.ok(&["hold", "--expect-repo", linked.to_str().unwrap()]),
        "starts are held\n"
    );
    assert_eq!(queue_json(&fx)["held"], true);
    assert_eq!(
        fx.ok(&["release", "--expect-repo", linked.to_str().unwrap()]),
        "starts are released\n"
    );
    assert_eq!(queue_json(&fx)["held"], false);
}

#[test]
fn queue_json_gives_the_newest_approval_row_id() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    assert_eq!(queue_json(&fx)["plans"][0]["approval_id"], Value::Null);
    fx.ok(&["plan", "approve", &id]);
    let first = queue_json(&fx)["plans"][0]["approval_id"].as_i64().unwrap();
    fx.ok(&["plan", "approve", &id]);
    let second = queue_json(&fx)["plans"][0]["approval_id"].as_i64().unwrap();
    assert!(second > first);
    let newest: i64 = fx
        .db()
        .query_row("SELECT MAX(id) FROM approvals", [], |r| r.get(0))
        .unwrap();
    assert_eq!(second, newest);
}

#[test]
fn queue_reports_the_review_of_a_plan_that_is_not_approved() {
    use hm::plan_review::{Finding, Outcome, Record, ReviewLock, Severity, key, write_record};
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    let review = |fx: &Fx| queue_json(fx)["plans"][0]["review"].clone();
    let line = |fx: &Fx, end: &str| {
        assert!(
            fx.ok(&["queue"]).contains(&format!(
                "{id}  waiting for approval  {end}  review 0 of 3\n"
            )),
            "{end}"
        );
    };
    assert_eq!(review(&fx), json!({"state": "none"}));
    line(&fx, "not reviewed");
    let (loaded, bytes) = plan::load_stored_bytes(&id, &fx.repo).unwrap();
    let dir = plan::stored_dir(&fx.repo, &id).unwrap();
    let k = key(&bytes, &plan::goal_state(&loaded, &dir)).unwrap();
    let lock = ReviewLock::take(&dir, &k).unwrap();
    assert_eq!(review(&fx), json!({"state": "running"}));
    line(&fx, "review running");
    drop(lock);
    assert_eq!(
        review(&fx),
        json!({"state": "did not run", "reason": "the review ended without a record"})
    );
    line(&fx, "review did not run");
    let finding = |severity| Finding {
        task: None,
        severity,
        text: "text".into(),
    };
    let record = |findings| Record {
        version: 1,
        key: k.clone(),
        commit: None,
        reviewed_at: 5,
        outcome: Outcome::Done { findings },
    };
    let mut five = vec![finding(Severity::Blocking); 2];
    five.extend(vec![finding(Severity::Minor); 3]);
    write_record(&dir, &record(five)).unwrap();
    assert_eq!(
        review(&fx),
        json!({"state": "done", "findings": 5, "blocking": 2})
    );
    line(&fx, "review: 2 blocking of 5");
    write_record(&dir, &record(vec![finding(Severity::Minor); 4])).unwrap();
    line(&fx, "review: 4 findings, none blocking");
    write_record(&dir, &record(vec![finding(Severity::Minor)])).unwrap();
    line(&fx, "review: 1 finding, none blocking");
    write_record(&dir, &record(vec![])).unwrap();
    assert_eq!(
        review(&fx),
        json!({"state": "done", "findings": 0, "blocking": 0})
    );
    line(&fx, "review: no findings");
}

#[test]
fn a_withdrawn_plan_shows_as_withdrawn_and_does_not_need_you() {
    let fx = Fx::new();
    std::fs::write(fx.root.0.join("goal.md"), "Add b.\nMore.\n").unwrap();
    let text = plan_text(&[("a", &[])]).replace("tasks:", "goal: goal.md\ntasks:");
    let id = fx.import(&text);
    let v = queue_json(&fx);
    assert_eq!(plan_actions(&v, &id), json!(["approve", "dismiss"]));
    assert_eq!(v["plans"][0]["goal_first_line"], "Add b.");
    assert!(fx.ok(&["queue"]).contains("waiting for approval"));
    fx.ok(&["plan", "dismiss", &id]);
    let out = fx.ok(&["queue"]);
    assert!(out.contains("p1  withdrawn\n  a  planned\n"), "{out}");
    assert!(!out.contains("waiting for approval"), "{out}");
    assert!(!out.contains("Needs you"), "{out}");
    let v = queue_json(&fx);
    assert_eq!(v["version"], 2);
    assert_eq!(v["plans"][0]["approval"], "withdrawn");
    assert_eq!(v["plans"][0]["actions"], json!([]));
    assert_eq!(v["plans"][0]["tasks"][0]["actions"], json!([]));
    assert_eq!(v["needs_you"], json!([]));
}

#[test]
fn a_plans_base_branch_shows_in_json_and_text_only_when_it_has_one() {
    let fx = Fx::new();
    let with = fx.import(&plan_text(&[("a", &[])]).replace("tasks:", "base_branch: poc\ntasks:"));
    let without = imported(&fx, &[("b", &[])]);
    let v = queue_json(&fx);
    let plan = |id: &str| {
        v["plans"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(plan(&with)["base_branch"], "poc");
    assert!(plan(&without).get("base_branch").is_none());
    let text = fx.ok(&["queue"]);
    let line = |id: &str| {
        text.lines()
            .find(|l| l.starts_with(&format!("{id}  ")))
            .unwrap()
            .to_string()
    };
    assert!(line(&with).ends_with("  on poc"), "{text}");
    assert!(!line(&without).contains(" on "), "{text}");
}

#[test]
fn an_approved_plan_has_no_review() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    fx.ok(&["plan", "approve", &id]);
    assert_eq!(queue_json(&fx)["plans"][0]["review"], Value::Null);
}

// ---------------------------------------------------------------- v2 facts

fn queue_json(fx: &Fx) -> Value {
    serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap()
}

/// A repository with plan `p1` of one task `a` that nothing blocks, approved,
/// with its row made.
fn one_planned_task() -> Fx {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    fx.ok(&["plan", "approve", &id]);
    work::ensure_tasks(
        &mut fx.db(),
        &id,
        &plan::load_stored(&id, &fx.repo).unwrap(),
    )
    .unwrap();
    fx
}

/// The process id of this test, a process that is running.
fn own() -> u32 {
    std::process::id()
}

/// The identity of the `hm` binary under test.
fn me() -> Option<String> {
    hm::build::identity_of(Path::new(env!("CARGO_BIN_EXE_hm")))
}

/// With the lock held and a record of this build, of another, of none, and a
/// table from before the column.
#[test]
fn a_supervisor_of_another_or_no_build_is_stale() {
    let fx = one_planned_task();
    let stale_line = "supervisor runs an older build of hm: restart it";
    let text_lines =
        |fx: &Fx| -> Vec<String> { fx.ok(&["queue"]).lines().map(str::to_string).collect() };

    // No supervisor reported: no stale, no line, whatever the record says.
    work::write_supervisor(&mut fx.db(), own(), "repository", true, None).unwrap();
    assert_eq!(queue_json(&fx)["supervisor"], Value::Null);
    assert!(!text_lines(&fx).iter().any(|l| l == stale_line));

    let _lock = hold(&fx, "work.lock");
    work::write_supervisor(&mut fx.db(), own(), "repository", true, me().as_deref()).unwrap();
    assert_eq!(queue_json(&fx)["supervisor"]["stale"], false);
    assert!(!text_lines(&fx).iter().any(|l| l == stale_line));

    work::write_supervisor(
        &mut fx.db(),
        own(),
        "repository",
        true,
        Some("0-0.000000000"),
    )
    .unwrap();
    assert_eq!(queue_json(&fx)["supervisor"]["stale"], true);
    let lines = text_lines(&fx);
    assert_eq!(lines[0], "supervisor: repository");
    assert_eq!(lines[1], stale_line);

    work::write_supervisor(&mut fx.db(), own(), "repository", true, None).unwrap();
    assert_eq!(queue_json(&fx)["supervisor"]["stale"], true);

    fx.db()
        .execute_batch(&format!(
            "DROP TABLE supervisor;
             CREATE TABLE supervisor (id INTEGER PRIMARY KEY CHECK (id = 1), pid INTEGER NOT NULL,
               scope TEXT NOT NULL, watch INTEGER NOT NULL, leaving INTEGER NOT NULL);
             INSERT INTO supervisor VALUES (1, {}, 'repository', 1, 0);",
            own()
        ))
        .unwrap();
    assert_eq!(queue_json(&fx)["supervisor"]["stale"], true);
    assert_eq!(text_lines(&fx)[1], stale_line);
}

/// Take the exclusive lock `name` of `hm/` from this process.
fn hold(fx: &Fx, name: &str) -> std::fs::File {
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(fx.repo.join(".git/hm").join(name))
        .unwrap();
    file.try_lock().unwrap();
    file
}

#[test]
fn halted_names_why_a_plan_is_not_served_and_a_finished_plan_is_never_halted() {
    let fx = Fx::new();
    fx.scenario();
    // p4 was approved and then its stored plan broke.
    let p4 = imported(&fx, &[("m", &[])]);
    fx.ok(&["plan", "approve", &p4]);
    common::write_editable(fx.repo.join(".git/hm/plans/p4/plan.yaml"), "not: [a plan");
    let v = queue_json(&fx);
    let plans = v["plans"].as_array().unwrap();
    let halted: Vec<_> = plans.iter().map(|p| p["halted"].clone()).collect();
    assert_eq!(
        halted,
        [
            Value::Null,
            json!("not approved"),
            json!("changed"),
            json!("does not load")
        ]
    );
    assert!(plans.iter().all(|p| p["finished"] == false));
    let needs = v["needs_you"].as_array().unwrap();
    for (plan, why) in [
        ("p2", "not approved"),
        ("p3", "changed"),
        ("p4", "does not load"),
    ] {
        let n = needs
            .iter()
            .find(|n| n["id"] == format!("halted:{plan}"))
            .unwrap();
        assert_eq!(n["halted"], why);
    }
    assert!(
        needs
            .iter()
            .filter(|n| n["kind"] != "halted")
            .all(|n| n.get("halted").is_none())
    );
    // An approval records its time; a plan never approved has none.
    assert!(plans[0]["approved_at"].is_i64());
    assert_eq!(plans[1]["approved_at"], Value::Null);
    // The edited plan is finished once every row is merged or cancelled.
    fx.set("p3", "k", "merged", None, None);
    let v = queue_json(&fx);
    assert_eq!(v["plans"][2]["finished"], true);
    assert_eq!(v["plans"][2]["halted"], Value::Null);
    assert_eq!(v["plans"][2]["approval"], "changed");
}

#[test]
fn a_continued_stacked_task_reports_its_reason_parent_and_starts() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[]), ("b", &["a"])]);
    fx.ok(&["plan", "approve", &id]);
    work::ensure_tasks(
        &mut fx.db(),
        &id,
        &plan::load_stored(&id, &fx.repo).unwrap(),
    )
    .unwrap();
    let plan = plan::load_stored(&id, &fx.repo).unwrap();
    let approval = approval::latest(&fx.repo, &id).unwrap().unwrap();
    let task = plan.tasks.iter().find(|t| t.key == "b").unwrap();
    let record = || {
        work::record_attempt(
            &mut fx.db(),
            &NewAttempt {
                plan_id: &id,
                key: "b",
                approval_id: approval.id,
                run_root: &fx.runs(),
                start_commit: "abc",
                task_text: &plan::render(task),
                task_hash: &plan::task_hash(task).unwrap(),
                config_text: "{}",
                publish_json: "{}",
                max_starts: 2,
                parent_key: Some("a"),
            },
        )
        .unwrap();
    };
    record();
    work::finish_attempt(&mut fx.db(), "p1-b-1", Outcome::Stalled, None, None).unwrap();
    fx.set(&id, "b", "planned", None, None);
    record();
    work::finish_attempt(&mut fx.db(), "p1-b-2", Outcome::Stalled, None, None).unwrap();
    let v = queue_json(&fx);
    let b = &v["plans"][0]["tasks"][1];
    assert_eq!(b["state"], "needs_person");
    assert_eq!(b["reason"], "stalled");
    assert_eq!(b["parent"], "a");
    assert_eq!(b["attempt"], 2);
    assert_eq!(b["starts_used"], 2);
    assert_eq!(b["starts_allowed"], 2);
    assert_eq!(b["thread"], "p1-b-2");
}

#[test]
fn an_amended_task_counts_only_the_starts_after_the_amendment() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    fx.ok(&["plan", "approve", &id]);
    let plan = plan::load_stored(&id, &fx.repo).unwrap();
    work::ensure_tasks(&mut fx.db(), &id, &plan).unwrap();
    let approval = approval::latest(&fx.repo, &id).unwrap().unwrap();
    let task = &plan.tasks[0];
    for n in 1..=2 {
        work::record_attempt(
            &mut fx.db(),
            &NewAttempt {
                plan_id: &id,
                key: "a",
                approval_id: approval.id,
                run_root: &fx.runs(),
                start_commit: "abc",
                task_text: &plan::render(task),
                task_hash: &plan::task_hash(task).unwrap(),
                config_text: "{}",
                publish_json: "{}",
                max_starts: 3,
                parent_key: None,
            },
        )
        .unwrap();
        let t = format!("{id}-a-{n}");
        work::finish_attempt(&mut fx.db(), &t, Outcome::Stalled, None, None).unwrap();
        if n == 1 {
            hm::amendment::insert(
                &fx.db(),
                &hm::amendment::Amendment {
                    plan_id: id.clone(),
                    key: "a".into(),
                    proposal: "k".into(),
                    attempt: 1,
                    commit: "c".into(),
                    task_hash: "h".into(),
                    plan_before: "b".into(),
                    plan_after: "a".into(),
                    approval: approval.id,
                    amended: vec![],
                    installed: true,
                },
            )
            .unwrap();
            fx.set(&id, "a", "planned", None, None);
        }
    }
    let v = queue_json(&fx);
    assert_eq!(v["plans"][0]["tasks"][0]["attempt"], 2);
    assert_eq!(v["plans"][0]["tasks"][0]["starts_used"], 1);
}

/// Plan p1 of tasks a (merged, two attempts), b (cancelled, one attempt) and
/// c (merged, its one attempt cleaned).
fn uncleaned() -> Fx {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[]), ("b", &[]), ("c", &[])]);
    fx.ok(&["plan", "approve", &id]);
    work::ensure_tasks(
        &mut fx.db(),
        &id,
        &plan::load_stored(&id, &fx.repo).unwrap(),
    )
    .unwrap();
    fx.record(&id, "a");
    work::finish_attempt(&mut fx.db(), "p1-a-1", Outcome::Stalled, None, None).unwrap();
    fx.set(&id, "a", "planned", None, None);
    fx.record(&id, "a");
    fx.record(&id, "b");
    fx.record(&id, "c");
    for (key, state) in [("a", "merged"), ("b", "cancelled"), ("c", "merged")] {
        fx.set(&id, key, state, None, None);
    }
    for (thread, note) in [
        ("p1-a-2", "branch is checked out"),
        ("p1-b-1", "skipped: pull request is recorded"),
    ] {
        fx.db()
            .execute(
                "UPDATE attempts SET clean_note = ?2 WHERE thread_id = ?1",
                [thread, note],
            )
            .unwrap();
    }
    // `p1-a-1` has a run folder with a `run.json` and no database, so a clean
    // is still owed for it.
    let owed = fx.runs().join("p1-a-1");
    std::fs::create_dir_all(&owed).unwrap();
    std::fs::write(owed.join("run.json"), "{}").unwrap();
    let dir = fx.runs().join("p1-c-1");
    std::fs::create_dir_all(&dir).unwrap();
    let run = rusqlite::Connection::open(dir.join("run.db")).unwrap();
    run.execute_batch(
        "CREATE TABLE cleaned (thread_id TEXT PRIMARY KEY, at INTEGER NOT NULL);
         INSERT INTO cleaned (thread_id, at) VALUES ('p1-c-1', 5);",
    )
    .unwrap();
    fx
}

#[test]
fn cleanup_lists_each_attempt_not_recorded_as_cleaned_with_what_it_was() {
    let fx = uncleaned();
    let v = queue_json(&fx);
    let tasks = v["plans"][0]["tasks"].as_array().unwrap();
    let run_dir = |t: &str| {
        std::path::absolute(fx.runs())
            .unwrap()
            .join(t)
            .to_string_lossy()
            .into_owned()
    };
    assert_eq!(
        tasks[0]["cleanup"],
        json!([
            {"thread": "p1-a-2", "run_dir": run_dir("p1-a-2"), "was": "merged",
             "abandon": false, "note": "branch is checked out"},
            {"thread": "p1-a-1", "run_dir": run_dir("p1-a-1"), "was": "abandoned",
             "abandon": true, "note": null}
        ])
    );
    assert_eq!(
        tasks[1]["cleanup"],
        json!([
            {"thread": "p1-b-1", "run_dir": run_dir("p1-b-1"), "was": "cancelled",
             "abandon": true, "note": "skipped: pull request is recorded"}
        ])
    );
    assert_eq!(tasks[2]["cleanup"], json!([]));
}

#[test]
fn a_cancelled_task_with_a_pull_request_needs_no_abandon_in_either_place() {
    let fx = uncleaned();
    fx.set(
        "p1",
        "b",
        "cancelled",
        None,
        Some("https://example.com/o/r/pull/3"),
    );
    let v = queue_json(&fx);
    let tasks = v["plans"][0]["tasks"].as_array().unwrap();
    assert_eq!(tasks[1]["cleanup"][0]["abandon"], json!(false));
    assert_eq!(entry(&v, "cleanup:p1-b-1")["abandon"], json!(false));
}

#[test]
fn a_not_cleaned_line_follows_its_task() {
    let fx = uncleaned();
    let text = fx.ok(&["queue"]);
    // `p1-a-1` has no note, so `hm work` still owes it a clean.
    let want = [
        "Needs you:",
        "  p1-a-2 is not cleaned: branch is checked out",
        "  p1-b-1 is not cleaned: skipped: pull request is recorded",
        "supervisor needed: run hm work --watch",
        "p1  finished",
        "  a  merged",
        "    not cleaned  p1-a-2  branch is checked out",
        "    not cleaned  p1-a-1",
        "  b  cancelled",
        "    not cleaned  p1-b-1  skipped: pull request is recorded",
        "  c  merged",
        "",
    ];
    assert_eq!(text, want.join("\n"));
}

#[test]
fn a_supervisor_that_holds_the_lock_is_reported_from_its_record() {
    let fx = one_planned_task();
    // A task is ready, so a supervisor is needed.
    let v = queue_json(&fx);
    assert_eq!(v["supervisor"], Value::Null);
    assert_eq!(v["supervisor_needed"], true);
    work::write_supervisor(&mut fx.db(), own(), "repository", true, me().as_deref()).unwrap();
    // The lock is free: the record of a supervisor that is gone says nothing.
    let v = queue_json(&fx);
    assert_eq!(v["supervisor"], Value::Null);
    assert_eq!(v["supervisor_needed"], true);
    let lock = hold(&fx, "work.lock");
    let v = queue_json(&fx);
    assert_eq!(
        v["supervisor"],
        json!({"scope": "repository", "plan": null, "watch": true, "pid": own(), "stale": false})
    );
    assert_eq!(v["supervisor_needed"], false);
    assert_eq!(v["supervisor_waiting"], false);
    // A repository supervisor with no --watch is not enough.
    work::write_supervisor(&mut fx.db(), own(), "repository", false, me().as_deref()).unwrap();
    let v = queue_json(&fx);
    assert_eq!(v["supervisor"]["watch"], false);
    assert_eq!(v["supervisor_needed"], true);
    // Nor is one that serves a single plan.
    work::write_supervisor(&mut fx.db(), own(), "p1", true, me().as_deref()).unwrap();
    let v = queue_json(&fx);
    assert_eq!(
        v["supervisor"],
        json!({"scope": "plan", "plan": "p1", "watch": true, "pid": own(), "stale": false})
    );
    assert_eq!(v["supervisor_needed"], true);
    // One that is leaving is not reported.
    work::write_supervisor(&mut fx.db(), own(), "repository", true, me().as_deref()).unwrap();
    let mut db = fx.db();
    let wake = work::wake_count(&db).unwrap();
    assert!(work::record_leaving(&mut db, wake).unwrap());
    let v = queue_json(&fx);
    assert_eq!(v["supervisor"], Value::Null);
    assert_eq!(v["supervisor_needed"], true);
    drop(lock);
}

#[test]
fn a_supervisor_is_needed_right_after_approval_before_any_row_exists() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    fx.ok(&["plan", "approve", &id]);
    let rows: i64 = fx
        .db()
        .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
    let v = queue_json(&fx);
    assert_eq!(v["plans"][0]["tasks"][0]["state"], "planned");
    assert_eq!(v["supervisor_needed"], true);
}

#[test]
fn a_supervisor_is_needed_while_a_single_plan_supervisor_runs_the_only_task() {
    let fx = one_planned_task();
    fx.record("p1", "a");
    work::write_supervisor(&mut fx.db(), own(), "p1", false, None).unwrap();
    let _lock = hold(&fx, "work.lock");
    let v = queue_json(&fx);
    assert_eq!(v["plans"][0]["tasks"][0]["state"], "running");
    assert_eq!(v["supervisor"]["scope"], "plan");
    assert_eq!(v["supervisor_needed"], true);
}

#[test]
fn a_waiting_supervisor_means_none_is_needed() {
    let fx = one_planned_task();
    let wait = hold(&fx, "work.wait.lock");
    let v = queue_json(&fx);
    assert_eq!(v["supervisor_waiting"], true);
    assert_eq!(v["supervisor"], Value::Null);
    assert_eq!(v["supervisor_needed"], false);
    drop(wait);
    let v = queue_json(&fx);
    assert_eq!(v["supervisor_waiting"], false);
    assert_eq!(v["supervisor_needed"], true);
}

#[test]
fn a_supervisor_is_needed_for_a_pr_open_task_not_for_one_that_needs_a_person() {
    let fx = one_planned_task();
    fx.set("p1", "a", "needs_person", Some("stalled"), None);
    let v = queue_json(&fx);
    assert_eq!(v["supervisor_needed"], false);
    fx.set(
        "p1",
        "a",
        "pr_open",
        None,
        Some("https://github.com/org/repo/pull/1"),
    );
    let v = queue_json(&fx);
    assert_eq!(v["supervisor_needed"], true);
}

/// The names of the columns of `attempts`, read without changing anything.
fn attempt_columns(fx: &Fx) -> Vec<String> {
    // Not `fx.db()`, which migrates.
    let conn = rusqlite::Connection::open(fx.repo.join(".git/hm/work.db")).unwrap();
    let mut stmt = conn
        .prepare("SELECT name FROM pragma_table_info('attempts')")
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// Make the attempts table as an older `hm` left it, without the two later
/// columns.
fn drop_late_attempt_columns(fx: &Fx) {
    let conn = rusqlite::Connection::open(fx.repo.join(".git/hm/work.db")).unwrap();
    conn.execute_batch(
        "ALTER TABLE attempts DROP COLUMN clean_note; ALTER TABLE attempts DROP COLUMN parent_key;",
    )
    .unwrap();
}

#[test]
fn queue_does_not_migrate_the_database_of_an_older_hm() {
    let fx = one_planned_task();
    fx.record("p1", "a");
    fx.set("p1", "a", "merged", None, None);
    drop_late_attempt_columns(&fx);
    let before = attempt_columns(&fx);
    let v = queue_json(&fx);
    assert_eq!(v["plans"][0]["approval"], "approved");
    assert_eq!(v["plans"][0]["halted"], Value::Null);
    assert_eq!(v["plans"][0]["finished"], true);
    assert_eq!(v["plans"][0]["tasks"][0]["cleanup"][0]["note"], Value::Null);
    assert_eq!(attempt_columns(&fx), before);
    assert!(
        !before
            .iter()
            .any(|c| c == "clean_note" || c == "parent_key")
    );
}

#[test]
fn a_pr_open_task_of_a_plan_that_does_not_load_needs_a_supervisor_on_an_older_database() {
    let fx = one_planned_task();
    fx.record("p1", "a");
    fx.set(
        "p1",
        "a",
        "pr_open",
        None,
        Some("https://github.com/org/repo/pull/1"),
    );
    common::write_editable(fx.repo.join(".git/hm/plans/p1/plan.yaml"), "not: [a plan");
    drop_late_attempt_columns(&fx);
    let v = queue_json(&fx);
    assert_eq!(v["plans"][0]["halted"], "does not load");
    assert_eq!(v["supervisor_needed"], true);
}

#[test]
fn an_older_database_with_a_task_that_needs_a_person_is_read_to_the_end() {
    let fx = one_planned_task();
    fx.record("p1", "a");
    fx.set("p1", "a", "needs_person", Some("stalled"), None);
    drop_late_attempt_columns(&fx);
    let conn = rusqlite::Connection::open(fx.repo.join(".git/hm/work.db")).unwrap();
    conn.execute_batch("ALTER TABLE attempts RENAME COLUMN config_text TO config_json;")
        .unwrap();
    drop(conn);
    let v = queue_json(&fx);
    assert_eq!(v["plans"][0]["tasks"][0]["state"], "needs_person");
    assert_eq!(v["supervisor_needed"], false);
}

#[test]
fn a_valid_approval_in_a_database_without_task_tables_needs_a_supervisor() {
    let fx = one_planned_task();
    let conn = rusqlite::Connection::open(fx.repo.join(".git/hm/work.db")).unwrap();
    conn.execute_batch("DROP TABLE tasks; DROP TABLE attempts;")
        .unwrap();
    drop(conn);
    let v = queue_json(&fx);
    assert_eq!(v["plans"][0]["approval"], "approved");
    assert_eq!(v["plans"][0]["tasks"][0]["state"], "planned");
    assert_eq!(v["supervisor_needed"], true);
}

#[test]
fn queue_leaves_nothing_beside_a_closed_wal_run_database() {
    let fx = one_planned_task();
    fx.record("p1", "a");
    fx.set("p1", "a", "cancelled", None, None);
    let dir = fx.runs().join("p1-a-1");
    std::fs::create_dir_all(&dir).unwrap();
    let run = rusqlite::Connection::open(dir.join("run.db")).unwrap();
    run.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE cleaned (thread_id TEXT PRIMARY KEY, at INTEGER NOT NULL);
         CREATE TABLE messages (id INTEGER PRIMARY KEY);",
    )
    .unwrap();
    drop(run);
    let names = || {
        let mut v: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        v.sort();
        v
    };
    let before = names();
    assert_eq!(before.len(), 1, "{before:?}");
    let v = queue_json(&fx);
    assert_eq!(v["plans"][0]["tasks"][0]["cleanup"][0]["thread"], "p1-a-1");
    assert_eq!(names(), before);
}

#[test]
fn the_text_says_which_supervisor_runs_or_that_one_is_needed() {
    let fx = one_planned_task();
    let first = |fx: &Fx| fx.ok(&["queue"]).lines().next().unwrap().to_string();
    assert_eq!(first(&fx), "supervisor needed: run hm work --watch");
    let lock = hold(&fx, "work.lock");
    work::write_supervisor(&mut fx.db(), own(), "repository", true, me().as_deref()).unwrap();
    assert_eq!(first(&fx), "supervisor: repository");
    work::write_supervisor(&mut fx.db(), own(), "p1", true, me().as_deref()).unwrap();
    assert_eq!(first(&fx), "supervisor: plan p1");
    drop(lock);
    // Nothing is needed once the only task waits for a person.
    fx.set("p1", "a", "needs_person", Some("stalled"), None);
    let text = fx.ok(&["queue"]);
    assert_eq!(
        text,
        "Needs you:\n  a of p1 needs you: stalled\np1  approved\n  a  needs_person  stalled\n"
    );
}

#[test]
fn starts_are_held_follows_the_needs_you_section() {
    let fx = one_planned_task();
    fx.set("p1", "a", "needs_person", Some("stalled"), None);
    fx.ok(&["hold"]);
    assert_eq!(
        fx.ok(&["queue"]),
        "Needs you:\n  a of p1 needs you: stalled\nstarts are held\n\
         p1  approved\n  a  needs_person  stalled\n"
    );
}

#[test]
fn a_stack_of_two_open_pull_requests_is_a_ready_group() {
    let fx = Fx::new();
    let cfg = fx.repo.join(".hm/config.yaml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(
        &cfg,
        text.replace("  max_tasks: 12\n", "  max_tasks: 12\n  stack: true\n"),
    )
    .unwrap();
    let id = imported(&fx, &[("a", &[]), ("b", &["a"])]);
    fx.ok(&["plan", "approve", &id]);
    work::ensure_tasks(
        &mut fx.db(),
        &id,
        &plan::load_stored(&id, &fx.repo).unwrap(),
    )
    .unwrap();
    assert_eq!(queue_json(&fx)["ready"], json!([]));
    let plan = plan::load_stored(&id, &fx.repo).unwrap();
    let approval = approval::latest(&fx.repo, &id).unwrap().unwrap();
    for (key, parent) in [("a", None), ("b", Some("a"))] {
        let task = plan.tasks.iter().find(|t| t.key == key).unwrap();
        work::record_attempt(
            &mut fx.db(),
            &NewAttempt {
                plan_id: &id,
                key,
                approval_id: approval.id,
                run_root: &fx.runs(),
                start_commit: "abc",
                task_text: &plan::render(task),
                task_hash: &plan::task_hash(task).unwrap(),
                config_text: "{}",
                publish_json: "{}",
                max_starts: 2,
                parent_key: parent,
            },
        )
        .unwrap();
    }
    let (u1, u2) = (
        "https://github.com/org/repo/pull/1",
        "https://github.com/org/repo/pull/2",
    );
    fx.set(&id, "a", "pr_open", None, Some(u1));
    fx.set(&id, "b", "pr_open", None, Some(u2));
    assert_eq!(
        queue_json(&fx)["ready"],
        json!([{"plan": id, "members": ["a", "b"], "merge_first": u1}])
    );
    let line = format!("  ready to merge: a, b of {id}; merge {u1} first");
    let text = fx.ok(&["queue"]);
    assert!(text.starts_with("Needs you:\n"), "{text}");
    assert!(text.lines().any(|l| l == line), "{text}");
}

/// The scenario, plus a task that cannot start (`f`, after `e` is cancelled)
/// and a thread with a clean note, with `p3` finished so that only `p2` is
/// halted: one line of each of the six kinds.
fn every_kind() -> Fx {
    let fx = Fx::new();
    fx.scenario();
    fx.ok(&["cancel", "p1", "e"]);
    fx.set("p3", "k", "merged", None, None);
    fx.db()
        .execute(
            "UPDATE attempts SET clean_note = 'branch is checked out' WHERE thread_id = 'p1-c-1'",
            [],
        )
        .unwrap();
    fx
}

#[test]
fn needs_you_has_a_line_of_each_kind_in_order() {
    let fx = every_kind();
    let v = queue_json(&fx);
    let got: Vec<(&str, &str, &str)> = v["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap(),
                n["kind"].as_str().unwrap(),
                n["text"].as_str().unwrap(),
            )
        })
        .collect();
    let u2 = "https://github.com/org/repo/pull/2";
    let ready = format!("ready to merge: b of p1; merge {u2} first");
    let want = [
        (
            "needs_person:p1:c",
            "needs_person",
            "c of p1 needs you: stalled",
        ),
        (
            "publish:p1:i",
            "publish",
            "i of p1 is approved and not published: publish.auto is not true",
        ),
        (
            "blocked:p1:f",
            "blocked",
            "f of p1 cannot start: needs e, which is cancelled",
        ),
        ("ready:p1:b", "ready", ready.as_str()),
        ("halted:p2", "halted", "p2 is waiting for your approval"),
        (
            "cleanup:p1-c-1",
            "cleanup",
            "p1-c-1 is not cleaned: branch is checked out",
        ),
    ];
    assert_eq!(got, want);
    let n = &v["needs_you"];
    assert_eq!(
        n[0],
        json!({"id": "needs_person:p1:c", "kind": "needs_person",
               "text": "c of p1 needs you: stalled", "plan": "p1", "key": "c",
               "thread": null, "actions": ["cancel", "continue"], "proposal": null})
    );
    assert_eq!(n[3]["key"], "b");
    assert_eq!(n[3]["thread"], Value::Null);
    assert_eq!(n[4]["key"], Value::Null);
    assert_eq!(n[5]["plan"], "p1");
    assert_eq!(n[5]["key"], "c");
    assert_eq!(n[5]["thread"], "p1-c-1");
}

#[test]
fn the_text_lists_what_waits_under_needs_you_and_nothing_when_nothing_does() {
    let fx = every_kind();
    let text = fx.ok(&["queue"]);
    let v = queue_json(&fx);
    let lines: Vec<String> = v["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| format!("  {}\n", n["text"].as_str().unwrap()))
        .collect();
    let want = format!("Needs you:\n{}", lines.concat());
    assert!(text.starts_with(&want), "{text}");
    assert_eq!(lines.len(), 6);
    // The text is the entry's text as it is, spaces and all.
    fx.set(
        "p1",
        "i",
        "approved",
        Some("publish failed:  two  spaces"),
        None,
    );
    let text = fx.ok(&["queue"]);
    assert!(
        text.contains("\n  i of p1 is approved and not published: publish failed:  two  spaces\n"),
        "{text}"
    );
    // Nothing waits on the person: a task that is only planned.
    let fx = one_planned_task();
    let text = fx.ok(&["queue"]);
    assert!(!text.contains("Needs you:"), "{text}");
    assert_eq!(queue_json(&fx)["needs_you"], json!([]));
}

fn plan_actions(v: &Value, plan: &str) -> Value {
    let p = v["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == plan)
        .unwrap();
    p["actions"].clone()
}

fn task_actions(v: &Value, plan: &str, key: &str) -> Value {
    let p = v["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == plan)
        .unwrap();
    let t = p["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == key)
        .unwrap();
    t["actions"].clone()
}

fn entry<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == id)
        .unwrap_or_else(|| panic!("no entry {id} in {v}"))
}

#[test]
fn the_top_level_offers_hold_and_then_release() {
    let fx = one_planned_task();
    assert_eq!(queue_json(&fx)["actions"], json!(["hold"]));
    fx.ok(&["hold"]);
    assert_eq!(queue_json(&fx)["actions"], json!(["release"]));
    fx.ok(&["release"]);
    assert_eq!(queue_json(&fx)["actions"], json!(["hold"]));
}

#[test]
fn approve_is_offered_for_a_plan_that_is_not_approved_and_loads() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    let broken = imported(&fx, &[("a", &[])]);
    std::fs::write(
        fx.repo.join(format!(".git/hm/plans/{broken}/plan.yaml")),
        "not: [a plan",
    )
    .unwrap();
    let v = queue_json(&fx);
    assert_eq!(plan_actions(&v, &id), json!(["approve", "dismiss"]));
    // A plan that does not load cannot be previewed, so it is not offered.
    assert_eq!(plan_actions(&v, &broken), json!([]));
    fx.ok(&["plan", "approve", &id]);
    let v = queue_json(&fx);
    assert_eq!(plan_actions(&v, &id), json!([]));
    assert_eq!(plan_actions(&v, &broken), json!([]));
}

#[test]
fn a_publish_entry_has_its_run_dir_and_the_publish_action() {
    let fx = one_planned_task();
    fx.record("p1", "a");
    work::finish_attempt(&mut fx.db(), "p1-a-1", Outcome::Approved, Some("abc"), None).unwrap();
    let v = queue_json(&fx);
    let n = entry(&v, "publish:p1:a");
    assert_eq!(n["actions"], json!(["publish"]));
    let run_dir = std::path::absolute(fx.runs())
        .unwrap()
        .join("p1-a-1")
        .to_string_lossy()
        .into_owned();
    assert_eq!(n["run_dir"], run_dir);
    assert!(n.get("abandon").is_none());
    // The other kinds have neither field.
    let fx = every_kind();
    let v = queue_json(&fx);
    for id in [
        "needs_person:p1:c",
        "blocked:p1:f",
        "ready:p1:b",
        "halted:p2",
    ] {
        assert!(entry(&v, id).get("run_dir").is_none(), "{id}");
        assert!(entry(&v, id).get("abandon").is_none(), "{id}");
    }
    assert_eq!(entry(&v, "blocked:p1:f")["actions"], json!(["cancel"]));
    assert_eq!(entry(&v, "halted:p2")["actions"], json!([]));
    assert_eq!(entry(&v, "ready:p1:b")["actions"], json!([]));
}

#[test]
fn a_held_publish_entry_also_offers_cancel() {
    let fx = one_planned_task();
    fx.record("p1", "a");
    let (o, h) = (Outcome::Approved, Some("held: x"));
    work::finish_attempt(&mut fx.db(), "p1-a-1", o, Some("abc"), h).unwrap();
    let acts = |fx: &Fx| entry(&queue_json(fx), "publish:p1:a")["actions"].clone();
    assert_eq!(acts(&fx), json!(["publish", "cancel"]));
    // Stopped after approval is not a hold.
    let sql = "UPDATE tasks SET reason = ?1 WHERE key = 'a'";
    fx.db()
        .execute(sql, [work::STOPPED_AFTER_APPROVAL])
        .unwrap();
    assert_eq!(acts(&fx), json!(["publish"]));
}

#[test]
fn a_cleanup_entry_offers_clean_with_abandon_for_a_thread_with_no_pull_request() {
    let fx = uncleaned();
    // The earlier attempt of `a` was abandoned; give it a note too.
    fx.db()
        .execute(
            "UPDATE attempts SET clean_note = 'left over' WHERE thread_id = 'p1-a-1'",
            [],
        )
        .unwrap();
    let v = queue_json(&fx);
    let run_dir = |t: &str| {
        std::path::absolute(fx.runs())
            .unwrap()
            .join(t)
            .to_string_lossy()
            .into_owned()
    };
    let merged = entry(&v, "cleanup:p1-a-2");
    assert_eq!(merged["actions"], json!(["clean"]));
    assert_eq!(merged["abandon"], false);
    assert_eq!(merged["run_dir"], run_dir("p1-a-2"));
    let abandoned = entry(&v, "cleanup:p1-a-1");
    assert_eq!(abandoned["actions"], json!(["clean"]));
    assert_eq!(abandoned["abandon"], true);
    assert_eq!(abandoned["run_dir"], run_dir("p1-a-1"));
    // A cancelled task with no pull request is cleaned with `--abandon`.
    let cancelled = entry(&v, "cleanup:p1-b-1");
    assert_eq!(cancelled["actions"], json!(["clean"]));
    assert_eq!(cancelled["abandon"], true);
}

#[test]
fn a_cleanup_entry_of_a_cancelled_task_with_a_pull_request_offers_clean() {
    let fx = uncleaned();
    let url = "https://github.com/org/repo/pull/9";
    fx.set("p1", "b", "cancelled", None, Some(url));
    let note = "skipped: pull request https://github.com/org/repo/pull/9 is recorded for this cancelled task; close it on GitHub, then clean up";
    fx.db()
        .execute(
            "UPDATE attempts SET clean_note = ?1 WHERE thread_id = 'p1-b-1'",
            [note],
        )
        .unwrap();
    let v = queue_json(&fx);
    let n = entry(&v, "cleanup:p1-b-1");
    assert_eq!(n["actions"], json!(["clean"]));
    assert_eq!(n["abandon"], false);
    assert!(n["text"].as_str().unwrap().ends_with(note), "{n}");
    let text = fx.ok(&["queue"]);
    assert!(
        text.contains(&format!("  p1-b-1 is not cleaned: {note}\n")),
        "{text}"
    );
}

#[test]
fn a_cleanup_entry_waits_while_a_task_stacked_on_it_is_open() {
    let fx = uncleaned();
    // `c` is stacked on `a` and its pull request is open.
    fx.db()
        .execute(
            "UPDATE attempts SET parent_key = 'a' WHERE thread_id = 'p1-c-1'",
            [],
        )
        .unwrap();
    let url = "https://github.com/org/repo/pull/3";
    fx.set("p1", "c", "pr_open", None, Some(url));
    let v = queue_json(&fx);
    let n = entry(&v, "cleanup:p1-a-2");
    assert_eq!(n["actions"], json!([]));
    assert!(
        n["text"]
            .as_str()
            .unwrap()
            .ends_with("; c, stacked on it, is pr_open"),
        "{n}"
    );
    fx.set("p1", "c", "merged", None, Some(url));
    let v = queue_json(&fx);
    assert_eq!(entry(&v, "cleanup:p1-a-2")["actions"], json!(["clean"]));
}

#[test]
fn the_continue_that_is_listed_is_accepted_and_none_is_listed_once_the_starts_are_used() {
    let fx = one_planned_task();
    fx.record("p1", "a");
    work::finish_attempt(&mut fx.db(), "p1-a-1", Outcome::Stalled, None, None).unwrap();
    let v = queue_json(&fx);
    assert_eq!(task_actions(&v, "p1", "a"), json!(["cancel", "continue"]));
    let o = fx.hm(&["continue", "p1", "a"]).output().unwrap();
    assert!(o.status.success(), "{o:?}");
    assert_eq!(fx.state("p1", "a"), ("planned".into(), None));
    // The second start is the last one.
    fx.record("p1", "a");
    work::finish_attempt(&mut fx.db(), "p1-a-2", Outcome::Stalled, None, None).unwrap();
    let v = queue_json(&fx);
    assert_eq!(task_actions(&v, "p1", "a"), json!(["cancel"]));
    let o = fx.hm(&["continue", "p1", "a"]).output().unwrap();
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("has used its 2 starts"),
        "{o:?}"
    );
    assert_eq!(
        fx.state("p1", "a"),
        ("needs_person".into(), Some("stalled".into()))
    );
}

#[test]
fn a_running_task_offers_stop_and_not_cancel() {
    let fx = one_planned_task();
    fx.record("p1", "a");
    let v = queue_json(&fx);
    assert_eq!(task_actions(&v, "p1", "a"), json!(["stop"]));
}

#[test]
fn a_finished_plan_whose_configuration_changed_is_headed_finished() {
    let fx = one_planned_task();
    fx.set("p1", "a", "merged", None, None);
    let config = fx.repo.join(".hm/config.yaml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text.replace("gate: \"true\"", "gate: \"false\"")).unwrap();
    let text = fx.ok(&["queue"]);
    assert!(text.starts_with("p1  finished\n"), "{text}");
    assert!(!text.contains("CHANGED"), "{text}");
    assert_eq!(queue_json(&fx)["plans"][0]["finished"], true);
}

#[test]
fn a_finished_plan_that_does_not_load_is_headed_finished_with_the_load_error() {
    let fx = one_planned_task();
    fx.set("p1", "a", "merged", None, None);
    common::write_editable(fx.repo.join(".git/hm/plans/p1/plan.yaml"), "not: [a plan");
    let text = fx.ok(&["queue"]);
    assert!(
        text.starts_with("p1  finished  the plan does not load: "),
        "{text}"
    );
}

#[test]
fn a_cancel_is_not_listed_for_a_cancelled_task_and_a_repeat_is_still_accepted() {
    let fx = one_planned_task();
    assert_eq!(task_actions(&queue_json(&fx), "p1", "a"), json!(["cancel"]));
    fx.ok(&["cancel", "p1", "a"]);
    assert_eq!(task_actions(&queue_json(&fx), "p1", "a"), json!([]));
    fx.ok(&["cancel", "p1", "a"]);
    assert_eq!(fx.state("p1", "a"), ("cancelled".into(), None));
}

#[test]
fn a_held_planned_task_and_a_task_that_only_waits_give_no_entry() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[]), ("b", &["a"])]);
    fx.ok(&["plan", "approve", &id]);
    work::ensure_tasks(
        &mut fx.db(),
        &id,
        &plan::load_stored(&id, &fx.repo).unwrap(),
    )
    .unwrap();
    // `b` only waits for `a`; `a` starts but for the hold.
    assert_eq!(queue_json(&fx)["needs_you"], json!([]));
    fx.ok(&["hold"]);
    assert_eq!(queue_json(&fx)["needs_you"], json!([]));
    let text = fx.ok(&["queue"]);
    assert!(!text.contains("Needs you:"), "{text}");
}

// ------------------------------------------------- folders for `hm peek`

#[test]
fn a_running_planner_run_names_its_folder() {
    let fx = Fx::new();
    let home = fx.root.0.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let common = hm::git::common_dir(&fx.repo).unwrap();
    let hash = hm::git::hash_bytes(&fx.repo, common.as_os_str().as_encoded_bytes()).unwrap();
    let run_root = home.join(".hm-runs").join(&hash[..12]);
    let id = hm::plan_run::create(&run_root, b"Goal").unwrap();
    let _run = hm::plan_run::begin(&run_root, &id).unwrap();
    let mut cmd = fx.hm(&["queue", "--json"]);
    let o = cmd.env("HOME", &home).output().unwrap();
    assert!(o.status.success(), "{o:?}");
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["planning"][0]["state"], "running");
    let want = std::path::absolute(run_root.join("plan-runs").join(&id)).unwrap();
    assert_eq!(v["planning"][0]["run_dir"], want.to_str().unwrap());
}

#[test]
fn a_plan_names_the_folder_of_its_review_while_one_is_running_or_recorded() {
    use hm::plan_review::{Outcome as ReviewOutcome, Record, ReviewLock, key, write_record};
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    let review_dir = |fx: &Fx| queue_json(fx)["plans"][0]["review_dir"].clone();
    assert_eq!(review_dir(&fx), Value::Null);
    let (loaded, bytes) = plan::load_stored_bytes(&id, &fx.repo).unwrap();
    let dir = plan::stored_dir(&fx.repo, &id).unwrap();
    let want = json!(std::path::absolute(&dir).unwrap().to_str().unwrap());
    let k = key(&bytes, &plan::goal_state(&loaded, &dir)).unwrap();
    let lock = ReviewLock::take(&dir, &k).unwrap();
    assert_eq!(review_dir(&fx), want);
    drop(lock);
    write_record(
        &dir,
        &Record {
            version: 1,
            key: k,
            commit: None,
            reviewed_at: 5,
            outcome: ReviewOutcome::Done { findings: vec![] },
        },
    )
    .unwrap();
    assert_eq!(review_dir(&fx), want);
    fx.ok(&["plan", "approve", &id]);
    assert_eq!(review_dir(&fx), want);
    // A finished plan has none.
    work::ensure_tasks(
        &mut fx.db(),
        &id,
        &plan::load_stored(&id, &fx.repo).unwrap(),
    )
    .unwrap();
    fx.set(&id, "a", "merged", None, None);
    let v = queue_json(&fx);
    assert_eq!(v["plans"][0]["finished"], true);
    assert_eq!(v["plans"][0]["review_dir"], Value::Null);
}

#[test]
fn a_conflicting_pr_open_task_waits_on_a_person_and_is_not_ready() {
    let fx = Fx::new();
    fx.scenario();
    assert_eq!(queue_json(&fx)["ready"].as_array().unwrap().len(), 1);
    // A stale value on `a`, which is merged, is ignored.
    fx.db()
        .execute(
            "UPDATE tasks SET conflict_base = 'main' WHERE plan_id = 'p1' AND key IN ('a', 'b')",
            [],
        )
        .unwrap();
    let line = "b of p1: pull request conflicts with main; cancel it and plan it again";
    let v = queue_json(&fx);
    let tasks = v["plans"][0]["tasks"].as_array().unwrap();
    let task = |k: &str| tasks.iter().find(|t| t["key"] == k).unwrap();
    assert_eq!(task("b")["conflicts_with"], "main");
    assert_eq!(
        task("b")["waits_on"],
        "pull request conflicts with main; cancel it and plan it again"
    );
    assert_eq!(task("a")["conflicts_with"], Value::Null);
    assert!(v["ready"].as_array().unwrap().is_empty(), "{v}");
    let needs = v["needs_you"].as_array().unwrap();
    assert!(needs.iter().all(|n| n["kind"] != "ready"), "{v}");
    let need = needs.iter().find(|n| n["id"] == "conflict:p1:b").unwrap();
    assert_eq!(need["kind"], "conflict");
    assert_eq!(need["text"], line);
    assert_eq!(need["key"], "b");
    assert_eq!(need["thread"], Value::Null);
    assert!(
        task("b")["actions"]
            .as_array()
            .unwrap()
            .contains(&json!("cancel"))
    );
    assert_eq!(need["actions"], json!(["cancel"]));
    assert!(needs.iter().all(|n| n["id"] != "conflict:p1:a"));
    let text = fx.ok(&["queue"]);
    assert!(text.lines().any(|l| l == format!("  {line}")), "{text}");
    assert!(!text.contains("ready to merge"), "{text}");
}

const U194: &str = "https://github.com/org/repo/pull/194";
const U195: &str = "https://github.com/org/repo/pull/195";

/// Plan `p1` of tasks `(key, needs, path)`, approved, with rows. `started`
/// lists the tasks with a finished attempt, with the task each started on.
fn merge_fx(stack: bool, tasks: &[(&str, &[&str], &str)], started: &[(&str, Option<&str>)]) -> Fx {
    let fx = Fx::new();
    if stack {
        let cfg = fx.repo.join(".hm/config.yaml");
        let text = std::fs::read_to_string(&cfg).unwrap();
        std::fs::write(
            &cfg,
            text.replace("  max_tasks: 12\n", "  max_tasks: 12\n  stack: true\n"),
        )
        .unwrap();
    }
    let mut text = String::from("version: 1\ntasks:\n");
    for (key, needs, path) in tasks {
        text.push_str(&format!(
            "  - key: {key}\n    title: Title of {key}\n    why: w\n    change: [c]\n    \
             limits: [l]\n    done_when: [d]\n    paths: [{path}]\n    needs: [{}]\n",
            needs.join(", ")
        ));
    }
    let id = fx.import(&text);
    fx.ok(&["plan", "approve", &id]);
    let plan = plan::load_stored(&id, &fx.repo).unwrap();
    work::ensure_tasks(&mut fx.db(), &id, &plan).unwrap();
    let approval = approval::latest(&fx.repo, &id).unwrap().unwrap();
    for (key, parent) in started {
        let task = plan.tasks.iter().find(|t| t.key == *key).unwrap();
        work::record_attempt(
            &mut fx.db(),
            &NewAttempt {
                plan_id: &id,
                key,
                approval_id: approval.id,
                run_root: &fx.runs(),
                start_commit: "abc",
                task_text: &plan::render(task),
                task_hash: &plan::task_hash(task).unwrap(),
                config_text: "{}",
                publish_json: "{}",
                max_starts: 2,
                parent_key: *parent,
            },
        )
        .unwrap();
        work::finish_attempt(
            &mut fx.db(),
            &format!("{id}-{key}-1"),
            Outcome::Approved,
            Some("abc"),
            None,
        )
        .unwrap();
    }
    fx
}

/// The p55 shape: a at 194, b at 195 started on a, c planned after a on b's path.
/// `extra` tasks follow c.
fn p55_with(extra: &[(&str, &[&str], &str)]) -> Fx {
    let mut tasks = vec![("a", &[][..], "pa"), ("b", &[], "pb"), ("c", &["a"], "pb")];
    tasks.extend_from_slice(extra);
    let fx = merge_fx(true, &tasks, &[("a", None), ("b", Some("a"))]);
    fx.set("p1", "a", "pr_open", None, Some(U194));
    fx.set("p1", "b", "pr_open", None, Some(U195));
    fx
}

fn p55() -> Fx {
    p55_with(&[])
}

fn merges(fx: &Fx) -> Vec<Value> {
    queue_json(fx)["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["kind"] == "merge")
        .cloned()
        .collect()
}

#[test]
fn a_plan_waiting_only_on_merges_lists_its_open_pull_requests() {
    let fx = p55();
    let m = merges(&fx);
    assert_eq!(m.len(), 1, "{m:?}");
    assert_eq!(m[0]["id"], "merge:p1");
    assert_eq!(
        m[0]["text"],
        "merge #194, #195 of p1, in this order: 1 task waits"
    );
    assert_eq!(m[0]["plan"], "p1");
    assert_eq!(m[0]["key"], Value::Null);
    assert_eq!(m[0]["pr_url"], U194);
    assert_eq!(m[0]["actions"], json!([]));
    let text = fx.ok(&["queue"]);
    assert!(text.starts_with("Needs you:\n"), "{text}");
    assert!(
        text.lines()
            .any(|l| l == "  merge #194, #195 of p1, in this order: 1 task waits"),
        "{text}"
    );
}

#[test]
fn a_second_waiting_task_changes_the_count_not_the_entries() {
    let fx = p55_with(&[("d", &["a"], "pb")]);
    let m = merges(&fx);
    assert_eq!(m.len(), 1);
    assert_eq!(
        m[0]["text"],
        "merge #194, #195 of p1, in this order: 2 tasks wait"
    );
}

#[test]
fn a_stack_lists_the_bottom_first_even_when_the_plan_lists_it_last() {
    let fx = merge_fx(
        true,
        &[("a", &[], "pa"), ("b", &[], "pb"), ("c", &["b"], "pa")],
        &[("b", None), ("a", Some("b"))],
    );
    fx.set("p1", "a", "pr_open", None, Some(U194));
    fx.set("p1", "b", "pr_open", None, Some(U195));
    let m = merges(&fx);
    assert_eq!(m[0]["pr_url"], U195);
    assert_eq!(
        m[0]["text"],
        "merge #195, #194 of p1, in this order: 1 task waits"
    );
}

#[test]
fn a_planned_task_that_can_start_gives_no_merge_entry() {
    // c waits, but d, which touches nothing, can start now.
    let fx = p55_with(&[("d", &[], "pd")]);
    assert!(merges(&fx).is_empty());
}

#[test]
fn a_ready_group_is_not_listed_again_as_a_merge() {
    let fx = merge_fx(false, &[("a", &[], "pa"), ("b", &[], "pa")], &[("a", None)]);
    fx.set("p1", "a", "pr_open", None, Some(U194));
    let v = queue_json(&fx);
    assert_eq!(v["ready"].as_array().unwrap().len(), 1, "{v}");
    assert!(merges(&fx).is_empty());
    assert!(
        v["needs_you"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "ready:p1:a")
    );
}

#[test]
fn a_busy_plan_gives_no_merge_entry() {
    // c and d wait; d is the one that changes state.
    let fx = p55_with(&[("d", &["c"], "pd")]);
    assert_eq!(merges(&fx).len(), 1);
    for state in ["approved", "running", "pushing"] {
        fx.set("p1", "d", state, None, None);
        assert!(merges(&fx).is_empty(), "{state}");
    }
    fx.set("p1", "d", "planned", None, None);
    assert_eq!(merges(&fx).len(), 1);
    // An open attempt of the plan.
    fx.db()
        .execute("UPDATE attempts SET outcome = NULL WHERE key = 'b'", [])
        .unwrap();
    assert!(merges(&fx).is_empty());
}

#[test]
fn a_conflicting_pull_request_is_left_out_of_the_merge_list() {
    let fx = p55();
    fx.db()
        .execute(
            "UPDATE tasks SET conflict_base = 'main' WHERE key = 'a'",
            [],
        )
        .unwrap();
    let v = queue_json(&fx);
    let ids: Vec<&str> = v["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"conflict:p1:a"), "{ids:?}");
    let m = merges(&fx);
    assert_eq!(m.len(), 1, "{ids:?}");
    assert_eq!(m[0]["text"], "merge #195 of p1: 1 task waits");
    assert_eq!(m[0]["pr_url"], U195);
    // Only `merge` entries carry pr_url.
    for n in v["needs_you"].as_array().unwrap() {
        assert_eq!(n.get("pr_url").is_some(), n["kind"] == "merge", "{n}");
    }
}

#[test]
fn a_plan_with_no_planned_task_gives_no_merge_entry() {
    // d, on b and needing a person, keeps the stack from being ready, so a
    // and b are open pull requests outside any ready group.
    let fx = merge_fx(
        true,
        &[("a", &[], "pa"), ("b", &[], "pb"), ("d", &[], "pd")],
        &[("a", None), ("b", Some("a")), ("d", Some("b"))],
    );
    fx.set("p1", "a", "pr_open", None, Some(U194));
    fx.set("p1", "b", "pr_open", None, Some(U195));
    fx.set("p1", "d", "needs_person", Some("stalled"), None);
    assert_eq!(queue_json(&fx)["ready"], json!([]));
    assert!(merges(&fx).is_empty());
}

#[test]
fn preview_and_queue_forecast_how_each_task_starts() {
    let fx = Fx::new();
    // b needs a; c is independent; the configuration does not stack.
    let id = imported(&fx, &[("a", &[]), ("b", &["a"]), ("c", &[])]);
    let v: Value = serde_json::from_str(&fx.ok(&["plan", "preview", &id])).unwrap();
    assert_eq!(v["version"], 1);
    let f = &v["forecast"];
    assert_eq!(f["at_once"], 2);
    assert_eq!(f["stack"], 0);
    assert_eq!(f["after_merge"], 1);
    assert_eq!(f["max_merges"], 2);
    assert_eq!(f["most_at_once"], 2);
    assert_eq!(f["shared_paths_only"], 0);
    assert_eq!(
        f["summary"],
        "forecast: 3 tasks: 2 can start at once, 0 stack, 1 need a merge first; 2 merges by you before the last task starts, if you merge every open pull request each time the plan waits; at most 2 start at the same time; 0 wait for a merge on shared paths alone"
    );
    assert!(
        f["note"]
            .as_str()
            .unwrap()
            .starts_with("a forecast from this plan alone")
    );
    let t = &v["tasks"][1]["forecast"];
    assert_eq!(t["starts"], "after_merge");
    assert_eq!(t["on"], json!(["a"]));
    assert_eq!(t["text"], "starts after a is merged: needs it");
    assert_eq!(v["tasks"][0]["forecast"]["starts"], "at_once");
    assert_eq!(v["tasks"][0]["forecast"]["on"], json!([]));
    // Not approved: the queue shows the same text under each task.
    let q = fx.ok(&["queue"]);
    assert!(
        q.contains("  a  planned\n    forecast: starts at once\n"),
        "{q}"
    );
    assert!(
        q.contains("    forecast: starts after a is merged: needs it\n"),
        "{q}"
    );
    let j = queue_json(&fx);
    assert_eq!(
        j["plans"][0]["tasks"][1]["forecast"],
        "starts after a is merged: needs it"
    );
    // Approved: no forecast.
    fx.ok(&["plan", "approve", &id]);
    assert_eq!(
        queue_json(&fx)["plans"][0]["tasks"][1]["forecast"],
        Value::Null
    );
    assert!(!fx.ok(&["queue"]).contains("forecast:"));
}

/// A one-task plan whose task is merged, so the plan is finished; returns
/// its id and its stored folder.
fn finished_plan(fx: &Fx) -> (String, PathBuf) {
    let id = imported(fx, &[("a", &[])]);
    fx.ok(&["plan", "approve", &id]);
    let stored = plan::load_stored(&id, &fx.repo).unwrap();
    work::ensure_tasks(&mut fx.db(), &id, &stored).unwrap();
    fx.set(
        &id,
        "a",
        "merged",
        None,
        Some("https://github.com/org/repo/pull/1"),
    );
    let dir = plan::stored_dir(&fx.repo, &id).unwrap();
    (id, dir)
}

fn acceptance_record(id: &str, review: Value, gate: Value) -> Value {
    json!({"version": 1, "plan": id, "commit": "abc", "branch": "main",
           "started_at": 10, "finished_at": 20, "gate": gate, "review": review})
}

fn done_review() -> Value {
    json!({"state": "done", "summary": "mostly",
           "parts": [
               {"part": "one", "verdict": "met", "evidence": "e1"},
               {"part": "two", "verdict": "partly", "evidence": "e2"},
               {"part": "three", "verdict": "missing", "evidence": "e3"}]})
}

fn plan_of(fx: &Fx, id: &str) -> Value {
    let v = queue_json(fx);
    v["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap()
        .clone()
}

fn abs(dir: &Path) -> String {
    std::path::absolute(dir)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

#[test]
fn a_finished_plan_shows_its_acceptance_in_text_and_json() {
    let fx = Fx::new();
    let (id, dir) = finished_plan(&fx);
    assert_eq!(plan_of(&fx, &id)["acceptance"], Value::Null);
    assert!(fx.ok(&["queue"]).starts_with(&format!("{id}  finished\n")));
    let gate = json!({"state": "passed", "duration_ms": 5});
    let rec = acceptance_record(&id, done_review(), gate.clone());
    std::fs::write(dir.join("acceptance.json"), rec.to_string()).unwrap();
    assert_eq!(
        plan_of(&fx, &id)["acceptance"],
        json!({"state": "done", "dir": abs(&dir), "commit": "abc", "branch": "main",
               "summary": "mostly", "met": 1, "partly": 1, "missing": 1,
               "parts": done_review()["parts"], "gate": gate, "stale": false})
    );
    let text = fx.ok(&["queue"]);
    assert!(
        text.contains(&format!(
            "{id}  finished  acceptance: 1 met, 1 partly, 1 missing; gate passed\n"
        )),
        "{text}"
    );
    // A failed gate and a gate that did not run.
    let failed = json!({"state": "failed", "duration_ms": 5, "tail": "t"});
    let rec = acceptance_record(&id, done_review(), failed);
    std::fs::write(dir.join("acceptance.json"), rec.to_string()).unwrap();
    assert!(fx.ok(&["queue"]).contains("; gate failed\n"));
    let gate = json!({"state": "did not run", "reason": "g"});
    let rec = acceptance_record(&id, done_review(), gate);
    std::fs::write(dir.join("acceptance.json"), rec.to_string()).unwrap();
    assert!(fx.ok(&["queue"]).contains("; gate did not run\n"));
}

#[test]
fn possible_omissions_show_in_text_and_json_for_a_plan_with_criteria() {
    let fx = Fx::new();
    let (id, dir) = finished_plan(&fx);
    let gate = json!({"state": "passed", "duration_ms": 5});
    let write = |review: Value| {
        let rec = acceptance_record(&id, review, gate.clone());
        std::fs::write(dir.join("acceptance.json"), rec.to_string()).unwrap();
    };
    let review = |obs: Value| {
        json!({"state": "done", "summary": "s", "observations": obs,
               "parts": [{"id": "c1", "part": "one", "verdict": "met", "evidence": "e"}]})
    };
    write(review(json!([])));
    assert_eq!(plan_of(&fx, &id)["acceptance"]["observations"], json!([]));
    assert!(!fx.ok(&["queue"]).contains("omission"));
    write(review(json!(["no docs"])));
    assert_eq!(
        plan_of(&fx, &id)["acceptance"]["observations"],
        json!(["no docs"])
    );
    let text = fx.ok(&["queue"]);
    assert!(
        text.contains("acceptance: 1 met, 0 partly, 0 missing; gate passed; 1 possible omission\n"),
        "{text}"
    );
    write(review(json!(["no docs", "no tests"])));
    assert_eq!(
        plan_of(&fx, &id)["acceptance"]["observations"],
        json!(["no docs", "no tests"])
    );
    assert!(
        fx.ok(&["queue"])
            .contains("gate passed; 2 possible omissions\n")
    );
    // Parts without an id: no field and no mention.
    let mut old = review(json!(["x"]));
    old["parts"][0].as_object_mut().unwrap().remove("id");
    write(old);
    assert!(
        plan_of(&fx, &id)["acceptance"]
            .get("observations")
            .is_none()
    );
    assert!(!fx.ok(&["queue"]).contains("omission"));
}

#[test]
fn a_review_that_did_not_run_and_a_missing_record_show_as_did_not_run() {
    let fx = Fx::new();
    let (id, dir) = finished_plan(&fx);
    let gate = json!({"state": "passed", "duration_ms": 5});
    let review = json!({"state": "did not run", "reason": "no codex"});
    let rec = acceptance_record(&id, review, gate.clone());
    std::fs::write(dir.join("acceptance.json"), rec.to_string()).unwrap();
    assert_eq!(
        plan_of(&fx, &id)["acceptance"],
        json!({"state": "did not run", "reason": "no codex", "dir": abs(&dir), "gate": gate,
               "stale": false})
    );
    let text = fx.ok(&["queue"]);
    assert!(
        text.contains(&format!("{id}  finished  acceptance did not run\n")),
        "{text}"
    );
    // A lock that nobody holds and no record.
    std::fs::remove_file(dir.join("acceptance.json")).unwrap();
    std::fs::write(dir.join("acceptance.lock"), "").unwrap();
    assert_eq!(
        plan_of(&fx, &id)["acceptance"],
        json!({"state": "did not run", "reason": "the acceptance ended without a record",
               "dir": abs(&dir), "gate": null, "stale": false})
    );
    assert!(fx.ok(&["queue"]).contains("acceptance did not run\n"));
}

#[test]
fn a_held_lock_is_a_running_acceptance_and_an_unfinished_plan_has_none() {
    let fx = Fx::new();
    let (id, dir) = finished_plan(&fx);
    let lock = std::fs::File::create(dir.join("acceptance.lock")).unwrap();
    lock.lock().unwrap();
    assert_eq!(
        plan_of(&fx, &id)["acceptance"],
        json!({"state": "running", "dir": abs(&dir), "stale": false})
    );
    let text = fx.ok(&["queue"]);
    assert!(
        text.contains(&format!("{id}  finished  acceptance running\n")),
        "{text}"
    );
    drop(lock);
    // A plan that is not finished shows nothing, even with a record.
    let other = imported(&fx, &[("a", &[])]);
    let odir = plan::stored_dir(&fx.repo, &other).unwrap();
    let rec = acceptance_record(
        &other,
        done_review(),
        json!({"state": "passed", "duration_ms": 1}),
    );
    std::fs::write(odir.join("acceptance.json"), rec.to_string()).unwrap();
    assert_eq!(plan_of(&fx, &other)["acceptance"], Value::Null);
    assert!(!fx.ok(&["queue"]).contains("acceptance:"));
}

fn set_finish(fx: &Fx, id: &str, kind: &str, claimed_at: Option<i64>) {
    let mut conn = fx.db();
    // Makes the table when it is not there yet.
    hm::finish::record(&mut conn, Some("none")).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO finishes (plan_id, kind, at, claimed_at) VALUES (?1, ?2, 1, ?3)",
        rusqlite::params![id, kind, claimed_at],
    )
    .unwrap();
}

fn suffix(id: &str) -> String {
    format!("  acceptance claimed, not run; run `hm plan acceptance {id}`\n")
}

fn finish_of(fx: &Fx, id: &str) -> Value {
    plan_of(fx, id)["finish"].clone()
}

#[test]
fn a_claim_with_no_run_is_shown_in_text_and_json() {
    let fx = Fx::new();
    let (id, dir) = finished_plan(&fx);
    // An unclaimed finish has no run to wait for.
    set_finish(&fx, &id, "earlier", None);
    assert_eq!(
        finish_of(&fx, &id),
        json!({"kind": "earlier", "claimed_at": null, "unrun": false, "checking": false})
    );
    assert!(!fx.ok(&["queue"]).contains("claimed, not run"));
    set_finish(&fx, &id, "owed", Some(7));
    let owed = json!({"kind": "owed", "claimed_at": 7, "unrun": true, "checking": false});
    assert_eq!(finish_of(&fx, &id), owed);
    assert_eq!(plan_of(&fx, &id)["acceptance"], Value::Null);
    assert_eq!(queue_json(&fx)["version"], 2);
    let text = fx.ok(&["queue"]);
    assert!(
        text.contains(&format!("{id}  finished{}", suffix(&id))),
        "{text}"
    );
    // A leftover lock that nobody holds, and no record.
    std::fs::write(dir.join("acceptance.lock"), "").unwrap();
    assert_eq!(finish_of(&fx, &id), owed);
    assert_eq!(
        plan_of(&fx, &id)["acceptance"],
        json!({"state": "did not run", "reason": "the acceptance ended without a record",
               "dir": abs(&dir), "gate": null, "stale": false})
    );
    let text = fx.ok(&["queue"]);
    assert!(text.contains(&suffix(&id)) && !text.contains("acceptance did not run"));
    // Any record, readable or not, ends it.
    std::fs::write(dir.join("acceptance.json"), "not json").unwrap();
    assert_eq!(finish_of(&fx, &id)["unrun"], false);
    assert!(!fx.ok(&["queue"]).contains("claimed, not run"));
    let gate = json!({"state": "passed", "duration_ms": 5});
    let rec = acceptance_record(&id, done_review(), gate);
    std::fs::write(dir.join("acceptance.json"), rec.to_string()).unwrap();
    assert_eq!(finish_of(&fx, &id)["unrun"], false);
    assert!(fx.ok(&["queue"]).contains("acceptance: 1 met"));
    // A folder that is gone has no run to name.
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(finish_of(&fx, &id)["unrun"], false);
    assert!(!fx.ok(&["queue"]).contains("claimed, not run"));
}

#[test]
fn a_claimed_plan_that_reopened_shows_its_run_or_its_lack_of_one() {
    let fx = Fx::new();
    let (id, dir) = finished_plan(&fx);
    set_finish(&fx, &id, "owed", Some(7));
    let url = "https://github.com/org/repo/pull/1";
    fx.set(&id, "a", "pr_open", None, Some(url));
    let owed = json!({"kind": "owed", "claimed_at": 7, "unrun": true, "checking": false});
    assert_eq!(plan_of(&fx, &id)["finished"], false);
    assert_eq!(finish_of(&fx, &id), owed);
    assert!(fx.ok(&["queue"]).contains(&suffix(&id)));
    let lock = std::fs::File::create(dir.join("acceptance.lock")).unwrap();
    lock.lock().unwrap();
    assert_eq!(
        plan_of(&fx, &id)["acceptance"],
        json!({"state": "running", "dir": abs(&dir), "stale": false})
    );
    assert_eq!(finish_of(&fx, &id)["unrun"], false);
    let text = fx.ok(&["queue"]);
    assert!(text.contains("acceptance running\n") && !text.contains("claimed, not run"));
    drop(lock);
    let gate = json!({"state": "passed", "duration_ms": 5});
    let rec = acceptance_record(&id, done_review(), gate);
    std::fs::write(dir.join("acceptance.json"), rec.to_string()).unwrap();
    assert_eq!(plan_of(&fx, &id)["acceptance"]["state"], "done");
    let after = json!({"kind": "owed", "claimed_at": 7, "unrun": false, "checking": false});
    assert_eq!(finish_of(&fx, &id), after);
    let text = fx.ok(&["queue"]);
    assert!(text.contains("acceptance: 1 met, 1 partly, 1 missing; gate passed\n"));
}

#[test]
fn a_finish_being_checked_is_shown_only_without_a_record() {
    let fx = Fx::new();
    let (id, dir) = finished_plan(&fx);
    set_finish(&fx, &id, "owed", Some(7));
    let lock = std::fs::File::create(dir.join("acceptance.lock")).unwrap();
    lock.lock().unwrap();
    // The lock is held and no record is stored.
    assert_eq!(finish_of(&fx, &id)["checking"], true);
    // A record stored by a rerun by hand while the lock is held.
    let gate = json!({"state": "passed", "duration_ms": 5});
    let rec = acceptance_record(&id, done_review(), gate);
    std::fs::write(dir.join("acceptance.json"), rec.to_string()).unwrap();
    assert_eq!(finish_of(&fx, &id)["checking"], false);
    // A stored record with the lock free.
    drop(lock);
    assert_eq!(finish_of(&fx, &id)["checking"], false);
}

fn file_gate(fx: &Fx, plan: &str, title: &str) -> i64 {
    use hm::backlog::{Backlog, Filer, NewEntry, Severity};
    Backlog::open(&fx.repo)
        .unwrap()
        .file(&NewEntry {
            title: title.into(),
            detail: "tail".into(),
            severity: Severity::Serious,
            filed_by: Filer::Reviewer,
            source_run: Some(format!("acceptance:{plan}")),
            source_key: Some("gate".into()),
            commit: None,
            created: 1,
        })
        .unwrap()
}

fn gate_lines(fx: &Fx) -> Vec<Value> {
    queue_json(fx)["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["kind"] == "gate_fails")
        .cloned()
        .collect()
}

#[test]
fn an_open_gate_entry_is_a_need_until_it_is_closed() {
    let fx = Fx::new();
    let (id, dir) = finished_plan(&fx);
    assert!(gate_lines(&fx).is_empty());
    let n = file_gate(&fx, &id, &format!("the gate fails on main after {id}"));
    let want = json!({"id": format!("gate_fails:{id}"), "kind": "gate_fails",
        "text": format!("the gate fails on main after {id}: see backlog {n}"),
        "plan": id, "key": null, "thread": null, "actions": []});
    // No acceptance.json at all.
    assert_eq!(gate_lines(&fx), std::slice::from_ref(&want));
    assert!(fx.ok(&["queue"]).contains(&format!(
        "Needs you:\n  the gate fails on main after {id}: see backlog {n}\n"
    )));
    // A record with a passed gate does not remove it.
    let rec = acceptance_record(
        &id,
        done_review(),
        json!({"state": "passed", "duration_ms": 1}),
    );
    std::fs::write(dir.join("acceptance.json"), rec.to_string()).unwrap();
    assert_eq!(gate_lines(&fx), std::slice::from_ref(&want));
    // Nor does a task that is no longer merged.
    fx.set(&id, "a", "planned", None, None);
    assert_eq!(gate_lines(&fx), std::slice::from_ref(&want));
    // Closing the entry does.
    fx.ok(&["backlog", "close", "--id", &n.to_string()]);
    assert!(gate_lines(&fx).is_empty());
}

/// A finished plan `p1` with a goal and a bare remote, a fake gate and a fake
/// `codex` whose body is `codex`; returns the plan id and what a run needs.
fn acceptance_fx(codex: &str) -> (Fx, String, std::ffi::OsString) {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fx::new();
    let bare = fx.root.0.join("remote.git");
    git(
        &fx.root.0,
        &["init", "-q", "--bare", bare.to_str().unwrap()],
    );
    git(
        &fx.repo,
        &["remote", "set-url", "origin", bare.to_str().unwrap()],
    );
    git(&fx.repo, &["push", "-q", "origin", "main"]);
    let tip = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(&fx.repo)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let bin = fx.root.0.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(fx.root.0.join("gate.sh"), "true\n").unwrap();
    let cfg = std::fs::read_to_string(fx.repo.join(".hm/config.yaml")).unwrap();
    let gate = format!("gate: sh {}", fx.root.0.join("gate.sh").display());
    std::fs::write(
        fx.repo.join(".hm/config.yaml"),
        cfg.replace("gate: \"true\"", &gate),
    )
    .unwrap();
    std::fs::write(fx.root.0.join("goal.md"), "Add b.\n").unwrap();
    let text = plan_text(&[("a", &[])]).replace("tasks:", "goal: goal.md\ntasks:");
    let id = fx.import(&text);
    fx.ok(&["plan", "approve", &id]);
    let stored = plan::load_stored(&id, &fx.repo).unwrap();
    let task = &stored.tasks[0];
    let ap = approval::latest(&fx.repo, &id).unwrap().unwrap();
    let cfg = hm::config::load(&fx.repo).unwrap().unwrap();
    let mut conn = fx.db();
    work::ensure_tasks(&mut conn, &id, &stored).unwrap();
    let at = work::record_attempt(
        &mut conn,
        &NewAttempt {
            plan_id: &id,
            key: "a",
            approval_id: ap.id,
            run_root: &fx.runs(),
            start_commit: tip.trim(),
            task_text: &plan::render(task),
            task_hash: &plan::task_hash(task).unwrap(),
            config_text: &cfg.render().unwrap(),
            publish_json: &serde_json::to_string(&ap.destination).unwrap(),
            max_starts: 2,
            parent_key: None,
        },
    )
    .unwrap();
    work::finish_attempt(
        &mut conn,
        &at.thread_id,
        Outcome::Approved,
        Some(tip.trim()),
        None,
    )
    .unwrap();
    drop(conn);
    fx.set(
        &id,
        "a",
        "merged",
        None,
        Some("https://github.com/org/repo/pull/1"),
    );
    let path = bin.join("codex");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=$2; shift; done\n{codex}"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    (fx, id, path.into())
}

fn run_acceptance(fx: &Fx, id: &str, path: &std::ffi::OsStr) -> hm::acceptance::Record {
    hm::acceptance::run(&fx.repo, id, Some(path), Some(&fx.runs())).unwrap()
}

const MISSING: &str = r#"{"summary":"s","parts":[{"part":"adds b","verdict":"met","evidence":"e"},{"part":"adds d","verdict":"missing","evidence":"no d"}]}"#;

fn lines_of(fx: &Fx, kind: &str) -> Vec<Value> {
    queue_json(fx)["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["kind"] == kind)
        .cloned()
        .collect()
}

fn want(kind: &str, id: &str, text: String) -> Value {
    json!({"id": format!("{kind}:{id}"), "kind": kind, "text": text,
        "plan": id, "key": null, "thread": null, "actions": []})
}

#[test]
fn a_missing_part_is_a_need_until_its_entry_is_closed() {
    let (fx, id, path) = acceptance_fx(&format!("printf '%s' '{MISSING}' > \"$out\"\n"));
    assert!(lines_of(&fx, "acceptance_gaps").is_empty());
    let n = run_acceptance(&fx, &id, &path).filed.unwrap().parts[0];
    let text = format!(
        "the acceptance of {id} has 1 open entries (1 parts, 0 review not run): see backlog {n}"
    );
    assert_eq!(
        lines_of(&fx, "acceptance_gaps"),
        [want("acceptance_gaps", &id, text.clone())]
    );
    assert!(fx.ok(&["queue"]).contains(&format!("  {text}\n")));
    fx.ok(&["backlog", "close", "--id", &n.to_string()]);
    assert!(lines_of(&fx, "acceptance_gaps").is_empty());
}

#[test]
fn criterion_and_observation_entries_are_counted_as_parts() {
    let (fx, id, path) = acceptance_fx("exit 1\n");
    let _ = path;
    let mut b = hm::backlog::Backlog::open(&fx.repo).unwrap();
    let mut file = |key: &str| {
        b.file(&hm::backlog::NewEntry {
            title: key.into(),
            detail: "d".into(),
            severity: hm::backlog::Severity::Minor,
            filed_by: hm::backlog::Filer::Reviewer,
            source_run: Some(format!("acceptance:{id}")),
            source_key: Some(key.into()),
            commit: None,
            created: 1,
        })
        .unwrap()
    };
    let (c, o) = (file("criterion:C1"), file("part:abc"));
    let lines = lines_of(&fx, "acceptance_gaps");
    let text = lines[0]["text"].as_str().unwrap();
    assert!(
        text.contains("has 2 open entries (2 parts, 0 review not run)"),
        "{text}"
    );
    assert!(text.ends_with(&format!("{c}, {o}")), "{text}");
}

#[test]
fn a_review_that_did_not_run_is_a_need_until_its_entry_is_dismissed() {
    let (fx, id, path) = acceptance_fx("exit 1\n");
    let n = run_acceptance(&fx, &id, &path)
        .filed
        .unwrap()
        .review
        .unwrap();
    let text = format!(
        "the acceptance of {id} has 1 open entries (0 parts, 1 review not run): see backlog {n}"
    );
    assert_eq!(
        lines_of(&fx, "acceptance_gaps"),
        [want("acceptance_gaps", &id, text)]
    );
    fx.ok(&["backlog", "close", "--id", &n.to_string(), "--dismiss"]);
    assert!(lines_of(&fx, "acceptance_gaps").is_empty());
}

#[test]
fn a_claimed_plan_with_no_record_is_a_need_until_a_record_is_stored() {
    let (fx, id, path) = acceptance_fx(&format!("printf '%s' '{MISSING}' > \"$out\"\n"));
    set_finish(&fx, &id, "owed", Some(7));
    let text = format!(
        "the acceptance of {id} was claimed and did not run: run `hm plan acceptance {id}`"
    );
    assert_eq!(
        lines_of(&fx, "acceptance_unrun"),
        [want("acceptance_unrun", &id, text)]
    );
    run_acceptance(&fx, &id, &path);
    assert!(lines_of(&fx, "acceptance_unrun").is_empty());
}

/// Rewrite the stored plan so its key changes.
fn amend_stored(dir: &std::path::Path) {
    let file = dir.join("plan.yaml");
    let text = std::fs::read_to_string(&file).unwrap();
    let amended = text.replace("done_when: [d]", "done_when: [d, e]");
    assert_ne!(text, amended);
    // Stored files are read-only: replace the file.
    std::fs::remove_file(&file).unwrap();
    std::fs::write(&file, amended).unwrap();
}

fn stale_of(fx: &Fx, id: &str) -> Value {
    plan_of(fx, id)["acceptance"]["stale"].clone()
}

#[test]
fn an_acceptance_of_an_amended_plan_is_shown_stale() {
    let (fx, id, path) = acceptance_fx(&format!("printf '%s' '{MISSING}' > \"$out\"\n"));
    let dir = plan::stored_dir(&fx.repo, &id).unwrap();
    assert!(run_acceptance(&fx, &id, &path).plan_key.is_some());
    assert_eq!(stale_of(&fx, &id), json!(false));
    let text = fx.ok(&["queue"]);
    assert!(
        text.contains("  acceptance: 1 met, 0 partly, 1 missing; gate passed"),
        "{text}"
    );
    amend_stored(&dir);
    assert_eq!(stale_of(&fx, &id), json!(true));
    let text = fx.ok(&["queue"]);
    assert!(
        text.contains(
            "  acceptance (of an earlier revision): 1 met, 0 partly, 1 missing; gate passed"
        ),
        "{text}"
    );
}

#[test]
fn a_record_without_a_plan_key_is_not_stale() {
    let (fx, id, path) = acceptance_fx(&format!("printf '%s' '{MISSING}' > \"$out\"\n"));
    let dir = plan::stored_dir(&fx.repo, &id).unwrap();
    run_acceptance(&fx, &id, &path);
    let file = dir.join("acceptance.json");
    let mut rec: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    rec.as_object_mut().unwrap().remove("plan_key").unwrap();
    std::fs::write(&file, rec.to_string()).unwrap();
    amend_stored(&dir);
    assert_eq!(stale_of(&fx, &id), json!(false));
    assert!(!fx.ok(&["queue"]).contains("earlier revision"));
}

#[test]
fn a_did_not_run_record_carries_the_key() {
    let (fx, id, _) = acceptance_fx("exit 1\n");
    let dir = plan::stored_dir(&fx.repo, &id).unwrap();
    assert!(hm::acceptance::note_did_not_run(&fx.repo, &dir, &id, "why").unwrap());
    assert_eq!(stale_of(&fx, &id), json!(false));
    amend_stored(&dir);
    assert_eq!(stale_of(&fx, &id), json!(true));
    let text = fx.ok(&["queue"]);
    assert!(
        text.contains("  acceptance (of an earlier revision) did not run\n"),
        "{text}"
    );
}

#[test]
fn a_did_not_run_record_written_without_the_goal_is_stale_once_it_is_back() {
    let (fx, id, _) = acceptance_fx("exit 1\n");
    let dir = plan::stored_dir(&fx.repo, &id).unwrap();
    let goal = std::fs::read(dir.join("goal.md")).unwrap();
    std::fs::remove_file(dir.join("goal.md")).unwrap();
    assert!(hm::acceptance::note_did_not_run(&fx.repo, &dir, &id, "why").unwrap());
    assert_eq!(stale_of(&fx, &id), json!(false));
    std::fs::write(dir.join("goal.md"), goal).unwrap();
    assert_eq!(stale_of(&fx, &id), json!(true));
}

#[test]
fn needs_you_lists_the_tasks_of_a_plan_in_its_task_order() {
    let fx = Fx::new();
    let id = imported(&fx, &[("b", &[]), ("a", &[])]);
    fx.ok(&["plan", "approve", &id]);
    work::ensure_tasks(
        &mut fx.db(),
        &id,
        &plan::load_stored(&id, &fx.repo).unwrap(),
    )
    .unwrap();
    for key in ["a", "b"] {
        fx.set(&id, key, "needs_person", Some("stalled"), None);
    }
    let v = queue_json(&fx);
    let ids: Vec<&str> = v["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            format!("needs_person:{id}:b"),
            format!("needs_person:{id}:a")
        ]
    );
    let text = fx.ok(&["queue"]);
    let at = |k: &str| {
        text.find(&format!("  {k} of {id} needs you: stalled\n"))
            .unwrap_or_else(|| panic!("{text}"))
    };
    assert!(at("b") < at("a"), "{text}");
}

#[test]
fn a_plan_waiting_for_approval_shows_how_many_reviews_it_has_had() {
    let fx = Fx::new();
    let id = imported(&fx, &[("a", &[])]);
    let dir = plan::stored_dir(&fx.repo, &id).unwrap();
    let line = |fx: &Fx| {
        let text = fx.ok(&["queue"]);
        text.lines()
            .find(|l| l.starts_with(&format!("{id}  waiting for approval")))
            .unwrap()
            .to_string()
    };
    assert!(line(&fx).contains("  review 0 of 3"));
    assert_eq!(
        queue_json(&fx)["plans"][0]["reviews"],
        json!({"count": 0, "limit": 3})
    );
    for n in ["1", "2"] {
        std::fs::create_dir_all(dir.join("reviews").join(n)).unwrap();
    }
    assert!(line(&fx).contains("  review 2 of 3"));
    assert_eq!(
        queue_json(&fx)["plans"][0]["reviews"],
        json!({"count": 2, "limit": 3})
    );
    let cfg = fx.repo.join(".hm/config.yaml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(&cfg, format!("{text}plan:\n  review_limit: 5\n")).unwrap();
    assert!(line(&fx).contains("  review 2 of 5"));
    fx.ok(&["plan", "approve", &id]);
    assert!(!fx.ok(&["queue"]).contains("review 2 of"));
    assert_eq!(queue_json(&fx)["plans"][0]["reviews"], Value::Null);
}

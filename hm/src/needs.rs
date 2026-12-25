//! What waits on a person (`hm/docs/panel.md` P6, P8): the lines of the work
//! database and the stored plans that `hm work` will not act on itself.
//!
//! The kinds are fixed: `needs_person`, `publish`, `blocked`, `halted` and
//! `cleanup` (an attempt with a clean note whose thread is not recorded as
//! cleaned, whatever its plan). A finished plan, one with task rows that are
//! all `merged` or `cancelled`, gives no other line. A task that only waits for another, or is held, gives none.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Result;
use rusqlite::Connection;

use crate::config::Config;
use crate::plan::{self, Plan};
use crate::proposal::{self, Check, State};
use crate::{approval, queue, work};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    NeedsPerson,
    Publish,
    Blocked,
    Halted,
    Cleanup,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::NeedsPerson => "needs_person",
            Kind::Publish => "publish",
            Kind::Blocked => "blocked",
            Kind::Halted => "halted",
            Kind::Cleanup => "cleanup",
        }
    }
}

/// One thing that waits on a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    pub plan_id: String,
    pub key: Option<String>,
    /// The thread of a `Cleanup` line; none for any other kind.
    pub thread: Option<String>,
    /// The run folder of a `Cleanup` line's attempt, or of a `Publish` line's
    /// approved attempt, as recorded; none for any other kind.
    pub run_dir: Option<std::path::PathBuf>,
    pub reason: String,
    /// The attempt number of a `Cleanup` line; none for any other kind.
    pub attempt: Option<i64>,
}

/// Whether a plan is served (its approval verifies and it loads) or halted,
/// and why: `not approved`, `changed` or `does not load`.
pub enum Standing {
    Served(Plan),
    Halted(&'static str),
}

/// Whether the configuration recorded with an attempt has `publish.auto: true`.
pub fn auto_publish(config_text: &str) -> bool {
    Config::parse(config_text, "the recorded configuration")
        .ok()
        .and_then(|c| c.publish)
        .is_some_and(|p| p.auto)
}

/// The standing of plan `id` as the supervisor reads it.
pub fn standing(repo: &Path, id: &str) -> Result<Standing> {
    let Ok(plan) = plan::load_stored(id, repo) else {
        return Ok(Standing::Halted("does not load"));
    };
    if approval::latest(repo, id)?.is_none() {
        return Ok(Standing::Halted("not approved"));
    }
    Ok(match approval::verify(repo, id) {
        Ok(_) => Standing::Served(plan),
        Err(_) => Standing::Halted("changed"),
    })
}

/// What a task built on a cancelled task is: its key, the nearest cancelled
/// task below it, and the key and pull request URL (if any) of each cancelled
/// one below.
pub type BuiltOnCancelled = (String, String, Vec<(String, Option<String>)>);

/// The tasks of plan `plan_id` that are `needs_person`, `approved` or
/// `pr_open` and have a `cancelled` task below, read from the tasks table.
pub fn built_on_cancelled(conn: &Connection, plan_id: &str) -> Result<Vec<BuiltOnCancelled>> {
    let mut stmt =
        conn.prepare("SELECT key, state, pr_url FROM tasks WHERE plan_id = ?1 ORDER BY key")?;
    let rows = stmt
        .query_map([plan_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for (key, state, _) in &rows {
        if !matches!(state.as_str(), "needs_person" | "approved" | "pr_open") {
            continue;
        }
        let dead: Vec<_> = work::below(conn, plan_id, key)?
            .into_iter()
            .filter_map(|b| rows.iter().find(|r| r.0 == b && r.1 == "cancelled"))
            .collect();
        if let Some(first) = dead.first() {
            let below = dead.iter().map(|d| (d.0.clone(), d.2.clone())).collect();
            out.push((key.clone(), first.0.clone(), below));
        }
    }
    Ok(out)
}

/// The threads of the `served` plans' listed tasks that are owed a clean:
/// `merged`, or `cancelled` with no pull request, with no clean note, and for
/// which `owed(run_dir, thread, merged)` (a look at the run folder, which the
/// caller does) says so. The work database and the loaded plans give the
/// candidates.
pub fn owed_cleans(
    conn: &Connection,
    served: &[(String, Plan)],
    owed: &dyn Fn(&Path, &str, bool) -> bool,
) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for (plan_id, plan) in served {
        for c in work::cleanable(conn, plan_id)?
            .iter()
            .filter(|c| plan.tasks.iter().any(|t| t.key == c.key))
        {
            let earlier = c
                .earlier
                .iter()
                .map(|e| (&e.thread, &e.run_dir, &e.note, false));
            for (t, dir, note, merged) in
                std::iter::once((&c.thread, &c.run_dir, &c.note, c.merged)).chain(earlier)
            {
                if note.is_none() && owed(dir, t, merged) {
                    out.insert(t.clone());
                }
            }
        }
    }
    Ok(out)
}

/// Whether a task of a `served` plan is eligible for a proposal, is not in
/// `skip` (by stall key) and has no record or run: work a supervisor must do.
/// A proposal in progress is not owed, and an error counts as not owed.
pub fn proposal_owed(
    conn: &Connection,
    repo: &Path,
    served: &[(String, Plan)],
    skip: &BTreeSet<String>,
) -> bool {
    served
        .iter()
        .any(|(id, plan)| plan_owes_proposal(conn, repo, id, plan, skip))
}

fn plan_owes_proposal(
    conn: &Connection,
    repo: &Path,
    plan_id: &str,
    plan: &Plan,
    skip: &BTreeSet<String>,
) -> bool {
    let Ok(keys) = proposal::stalled_keys(conn, plan_id) else {
        return false;
    };
    keys.iter()
        .filter(|k| plan.tasks.iter().any(|t| &t.key == *k))
        .any(|k| match proposal::check_in(conn, repo, plan_id, k) {
            Ok(Check::Eligible(stall)) => {
                !skip.contains(&stall.key)
                    && matches!(proposal::state(repo, &stall), Ok(State::None))
            }
            _ => false,
        })
}

/// Whether a repository supervisor with `--watch` has something left to do,
/// from the work database and the loaded plans alone: a task `running`,
/// `cancelling` or `pr_open`, or `pushing` under `publish.auto`, of any plan;
/// a clean owed; and, for the `served` plans (id and loaded plan), an
/// `approved` task with no reason under `publish.auto`, a task `next_ready`
/// names that has no stored reason while starts are not held (a task with no
/// row yet counts as `planned`), or a drop owed. A plan whose rows are all
/// `merged` or `cancelled` has nothing to start.
///
/// Nothing else is read: `owed` is what `owed_cleans` found (threads not
/// recorded as cleaned, with no note), and `stack` is `work.stack` as the
/// caller read it; an error there matters only when a task's readiness is
/// asked for.
pub fn work_remains(
    conn: &Connection,
    repo: &Path,
    served: &[(String, Plan)],
    stack: &Result<bool>,
    owed: &BTreeSet<String>,
    skip: &BTreeSet<String>,
) -> Result<bool> {
    let any_state: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE state IN ('running', 'cancelling', 'pr_open'))",
        [],
        |r| r.get(0),
    )?;
    if any_state || !owed.is_empty() {
        return Ok(true);
    }
    let observed = work::observable(conn)?;
    let auto = |t: &work::Observed| auto_publish(&t.config_text);
    if observed.iter().any(|t| t.state == "pushing" && auto(t)) {
        return Ok(true);
    }
    let held = work::is_held(conn)?;
    for (plan_id, plan) in served {
        // Publishing visits the tasks the plan lists, so only those keep the
        // process up.
        let listed = |k: &str| plan.tasks.iter().any(|t| t.key == k);
        let publishes = observed.iter().any(|t| {
            &t.plan_id == plan_id
                && listed(&t.key)
                && t.state == "approved"
                && t.reason.is_none()
                && auto(t)
        });
        if publishes || !built_on_cancelled(conn, plan_id)?.is_empty() {
            return Ok(true);
        }
        let finished: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE plan_id = ?1)
                AND NOT EXISTS(SELECT 1 FROM tasks WHERE plan_id = ?1
                               AND state NOT IN ('merged', 'cancelled'))",
            [plan_id],
            |r| r.get(0),
        )?;
        // A hold on starts does not affect a proposal that is owed.
        if plan_owes_proposal(conn, repo, plan_id, plan, skip) {
            return Ok(true);
        }
        if held || finished {
            continue;
        }
        // A task the plan lists with no row yet is `planned`, as `hm work`
        // will make it.
        let mut stored = work::task_rows(conn, plan_id, plan)?;
        let rows: Vec<work::TaskRow> = plan
            .tasks
            .iter()
            .map(|t| match stored.iter().position(|r| r.key == t.key) {
                Some(i) => stored.swap_remove(i),
                None => work::TaskRow {
                    key: t.key.clone(),
                    state: "planned".to_string(),
                    reason: None,
                    merge_commit: None,
                },
            })
            .collect();
        let stack = stack.as_ref().map_err(|e| anyhow::anyhow!("{e:#}"))?;
        let ready = work::next_ready(plan_id, plan, &rows, &[], *stack).key;
        if ready.is_some_and(|k| rows.iter().any(|r| r.key == k && r.reason.is_none())) {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Line {
    /// Whether this is the line of a plan halted only because it was never
    /// approved, which the exit status of `hm work` does not count.
    pub fn is_unapproved(&self) -> bool {
        self.kind == Kind::Halted && self.reason == "not approved"
    }
}

/// The lines for every plan of the repository, in plan order.
pub fn lines(conn: &Connection, repo: &Path) -> Result<Vec<Line>> {
    let mut plans = Vec::new();
    for id in queue::plan_ids(repo)? {
        if crate::withdraw::is_withdrawn(conn, &id)? {
            continue;
        }
        let standing = standing(repo, &id)?;
        let order = plan::load_stored(&id, repo)
            .map(|p| p.tasks.into_iter().map(|t| t.key).collect())
            .unwrap_or_default();
        plans.push((id, standing, order));
    }
    collect(conn, &plans)
}

/// `lines` for plans whose standing and task keys in plan order are given
/// (the keys are empty when the plan does not load).
///
/// The order is made here and used by every reader: plans as given; within a
/// plan, its `halted` line, then the other lines by the position of their task
/// in the keys (tasks not in them after, by key); at one task, its line that
/// is not a cleanup, then its `cleanup` lines by attempt number.
pub(crate) fn collect(
    conn: &Connection,
    plans: &[(String, Standing, Vec<String>)],
) -> Result<Vec<Line>> {
    let mut stmt =
        conn.prepare("SELECT plan_id, key, state, reason FROM tasks ORDER BY plan_id, key")?;
    let tasks = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let observed = work::observable(conn)?;
    // A note whose thread a person has cleaned by hand gives no line.
    let notes: Vec<_> = work::clean_notes(conn)?
        .into_iter()
        .filter(|n| queue::thread_cleaned(&n.run_dir, &n.thread) != Some(true))
        .collect();
    let mut out = Vec::new();
    for (id, standing, order) in plans {
        let start = out.len();
        // Whether the plan is finished or not, an uncleaned thread waits.
        for n in notes.iter().filter(|n| &n.plan_id == id) {
            out.push(Line {
                kind: Kind::Cleanup,
                plan_id: id.clone(),
                key: Some(n.key.clone()),
                thread: Some(n.thread.clone()),
                run_dir: Some(n.run_dir.clone()),
                reason: format!("{}: {}", n.thread, n.note),
                attempt: Some(n.number),
            });
        }
        let mine: Vec<_> = tasks.iter().filter(|t| &t.0 == id).collect();
        let finished = mine
            .iter()
            .all(|t| matches!(t.2.as_str(), "merged" | "cancelled"));
        if !mine.is_empty() && finished {
            sort_plan(&mut out[start..], order);
            continue;
        }
        let line = |kind, key: Option<&str>, reason: &str| Line {
            kind,
            plan_id: id.clone(),
            key: key.map(str::to_string),
            thread: None,
            run_dir: None,
            reason: reason.to_string(),
            attempt: None,
        };
        if let Standing::Halted(why) = standing {
            out.push(line(Kind::Halted, None, why));
        }
        for (_, key, state, reason) in mine {
            // A row of a task the served plan no longer lists is not reported
            // anywhere, so it is not waited on either.
            if matches!(standing, Standing::Served(p) if !p.tasks.iter().any(|t| &t.key == key)) {
                continue;
            }
            let key = Some(key.as_str());
            match state.as_str() {
                "needs_person" => {
                    let why = reason.as_deref().unwrap_or("needs a person");
                    out.push(line(Kind::NeedsPerson, key, why));
                }
                "approved" | "pushing" => {
                    let seen = observed
                        .iter()
                        .find(|o| &o.plan_id == id && Some(o.key.as_str()) == key);
                    let auto = seen.is_some_and(|o| auto_publish(&o.config_text));
                    let publish = |why: &str| Line {
                        run_dir: seen.map(|o| o.run_dir.clone()),
                        ..line(Kind::Publish, key, why)
                    };
                    match reason {
                        Some(why) if state == "approved" => out.push(publish(why)),
                        _ if !auto => out.push(publish("publish.auto is not true")),
                        _ => {}
                    }
                }
                "planned" => {
                    let Standing::Served(plan) = standing else {
                        continue;
                    };
                    let Some(task) = plan.tasks.iter().find(|t| Some(t.key.as_str()) == key) else {
                        continue;
                    };
                    let cancelled = task.needs.iter().find(|n| {
                        tasks
                            .iter()
                            .any(|o| &o.0 == id && &o.1 == *n && o.2 == "cancelled")
                    });
                    match (reason, cancelled) {
                        (Some(why), _) => out.push(line(Kind::Blocked, key, why)),
                        (None, Some(n)) => {
                            let why = format!("needs {n}, which is cancelled");
                            out.push(line(Kind::Blocked, key, &why));
                        }
                        (None, None) => {}
                    }
                }
                _ => {}
            }
        }
        sort_plan(&mut out[start..], order);
    }
    Ok(out)
}

/// Put the lines of one plan in order (see `collect`).
fn sort_plan(lines: &mut [Line], order: &[String]) {
    lines.sort_by_cached_key(|l| {
        let at = order.iter().position(|k| Some(k) == l.key.as_ref());
        (
            l.kind != Kind::Halted,
            at.unwrap_or(order.len()),
            l.key.clone().unwrap_or_default(),
            l.kind == Kind::Cleanup,
            l.attempt,
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUTO: &str = "version: 1\ngate: g\npublish:\n  repo: a/b\n  auto: true\n";
    const MANUAL: &str = "version: 1\ngate: g\npublish:\n  repo: a/b\n";

    fn plan() -> Plan {
        let task = |k: &str, needs: &str| {
            format!(
                "- key: {k}\n  title: t\n  why: w\n  change: [c]\n  limits: [l]\n  done_when: [d]\n  paths: [{k}]\n  needs: [{needs}]\n"
            )
        };
        let y = format!("version: 1\ntasks:\n{}{}", task("a", ""), task("b", "a"));
        plan::parse(y.as_bytes(), "t", 10).unwrap()
    }

    /// Tasks `a` and `b` of plan `p1` in the given states, `a` with an
    /// approved attempt that recorded `config`.
    fn db(a: (&str, Option<&str>), b: (&str, Option<&str>), config: &str) -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(work::SCHEMA).unwrap();
        for (k, (state, reason)) in [("a", a), ("b", b)] {
            c.execute(
                "INSERT INTO tasks (plan_id, key, state, reason) VALUES ('p1', ?1, ?2, ?3)",
                rusqlite::params![k, state, reason],
            )
            .unwrap();
        }
        c.execute(
            "INSERT INTO attempts (plan_id, key, number, thread_id, run_dir, start_commit,
                 task_text, config_text, publish_json, approval_id, outcome, approved_commit,
                 created_at)
             VALUES ('p1', 'a', 1, 'p1-a-1', x'2f78', 's', 't', ?1, '{}', 1, 'approved', 'c', 0)",
            [config],
        )
        .unwrap();
        c
    }

    fn of(c: &Connection, standing: Standing) -> Vec<(Kind, Option<String>, String)> {
        let order = vec!["a".to_string(), "b".to_string()];
        collect(c, &[("p1".to_string(), standing, order)])
            .unwrap()
            .into_iter()
            .map(|l| (l.kind, l.key, l.reason))
            .collect()
    }

    fn one(kind: Kind, key: &str, why: &str) -> Vec<(Kind, Option<String>, String)> {
        vec![(kind, Some(key.to_string()), why.to_string())]
    }

    #[test]
    fn a_task_in_needs_person_is_a_line() {
        let c = db(("needs_person", Some("stalled")), ("planned", None), AUTO);
        assert_eq!(
            of(&c, Standing::Served(plan())),
            one(Kind::NeedsPerson, "a", "stalled")
        );
    }

    #[test]
    fn an_approved_task_with_a_reason_is_a_publish_line() {
        let c = db(
            ("approved", Some("publish failed: x")),
            ("planned", None),
            AUTO,
        );
        assert_eq!(
            of(&c, Standing::Served(plan())),
            one(Kind::Publish, "a", "publish failed: x")
        );
    }

    #[test]
    fn approved_or_pushing_without_auto_is_a_publish_line() {
        for state in ["approved", "pushing"] {
            let c = db((state, None), ("planned", None), MANUAL);
            assert_eq!(
                of(&c, Standing::Served(plan())),
                one(Kind::Publish, "a", "publish.auto is not true")
            );
            let c = db((state, None), ("planned", None), AUTO);
            assert_eq!(of(&c, Standing::Served(plan())), vec![]);
        }
    }

    #[test]
    fn a_planned_task_with_a_stored_reason_is_blocked() {
        let c = db(("pr_open", None), ("planned", Some("a is not open")), AUTO);
        assert_eq!(
            of(&c, Standing::Served(plan())),
            one(Kind::Blocked, "b", "a is not open")
        );
    }

    #[test]
    fn a_planned_row_the_plan_no_longer_lists_is_not_blocked() {
        let c = db(("pr_open", None), ("planned", Some("stays planned")), AUTO);
        let y = "version: 1\ntasks:\n- key: a\n  title: t\n  why: w\n  change: [c]\n  limits: [l]\n  done_when: [d]\n  paths: [a]\n  needs: []\n";
        let only_a = plan::parse(y.as_bytes(), "t", 10).unwrap();
        assert_eq!(of(&c, Standing::Served(only_a)), vec![]);
        let c = db(("cancelled", None), ("planned", None), AUTO);
        let y = y.replace("key: a", "key: z");
        let only_z = plan::parse(y.as_bytes(), "t", 10).unwrap();
        assert_eq!(of(&c, Standing::Served(only_z)), vec![]);
    }

    #[test]
    fn a_row_the_served_plan_no_longer_lists_gives_no_line_in_any_state() {
        let y = "version: 1\ntasks:\n- key: a\n  title: t\n  why: w\n  change: [c]\n  limits: [l]\n  done_when: [d]\n  paths: [a]\n  needs: []\n";
        let only_a = || plan::parse(y.as_bytes(), "t", 10).unwrap();
        for (state, reason) in [
            ("needs_person", Some("stalled")),
            ("approved", None),
            ("approved", Some("publish failed: x")),
            ("pushing", None),
        ] {
            let c = db(("pr_open", None), (state, reason), MANUAL);
            assert_eq!(of(&c, Standing::Served(only_a())), vec![], "{state}");
        }
    }

    #[test]
    fn a_planned_task_that_needs_a_cancelled_task_is_blocked() {
        let c = db(("cancelled", None), ("planned", None), AUTO);
        assert_eq!(
            of(&c, Standing::Served(plan())),
            one(Kind::Blocked, "b", "needs a, which is cancelled")
        );
    }

    /// A repository with a configuration that publishes to `origin`.
    fn temp_repo() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hm-needs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".hm")).unwrap();
        let remote = dir.join("remote.git");
        let git = |args: &[&str]| {
            let o = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap();
            assert!(o.status.success(), "git {args:?}: {o:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["init", "-q", "--bare", remote.to_str().unwrap()]);
        git(&["remote", "add", "origin", remote.to_str().unwrap()]);
        std::fs::write(
            dir.join(".hm/config.yaml"),
            "version: 1\ngate: \"true\"\npublish:\n  repo: org/repo\n  remote: origin\n  branch: main\n",
        )
        .unwrap();
        dir
    }

    /// Hand-edit a file of an approved plan: make it writable, then write it.
    fn write_editable(path: &Path, contents: impl AsRef<[u8]>) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    /// Import the plan of the tests; returns its id and where it is stored.
    fn import(repo: &Path) -> (String, std::path::PathBuf) {
        let task = |k: &str| {
            format!(
                "- key: {k}\n  title: t\n  why: w\n  change: [c]\n  limits: [l]\n  done_when: [d]\n  paths: [{k}]\n  needs: []\n"
            )
        };
        let file = repo.join("plan.yaml");
        std::fs::write(&file, format!("version: 1\ntasks:\n{}", task("a"))).unwrap();
        let id = plan::import(&file, repo).unwrap();
        let stored = crate::git::common_dir(repo)
            .unwrap()
            .join("hm/plans")
            .join(&id)
            .join("plan.yaml");
        (id, stored)
    }

    #[test]
    fn a_halted_plan_is_a_line_for_each_reason() {
        let repo = temp_repo();
        let (unapproved, _) = import(&repo);
        let (edited, stored) = import(&repo);
        approval::approve(&repo, &edited).unwrap();
        assert!(matches!(
            standing(&repo, &edited).unwrap(),
            Standing::Served(_)
        ));
        let text = std::fs::read_to_string(&stored).unwrap();
        write_editable(&stored, text + "# edited\n");
        let (broken, stored) = import(&repo);
        approval::approve(&repo, &broken).unwrap();
        write_editable(&stored, "not: [a plan");
        let conn = approval::open(&repo).unwrap();
        let got: Vec<_> = lines(&conn, &repo)
            .unwrap()
            .into_iter()
            .map(|l| (l.kind, l.plan_id, l.key, l.reason))
            .collect();
        let halted = |id: &String, why: &str| (Kind::Halted, id.clone(), None, why.to_string());
        assert_eq!(
            got,
            [
                halted(&unapproved, "not approved"),
                halted(&edited, "changed"),
                halted(&broken, "does not load"),
            ]
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// A run folder whose `run.db` records `p1-a-1` as cleaned when `cleaned`.
    fn run_folder(name: &str, cleaned: bool) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hm-needs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = Connection::open(dir.join("run.db")).unwrap();
        c.execute_batch("CREATE TABLE cleaned (thread_id TEXT PRIMARY KEY, at INTEGER NOT NULL);")
            .unwrap();
        if cleaned {
            c.execute(
                "INSERT INTO cleaned (thread_id, at) VALUES ('p1-a-1', 1)",
                [],
            )
            .unwrap();
        }
        dir
    }

    #[test]
    fn an_attempt_with_a_note_and_no_cleaned_record_is_a_cleanup_line() {
        let dir = run_folder("note", false);
        let c = db(("merged", None), ("merged", None), AUTO);
        c.execute(
            "UPDATE attempts SET clean_note = 'branch is checked out', run_dir = ?1",
            [dir.as_os_str().as_encoded_bytes()],
        )
        .unwrap();
        // The plan is finished, and the thread still waits.
        assert_eq!(
            of(&c, Standing::Served(plan())),
            one(Kind::Cleanup, "a", "p1-a-1: branch is checked out")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_note_whose_thread_is_recorded_as_cleaned_gives_no_line() {
        let dir = run_folder("cleaned", true);
        let c = db(("merged", None), ("merged", None), AUTO);
        c.execute(
            "UPDATE attempts SET clean_note = 'branch is checked out', run_dir = ?1",
            [dir.as_os_str().as_encoded_bytes()],
        )
        .unwrap();
        assert_eq!(of(&c, Standing::Served(plan())), vec![]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn kinds(
        c: &Connection,
        standing: Standing,
        order: &[&str],
    ) -> Vec<(Kind, String, Option<i64>)> {
        let order = order.iter().map(|k| k.to_string()).collect();
        collect(c, &[("p1".to_string(), standing, order)])
            .unwrap()
            .into_iter()
            .map(|l| (l.kind, l.key.unwrap_or_default(), l.attempt))
            .collect()
    }

    #[test]
    fn lines_follow_the_plan_task_order_and_cleanups_follow_attempts() {
        let dir = run_folder("order", false);
        let c = db(
            ("needs_person", Some("r")),
            ("needs_person", Some("r")),
            AUTO,
        );
        c.execute("DELETE FROM attempts", []).unwrap();
        for (k, n) in [("a", 2), ("b", 1), ("a", 1)] {
            c.execute(
                "INSERT INTO attempts (plan_id, key, number, thread_id, run_dir, start_commit,
                     task_text, config_text, publish_json, approval_id, outcome, clean_note,
                     created_at)
                 VALUES ('p1', ?1, ?2, ?3, ?4, 's', 't', ?5, '{}', 1, 'stalled', 'n', 0)",
                rusqlite::params![
                    k,
                    n,
                    format!("p1-{k}-{n}"),
                    dir.as_os_str().as_encoded_bytes(),
                    AUTO
                ],
            )
            .unwrap();
        }
        let y = plan::parse(plan_yaml_with_order(&["b", "a"]).as_bytes(), "t", 10).unwrap();
        let got = kinds(&c, Standing::Served(y), &["b", "a"]);
        let want = |k: &str, kind, n| (kind, k.to_string(), n);
        assert_eq!(
            got,
            [
                want("b", Kind::NeedsPerson, None),
                want("b", Kind::Cleanup, Some(1)),
                want("a", Kind::NeedsPerson, None),
                want("a", Kind::Cleanup, Some(1)),
                want("a", Kind::Cleanup, Some(2)),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn plan_yaml_with_order(keys: &[&str]) -> String {
        let task = |k: &str| {
            format!(
                "- key: {k}\n  title: t\n  why: w\n  change: [c]\n  limits: [l]\n  done_when: [d]\n  paths: [{k}]\n  needs: []\n"
            )
        };
        let body: String = keys.iter().map(|k| task(k)).collect();
        format!("version: 1\ntasks:\n{body}")
    }

    #[test]
    fn a_halted_plan_with_no_order_gives_halted_then_key_order() {
        let c = db(
            ("needs_person", Some("r")),
            ("needs_person", Some("r")),
            AUTO,
        );
        let got = kinds(&c, Standing::Halted("changed"), &[]);
        let want = |k: &str, kind| (kind, k.to_string(), None);
        assert_eq!(
            got,
            [
                want("", Kind::Halted),
                want("a", Kind::NeedsPerson),
                want("b", Kind::NeedsPerson),
            ]
        );
    }

    #[test]
    fn a_finished_plan_and_a_held_planned_task_give_no_line() {
        let c = db(("merged", None), ("cancelled", Some("r")), AUTO);
        assert_eq!(of(&c, Standing::Halted("changed")), vec![]);
        // `a` needs nothing, so it would start but for the hold.
        let mut c = db(("planned", None), ("planned", None), AUTO);
        work::set_held(&mut c, true).unwrap();
        assert!(work::is_held(&c).unwrap());
        assert_eq!(of(&c, Standing::Served(plan())), vec![]);
    }
}

//! `hm stats`: outcome figures per plan and task, read from the work database
//! and the run databases of its attempts. Reads only: no lock is taken, no
//! migration is run and no file is written by hm.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use crate::engine::Verdict;
use crate::model::Kind;
use crate::queue::{open_read_only, open_run_db};
use crate::{approval, work};

/// What one task shows. `None` is unknown.
#[derive(Debug, Clone)]
pub struct TaskStats {
    pub key: String,
    pub state: String,
    pub attempts: i64,
    pub approved: i64,
    pub stalled: i64,
    pub rounds: Option<i64>,
    pub blocking_rounds: Option<i64>,
    pub outside_blocking: Option<i64>,
    pub first_round: Option<bool>,
    pub approval_to_merge_secs: Option<i64>,
}

/// The figures of one plan, or of all of them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Figures {
    pub merged: i64,
    pub cancelled: i64,
    pub needs_person: i64,
    pub open_tasks: i64,
    pub attempts: i64,
    pub approved: i64,
    pub stalled: i64,
    pub open_attempts: i64,
    pub first_round_approved: i64,
    pub first_round_of: i64,
    pub rounds: i64,
    pub unknown_tasks: i64,
    pub blocking_rounds: i64,
    pub outside_blocking: i64,
    /// Action counts, most frequent first, then by name.
    pub actions: Vec<(String, i64)>,
}

#[derive(Debug, Clone)]
pub struct PlanStats {
    pub id: String,
    pub approved: bool,
    pub tasks: Vec<TaskStats>,
    pub figures: Figures,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub plans: Vec<PlanStats>,
    pub total: Figures,
    /// There was no work database.
    pub no_database: bool,
}

fn sorted_actions(counts: BTreeMap<String, i64>) -> Vec<(String, i64)> {
    let mut v: Vec<_> = counts.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

fn figures(tasks: &[&TaskStats], actions: BTreeMap<String, i64>) -> Figures {
    let mut f = Figures::default();
    for t in tasks {
        match t.state.as_str() {
            "merged" => f.merged += 1,
            "cancelled" => f.cancelled += 1,
            "needs_person" => f.needs_person += 1,
            _ => f.open_tasks += 1,
        }
        f.attempts += t.attempts;
        f.approved += t.approved;
        f.stalled += t.stalled;
        f.open_attempts += t.attempts - t.approved - t.stalled;
        if t.attempts > 0 {
            f.first_round_of += 1;
            if t.first_round == Some(true) {
                f.first_round_approved += 1;
            }
        }
        match (t.rounds, t.blocking_rounds, t.outside_blocking) {
            (Some(r), Some(b), Some(o)) => {
                f.rounds += r;
                f.blocking_rounds += b;
                f.outside_blocking += o;
            }
            _ => f.unknown_tasks += 1,
        }
    }
    f.actions = sorted_actions(actions);
    f
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
        [table, column],
        |r| r.get(0),
    )?)
}

/// The tables and columns the figures are read from. `tasks.merged_at` is
/// the only optional one; it is not listed.
const REQUIRED: &[(&str, &[&str])] = &[
    ("tasks", &["plan_id", "key", "state"]),
    (
        "attempts",
        &[
            "id",
            "plan_id",
            "key",
            "thread_id",
            "run_dir",
            "outcome",
            "approval_id",
        ],
    ),
    ("approvals", &["id", "plan_id", "approved_at"]),
    ("actions", &["plan_id", "action"]),
];

fn check_schema(conn: &Connection) -> Result<()> {
    for (table, columns) in REQUIRED {
        if !work::has_table(conn, table)? {
            bail!("work database lacks {table}");
        }
        for column in *columns {
            if !has_column(conn, table, column)? {
                bail!("work database lacks {table}.{column}");
            }
        }
    }
    Ok(())
}

fn plan_order(id: &str) -> (u64, String) {
    let n = id
        .strip_prefix('p')
        .and_then(|d| d.parse::<u64>().ok())
        .unwrap_or(u64::MAX);
    (n, id.to_string())
}

/// What a run database says of one thread: its rounds, the verdicts with a
/// blocking issue and the distinct blocking outside issues. `None` when it
/// cannot be read.
fn thread_figures(dir: &Path, thread: &str) -> Option<(i64, i64, BTreeSet<String>)> {
    let db = dir.join("run.db");
    if !db.is_file() {
        return None;
    }
    let conn = open_run_db(&db).ok()?;
    conn.execute_batch("BEGIN").ok()?;
    let round: i64 = conn
        .query_row("SELECT round FROM threads WHERE id = ?1", [thread], |r| {
            r.get(0)
        })
        .ok()?;
    let mut stmt = conn
        .prepare("SELECT body FROM messages WHERE thread_id = ?1 AND kind IN (?2, ?3) ORDER BY id")
        .ok()?;
    let bodies = stmt
        .query_map(
            params![thread, Kind::ReviewFeedback.as_str(), Kind::Notice.as_str()],
            |r| r.get::<_, String>(0),
        )
        .ok()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .ok()?;
    let mut blocking_rounds = 0;
    let mut outside = BTreeSet::new();
    for body in bodies {
        let Ok(v) = serde_json::from_str::<Verdict>(&body) else {
            continue;
        };
        if v.issues.iter().any(|i| i.severity == "blocking") {
            blocking_rounds += 1;
        }
        for i in &v.issues {
            if i.severity == "blocking" && i.is_outside() {
                outside.insert(i.id.clone());
            }
        }
    }
    Some((round, blocking_rounds, outside))
}

struct AttemptRow {
    thread: Option<String>,
    dir: Option<PathBuf>,
    outcome: Option<String>,
    approval_id: Option<i64>,
}

/// Everything for the plans wanted, read in one transaction.
fn read(conn: &Connection, only: Option<&str>) -> Result<Stats> {
    let mut ids: BTreeSet<String> = BTreeSet::new();
    let mut approvals: BTreeMap<i64, i64> = BTreeMap::new();
    let mut approved_plans: BTreeSet<String> = BTreeSet::new();
    let mut tasks: BTreeMap<String, Vec<(String, String, Option<i64>)>> = BTreeMap::new();
    check_schema(conn)?;
    // Only `tasks.merged_at` may be absent; it reads as NULL.
    let col = |table: &str, name: &str| -> Result<String> {
        Ok(if has_column(conn, table, name)? {
            name.to_string()
        } else {
            "NULL".to_string()
        })
    };
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT {}, {}, {}, {} FROM tasks ORDER BY 2",
            col("tasks", "plan_id")?,
            col("tasks", "key")?,
            col("tasks", "state")?,
            col("tasks", "merged_at")?
        ))?;
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })? {
            let (plan, key, state, at) = row?;
            if let Some(p) = &plan {
                ids.insert(p.clone());
            }
            let (Some(plan), Some(key)) = (plan, key) else {
                continue;
            };
            tasks.entry(plan).or_default().push((
                key,
                state.unwrap_or_else(|| "unknown".into()),
                at,
            ));
        }
    }
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT {}, {}, {} FROM approvals",
            col("approvals", "id")?,
            col("approvals", "plan_id")?,
            col("approvals", "approved_at")?
        ))?;
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, Option<i64>>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<i64>>(2)?,
            ))
        })? {
            let (id, Some(plan), at) = row? else {
                continue;
            };
            ids.insert(plan.clone());
            approved_plans.insert(plan);
            if let (Some(id), Some(at)) = (id, at) {
                approvals.insert(id, at);
            }
        }
    }
    let mut actions: Vec<(Option<String>, String)> = Vec::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT {}, {} FROM actions",
            col("actions", "plan_id")?,
            col("actions", "action")?
        ))?;
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
            ))
        })? {
            let (plan, action) = row?;
            if let Some(p) = &plan {
                ids.insert(p.clone());
            }
            if let Some(action) = action {
                actions.push((plan, action));
            }
        }
    }
    let mut attempts: BTreeMap<(String, String), Vec<AttemptRow>> = BTreeMap::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT {}, {}, {}, {}, {}, {} FROM attempts ORDER BY {}",
            col("attempts", "plan_id")?,
            col("attempts", "key")?,
            col("attempts", "thread_id")?,
            col("attempts", "run_dir")?,
            col("attempts", "outcome")?,
            col("attempts", "approval_id")?,
            "id",
        ))?;
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
                AttemptRow {
                    thread: r.get::<_, Option<String>>(2)?,
                    dir: r
                        .get::<_, Option<Vec<u8>>>(3)?
                        .map(|b| PathBuf::from(OsString::from_vec(b))),
                    outcome: r.get(4)?,
                    approval_id: r.get(5)?,
                },
            ))
        })? {
            let (Some(plan), Some(key), a) = row? else {
                continue;
            };
            attempts.entry((plan, key)).or_default().push(a);
        }
    }

    let wanted: Vec<String> = match only {
        Some(id) => {
            if !ids.contains(id) {
                bail!("plan {id} has no rows in the work database");
            }
            vec![id.to_string()]
        }
        None => {
            let mut v: Vec<String> = ids.into_iter().collect();
            v.sort_by_key(|i| plan_order(i));
            v
        }
    };

    let mut out = Stats::default();
    for id in &wanted {
        let mut lines = Vec::new();
        for (key, state, merged_at) in tasks.get(id).map(Vec::as_slice).unwrap_or_default() {
            let rows = attempts
                .get(&(id.clone(), key.clone()))
                .map(Vec::as_slice)
                .unwrap_or_default();
            let approved = rows
                .iter()
                .filter(|a| a.outcome.as_deref() == Some("approved"))
                .count() as i64;
            let stalled = rows
                .iter()
                .filter(|a| a.outcome.as_deref() == Some("stalled"))
                .count() as i64;
            let per_thread: Option<Vec<(i64, i64, BTreeSet<String>)>> = rows
                .iter()
                .map(|a| thread_figures(a.dir.as_deref()?, a.thread.as_deref()?))
                .collect();
            let sum = |f: fn(&(i64, i64, BTreeSet<String>)) -> i64| {
                per_thread.as_ref().map(|v| v.iter().map(f).sum::<i64>())
            };
            let rounds = sum(|t| t.0);
            // The same outside issue named by several attempts counts once.
            let outside_blocking = per_thread.as_ref().map(|v| {
                v.iter()
                    .flat_map(|t| t.2.iter())
                    .collect::<BTreeSet<_>>()
                    .len() as i64
            });
            let first_round = rounds.map(|r| rows.len() == 1 && approved == 1 && r == 1);
            let approval_at = rows
                .iter()
                .rev()
                .find(|a| a.outcome.as_deref() == Some("approved"))
                .and_then(|a| a.approval_id)
                .and_then(|i| approvals.get(&i).copied());
            lines.push(TaskStats {
                key: key.clone(),
                state: state.clone(),
                attempts: rows.len() as i64,
                approved,
                stalled,
                rounds,
                blocking_rounds: sum(|t| t.1),
                outside_blocking,
                first_round,
                approval_to_merge_secs: merged_at.zip(approval_at).map(|(m, a)| m - a),
            });
        }
        let mut counts = BTreeMap::new();
        for (plan, action) in &actions {
            if plan.as_deref() == Some(id) {
                *counts.entry(action.clone()).or_insert(0) += 1;
            }
        }
        let refs: Vec<&TaskStats> = lines.iter().collect();
        let f = figures(&refs, counts);
        out.plans.push(PlanStats {
            id: id.clone(),
            approved: approved_plans.contains(id),
            tasks: lines,
            figures: f,
        });
    }
    let mut counts = BTreeMap::new();
    for (plan, action) in &actions {
        if only.is_none() || plan.as_deref() == only {
            *counts.entry(action.clone()).or_insert(0) += 1;
        }
    }
    let all: Vec<&TaskStats> = out.plans.iter().flat_map(|p| p.tasks.iter()).collect();
    out.total = figures(&all, counts);
    Ok(out)
}

/// The figures for the repository, or for one plan. Reads only.
pub fn gather(repo: &Path, plan: Option<&str>) -> Result<Stats> {
    let db = approval::db_path(repo)?;
    if !db.exists() {
        return Ok(Stats {
            no_database: true,
            ..Stats::default()
        });
    }
    let conn = open_read_only(&db)?;
    conn.execute_batch("BEGIN")?;
    let stats = read(&conn, plan);
    drop(conn);
    stats
}

fn figures_json(f: &Figures) -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    m.insert(
        "tasks".into(),
        json!({"merged": f.merged, "cancelled": f.cancelled,
               "needs_person": f.needs_person, "open": f.open_tasks}),
    );
    m.insert(
        "attempts".into(),
        json!({"total": f.attempts, "approved": f.approved,
               "stalled": f.stalled, "open": f.open_attempts}),
    );
    m.insert(
        "first_round".into(),
        json!({"approved": f.first_round_approved, "of": f.first_round_of}),
    );
    m.insert(
        "rounds".into(),
        json!({"total": f.rounds, "unknown_tasks": f.unknown_tasks}),
    );
    m.insert("blocking_rounds".into(), json!(f.blocking_rounds));
    m.insert("outside_blocking".into(), json!(f.outside_blocking));
    let actions: serde_json::Map<String, Value> = f
        .actions
        .iter()
        .map(|(k, n)| (k.clone(), json!(n)))
        .collect();
    m.insert("actions".into(), Value::Object(actions));
    m
}

pub fn to_json(s: &Stats) -> Value {
    let plans: Vec<Value> = s
        .plans
        .iter()
        .map(|p| {
            let mut m = serde_json::Map::new();
            m.insert("id".into(), json!(p.id));
            m.insert("approved".into(), json!(p.approved));
            m.extend(figures_json(&p.figures));
            let lines: Vec<Value> = p
                .tasks
                .iter()
                .map(|t| {
                    json!({"key": t.key, "state": t.state, "attempts": t.attempts,
                           "approved": t.approved, "stalled": t.stalled,
                           "rounds": t.rounds, "blocking_rounds": t.blocking_rounds,
                           "outside_blocking": t.outside_blocking,
                           "first_round": t.first_round,
                           "approval_to_merge_secs": t.approval_to_merge_secs})
                })
                .collect();
            m.insert("task_lines".into(), Value::Array(lines));
            Value::Object(m)
        })
        .collect();
    json!({"version": 1, "plans": plans, "total": figures_json(&s.total)})
}

fn unknown<T: ToString>(v: Option<T>) -> String {
    v.map_or("unknown".to_string(), |v| v.to_string())
}

fn block(out: &mut String, f: &Figures) {
    let _ = writeln!(
        out,
        "  tasks: {} merged, {} cancelled, {} needs a person, {} open",
        f.merged, f.cancelled, f.needs_person, f.open_tasks
    );
    let _ = writeln!(
        out,
        "  attempts: {} ({} approved, {} stalled, {} open); first round: {} of {}",
        f.attempts,
        f.approved,
        f.stalled,
        f.open_attempts,
        f.first_round_approved,
        f.first_round_of
    );
    let _ = writeln!(
        out,
        "  review rounds: {} ({} tasks unknown); with a blocking issue: {}; blocking findings outside the task: {}",
        f.rounds, f.unknown_tasks, f.blocking_rounds, f.outside_blocking
    );
    let actions = if f.actions.is_empty() {
        "none".to_string()
    } else {
        f.actions
            .iter()
            .map(|(k, n)| format!("{k} {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let _ = writeln!(out, "  actions: {actions}");
}

pub fn to_text(s: &Stats) -> String {
    if s.no_database {
        return "no work database\n".to_string();
    }
    let mut out = String::new();
    for p in &s.plans {
        let _ = writeln!(
            out,
            "plan {}  {}",
            p.id,
            if p.approved {
                "approved"
            } else {
                "not approved"
            }
        );
        block(&mut out, &p.figures);
        if !p.tasks.is_empty() {
            let mut rows = vec![[
                "task".to_string(),
                "state".into(),
                "attempts (approved, stalled)".into(),
                "first round".into(),
                "rounds".into(),
                "blocking".into(),
                "outside".into(),
                "approval to merge".into(),
            ]];
            for t in &p.tasks {
                rows.push([
                    t.key.clone(),
                    t.state.clone(),
                    format!("{} ({}, {})", t.attempts, t.approved, t.stalled),
                    match t.first_round {
                        Some(true) => "yes".into(),
                        Some(false) => "no".into(),
                        None => "unknown".into(),
                    },
                    unknown(t.rounds),
                    unknown(t.blocking_rounds),
                    unknown(t.outside_blocking),
                    t.approval_to_merge_secs.map_or("unknown".to_string(), |s| {
                        format!("{:.1} h", s as f64 / 3600.0)
                    }),
                ]);
            }
            let widths: Vec<usize> = (0..7)
                .map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0))
                .collect();
            for r in &rows {
                let mut line = String::from(" ");
                for (c, cell) in r.iter().enumerate() {
                    line.push(' ');
                    if c < 7 {
                        let _ = write!(line, "{cell:<w$} ", w = widths[c]);
                    } else {
                        line.push_str(cell);
                    }
                }
                let _ = writeln!(out, "{}", line.trim_end());
            }
        }
        out.push('\n');
    }
    out.push_str("total\n");
    block(&mut out, &s.total);
    out
}

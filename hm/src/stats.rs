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
use crate::{acceptance, approval, plan as plans, work};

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
    pub usage: Usage,
    pub attempts_recorded: i64,
}

/// A sum that may be absent (no value) or past what can be added.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Fig<T> {
    #[default]
    Absent,
    Val(T),
    Overflow,
}

impl<T: Copy + serde::Serialize> Fig<T> {
    fn json(self) -> Value {
        match self {
            Fig::Val(v) => json!(v),
            _ => Value::Null,
        }
    }
}

fn sum_int(vals: impl Iterator<Item = Option<i64>>) -> Fig<i64> {
    let mut acc = Fig::Absent;
    for v in vals.flatten() {
        acc = match acc {
            Fig::Absent => Fig::Val(v),
            Fig::Val(a) => a.checked_add(v).map_or(Fig::Overflow, Fig::Val),
            Fig::Overflow => Fig::Overflow,
        };
    }
    acc
}

fn add_cost(acc: Fig<f64>, v: f64) -> Fig<f64> {
    let s = match acc {
        Fig::Absent => v,
        Fig::Val(a) => a + v,
        Fig::Overflow => return Fig::Overflow,
    };
    if s.is_finite() {
        Fig::Val(s)
    } else {
        Fig::Overflow
    }
}

/// One row of the `usage` table, as far as stats reads it.
#[derive(Debug, Clone)]
struct UsageRow {
    role: String,
    plan: Option<String>,
    key: Option<String>,
    attempt: Option<i64>,
    /// input, cache read, cache write, 5m, 1h, output, reasoning.
    n: [Option<i64>; 7],
    cost: Option<f64>,
}

/// The sum of some usage rows.
#[derive(Debug, Clone, Default)]
pub struct Usage {
    pub rows: i64,
    pub input: Fig<i64>,
    pub cache_read: Fig<i64>,
    pub cache_write: Fig<i64>,
    pub cache_write_5m: Fig<i64>,
    pub cache_write_1h: Fig<i64>,
    pub output: Fig<i64>,
    pub reasoning: Fig<i64>,
    pub cost: Fig<f64>,
    pub cost_rows: i64,
}

impl Usage {
    fn of<'a>(rows: impl Iterator<Item = &'a UsageRow>) -> Usage {
        let rows: Vec<&UsageRow> = rows.collect();
        let col = |i: usize| sum_int(rows.iter().map(|r| r.n[i]));
        let mut cost = Fig::Absent;
        for c in rows.iter().filter_map(|r| r.cost) {
            cost = add_cost(cost, c);
        }
        Usage {
            rows: rows.len() as i64,
            input: col(0),
            cache_read: col(1),
            cache_write: col(2),
            cache_write_5m: col(3),
            cache_write_1h: col(4),
            output: col(5),
            reasoning: col(6),
            cost,
            cost_rows: rows.iter().filter(|r| r.cost.is_some()).count() as i64,
        }
    }

    /// input + cache read + cache write + output, null counting as 0.
    pub fn tokens(&self) -> Fig<i64> {
        let mut t = 0i64;
        for f in [self.input, self.cache_read, self.cache_write, self.output] {
            match f {
                Fig::Overflow => return Fig::Overflow,
                Fig::Val(v) => match t.checked_add(v) {
                    Some(x) => t = x,
                    None => return Fig::Overflow,
                },
                Fig::Absent => {}
            }
        }
        Fig::Val(t)
    }

    fn tokens_reported(&self) -> bool {
        [self.input, self.cache_read, self.cache_write, self.output]
            .iter()
            .any(|f| *f != Fig::Absent)
    }
}

const ROLES: [&str; 5] = [
    "builder",
    "reviewer",
    "planner",
    "plan_reviewer",
    "acceptance_reviewer",
];
const BUCKETS: [&str; 5] = [
    "merged",
    "did_not_merge",
    "open",
    "planning_approved",
    "planning_unapproved",
];

/// Usage of a plan, or of all rows: whole, by role, and by where it went.
#[derive(Debug, Clone, Default)]
pub struct Spend {
    pub usage: Usage,
    pub attempts_recorded: i64,
    pub roles: Vec<(&'static str, Usage)>,
    pub spent: Vec<(&'static str, Usage)>,
}

impl Spend {
    /// `(share_tokens, share_cost)` of role `i`.
    fn share(&self, i: usize) -> (Fig<f64>, Fig<f64>) {
        let u = &self.roles[i].1;
        let mut den_t = Fig::Val(0i64);
        let mut den_c: Fig<f64> = Fig::Absent;
        for (_, r) in &self.roles {
            den_t = match (den_t, r.tokens()) {
                (Fig::Val(a), Fig::Val(b)) => a.checked_add(b).map_or(Fig::Overflow, Fig::Val),
                _ => Fig::Overflow,
            };
            den_c = match r.cost {
                Fig::Absent => den_c,
                Fig::Overflow => Fig::Overflow,
                Fig::Val(c) => add_cost(den_c, c),
            };
        }
        let tokens = match (u.tokens(), den_t) {
            (Fig::Val(_), _) if !u.tokens_reported() => Fig::Absent,
            (Fig::Overflow, _) | (_, Fig::Overflow) => Fig::Overflow,
            (Fig::Val(_), Fig::Val(0)) => Fig::Absent,
            (Fig::Val(t), Fig::Val(d)) => Fig::Val(t as f64 / d as f64),
            _ => Fig::Absent,
        };
        let cost = match (u.cost, den_c) {
            (Fig::Absent, _) => Fig::Absent,
            (Fig::Overflow, _) | (_, Fig::Overflow) => Fig::Overflow,
            (Fig::Val(_), Fig::Val(0.0)) => Fig::Absent,
            (Fig::Val(c), Fig::Val(d)) => Fig::Val(c / d),
            _ => Fig::Absent,
        };
        (tokens, cost)
    }
}

/// What the work database says about where a row's spending went.
struct Owners<'a> {
    approved_plans: &'a BTreeSet<String>,
    states: BTreeMap<(&'a str, &'a str), &'a str>,
    outcomes: BTreeMap<(&'a str, &'a str, i64), Option<&'a str>>,
}

impl Owners<'_> {
    /// The index in `BUCKETS`, or none.
    fn bucket(&self, r: &UsageRow) -> Option<usize> {
        if matches!(
            r.role.as_str(),
            "planner" | "plan_reviewer" | "acceptance_reviewer"
        ) {
            return match &r.plan {
                Some(p) if self.approved_plans.contains(p) => Some(3),
                Some(_) => Some(4),
                None if r.role == "planner" => Some(4),
                None => None,
            };
        }
        let (Some(p), Some(k)) = (r.plan.as_deref(), r.key.as_deref()) else {
            return Some(2);
        };
        let state = self.states.get(&(p, k)).copied();
        if state == Some("cancelled") {
            return Some(1);
        }
        let outcome = r
            .attempt
            .and_then(|n| self.outcomes.get(&(p, k, n)).copied().flatten());
        Some(match (outcome, state) {
            (Some("stalled"), _) => 1,
            (Some("approved"), Some("merged")) => 0,
            _ => 2,
        })
    }
}

fn spend(rows: &[&UsageRow], attempts_recorded: i64, owners: &Owners) -> Spend {
    let mut spent = Vec::new();
    for (i, name) in BUCKETS.iter().enumerate() {
        let u = Usage::of(rows.iter().copied().filter(|r| owners.bucket(r) == Some(i)));
        spent.push((*name, u));
    }
    Spend {
        usage: Usage::of(rows.iter().copied()),
        attempts_recorded,
        roles: ROLES
            .iter()
            .map(|n| (*n, Usage::of(rows.iter().copied().filter(|r| r.role == *n))))
            .collect(),
        spent,
    }
}

fn read_usage(conn: &Connection) -> Result<Vec<UsageRow>> {
    if !work::has_table(conn, "usage")? {
        return Ok(Vec::new());
    }
    for column in [
        "role",
        "plan_id",
        "task_key",
        "attempt",
        "input_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
        "cache_write_5m_tokens",
        "cache_write_1h_tokens",
        "output_tokens",
        "reasoning_tokens",
        "cost_usd",
    ] {
        if !has_column(conn, "usage", column)? {
            bail!("work database lacks usage.{column}");
        }
    }
    let mut stmt = conn.prepare(
        "SELECT role, plan_id, task_key, attempt, input_tokens, cache_read_tokens,
                cache_write_tokens, cache_write_5m_tokens, cache_write_1h_tokens,
                output_tokens, reasoning_tokens, cost_usd FROM usage ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        let mut n = [None; 7];
        for (i, slot) in n.iter_mut().enumerate() {
            *slot = r.get::<_, Option<i64>>(4 + i)?;
        }
        Ok(UsageRow {
            role: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
            plan: r.get(1)?,
            key: r.get(2)?,
            attempt: r.get(3)?,
            n,
            cost: r.get(11)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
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

/// What the latest acceptance record of a plan, or of all plans, shows.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Accept {
    /// Plans with a readable record.
    pub results: i64,
    /// The record of this plan has no done review.
    pub review_missing: bool,
    pub met: i64,
    pub partly: i64,
    pub missing: i64,
}

impl Accept {
    /// Reads `acceptance.json` of the stored plan folder directly, so a record
    /// counts also while the lock is held. Reads only.
    fn of(repo: &Path, id: &str) -> Accept {
        let rec = plans::stored_dir(repo, id)
            .ok()
            .and_then(|d| acceptance::read_record(&d).ok().flatten());
        let Some(rec) = rec else {
            return Accept::default();
        };
        let mut a = Accept {
            results: 1,
            ..Accept::default()
        };
        match &rec.review {
            acceptance::ReviewResult::Done { parts, .. } => {
                for p in parts {
                    match p.verdict {
                        acceptance::Verdict::Met => a.met += 1,
                        acceptance::Verdict::Partly => a.partly += 1,
                        acceptance::Verdict::Missing => a.missing += 1,
                    }
                }
            }
            acceptance::ReviewResult::DidNotRun { .. } => a.review_missing = true,
        }
        a
    }

    fn json(&self) -> Value {
        json!({"results": self.results, "met": self.met,
               "partly": self.partly, "missing": self.missing})
    }
}

#[derive(Debug, Clone)]
pub struct PlanStats {
    pub accept: Accept,
    pub id: String,
    pub approved: bool,
    pub tasks: Vec<TaskStats>,
    pub figures: Figures,
    pub spend: Spend,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub plans: Vec<PlanStats>,
    pub total: Figures,
    pub total_accept: Accept,
    pub total_spend: Spend,
    /// Rows with no plan; none with `--plan`.
    pub unattributed: Option<Usage>,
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
    number: Option<i64>,
    thread: Option<String>,
    dir: Option<PathBuf>,
    outcome: Option<String>,
    approval_id: Option<i64>,
}

/// Everything for the plans wanted, read in one transaction.
fn read(conn: &Connection, repo: &Path, only: Option<&str>) -> Result<Stats> {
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
            "SELECT {}, {}, {}, {}, {}, {}, {} FROM attempts ORDER BY {}",
            col("attempts", "plan_id")?,
            col("attempts", "key")?,
            col("attempts", "number")?,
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
                    number: r.get(2)?,
                    thread: r.get::<_, Option<String>>(3)?,
                    dir: r
                        .get::<_, Option<Vec<u8>>>(4)?
                        .map(|b| PathBuf::from(OsString::from_vec(b))),
                    outcome: r.get(5)?,
                    approval_id: r.get(6)?,
                },
            ))
        })? {
            let (Some(plan), Some(key), a) = row? else {
                continue;
            };
            attempts.entry((plan, key)).or_default().push(a);
        }
    }

    let usage_rows = read_usage(conn)?;
    let wanted: Vec<String> = match only {
        Some(id) => {
            if ids.contains(id) {
                vec![id.to_string()]
            } else if usage_rows.iter().any(|r| r.plan.as_deref() == Some(id)) {
                // A plan only in usage rows: no plan block, only the total.
                Vec::new()
            } else {
                bail!("plan {id} has no rows in the work database");
            }
        }
        None => {
            let mut v: Vec<String> = ids.into_iter().collect();
            v.sort_by_key(|i| plan_order(i));
            v
        }
    };

    let mut owners = Owners {
        approved_plans: &approved_plans,
        states: BTreeMap::new(),
        outcomes: BTreeMap::new(),
    };
    for (plan, list) in &tasks {
        for (key, state, _) in list {
            owners.states.insert((plan, key), state);
        }
    }
    for ((plan, key), list) in &attempts {
        for a in list {
            if let Some(n) = a.number {
                owners.outcomes.insert((plan, key, n), a.outcome.as_deref());
            }
        }
    }
    let recorded: BTreeSet<(&str, &str, i64)> = usage_rows
        .iter()
        .filter_map(|r| Some((r.plan.as_deref()?, r.key.as_deref()?, r.attempt?)))
        .collect();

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
                usage: Usage::of(
                    usage_rows
                        .iter()
                        .filter(|r| r.plan.as_deref() == Some(id) && r.key.as_deref() == Some(key)),
                ),
                attempts_recorded: rows
                    .iter()
                    .filter_map(|a| a.number)
                    .filter(|n| recorded.contains(&(id.as_str(), key.as_str(), *n)))
                    .count() as i64,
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
        let plan_rows: Vec<&UsageRow> = usage_rows
            .iter()
            .filter(|r| r.plan.as_deref() == Some(id))
            .collect();
        let rec = lines.iter().map(|t| t.attempts_recorded).sum();
        out.plans.push(PlanStats {
            accept: Accept::of(repo, id),
            id: id.clone(),
            approved: approved_plans.contains(id),
            tasks: lines,
            figures: f,
            spend: spend(&plan_rows, rec, &owners),
        });
    }
    let total_rows: Vec<&UsageRow> = usage_rows
        .iter()
        .filter(|r| only.is_none() || r.plan.as_deref() == only)
        .collect();
    out.total_spend = spend(
        &total_rows,
        out.plans.iter().map(|p| p.spend.attempts_recorded).sum(),
        &owners,
    );
    out.unattributed = match only {
        None => Some(Usage::of(usage_rows.iter().filter(|r| r.plan.is_none()))),
        Some(_) => None,
    };
    let mut counts = BTreeMap::new();
    for (plan, action) in &actions {
        if only.is_none() || plan.as_deref() == only {
            *counts.entry(action.clone()).or_insert(0) += 1;
        }
    }
    let all: Vec<&TaskStats> = out.plans.iter().flat_map(|p| p.tasks.iter()).collect();
    out.total = figures(&all, counts);
    for p in &out.plans {
        let t = &mut out.total_accept;
        t.results += p.accept.results;
        t.met += p.accept.met;
        t.partly += p.accept.partly;
        t.missing += p.accept.missing;
    }
    Ok(out)
}

/// The figures for the repository, or for one plan. Reads only.
pub fn gather(repo: &Path, plan: Option<&str>) -> Result<Stats> {
    let db = approval::db_path(repo)?;
    if !db.exists() {
        let none = Spend {
            roles: ROLES.iter().map(|n| (*n, Usage::default())).collect(),
            spent: BUCKETS.iter().map(|n| (*n, Usage::default())).collect(),
            ..Spend::default()
        };
        return Ok(Stats {
            no_database: true,
            total_spend: none,
            unattributed: plan.is_none().then(Usage::default),
            ..Stats::default()
        });
    }
    let conn = open_read_only(&db)?;
    conn.execute_batch("BEGIN")?;
    let stats = read(&conn, repo, plan);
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

fn usage_json(u: &Usage) -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    m.insert("rows".into(), json!(u.rows));
    m.insert("input".into(), u.input.json());
    m.insert("cache_read".into(), u.cache_read.json());
    m.insert("cache_write".into(), u.cache_write.json());
    m.insert("cache_write_5m".into(), u.cache_write_5m.json());
    m.insert("cache_write_1h".into(), u.cache_write_1h.json());
    m.insert("output".into(), u.output.json());
    m.insert("reasoning".into(), u.reasoning.json());
    m.insert("tokens".into(), u.tokens().json());
    m.insert("cost_usd".into(), u.cost.json());
    m.insert("cost_rows".into(), json!(u.cost_rows));
    m
}

fn spend_json(s: &Spend) -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    m.insert("usage".into(), Value::Object(usage_json(&s.usage)));
    m.insert("attempts_recorded".into(), json!(s.attempts_recorded));
    let mut roles = serde_json::Map::new();
    for (i, (name, u)) in s.roles.iter().enumerate() {
        let (t, c) = s.share(i);
        let mut o = usage_json(u);
        o.insert("share_tokens".into(), t.json());
        o.insert("share_cost".into(), c.json());
        roles.insert((*name).into(), Value::Object(o));
    }
    m.insert("roles".into(), Value::Object(roles));
    let spent: serde_json::Map<String, Value> = s
        .spent
        .iter()
        .map(|(n, u)| ((*n).to_string(), Value::Object(usage_json(u))))
        .collect();
    m.insert("spent".into(), Value::Object(spent));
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
            m.insert("acceptance".into(), p.accept.json());
            m.extend(spend_json(&p.spend));
            let lines: Vec<Value> = p
                .tasks
                .iter()
                .map(|t| {
                    json!({"key": t.key, "state": t.state, "attempts": t.attempts,
                           "approved": t.approved, "stalled": t.stalled,
                           "rounds": t.rounds, "blocking_rounds": t.blocking_rounds,
                           "outside_blocking": t.outside_blocking,
                           "first_round": t.first_round,
                           "approval_to_merge_secs": t.approval_to_merge_secs,
                           "usage": usage_json(&t.usage),
                           "attempts_recorded": t.attempts_recorded})
                })
                .collect();
            m.insert("task_lines".into(), Value::Array(lines));
            Value::Object(m)
        })
        .collect();
    let mut total = figures_json(&s.total);
    total.insert("acceptance".into(), s.total_accept.json());
    total.extend(spend_json(&s.total_spend));
    json!({"version": 1, "plans": plans, "total": total,
           "unattributed": s.unattributed.as_ref().map(|u| Value::Object(usage_json(u)))})
}

fn fig_text(f: Fig<i64>) -> String {
    match f {
        Fig::Val(v) => v.to_string(),
        Fig::Overflow => "overflow".into(),
        Fig::Absent => "-".into(),
    }
}

fn dollars(u: &Usage) -> String {
    if u.rows == 0 {
        return "not recorded".into();
    }
    let partial = if u.cost_rows < u.rows {
        format!(" (partial: {} of {} rows)", u.cost_rows, u.rows)
    } else {
        String::new()
    };
    match u.cost {
        Fig::Overflow => format!("overflow{partial}"),
        Fig::Absent => "no dollar figure".into(),
        Fig::Val(c) => format!("${c:.2}{partial}"),
    }
}

fn usage_cells(u: &Usage) -> Vec<String> {
    vec![
        fig_text(u.input),
        fig_text(u.cache_read),
        fig_text(u.cache_write),
        fig_text(u.cache_write_5m),
        fig_text(u.cache_write_1h),
        fig_text(u.output),
        fig_text(u.reasoning),
        dollars(u),
    ]
}

fn usage_line(u: &Usage) -> String {
    if u.rows == 0 {
        return "not recorded".into();
    }
    format!(
        "in {}, cache read {}, cache write {} (5 m {}, 1 h {}), out {}, reasoning {}, tokens {}, dollars {}",
        fig_text(u.input),
        fig_text(u.cache_read),
        fig_text(u.cache_write),
        fig_text(u.cache_write_5m),
        fig_text(u.cache_write_1h),
        fig_text(u.output),
        fig_text(u.reasoning),
        fig_text(u.tokens()),
        dollars(u)
    )
}

fn recorded_note(recorded: i64, attempts: i64) -> String {
    if recorded < attempts {
        format!(" ({recorded} of {attempts} attempts recorded)")
    } else {
        String::new()
    }
}

fn pct(f: Fig<f64>) -> String {
    match f {
        Fig::Val(v) => format!("{:.1}%", v * 100.0),
        Fig::Overflow => "overflow".into(),
        Fig::Absent => "n/a".into(),
    }
}

fn spend_block(out: &mut String, s: &Spend, attempts: i64) {
    let _ = writeln!(
        out,
        "  usage: {}{}",
        usage_line(&s.usage),
        recorded_note(s.attempts_recorded, attempts)
    );
    let _ = writeln!(
        out,
        "  token totals and shares cover only the figures that were reported; an attempt counts as recorded with one row"
    );
    for (i, (name, u)) in s.roles.iter().enumerate() {
        let (t, c) = s.share(i);
        let _ = writeln!(
            out,
            "  role {name}: {}; share of tokens {}, share of reported dollars {}",
            usage_line(u),
            pct(t),
            pct(c)
        );
    }
    for (name, u) in &s.spent {
        let _ = writeln!(out, "  spent {name}: {}", usage_line(u));
    }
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
        if p.accept.results > 0 {
            if p.accept.review_missing {
                out.push_str("  acceptance: review did not run\n");
            } else {
                let _ = writeln!(
                    out,
                    "  acceptance: {} met, {} partly, {} missing",
                    p.accept.met, p.accept.partly, p.accept.missing
                );
            }
        }
        spend_block(&mut out, &p.spend, p.figures.attempts);
        if !p.tasks.is_empty() {
            let head: Vec<String> = [
                "task",
                "state",
                "attempts (approved, stalled)",
                "first round",
                "rounds",
                "blocking",
                "outside",
                "approval to merge",
                "in",
                "cache read",
                "cache write",
                "of which 5 m",
                "of which 1 h",
                "out",
                "reasoning",
                "dollars",
            ]
            .map(String::from)
            .to_vec();
            let mut rows = vec![head];
            for t in &p.tasks {
                let mut row = vec![
                    format!(
                        "{}{}",
                        t.key,
                        recorded_note(t.attempts_recorded, t.attempts)
                    ),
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
                ];
                row.extend(usage_cells(&t.usage));
                rows.push(row);
            }
            let last = rows[0].len() - 1;
            let widths: Vec<usize> = (0..=last)
                .map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0))
                .collect();
            for r in &rows {
                let mut line = String::from(" ");
                for (c, cell) in r.iter().enumerate() {
                    line.push(' ');
                    if c < last {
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
    let a = &s.total_accept;
    if a.results > 0 {
        let _ = writeln!(
            out,
            "  acceptance: {} plans with a result, {} met, {} partly, {} missing",
            a.results, a.met, a.partly, a.missing
        );
    }
    spend_block(&mut out, &s.total_spend, s.total.attempts);
    if let Some(u) = s.unattributed.as_ref().filter(|u| u.rows > 0) {
        out.push_str("\nunattributed\n");
        let _ = writeln!(out, "  {}", usage_line(u));
    }
    out
}

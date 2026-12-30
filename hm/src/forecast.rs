//! How each task of a plan will start, simulated with `work::next_ready`.
//!
//! The simulation calls the function the supervisor uses and copies none of
//! its rules. Every task starts `planned`; a pass starts tasks while
//! `next_ready` names one; when tasks remain, every open pull request is
//! merged and the next pass begins.

use serde_json::{Value, json};

use crate::plan::Plan;
use crate::work::{self, Holder, TaskRow};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Starts {
    AtOnce,
    Stacks,
    AfterMerge,
    Unknown,
}

impl Starts {
    pub fn name(self) -> &'static str {
        match self {
            Starts::AtOnce => "at_once",
            Starts::Stacks => "stacks",
            Starts::AfterMerge => "after_merge",
            Starts::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskForecast {
    pub key: String,
    pub text: String,
    pub starts: Starts,
    pub on: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forecast {
    pub tasks: Vec<TaskForecast>,
    pub summary: String,
    pub note: &'static str,
    pub at_once: usize,
    pub stack: usize,
    pub after_merge: usize,
    pub max_merges: usize,
    pub most_at_once: usize,
    pub shared_paths_only: usize,
}

const NOTE: &str = "a forecast from this plan alone: unmerged work of other plans, and files a builder changes outside its declared paths, can add waits; a stack also depends on checks of the open pull request made when the task starts";

impl Forecast {
    pub fn task(&self, key: &str) -> Option<&TaskForecast> {
        self.tasks.iter().find(|t| t.key == key)
    }

    /// The members `hm plan preview` adds to a task.
    pub fn task_json(t: &TaskForecast) -> Value {
        json!({"text": t.text, "starts": t.starts.name(), "on": t.on})
    }

    /// The top-level member of `hm plan preview`.
    pub fn json(&self) -> Value {
        json!({
            "summary": self.summary, "note": self.note, "at_once": self.at_once,
            "stack": self.stack, "after_merge": self.after_merge,
            "max_merges": self.max_merges, "most_at_once": self.most_at_once,
            "shared_paths_only": self.shared_paths_only,
        })
    }
}

/// What the simulation knows of a task.
struct Sim {
    state: &'static str,
    parent: Option<String>,
    pass: usize,
    /// The blockers collected at the last merge step.
    blockers: Vec<String>,
    started: bool,
}

pub fn forecast(plan_id: &str, plan: &Plan, stack: bool) -> Forecast {
    let mut sim: Vec<Sim> = plan
        .tasks
        .iter()
        .map(|_| Sim {
            state: "planned",
            parent: None,
            pass: 0,
            blockers: Vec::new(),
            started: false,
        })
        .collect();
    let rows = |sim: &[Sim]| -> Vec<TaskRow> {
        plan.tasks
            .iter()
            .zip(sim)
            .map(|(t, s)| TaskRow {
                key: t.key.clone(),
                state: s.state.to_string(),
                reason: None,
                merge_commit: None,
            })
            .collect()
    };
    // In key order, as the supervisor reads its holders.
    let holders = |sim: &[Sim]| -> Vec<Holder> {
        let mut h: Vec<Holder> = plan
            .tasks
            .iter()
            .zip(sim)
            .filter(|(_, s)| s.state == "pr_open")
            .map(|(t, s)| Holder {
                plan_id: plan_id.to_string(),
                key: t.key.clone(),
                parent: s.parent.clone(),
                paths: t.paths.clone(),
            })
            .collect();
        h.sort_by(|a, b| a.key.cmp(&b.key));
        h
    };
    let mut merges = 0;
    let mut pass = 0;
    let mut most_at_once = 0;
    loop {
        let mut started_now = 0;
        while let Some(key) = {
            let (r, h) = (rows(&sim), holders(&sim));
            work::next_ready(plan_id, plan, &r, &h, stack).key
        } {
            let r = rows(&sim);
            let state = |k: &str| r.iter().find(|x| x.key == k).map(|x| x.state.as_str());
            let i = plan.tasks.iter().position(|t| t.key == key).unwrap();
            let task = &plan.tasks[i];
            let parent = (stack && work::stackable(&task.needs, state))
                .then(|| task.needs.iter().find(|n| state(n) != Some("merged")))
                .flatten()
                .cloned();
            let s = &mut sim[i];
            (s.state, s.parent, s.pass, s.started) = ("pr_open", parent, pass, true);
            started_now += 1;
        }
        most_at_once = most_at_once.max(started_now);
        let open = sim.iter().filter(|s| s.state == "pr_open").count();
        if !sim.iter().any(|s| s.state == "planned") || (started_now == 0 && open == 0) {
            break;
        }
        let (r, h) = (rows(&sim), holders(&sim));
        let state = |k: &str| r.iter().find(|x| x.key == k).map(|x| x.state.as_str());
        for (t, s) in plan.tasks.iter().zip(sim.iter_mut()) {
            if s.state != "planned" {
                continue;
            }
            let mut blockers: Vec<String> = Vec::new();
            let stacked = stack && work::stackable(&t.needs, state);
            if !stacked {
                blockers.extend(
                    t.needs
                        .iter()
                        .filter(|n| state(n) != Some("merged"))
                        .cloned(),
                );
            }
            let skip = work::stack_skip(plan_id, t, stack, state, &h);
            for o in work::overlap_holders(plan_id, t, &h, &skip) {
                if !blockers.contains(&o.key) {
                    blockers.push(o.key.clone());
                }
            }
            s.blockers = blockers;
        }
        for s in sim.iter_mut().filter(|s| s.state == "pr_open") {
            s.state = "merged";
            merges += 1;
        }
        pass += 1;
    }

    let tasks: Vec<TaskForecast> = plan
        .tasks
        .iter()
        .zip(&sim)
        .map(|(t, s)| {
            let (starts, on, text) = if !s.started {
                (
                    Starts::Unknown,
                    Vec::new(),
                    "cannot be forecast".to_string(),
                )
            } else if let Some(p) = &s.parent {
                (
                    Starts::Stacks,
                    vec![p.clone()],
                    format!("stacks on {p}: starts when it has a pull request"),
                )
            } else if s.pass == 0 {
                (Starts::AtOnce, Vec::new(), "starts at once".to_string())
            } else {
                let on = s.blockers.clone();
                let all_needs = on.iter().all(|k| t.needs.contains(k));
                let any_need = on.iter().any(|k| t.needs.contains(k));
                let why = match (all_needs, any_need) {
                    (true, _) if on.len() == 1 => "needs it",
                    (true, _) => "needs them",
                    (_, false) => "same files",
                    _ => "needs or same files",
                };
                let text = format!(
                    "starts after {} {} merged: {why}",
                    on.join(", "),
                    if on.len() == 1 { "is" } else { "are" }
                );
                (Starts::AfterMerge, on, text)
            };
            TaskForecast {
                key: t.key.clone(),
                text,
                starts,
                on,
            }
        })
        .collect();
    let count = |k: Starts| tasks.iter().filter(|t| t.starts == k).count();
    let (at_once, stacked, after_merge, unknown) = (
        count(Starts::AtOnce),
        count(Starts::Stacks),
        count(Starts::AfterMerge),
        count(Starts::Unknown),
    );
    let mut f = Forecast {
        tasks,
        summary: String::new(),
        note: NOTE,
        at_once,
        stack: stacked,
        after_merge,
        max_merges: merges,
        most_at_once,
        shared_paths_only: 0,
    };
    let waits = shared_waits(plan, &f);
    f.shared_paths_only = waits.len();
    for w in &waits {
        let more = w.paths.len().saturating_sub(3);
        let mut list = w
            .paths
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if more > 0 {
            list.push_str(&format!(" and {more} more"));
        }
        if let Some(t) = f.tasks.iter_mut().find(|t| t.key == w.key) {
            t.text.push_str(&format!(": {list}"));
        }
    }
    let mut summary = format!(
        "forecast: {} tasks: {at_once} can start at once, {stacked} stack, {after_merge} need a merge first; {merges} merges by you before the last task starts, if you merge every open pull request each time the plan waits; at most {most_at_once} start at the same time; {} wait for a merge on shared paths alone",
        f.tasks.len(),
        f.shared_paths_only
    );
    if unknown != 0 {
        summary.push_str(&format!("; {unknown} cannot be forecast"));
    }
    f.summary = summary;
    f
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedWait {
    pub key: String,
    /// The keys the task waits for, as in its TaskForecast `on`.
    pub on: Vec<String>,
    /// The task's declared paths that overlap a declared path of a task in `on`.
    pub paths: Vec<String>,
}

/// The tasks that wait for a merge only because they share declared paths.
pub fn shared_waits(plan: &Plan, f: &Forecast) -> Vec<SharedWait> {
    let mut out = Vec::new();
    for t in &plan.tasks {
        let Some(tf) = f.tasks.iter().find(|x| x.key == t.key) else {
            continue;
        };
        if tf.starts != Starts::AfterMerge
            || tf.on.is_empty()
            || tf.on.iter().any(|k| t.needs.contains(k))
        {
            continue;
        }
        let mut paths: Vec<String> = Vec::new();
        for p in &t.paths {
            let hit = plan.tasks.iter().any(|o| {
                tf.on.contains(&o.key) && work::overlaps(std::slice::from_ref(p), &o.paths)
            });
            if hit && !paths.contains(p) {
                paths.push(p.clone());
            }
        }
        out.push(SharedWait {
            key: t.key.clone(),
            on: tf.on.clone(),
            paths,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan;

    fn plan_of(spec: &[(&str, &[&str], &[&str])]) -> Plan {
        let mut y = String::from("version: 1\ntasks:\n");
        for (k, paths, needs) in spec {
            y.push_str(&format!(
                "- key: {k}\n  title: t\n  why: w\n  change: [c]\n  limits: [l]\n  done_when: [d]\n  paths: [{}]\n  needs: [{}]\n",
                paths.join(", "),
                needs.join(", ")
            ));
        }
        plan::parse(y.as_bytes(), "t", 10).unwrap()
    }

    fn texts(f: &Forecast) -> Vec<&str> {
        f.tasks.iter().map(|t| t.text.as_str()).collect()
    }

    fn shape(f: &Forecast) -> (usize, usize, usize, usize) {
        (f.at_once, f.stack, f.after_merge, f.max_merges)
    }

    type Spec<'a> = [(&'a str, &'a [&'a str], &'a [&'a str])];

    fn waits(spec: &Spec) -> Vec<SharedWait> {
        let p = plan_of(spec);
        shared_waits(&p, &forecast("p", &p, false))
    }

    #[test]
    fn shared_waits_lists_tasks_held_by_paths_alone() {
        let w = waits(&[("a", &["x"], &[]), ("b", &["x"], &[]), ("c", &["x"], &[])]);
        assert_eq!(w.len(), 2);
        assert_eq!((w[0].key.as_str(), w[0].on.len()), ("b", 1));
        assert_eq!(
            (&w[0].on[..], &w[0].paths[..]),
            (&["a".to_string()][..], &["x".to_string()][..])
        );
        assert_eq!((w[1].key.as_str(), w[1].on.len()), ("c", 1));
        assert_eq!(
            (&w[1].on[..], &w[1].paths[..]),
            (&["b".to_string()][..], &["x".to_string()][..])
        );
    }

    #[test]
    fn shared_waits_skips_needs_and_mixed_waits() {
        let chain: &Spec = &[
            ("a", &["x"], &[]),
            ("b", &["y"], &["a"]),
            ("c", &["z"], &["b"]),
        ];
        assert!(waits(chain).is_empty());
        let mixed: &Spec = &[
            ("a", &["x"], &[]),
            ("b", &["y"], &[]),
            ("c", &["x", "y"], &["b"]),
        ];
        assert!(waits(mixed).is_empty());
    }

    #[test]
    fn shared_waits_keeps_declared_order_and_only_overlapping_paths() {
        let w = waits(&[
            ("a", &["x"], &[]),
            ("b", &["y"], &[]),
            ("c", &["w", "y/f", "x"], &[]),
        ]);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].on, ["a", "b"]);
        assert_eq!(w[0].paths, ["y/f", "x"]);
    }

    #[test]
    fn shared_waits_is_empty_for_disjoint_tasks() {
        assert!(waits(&[("a", &["x"], &[]), ("b", &["y"], &[])]).is_empty());
    }

    #[test]
    fn disjoint_tasks_start_at_once() {
        let p = plan_of(&[("a", &["x"], &[]), ("b", &["y"], &[]), ("c", &["z"], &[])]);
        let f = forecast("p", &p, false);
        assert_eq!(shape(&f), (3, 0, 0, 0));
        assert_eq!(texts(&f), ["starts at once"; 3]);
        assert!(f.summary.starts_with(
            "forecast: 3 tasks: 3 can start at once, 0 stack, 0 need a merge first; 0 merges by you"
        ));
        assert!(!f.summary.contains("cannot be forecast"));
    }

    #[test]
    fn a_chain_stacks_or_waits_for_merges() {
        let p = plan_of(&[
            ("a", &["x"], &[]),
            ("b", &["y"], &["a"]),
            ("c", &["z"], &["b"]),
        ]);
        let f = forecast("p", &p, true);
        assert_eq!(shape(&f), (1, 2, 0, 0));
        assert_eq!(
            f.tasks[1].text,
            "stacks on a: starts when it has a pull request"
        );
        assert_eq!(f.tasks[2].on, ["b"]);
        let f = forecast("p", &p, false);
        assert_eq!(shape(&f), (1, 0, 2, 2));
        assert_eq!(f.tasks[1].text, "starts after a is merged: needs it");
        assert_eq!(f.tasks[2].text, "starts after b is merged: needs it");
    }

    #[test]
    fn three_tasks_sharing_a_path_wait_for_the_one_before() {
        let p = plan_of(&[("a", &["x"], &[]), ("b", &["x"], &[]), ("c", &["x"], &[])]);
        let f = forecast("p", &p, false);
        assert_eq!(shape(&f), (1, 0, 2, 2));
        assert_eq!(f.tasks[1].text, "starts after a is merged: same files: x");
        assert_eq!(f.tasks[2].text, "starts after b is merged: same files: x");
    }

    #[test]
    fn same_files_text_lists_three_paths_then_more() {
        let five: &[&str] = &["p1", "p2", "p3", "p4", "p5"];
        let p = plan_of(&[("a", five, &[]), ("b", five, &[])]);
        let f = forecast("p", &p, false);
        assert_eq!(
            f.tasks[1].text,
            "starts after a is merged: same files: p1, p2, p3 and 2 more"
        );
    }

    #[test]
    fn most_at_once_and_shared_paths_only() {
        let p = plan_of(&[("a", &["x"], &[]), ("b", &["y"], &[]), ("c", &["z"], &[])]);
        let f = forecast("p", &p, false);
        assert_eq!((f.most_at_once, f.shared_paths_only), (3, 0));
        assert!(f.summary.ends_with(
            "each time the plan waits; at most 3 start at the same time; 0 wait for a merge on shared paths alone"
        ));
        let p = plan_of(&[("a", &["x"], &[]), ("b", &["x"], &[]), ("c", &["x"], &[])]);
        let f = forecast("p", &p, false);
        assert_eq!((f.most_at_once, f.shared_paths_only), (1, 2));
        assert!(f.summary.ends_with(
            "each time the plan waits; at most 1 start at the same time; 2 wait for a merge on shared paths alone"
        ));
        assert_eq!(f.json()["most_at_once"], 1);
        assert_eq!(f.json()["shared_paths_only"], 2);
    }

    #[test]
    fn a_need_listed_after_its_dependent_is_found() {
        let p = plan_of(&[("b", &["y"], &["a"]), ("a", &["x"], &[])]);
        let f = forecast("p", &p, false);
        assert_eq!(f.tasks[0].starts, Starts::AfterMerge);
        assert_eq!(f.tasks[1].starts, Starts::AtOnce);
        assert_eq!(f.max_merges, 1);
    }

    #[test]
    fn two_needs_without_stacking_take_two_merges() {
        let p = plan_of(&[
            ("a", &["x"], &[]),
            ("b", &["y"], &[]),
            ("c", &["z"], &["a", "b"]),
        ]);
        let f = forecast("p", &p, false);
        assert_eq!(shape(&f), (2, 0, 1, 2));
        assert_eq!(f.tasks[2].text, "starts after a, b are merged: needs them");
    }

    #[test]
    fn a_task_overlapping_a_stacked_one_waits_for_it_and_its_parent() {
        let p = plan_of(&[
            ("a", &["x"], &[]),
            ("b", &["y"], &["a"]),
            ("c", &["y"], &[]),
        ]);
        let f = forecast("p", &p, true);
        assert_eq!(f.tasks[1].starts, Starts::Stacks);
        assert_eq!(f.tasks[2].text, "starts after b is merged: same files: y");
        assert_eq!(f.max_merges, 2);
    }

    #[test]
    fn a_task_names_every_holder_it_overlaps() {
        let p = plan_of(&[
            ("z", &["x"], &[]),
            ("a", &["y"], &[]),
            ("c", &["x", "y"], &[]),
        ]);
        let f = forecast("p", &p, false);
        assert_eq!(f.tasks[2].on, ["a", "z"]);
        assert_eq!(
            f.tasks[2].text,
            "starts after a, z are merged: same files: x, y"
        );
        assert_eq!(f.max_merges, 2);
    }

    #[test]
    fn a_task_waiting_on_a_need_and_a_holder_says_both() {
        let p = plan_of(&[
            ("a", &["x"], &[]),
            ("b", &["y"], &[]),
            ("c", &["y", "w"], &["a"]),
        ]);
        let f = forecast("p", &p, false);
        assert_eq!(
            f.tasks[2].text,
            "starts after a, b are merged: needs or same files"
        );
    }

    #[test]
    fn the_first_in_plan_order_starts_first() {
        let p = plan_of(&[("a", &["x"], &[]), ("b", &["x"], &[])]);
        let f = forecast("p", &p, true);
        assert_eq!(f.tasks[0].starts, Starts::AtOnce);
        assert_eq!(f.tasks[1].starts, Starts::AfterMerge);
        assert_eq!(f.tasks[1].on, ["a"]);
    }

    #[test]
    fn a_task_that_stacks_in_a_later_pass_names_only_its_parent() {
        // c needs b, which waits for a: after a merges, b starts and c stacks.
        let p = plan_of(&[
            ("a", &["x"], &[]),
            ("b", &["x"], &[]),
            ("c", &["y"], &["b"]),
        ]);
        let f = forecast("p", &p, true);
        assert_eq!(f.tasks[2].starts, Starts::Stacks);
        assert_eq!(f.tasks[2].on, ["b"]);
        assert_eq!(f.max_merges, 1);
    }

    #[test]
    fn a_task_that_cannot_start_is_unknown() {
        let mut p = plan_of(&[("a", &["x"], &[]), ("b", &["y"], &["a"])]);
        p.tasks[0].needs = vec!["b".to_string()];
        let f = forecast("p", &p, true);
        assert_eq!(f.tasks[0].starts, Starts::Unknown);
        assert_eq!(f.tasks[0].text, "cannot be forecast");
        assert!(f.summary.ends_with("; 2 cannot be forecast"));
    }
}

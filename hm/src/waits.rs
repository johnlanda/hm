//! What a planned task waits for, as the `waits_on` text of `hm queue` and
//! the `waits_for` fact that says what ends the wait.

use crate::plan;
use crate::work::{self, Holder};

/// The one task whose change ends a wait, and what must happen to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitsFor {
    pub plan: String,
    pub key: String,
    pub pr_url: Option<String>,
    /// `merged`, `pull_request` or `all_but_one`.
    pub until: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wait {
    pub text: String,
    pub waits_for: Option<WaitsFor>,
}

/// `#<num>` for a URL ending in `/pull/<digits>`, else the URL itself.
pub(crate) fn pr_ref(url: &str) -> String {
    match url.rsplit_once("/pull/") {
        Some((_, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => format!("#{n}"),
        _ => url.to_string(),
    }
}

/// Why planned `task` of plan `plan_id` is not started, `None` when nothing
/// holds it. `state` gives the state of a task of the plan; `info` the state
/// and pull request URL of any task by (plan, key).
pub fn wait<'a>(
    plan_id: &str,
    task: &plan::Task,
    stack: bool,
    state: impl Fn(&str) -> Option<&'a str> + Copy,
    holders: &[Holder],
    info: impl Fn(&str, &str) -> Option<(String, Option<String>)>,
) -> Option<Wait> {
    let unmerged: Vec<&String> = task
        .needs
        .iter()
        .filter(|n| state(n) != Some("merged"))
        .collect();
    let mine = |key: &str, until, url: Option<String>| WaitsFor {
        plan: plan_id.to_string(),
        key: key.to_string(),
        pr_url: url,
        until,
    };
    if let Some(n) = unmerged.iter().find(|n| {
        !matches!(
            state(n),
            Some("planned" | "running" | "approved" | "pushing" | "pr_open")
        )
    }) {
        let text = format!("needs {n}, which is {}", state(n).unwrap_or("unknown"));
        return Some(Wait {
            text,
            waits_for: None,
        });
    }
    if stack && unmerged.len() == 1 && state(unmerged[0]) != Some("pr_open") {
        let n = unmerged[0];
        return Some(Wait {
            text: format!("starts when {n} has a pull request: needs it"),
            waits_for: Some(mine(n, "pull_request", None)),
        });
    }
    if !unmerged.is_empty() && (!stack || unmerged.len() >= 2) {
        let first = unmerged[0];
        let url = (state(first) == Some("pr_open"))
            .then(|| info(plan_id, first).and_then(|(_, u)| u))
            .flatten();
        let (text, until) = if unmerged.len() == 1 {
            let text = match &url {
                Some(u) => format!("starts after {} is merged: needs {first}", pr_ref(u)),
                None => format!("starts after {first} is merged: needs it"),
            };
            (text, "merged")
        } else {
            let names: Vec<&str> = unmerged.iter().map(|n| n.as_str()).collect();
            let names = names.join(", ");
            if stack {
                (
                    format!(
                        "starts when all but one of {names} are merged and the last has a pull request: needs them"
                    ),
                    "all_but_one",
                )
            } else {
                (
                    format!("starts after {names} are merged: needs them"),
                    "merged",
                )
            }
        };
        return Some(Wait {
            text,
            waits_for: Some(mine(first, until, url)),
        });
    }
    let skip = work::stack_skip(plan_id, task, stack, state, holders);
    let h = work::overlap_holders(plan_id, task, holders, &skip).next()?;
    let name = if h.plan_id == plan_id {
        h.key.clone()
    } else {
        format!("{}/{}", h.plan_id, h.key)
    };
    let url = info(&h.plan_id, &h.key)
        .filter(|(s, _)| s == "pr_open")
        .and_then(|(_, u)| u);
    let text = match &url {
        Some(u) => format!(
            "starts after {} is merged: {name} changes the same files",
            pr_ref(u)
        ),
        None => format!("starts after {name} is merged: it changes the same files"),
    };
    Some(Wait {
        text,
        waits_for: Some(WaitsFor {
            plan: h.plan_id.clone(),
            key: h.key.clone(),
            pr_url: url,
            until: "merged",
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const URL: &str = "https://github.com/o/r/pull/195";

    fn task(needs: &[&str], paths: &[&str]) -> plan::Task {
        let y = format!(
            "version: 1\ntasks:\n- key: t\n  title: t\n  why: w\n  change: [c]\n  limits: [l]\n  done_when: [d]\n  paths: [{}]\n  needs: []\n",
            paths.join(", "),
        );
        let mut t = plan::parse(y.as_bytes(), "t", 10).unwrap().tasks.remove(0);
        t.needs = needs.iter().map(|s| s.to_string()).collect();
        t
    }

    fn holder(plan_id: &str, key: &str, paths: &[&str]) -> Holder {
        Holder {
            plan_id: plan_id.into(),
            key: key.into(),
            parent: None,
            paths: paths.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// `states` are tasks of plan `p1`, `others` tasks of other plans.
    fn run(
        stack: bool,
        t: &plan::Task,
        states: &[(&str, &str, Option<&str>)],
        holders: &[Holder],
        others: &[(&str, &str, &str, Option<&str>)],
    ) -> Option<Wait> {
        let map: HashMap<&str, &str> = states.iter().map(|(k, s, _)| (*k, *s)).collect();
        let info = |p: &str, k: &str| {
            let all = states
                .iter()
                .map(|(k, s, u)| ("p1", *k, *s, *u))
                .chain(others.iter().copied());
            all.into_iter()
                .find(|(pp, kk, ..)| *pp == p && *kk == k)
                .map(|(_, _, s, u)| (s.to_string(), u.map(str::to_string)))
        };
        wait("p1", t, stack, |k| map.get(k).copied(), holders, info)
    }

    fn wf(plan: &str, key: &str, url: Option<&str>, until: &'static str) -> Option<WaitsFor> {
        Some(WaitsFor {
            plan: plan.into(),
            key: key.into(),
            pr_url: url.map(str::to_string),
            until,
        })
    }

    #[test]
    fn a_need_that_cannot_merge_is_named_with_its_state() {
        let t = task(&["e"], &["x"]);
        let w = run(false, &t, &[("e", "cancelled", None)], &[], &[]).unwrap();
        assert_eq!(w.text, "needs e, which is cancelled");
        assert_eq!(w.waits_for, None);
    }

    #[test]
    fn stack_on_a_running_need_waits_for_its_pull_request() {
        let t = task(&["a"], &["x"]);
        let w = run(true, &t, &[("a", "running", None)], &[], &[]).unwrap();
        assert_eq!(w.text, "starts when a has a pull request: needs it");
        assert_eq!(w.waits_for, wf("p1", "a", None, "pull_request"));
    }

    #[test]
    fn a_pr_open_need_names_its_pull_request() {
        let t = task(&["a"], &["x"]);
        let w = run(false, &t, &[("a", "pr_open", Some(URL))], &[], &[]).unwrap();
        assert_eq!(w.text, "starts after #195 is merged: needs a");
        assert_eq!(w.waits_for, wf("p1", "a", Some(URL), "merged"));
        let w = run(false, &t, &[("a", "running", None)], &[], &[]).unwrap();
        assert_eq!(w.text, "starts after a is merged: needs it");
        assert_eq!(w.waits_for, wf("p1", "a", None, "merged"));
    }

    #[test]
    fn two_unmerged_needs() {
        let t = task(&["a", "b"], &["x"]);
        let s = [("a", "running", None), ("b", "planned", None)];
        let w = run(false, &t, &s, &[], &[]).unwrap();
        assert_eq!(w.text, "starts after a, b are merged: needs them");
        assert_eq!(w.waits_for, wf("p1", "a", None, "merged"));
        let w = run(true, &t, &s, &[], &[]).unwrap();
        assert_eq!(
            w.text,
            "starts when all but one of a, b are merged and the last has a pull request: needs them"
        );
        assert_eq!(w.waits_for, wf("p1", "a", None, "all_but_one"));
    }

    #[test]
    fn nothing_to_wait_for() {
        let t = task(&["a"], &["x"]);
        assert_eq!(run(false, &t, &[("a", "merged", None)], &[], &[]), None);
        // A sole open need it can stack on, and no other holder.
        let s = [("a", "pr_open", Some(URL))];
        let held = [holder("p1", "a", &["x"])];
        assert_eq!(run(true, &t, &s, &held, &[]), None);
    }

    #[test]
    fn a_holder_that_changes_the_same_files() {
        let t = task(&[], &["x"]);
        let h = [holder("p1", "h", &["x/y"])];
        let s = [("h", "pr_open", Some(URL))];
        let w = run(false, &t, &s, &h, &[]).unwrap();
        assert_eq!(
            w.text,
            "starts after #195 is merged: h changes the same files"
        );
        assert_eq!(w.waits_for, wf("p1", "h", Some(URL), "merged"));
        let s = [("h", "running", None)];
        let w = run(false, &t, &s, &h, &[]).unwrap();
        assert_eq!(
            w.text,
            "starts after h is merged: it changes the same files"
        );
        assert_eq!(w.waits_for, wf("p1", "h", None, "merged"));
        let h = [holder("p52", "key", &["x"])];
        let w = run(false, &t, &[], &h, &[("p52", "key", "running", None)]).unwrap();
        assert_eq!(
            w.text,
            "starts after p52/key is merged: it changes the same files"
        );
        assert_eq!(w.waits_for, wf("p52", "key", None, "merged"));
    }

    #[test]
    fn pr_ref_falls_back_to_the_url() {
        assert_eq!(pr_ref("https://x/pull/7"), "#7");
        assert_eq!(pr_ref("https://x/pull/7/files"), "https://x/pull/7/files");
    }
}

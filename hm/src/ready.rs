//! Which pull requests of a plan are ready to merge as a group (panel rule
//! P11). A pure function of what is recorded; nothing is asked of GitHub, so
//! a pull request not yet retargeted still counts as a bottom.

use crate::work::stackable;

/// What is known of one task of a plan.
#[derive(Debug, Clone, Copy)]
pub struct TaskFacts<'a> {
    pub key: &'a str,
    pub needs: &'a [String],
    pub state: &'a str,
    pub pr_url: Option<&'a str>,
    /// The `parent_key` of the task's first attempt.
    pub parent: Option<&'a str>,
    pub has_attempt: bool,
    /// GitHub reports the task's open pull request as conflicting.
    pub conflicting: bool,
}

/// A ready group: the member keys from the bottom up, and the pull request
/// URL of the bottom member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyGroup {
    pub members: Vec<String>,
    pub merge_first: String,
}

/// The ready groups of one plan, given its tasks in plan order and whether
/// `work.stack` is on.
pub fn ready_groups(tasks: &[TaskFacts], stack: bool) -> Vec<ReadyGroup> {
    let group = |members: &[&TaskFacts]| {
        Some(ReadyGroup {
            members: members.iter().map(|t| t.key.to_string()).collect(),
            merge_first: members.first()?.pr_url?.to_string(),
        })
    };
    if !stack {
        return tasks
            .iter()
            .filter(|t| t.state == "pr_open" && !t.conflicting)
            .filter_map(|t| group(&[t]))
            .collect();
    }
    let state_of = |k: &str| tasks.iter().find(|t| t.key == k).map(|t| t.state);
    // `t` is on `k` when `k` is its parent and is not merged.
    let on =
        |t: &TaskFacts, k: &str| t.parent == Some(k) && state_of(k).is_some_and(|s| s != "merged");
    let on_nothing = |t: &TaskFacts| !t.parent.is_some_and(|p| on(t, p));
    let mut out = Vec::new();
    for bottom in tasks
        .iter()
        .filter(|t| t.state == "pr_open" && !t.conflicting && on_nothing(t))
    {
        let mut members = vec![bottom];
        while let Some(next) = tasks
            .iter()
            .find(|t| t.state != "merged" && on(t, members[members.len() - 1].key))
        {
            members.push(next);
        }
        let all_open = members
            .iter()
            .all(|m| m.state == "pr_open" && !m.conflicting);
        let will_join = |t: &TaskFacts| {
            matches!(t.state, "planned" | "running" | "approved" | "pushing")
                && (members.iter().any(|m| on(t, m.key))
                    || (!t.has_attempt && stackable(t.needs, state_of) && {
                        let mut unmerged = t.needs.iter().filter(|n| state_of(n) != Some("merged"));
                        unmerged
                            .next()
                            .is_some_and(|n| members.iter().any(|m| m.key == n))
                    }))
        };
        if all_open && !tasks.iter().any(will_join) {
            out.extend(group(&members));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t<'a>(
        key: &'a str,
        needs: &'a [String],
        state: &'a str,
        parent: Option<&'a str>,
    ) -> TaskFacts<'a> {
        TaskFacts {
            key,
            needs,
            state,
            pr_url: Some(match key {
                "a" => "url-a",
                "b" => "url-b",
                _ => "url-c",
            }),
            parent,
            has_attempt: state != "planned" || parent.is_some(),
            conflicting: false,
        }
    }

    fn conflicting<'a>(mut f: TaskFacts<'a>) -> TaskFacts<'a> {
        f.conflicting = true;
        f
    }

    fn keys(g: &[ReadyGroup]) -> Vec<Vec<&str>> {
        g.iter()
            .map(|g| g.members.iter().map(String::as_str).collect())
            .collect()
    }

    fn n(keys: &[&str]) -> Vec<String> {
        keys.iter().map(|k| k.to_string()).collect()
    }

    #[test]
    fn stacking_off_makes_a_group_of_one_per_open_pull_request() {
        let none = n(&[]);
        let g = ready_groups(
            &[
                t("a", &none, "pr_open", None),
                t("b", &none, "pr_open", None),
            ],
            false,
        );
        assert_eq!(keys(&g), [vec!["a"], vec!["b"]]);
    }

    #[test]
    fn a_chain_of_two_is_one_group_with_the_lower_url() {
        let (none, a) = (n(&[]), n(&["a"]));
        let g = ready_groups(
            &[
                t("a", &none, "pr_open", None),
                t("b", &a, "pr_open", Some("a")),
            ],
            true,
        );
        assert_eq!(keys(&g), [vec!["a", "b"]]);
        assert_eq!(g[0].merge_first, "url-a");
    }

    #[test]
    fn a_planned_task_that_will_be_stacked_on_the_top_holds_the_group_back() {
        let (none, a, b) = (n(&[]), n(&["a"]), n(&["b"]));
        let g = ready_groups(
            &[
                t("a", &none, "pr_open", None),
                t("b", &a, "pr_open", Some("a")),
                t("c", &b, "planned", None),
            ],
            true,
        );
        assert!(g.is_empty());
    }

    #[test]
    fn a_planned_task_needing_two_unmerged_tasks_holds_back_neither() {
        let (none, ab) = (n(&[]), n(&["a", "b"]));
        let g = ready_groups(
            &[
                t("a", &none, "pr_open", None),
                t("b", &none, "pr_open", None),
                t("c", &ab, "planned", None),
            ],
            true,
        );
        assert_eq!(keys(&g), [vec!["a"], vec!["b"]]);
    }

    #[test]
    fn a_merged_lower_task_leaves_a_group_starting_at_the_upper_one() {
        let (none, a) = (n(&[]), n(&["a"]));
        let g = ready_groups(
            &[
                t("a", &none, "merged", None),
                t("b", &a, "pr_open", Some("a")),
            ],
            true,
        );
        assert_eq!(keys(&g), [vec!["b"]]);
        assert_eq!(g[0].merge_first, "url-b");
    }

    #[test]
    fn two_tasks_on_one_parent_give_one_group_with_the_first() {
        let (none, a) = (n(&[]), n(&["a"]));
        let g = ready_groups(
            &[
                t("a", &none, "pr_open", None),
                t("b", &a, "pr_open", Some("a")),
                t("c", &a, "pr_open", Some("a")),
            ],
            true,
        );
        assert_eq!(keys(&g), [vec!["a", "b"]]);
    }

    #[test]
    fn a_merged_child_does_not_take_the_place_of_an_open_sibling() {
        let (none, a) = (n(&[]), n(&["a"]));
        let g = ready_groups(
            &[
                t("a", &none, "pr_open", None),
                t("b", &a, "merged", Some("a")),
                t("c", &a, "pr_open", Some("a")),
            ],
            true,
        );
        assert_eq!(keys(&g), [vec!["a", "c"]]);
    }

    #[test]
    fn a_member_that_needs_a_person_makes_no_group() {
        let (none, a) = (n(&[]), n(&["a"]));
        let g = ready_groups(
            &[
                t("a", &none, "pr_open", None),
                t("b", &a, "needs_person", Some("a")),
            ],
            true,
        );
        assert!(g.is_empty());
    }

    #[test]
    fn a_conflicting_task_alone_makes_no_group() {
        let none = n(&[]);
        for stack in [true, false] {
            let g = ready_groups(&[conflicting(t("a", &none, "pr_open", None))], stack);
            assert!(g.is_empty(), "stack {stack}");
        }
    }

    #[test]
    fn a_stack_with_a_conflicting_member_makes_no_group() {
        let (none, a) = (n(&[]), n(&["a"]));
        for (low, high) in [(true, false), (false, true)] {
            let mut a_t = t("a", &none, "pr_open", None);
            let mut b_t = t("b", &a, "pr_open", Some("a"));
            a_t.conflicting = low;
            b_t.conflicting = high;
            assert!(ready_groups(&[a_t, b_t], true).is_empty());
        }
    }

    #[test]
    fn a_running_task_on_a_member_makes_no_group() {
        let (none, a) = (n(&[]), n(&["a"]));
        let g = ready_groups(
            &[
                t("a", &none, "pr_open", None),
                t("b", &a, "running", Some("a")),
            ],
            true,
        );
        assert!(g.is_empty());
    }
}

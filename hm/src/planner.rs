//! The planner's answer (rules G8 and G9 of `docs/planner.md`): one JSON
//! object that holds either tasks, from which `hm` writes the plan file, or
//! questions. An answer is accepted as it is or rejected; nothing is repaired.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;

use crate::plan::{self, Task};

const MAX_QUESTIONS: usize = 5;

/// What `answer` decides.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The bytes of a `plan.yaml` that `plan::parse` accepts.
    Plan(Vec<u8>),
    /// The questions, as given.
    Questions(Vec<String>),
    /// The reasons for a rejection, each one line.
    Rejected(Vec<String>),
}

#[derive(Serialize)]
struct PlanFile<'a> {
    version: u32,
    planned_at: &'a str,
    goal: &'a str,
    tasks: &'a [Task],
}

/// A JSON value read so that a repeated member name in any object is an
/// error, where `serde_json::Value` would keep the last one.
struct Strict(Value);

impl<'de> serde::Deserialize<'de> for Strict {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Strict, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Value;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
                Ok(Value::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
                Ok(serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number))
            }
            fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                Ok(Value::String(v.to_owned()))
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut v = Vec::new();
                while let Some(Strict(x)) = a.next_element()? {
                    v.push(x);
                }
                Ok(Value::Array(v))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut m = serde_json::Map::new();
                while let Some((k, Strict(v))) = a.next_entry::<String, Strict>()? {
                    if m.contains_key(&k) {
                        return Err(serde::de::Error::custom(format!("duplicate key {k:?}")));
                    }
                    m.insert(k, v);
                }
                Ok(Value::Object(m))
            }
        }
        d.deserialize_any(V).map(Strict)
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn reject(reason: impl AsRef<str>) -> Outcome {
    Outcome::Rejected(vec![one_line(reason.as_ref())])
}

/// Decide on the planner's answer `text`. `backlog` holds the backlog
/// numbers the goal names, `commit` the commit planned at, and `max_tasks`
/// is `work.max_tasks`.
pub fn answer(text: &str, backlog: &[u32], commit: &str, max_tasks: i64) -> Outcome {
    let value: Value = match serde_json::from_str::<Strict>(text) {
        Ok(v) => v.0,
        Err(e) => return reject(format!("the answer is not JSON: {e}")),
    };
    let Value::Object(mut obj) = value else {
        return reject("the answer must be one JSON object");
    };
    let unknown: Vec<String> = obj
        .keys()
        .filter(|k| *k != "tasks" && *k != "questions")
        .map(|k| {
            one_line(&format!(
                "the answer has the key {k:?}, which the schema does not have"
            ))
        })
        .collect();
    if !unknown.is_empty() {
        return Outcome::Rejected(unknown);
    }
    match (obj.remove("tasks"), obj.remove("questions")) {
        (Some(_), Some(_)) => reject("the answer has both tasks and questions"),
        (None, None) => reject("the answer has neither tasks nor questions"),
        (None, Some(q)) => questions(q),
        (Some(t), None) => tasks(t, backlog, commit, max_tasks),
    }
}

fn questions(value: Value) -> Outcome {
    let qs: Vec<String> = match serde_json::from_value(value) {
        Ok(q) => q,
        Err(e) => return reject(format!("questions must be a list of strings: {e}")),
    };
    if qs.is_empty() {
        return reject("questions must not be empty");
    }
    if qs.len() > MAX_QUESTIONS {
        return reject(format!(
            "{} questions, at most {MAX_QUESTIONS} allowed",
            qs.len()
        ));
    }
    for (i, q) in qs.iter().enumerate() {
        if q.trim().is_empty() {
            return reject(format!("question {} is only white space", i + 1));
        }
        if q.contains([
            '\n', '\r', '\u{0B}', '\u{0C}', '\u{85}', '\u{2028}', '\u{2029}',
        ]) {
            return reject(format!("question {} holds a line break", i + 1));
        }
    }
    Outcome::Questions(qs)
}

fn tasks(value: Value, backlog: &[u32], commit: &str, max_tasks: i64) -> Outcome {
    let Value::Array(items) = &value else {
        return reject("tasks must be a list");
    };
    if let Some(i) = items.iter().position(|t| !t.is_object()) {
        return reject(format!("task {} must be a JSON object", i + 1));
    }
    let tasks: Vec<Task> = match serde_json::from_value(value) {
        Ok(t) => t,
        Err(e) => return reject(format!("tasks: {e}")),
    };
    if tasks.is_empty() {
        return reject("tasks must not be empty");
    }
    let mut reasons = Vec::new();
    let mut named: HashMap<u32, &str> = HashMap::new();
    for t in &tasks {
        for n in &t.backlog {
            if !backlog.contains(n) {
                reasons.push(one_line(&format!(
                    "task {}: backlog {n} is not named by the goal",
                    t.key
                )));
            } else if let Some(first) = named.insert(*n, &t.key)
                && first != t.key
            {
                {
                    reasons.push(one_line(&format!(
                        "backlog {n} is named by tasks {first} and {}",
                        t.key
                    )));
                }
            }
        }
    }
    if !reasons.is_empty() {
        return Outcome::Rejected(reasons);
    }
    let file = PlanFile {
        version: 1,
        planned_at: commit,
        goal: "goal.md",
        tasks: &tasks,
    };
    let bytes = match serde_yaml_ng::to_string(&file) {
        Ok(s) => s.into_bytes(),
        Err(e) => return reject(format!("the plan cannot be written: {e}")),
    };
    match plan::parse(&bytes, "plan.yaml", max_tasks) {
        Ok(_) => Outcome::Plan(bytes),
        Err(e) => reject(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    fn task(key: &str, backlog: &str) -> String {
        format!(
            r#"{{"key":"{key}","title":"T {key}","why":"w","change":["c"],"limits":["l"],"done_when":["d"],"paths":["a/b.rs"],"backlog":[{backlog}]}}"#
        )
    }

    fn tasks_json(ts: &[String]) -> String {
        format!(r#"{{"tasks":[{}]}}"#, ts.join(","))
    }

    fn rejected(text: &str) -> Vec<String> {
        match answer(text, &[1, 2, 3], COMMIT, 8) {
            Outcome::Rejected(r) => {
                assert!(!r.is_empty());
                assert!(r.iter().all(|l| !l.contains('\n')), "{r:?}");
                r
            }
            o => panic!("expected a rejection, got {o:?}"),
        }
    }

    #[test]
    fn valid_tasks_give_plan_bytes() {
        let text = tasks_json(&[task("a", "1"), task("b", "2,3")]);
        let Outcome::Plan(bytes) = answer(&text, &[1, 2, 3], COMMIT, 8) else {
            panic!("expected a plan");
        };
        let p = plan::parse(&bytes, "plan.yaml", 8).unwrap();
        assert_eq!(p.version, 1);
        assert_eq!(p.goal.as_deref(), Some("goal.md"));
        assert_eq!(p.planned_at.as_deref(), Some(COMMIT));
        assert_eq!(p.tasks.len(), 2);
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains(COMMIT));
        assert!(s.contains("goal: goal.md"));
    }

    #[test]
    fn valid_questions_come_back() {
        let out = answer(r#"{"questions":["What?"," Why? "]}"#, &[], COMMIT, 8);
        assert_eq!(
            out,
            Outcome::Questions(vec!["What?".to_string(), " Why? ".to_string()])
        );
    }

    #[test]
    fn not_json() {
        rejected("tasks: []");
    }

    #[test]
    fn both_keys() {
        let text = format!(r#"{{"tasks":[{}],"questions":["q"]}}"#, task("a", ""));
        rejected(&text);
    }

    #[test]
    fn neither_key() {
        rejected("{}");
    }

    #[test]
    fn empty_lists() {
        rejected(r#"{"tasks":[]}"#);
        rejected(r#"{"questions":[]}"#);
    }

    #[test]
    fn too_many_questions() {
        rejected(r#"{"questions":["a","b","c","d","e","f"]}"#);
        assert!(matches!(
            answer(r#"{"questions":["a","b","c","d","e"]}"#, &[], COMMIT, 8),
            Outcome::Questions(_)
        ));
    }

    #[test]
    fn blank_question() {
        rejected(r#"{"questions":["ok","  \t "]}"#);
        rejected(r#"{"questions":[""]}"#);
    }

    #[test]
    fn question_with_line_break() {
        rejected(r#"{"questions":["a\nb"]}"#);
        rejected(r#"{"questions":["a\rb"]}"#);
        rejected(r#"{"questions":["a b"]}"#);
        rejected(r#"{"questions":["a b"]}"#);
        rejected(r#"{"questions":["a\u0085b"]}"#);
    }

    #[test]
    fn task_must_be_an_object() {
        rejected(r#"{"tasks":[["a","T","w",["c"],["l"],["d"],["p"]]]}"#);
    }

    #[test]
    fn repeated_member() {
        rejected(r#"{"questions":[],"questions":["Which file?"]}"#);
        let t = task("a", "").replace(r#""why":"w""#, r#""why":"w","why":"x""#);
        rejected(&tasks_json(&[t]));
    }

    #[test]
    fn unknown_key() {
        let text = format!(r#"{{"tasks":[{}],"note":"x"}}"#, task("a", ""));
        rejected(&text);
        let t = task("a", "").replace(r#""why""#, r#""extra":"x","why""#);
        rejected(&tasks_json(&[t]));
    }

    #[test]
    fn backlog_number_not_in_goal() {
        rejected(&tasks_json(&[task("a", "9")]));
    }

    #[test]
    fn backlog_number_named_twice() {
        rejected(&tasks_json(&[task("a", "1"), task("b", "1")]));
    }

    #[test]
    fn plan_parse_rejects() {
        // Bad key, then too many tasks.
        rejected(&tasks_json(&[task("A", "")]));
        let text = tasks_json(&[task("a", ""), task("b", "")]);
        match answer(&text, &[], COMMIT, 1) {
            Outcome::Rejected(r) => assert_eq!(r.len(), 1),
            o => panic!("{o:?}"),
        }
    }
}

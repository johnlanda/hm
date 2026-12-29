//! The amended plan (rule M6 of `docs/amendments.md`): `hm` turns the
//! planner's answer to a stall into the bytes of an amended plan, the
//! planner's reason for proposing nothing, or one-line rejection reasons.
//! Nothing is repaired: an answer is accepted as it is or rejected.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::plan::{self, Criterion, Task};

/// What `answer` decides.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// The bytes of a `plan.yaml` that `plan::parse` accepts.
    Amended(Vec<u8>),
    /// The planner's reason for proposing nothing, on one line.
    None(String),
    /// The reasons for a rejection, each one line.
    Rejected(Vec<String>),
}

/// The six fields of a task the planner may reword.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reworded {
    title: String,
    why: String,
    change: Vec<String>,
    limits: Vec<String>,
    done_when: Vec<String>,
    paths: Vec<String>,
}

#[derive(Serialize)]
struct PlanFile<'a> {
    version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    planned_at: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base_branch: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    goal: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    criteria_from: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    criteria: Option<&'a [Criterion]>,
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

fn reject(reason: impl AsRef<str>) -> Answer {
    Answer::Rejected(vec![one_line(reason.as_ref())])
}

/// Decide on the planner's answer `text` to the stall of the task `key` in
/// the stored plan `plan_bytes`. A stored plan that does not parse, or a
/// `key` no task has, is an error: those are the caller's.
///
/// The amended bytes are not the stored bytes with a splice. The stored plan
/// is parsed; in the task with `key` the title, why, change, limits,
/// done_when and paths are replaced with the answer's, and key, needs and
/// backlog are kept. The plan is then written anew with
/// `serde_yaml_ng::to_string`: `version`, `planned_at`, `base_branch`, `goal`
/// and `criteria` (each of the last four only when the stored plan has it) and all tasks in their
/// stored order. Comments, quoting and layout of the stored file are not
/// kept; every value is, so `plan::task_hash` of every other task is
/// unchanged. `plan::parse` then checks the new bytes.
pub fn answer(plan_bytes: &[u8], key: &str, text: &str, max_tasks: i64) -> Result<Answer> {
    let mut stored = plan::parse(plan_bytes, "plan.yaml", max_tasks)?;
    let index = stored
        .tasks
        .iter()
        .position(|t| t.key == key)
        .ok_or_else(|| anyhow!("the plan has no task {key:?}"))?;

    let value = match serde_json::from_str::<Strict>(text) {
        Ok(v) => v.0,
        Err(e) => return Ok(reject(format!("the answer is not JSON: {e}"))),
    };
    let Value::Object(mut obj) = value else {
        return Ok(reject("the answer must be one JSON object"));
    };
    let unknown: Vec<String> = obj
        .keys()
        .filter(|k| *k != "task" && *k != "none")
        .map(|k| {
            one_line(&format!(
                "the answer has the member {k:?}, which the schema does not have"
            ))
        })
        .collect();
    if !unknown.is_empty() {
        return Ok(Answer::Rejected(unknown));
    }
    let task = match (obj.remove("task"), obj.remove("none")) {
        (Some(_), Some(_)) => return Ok(reject("the answer has both task and none")),
        (None, None) => return Ok(reject("the answer has neither task nor none")),
        (None, Some(none)) => {
            let Value::String(s) = none else {
                return Ok(reject("none must be a string"));
            };
            let s = one_line(&s);
            if s.is_empty() {
                return Ok(reject("none must not be empty"));
            }
            return Ok(Answer::None(s));
        }
        (Some(t), None) => t,
    };
    let Value::Object(members) = &task else {
        return Ok(reject("task must be an object"));
    };
    const SIX: [&str; 6] = ["title", "why", "change", "limits", "done_when", "paths"];
    let extra: Vec<String> = members
        .keys()
        .filter(|k| !SIX.contains(&k.as_str()))
        .map(|k| {
            one_line(&format!(
                "task has the member {k:?}, which the schema does not have"
            ))
        })
        .collect();
    if !extra.is_empty() {
        return Ok(Answer::Rejected(extra));
    }
    let new: Reworded = match serde_json::from_value(task) {
        Ok(n) => n,
        Err(e) => return Ok(reject(format!("task: {e}"))),
    };

    let before = plan::render(&stored.tasks[index]);
    let t = &mut stored.tasks[index];
    t.title = new.title;
    t.why = new.why;
    t.change = new.change;
    t.limits = new.limits;
    t.done_when = new.done_when;
    t.paths = new.paths;
    let file = PlanFile {
        version: stored.version,
        planned_at: stored.planned_at.as_deref(),
        base_branch: stored.base_branch.as_deref(),
        goal: stored.goal.as_deref(),
        criteria_from: stored.criteria_from.as_deref(),
        criteria: stored.criteria.as_deref(),
        tasks: &stored.tasks,
    };
    let bytes = serde_yaml_ng::to_string(&file)?.into_bytes();
    if let Err(e) = plan::parse(&bytes, "plan.yaml", max_tasks) {
        return Ok(reject(e.to_string()));
    }
    if plan::render(&stored.tasks[index]) == before {
        return Ok(reject("the reworded task renders the same as before"));
    }
    Ok(Answer::Amended(bytes))
}

/// The schema of the planner's answer.
pub fn answer_schema() -> Value {
    let strings = json!({ "type": "array", "items": { "type": "string" } });
    json!({
        "type": "object",
        "additionalProperties": false,
        "minProperties": 1,
        "maxProperties": 1,
        "properties": {
            "task": {
                "type": "object",
                "additionalProperties": false,
                "required": ["title", "why", "change", "limits", "done_when", "paths"],
                "properties": {
                    "title": { "type": "string" },
                    "why": { "type": "string" },
                    "change": strings,
                    "limits": strings,
                    "done_when": strings,
                    "paths": strings
                }
            },
            "none": { "type": "string", "minLength": 1 }
        }
    })
}

/// The key of a proposal: a hash of the plan, the approval, the stalled
/// task, the attempt and the commit. No two inputs give the same bytes:
/// each text field follows its decimal byte length, so where it ends is
/// fixed, and each integer ends at a newline, so where it ends is fixed.
pub fn key(
    plan_bytes: &[u8],
    approval: i64,
    task: &str,
    attempt: i64,
    commit: &str,
) -> Result<String> {
    let mut b = b"hm amend proposal 1\n".to_vec();
    b.extend(format!("plan {}\n", plan_bytes.len()).as_bytes());
    b.extend(plan_bytes);
    b.extend(format!("\napproval {approval}\ntask {}\n{task}\n", task.len()).as_bytes());
    b.extend(format!("attempt {attempt}\ncommit {}\n{commit}\n", commit.len()).as_bytes());
    crate::git::hash_bytes_sha1(&b)
}

/// What a proposal came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state")]
pub enum Outcome {
    #[serde(rename = "reworded")]
    Reworded { amended_plan: String },
    #[serde(rename = "none")]
    None { reason: String },
    #[serde(rename = "did not run")]
    DidNotRun { reason: String },
}

/// The stored proposal for one key. `plan` and `amended_plan` are the YAML
/// text. The key is not checked against the other fields on read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub version: u32,
    pub key: String,
    pub plan: String,
    pub approval: i64,
    pub task: String,
    pub attempt: i64,
    pub commit: String,
    pub made_at: u64,
    #[serde(flatten)]
    pub outcome: Outcome,
}

/// Write the record to `amend-<key>.json` through a temporary file.
pub fn write_record(plan_dir: &Path, r: &Record) -> Result<()> {
    let tmp = plan_dir.join(format!(".amend-{}.json.{}.tmp", r.key, std::process::id()));
    let dest = plan_dir.join(format!("amend-{}.json", r.key));
    let mut bytes = serde_json::to_vec(r)?;
    bytes.push(b'\n');
    // The temporary name is per process, so writers in one process take turns.
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = WRITING.lock().unwrap_or_else(|p| p.into_inner());
    let result = fs::write(&tmp, bytes)
        .with_context(|| tmp.display().to_string())
        .and_then(|()| fs::rename(&tmp, &dest).map_err(|e| anyhow!("{}: {e}", dest.display())));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Read the record for a key: None when there is none.
pub fn read_record(plan_dir: &Path, key: &str) -> Result<Option<Record>> {
    let path = plan_dir.join(format!("amend-{key}.json"));
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow!("{}: {e}", path.display())),
    };
    let r = serde_json::from_slice(&bytes).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    Ok(Some(r))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(plan: &[u8], ap: i64, task: &str, at: i64, c: &str) -> String {
        key(plan, ap, task, at, c).unwrap()
    }

    #[test]
    fn key_depends_on_every_input() {
        let base = k(b"p", 1, "t", 2, "c");
        assert_eq!(base.len(), 40);
        assert!(base.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(base, k(b"p", 1, "t", 2, "c"));
        for other in [
            k(b"q", 1, "t", 2, "c"),
            k(b"p", 2, "t", 2, "c"),
            k(b"p", 1, "u", 2, "c"),
            k(b"p", 1, "t", 3, "c"),
            k(b"p", 1, "t", 2, "d"),
        ] {
            assert_ne!(base, other);
        }
        assert_ne!(k(b"ab", 1, "c", 1, "x"), k(b"a", 1, "bc", 1, "x"));
        assert_ne!(k(b"p", 1, "t", 1, ""), k(b"p", 1, "t", 1, "0"));
        let laid =
            "hm amend proposal 1\nplan 2\nab\napproval 4\ntask 1\na\nattempt 3\ncommit 3\nabc\n";
        assert_eq!(
            k(b"ab", 4, "a", 3, "abc"),
            crate::git::hash_bytes_sha1(laid.as_bytes()).unwrap()
        );
    }

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("hm-am-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn rec(key: &str, outcome: Outcome) -> Record {
        Record {
            version: 1,
            key: key.into(),
            plan: "version: 1\n".into(),
            approval: 4,
            task: "a".into(),
            attempt: 3,
            commit: "abc".into(),
            made_at: 1797534684,
            outcome,
        }
    }

    #[test]
    fn records_round_trip() {
        let d = dir("rt");
        let cases = [
            (
                Outcome::Reworded {
                    amended_plan: "x: 1\n".into(),
                },
                "reworded",
            ),
            (Outcome::None { reason: "r".into() }, "none"),
            (Outcome::DidNotRun { reason: "r".into() }, "did not run"),
        ];
        for (i, (o, state)) in cases.into_iter().enumerate() {
            let r = rec(&format!("k{i}"), o);
            write_record(&d, &r).unwrap();
            assert_eq!(read_record(&d, &r.key).unwrap(), Some(r.clone()));
            let text = fs::read_to_string(d.join(format!("amend-k{i}.json"))).unwrap();
            assert!(text.ends_with('\n'));
            let v: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["state"], state);
            for m in ["key", "plan", "approval", "task", "attempt", "commit"] {
                assert!(v.get(m).is_some(), "{m}");
            }
        }
    }

    #[test]
    fn record_is_replaced_and_missing_or_bad_is_told() {
        let d = dir("rep");
        write_record(
            &d,
            &rec(
                "k",
                Outcome::None {
                    reason: "one".into(),
                },
            ),
        )
        .unwrap();
        let second = rec(
            "k",
            Outcome::DidNotRun {
                reason: "two".into(),
            },
        );
        write_record(&d, &second).unwrap();
        assert_eq!(read_record(&d, "k").unwrap(), Some(second));
        let names: Vec<_> = fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["amend-k.json"]);
        assert_eq!(read_record(&d, "none").unwrap(), None);
        fs::write(d.join("amend-bad.json"), "{").unwrap();
        let e = read_record(&d, "bad").unwrap_err().to_string();
        assert!(e.contains("amend-bad.json"), "{e}");
    }

    const STORED: &str = "\
# a comment
version: 1
planned_at: 0123456789abcdef0123456789abcdef01234567
goal: goal.md
tasks:
  - key: a
    title: Old A
    why: old why
    change: [old change]
    limits: [old limit]
    done_when: [old done]
    paths: [a/old.rs]
  - key: b
    title: Old B
    why: old why b
    change: [change b]
    limits: [limit b]
    done_when: [done b]
    paths: [b/old.rs]
    needs: [a]
    backlog: [4]
";

    const NO_GOAL: &str = "\
version: 1
tasks:
  - key: b
    title: Old B
    why: old why b
    change: [change b]
    limits: [limit b]
    done_when: [done b]
    paths: [b/old.rs]
";

    fn new_task() -> String {
        r#"{"task":{"title":"New B","why":"new why","change":["nc"],"limits":["nl"],"done_when":["nd"],"paths":["b/new.rs"]}}"#.to_string()
    }

    fn rejected(text: &str, needle: &str) -> Vec<String> {
        match answer(STORED.as_bytes(), "b", text, 8).unwrap() {
            Answer::Rejected(r) => {
                assert!(!r.is_empty());
                assert!(r.iter().all(|l| !l.contains(['\n', '\r'])), "{r:?}");
                assert!(r.iter().any(|l| l.contains(needle)), "{needle:?} in {r:?}");
                r
            }
            o => panic!("expected a rejection, got {o:?}"),
        }
    }

    #[test]
    fn amends_one_task() {
        let before = plan::parse(STORED.as_bytes(), "p", 8).unwrap();
        let Answer::Amended(bytes) = answer(STORED.as_bytes(), "b", &new_task(), 8).unwrap() else {
            panic!("expected an amended plan");
        };
        let after = plan::parse(&bytes, "p", 8).unwrap();
        assert_eq!(after.version, before.version);
        assert_eq!(after.goal, before.goal);
        assert_eq!(after.planned_at, before.planned_at);
        assert_eq!(after.goal.as_deref(), Some("goal.md"));
        let b = &after.tasks[1];
        assert_eq!(b.key, "b");
        assert_eq!(b.title, "New B");
        assert_eq!(b.why, "new why");
        assert_eq!(b.change, ["nc"]);
        assert_eq!(b.limits, ["nl"]);
        assert_eq!(b.done_when, ["nd"]);
        assert_eq!(b.paths, ["b/new.rs"]);
        assert_eq!(b.needs, ["a"]);
        assert_eq!(b.backlog, [4]);
        assert_eq!(
            plan::task_hash(&after.tasks[0]).unwrap(),
            plan::task_hash(&before.tasks[0]).unwrap()
        );
    }

    #[test]
    fn amendment_keeps_criteria_from() {
        let stored = STORED.replace("goal: goal.md\n", "goal: goal.md\ncriteria_from: goal\n")
            + "criteria:\n  - id: C1\n    text: One\n    tasks: [b]\n";
        let Answer::Amended(bytes) = answer(stored.as_bytes(), "b", &new_task(), 8).unwrap() else {
            panic!("expected an amended plan");
        };
        let after = plan::parse(&bytes, "p", 8).unwrap();
        assert_eq!(after.criteria_from.as_deref(), Some("goal"));
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains("criteria_from: goal\n"), "{s}");
    }

    #[test]
    fn no_goal_and_no_planned_at_stay_absent() {
        let Answer::Amended(bytes) = answer(NO_GOAL.as_bytes(), "b", &new_task(), 8).unwrap()
        else {
            panic!("expected an amended plan");
        };
        let after = plan::parse(&bytes, "p", 8).unwrap();
        assert!(after.goal.is_none() && after.planned_at.is_none());
        let s = String::from_utf8(bytes).unwrap();
        assert!(!s.contains("goal") && !s.contains("planned_at"), "{s}");
        assert!(
            after.base_branch.is_none() && !s.contains("base_branch"),
            "{s}"
        );
    }

    #[test]
    fn amendment_keeps_base_branch() {
        let stored = STORED.replace("goal: goal.md\n", "goal: goal.md\nbase_branch: poc\n");
        let Answer::Amended(bytes) = answer(stored.as_bytes(), "b", &new_task(), 8).unwrap() else {
            panic!("expected an amended plan");
        };
        let after = plan::parse(&bytes, "p", 8).unwrap();
        assert_eq!(after.base_branch.as_deref(), Some("poc"));
    }

    #[test]
    fn none_is_one_line() {
        let out = answer(STORED.as_bytes(), "b", r#"{"none":"a\n b"}"#, 8).unwrap();
        assert_eq!(out, Answer::None("a b".to_string()));
    }

    #[test]
    fn r1_not_json() {
        rejected("{", "the answer is not JSON: ");
        rejected(r#"{"none":"a","none":"b"}"#, "the answer is not JSON: ");
    }

    #[test]
    fn r2_not_an_object() {
        rejected("[1]", "the answer must be one JSON object");
    }

    #[test]
    fn r3_unknown_members() {
        rejected(
            r#"{"x":1}"#,
            r#"the answer has the member "x", which the schema does not have"#,
        );
        let r = rejected(r#"{"x":1,"y":2}"#, r#"the member "x""#);
        assert_eq!(
            r,
            [
                r#"the answer has the member "x", which the schema does not have"#,
                r#"the answer has the member "y", which the schema does not have"#,
            ]
        );
    }

    #[test]
    fn r4_both_or_neither() {
        let both = format!(r#"{{"none":"x",{}"#, &new_task()[1..]);
        rejected(&both, "the answer has both task and none");
        rejected("{}", "the answer has neither task nor none");
    }

    #[test]
    fn r5_none_not_a_string() {
        rejected(r#"{"none":3}"#, "none must be a string");
    }

    #[test]
    fn r6_none_empty() {
        rejected(r#"{"none":" \n "}"#, "none must not be empty");
    }

    #[test]
    fn r7_task_not_an_object() {
        rejected(r#"{"task":[]}"#, "task must be an object");
    }

    #[test]
    fn r8_unknown_task_members() {
        let t = new_task().replace(r#""title""#, r#""key":"b","needs":[],"title""#);
        let r = rejected(
            &t,
            r#"task has the member "key", which the schema does not have"#,
        );
        assert_eq!(
            r,
            [
                r#"task has the member "key", which the schema does not have"#,
                r#"task has the member "needs", which the schema does not have"#,
            ]
        );
    }

    #[test]
    fn r9_missing_or_wrong_type() {
        rejected(r#"{"task":{"title":"t"}}"#, "task: missing field");
        let t = new_task().replace(r#""why":"new why""#, r#""why":["x"]"#);
        rejected(&t, "task: ");
    }

    #[test]
    fn r10_plan_refuses() {
        let t = new_task().replace("New B", &"x".repeat(73));
        rejected(&t, "title must be one non-empty line of at most 72 bytes");
    }

    #[test]
    fn r11_same_render() {
        let same = r#"{"task":{"title":"Old B","why":"old why b","change":["change b"],"limits":["limit b"],"done_when":["done b"],"paths":["b/old.rs"]}}"#;
        rejected(same, "the reworded task renders the same as before");
        let spaced = same.replace("old why b", "old why b \\n");
        rejected(&spaced, "the reworded task renders the same as before");
    }

    #[test]
    fn caller_errors() {
        assert!(answer(STORED.as_bytes(), "zz", &new_task(), 8).is_err());
        assert!(answer(b"version: [", "b", &new_task(), 8).is_err());
    }

    #[test]
    fn schema_shape() {
        let s = answer_schema();
        let props = s["properties"].as_object().unwrap();
        assert_eq!(props.keys().collect::<Vec<_>>(), ["none", "task"]);
        let mut req: Vec<&str> = s["properties"]["task"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        req.sort();
        assert_eq!(
            req,
            ["change", "done_when", "limits", "paths", "title", "why"]
        );
    }
}

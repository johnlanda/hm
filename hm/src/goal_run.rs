//! `hm plan --goal` as one recorded run: what the command prints, and how the
//! run ended, written to the run's folder.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;

use crate::plan_run::{Ended, PlanRun};
use crate::planner::{self, Planned};

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Plan `goal` in `repo`, print the result to `out` and `err`, record how the
/// run ended in `run` and return the exit code: 0 stored, 2 questions, 1
/// otherwise. A failure to record is printed to `err` and changes no code.
pub fn execute(
    repo: &Path,
    run: &PlanRun,
    goal: &[u8],
    out: &mut dyn Write,
    err: &mut dyn Write,
    path: Option<&OsStr>,
    base: Option<&str>,
) -> u8 {
    let finish_errors = RefCell::new(Vec::new());
    let finish = |ended: Ended| {
        if let Err(e) = run.finish(&ended) {
            finish_errors.borrow_mut().push(format!("{e:#}"));
        }
    };
    let planned = planner::plan_goal(
        goal,
        repo,
        path,
        Some(&run.events_path()),
        Some(run.id()),
        base,
        |id| {
            let _ = writeln!(out, "{id}");
            let _ = out.flush();
            finish(Ended::Stored {
                plan: id.to_string(),
            });
        },
    );
    let code = match planned {
        Ok(Planned::Stored {
            id,
            summary,
            unnamed,
        }) => {
            let _ = write!(out, "{summary}");
            if !unnamed.is_empty() {
                let list: Vec<String> = unnamed.iter().map(u32::to_string).collect();
                let _ = writeln!(out, "backlog entries no task names: {}", list.join(", "));
            }
            // The review is advisory: whatever it does, the exit is 0.
            match crate::plan_review::review(repo, &id, path) {
                Ok(record) => {
                    let _ = write!(out, "{}", crate::plan_review::describe(&record));
                }
                Err(e) => {
                    let _ = writeln!(out, "review: failed: {}", one_line(&format!("{e:#}")));
                }
            }
            0
        }
        Ok(Planned::Questions(questions)) => {
            for q in &questions {
                let _ = writeln!(out, "{q}");
            }
            finish(Ended::Questions(questions));
            2
        }
        Ok(Planned::Rejected(reasons)) => {
            for r in &reasons {
                let _ = writeln!(err, "hm: {r}");
            }
            finish(Ended::Failed {
                reason: reasons.join("; "),
            });
            1
        }
        Err(e) => {
            let _ = writeln!(err, "hm: {e:#}");
            finish(Ended::Failed {
                reason: one_line(&format!("{e:#}")),
            });
            1
        }
    };
    let _ = out.flush();
    for e in finish_errors.into_inner() {
        let _ = writeln!(err, "hm: {e}");
    }
    code
}

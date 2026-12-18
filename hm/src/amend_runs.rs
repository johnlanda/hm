//! `hm work` starts `hm plan amend` for a stalled task that is eligible for a
//! proposal and has no current record, one run at a time.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result};
use rusqlite::Connection;

use crate::proposal::{self, Check, State};
use crate::{git, plan};

/// Runs a process starts for one proposal key, at most.
const MAX_TRIES: u32 = 3;

/// The running proposal child of a supervisor, and what it has said.
#[derive(Default)]
pub struct Proposer {
    /// Plan, task, proposal key and the child.
    child: Option<(String, String, String, Child)>,
    /// How many runs this process started for each proposal key.
    pub tries: BTreeMap<String, u32>,
    /// The line last printed for each (plan, task).
    said: BTreeMap<(String, String), String>,
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Proposer {
    pub fn running(&self) -> bool {
        self.child.is_some()
    }

    /// The keys this process will not start again.
    pub fn exhausted_keys(&self) -> BTreeSet<String> {
        self.tries
            .iter()
            .filter(|(_, n)| **n >= MAX_TRIES)
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Whether the child has ended; says so when it has.
    pub fn reap(&mut self) -> Result<bool> {
        let Some((plan_id, task, _, child)) = &mut self.child else {
            return Ok(false);
        };
        let Some(status) = child.try_wait()? else {
            return Ok(false);
        };
        eprintln!("hm work: the proposal run for {task} of {plan_id} ended: {status}");
        self.child = None;
        Ok(true)
    }

    /// Look at every stalled task of `plans`, in order, and start a run for
    /// one that is eligible and has no current record.
    pub fn pass(
        &mut self,
        conn: &Connection,
        repo: &Path,
        exe: &Path,
        plans: &[String],
    ) -> Result<()> {
        self.reap()?;
        let mut visited = BTreeSet::new();
        for plan_id in plans {
            for task in proposal::stalled_keys(conn, plan_id)? {
                let slot = (plan_id.clone(), task.clone());
                visited.insert(slot.clone());
                let why = match proposal::check_in(conn, repo, plan_id, &task) {
                    Ok(Check::Branch(l)) => Some(l),
                    Err(e) => Some(one_line(&format!("{e:#}"))),
                    Ok(Check::No(_)) => None,
                    Ok(Check::Eligible(stall)) => match proposal::state(repo, &stall) {
                        Err(e) => Some(one_line(&format!("{e:#}"))),
                        Ok(state) => self.eligible(repo, exe, &stall, state)?,
                    },
                };
                match why {
                    Some(l) => {
                        if self.said.get(&slot) != Some(&l) {
                            eprintln!("hm work: no proposal for {task} of {plan_id}: {l}");
                            self.said.insert(slot, l);
                        }
                    }
                    None => {
                        self.said.remove(&slot);
                    }
                }
            }
        }
        self.said.retain(|k, _| visited.contains(k));
        Ok(())
    }

    /// An eligible stall: the line to say when its key is exhausted, else
    /// start a run if none is going and the key may be tried.
    fn eligible(
        &mut self,
        repo: &Path,
        exe: &Path,
        stall: &proposal::Stall,
        state: State,
    ) -> Result<Option<String>> {
        let key = &stall.key;
        let tries = self.tries.get(key).copied().unwrap_or(0);
        let own = self.child.as_ref().is_some_and(|c| &c.2 == key);
        if tries >= MAX_TRIES && !own && state == State::None {
            return Ok(Some(format!(
                "the proposal run ended {MAX_TRIES} times without a record"
            )));
        }
        if self.child.is_none() && tries < MAX_TRIES && state == State::None {
            self.start(repo, exe, stall)?;
        }
        Ok(None)
    }

    fn start(&mut self, repo: &Path, exe: &Path, stall: &proposal::Stall) -> Result<()> {
        let (plan_id, task) = (&stall.plan_id, &stall.task);
        let log_path = plan::stored_dir(repo, plan_id)?.join("amend.log");
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .with_context(|| format!("cannot open {}", log_path.display()))?;
        let mut cmd = Command::new(exe);
        cmd.args(["plan", "amend", plan_id, task])
            .arg("--repo")
            .arg(repo);
        git::clear_repo_env(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .process_group(0);
        eprintln!("hm work: proposing a rewording of {task} of {plan_id}");
        let child = cmd
            .spawn()
            .with_context(|| format!("cannot start {}", exe.display()))?;
        *self.tries.entry(stall.key.clone()).or_insert(0) += 1;
        self.child = Some((plan_id.clone(), task.clone(), stall.key.clone(), child));
        Ok(())
    }
}

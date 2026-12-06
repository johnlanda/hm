//! Report a thread's progress to Herdr, a terminal workspace manager, when
//! `hm` runs in one of its panes.
//!
//! Herdr is only a viewer: no failure or delay here may change the thread, its
//! exit code or its stored state. The calls are made in order by a worker
//! thread, so a slow `herdr` never holds up the engine.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::proc;

/// How long one `herdr` call may take.
const LIMIT: Duration = Duration::from_secs(2);

/// Reports to one Herdr pane, or does nothing when `hm` is not in one.
pub struct Reporter {
    target: Option<Target>,
    last_seq: u128,
    finished: bool,
}

struct Target {
    pane: OsString,
    jobs: Option<mpsc::Sender<Vec<OsString>>>,
    worker: JoinHandle<()>,
}

impl Reporter {
    /// Active only when `HERDR_ENV` is exactly `1` and `HERDR_PANE_ID` is
    /// not empty. The program is `herdr`, or `HM_HERDR` when set.
    pub fn from_env() -> Reporter {
        let on = std::env::var_os("HERDR_ENV").is_some_and(|v| v == "1");
        let pane = std::env::var_os("HERDR_PANE_ID").filter(|p| !p.is_empty());
        let target = pane.filter(|_| on).and_then(|pane| {
            let program = std::env::var_os("HM_HERDR").unwrap_or_else(|| "herdr".into());
            let (jobs, queue) = mpsc::channel::<Vec<OsString>>();
            let spawned = thread::Builder::new().name("herdr".into()).spawn(move || {
                let mut warned = false;
                for args in queue {
                    let mut cmd = Command::new(&program);
                    cmd.args(args);
                    let ok = proc::run(cmd, LIMIT).is_ok_and(|d| d.success());
                    if !ok && !warned {
                        warned = true;
                        eprintln!("herdr reporting failed; continuing");
                    }
                }
            });
            match spawned {
                Ok(worker) => Some(Target {
                    pane,
                    jobs: Some(jobs),
                    worker,
                }),
                Err(_) => {
                    eprintln!("herdr reporting failed; continuing");
                    None
                }
            }
        });
        Reporter {
            target,
            last_seq: 0,
            finished: false,
        }
    }

    /// The loop of thread `id` is starting.
    pub fn started(&mut self, id: &str) {
        let title = format!("hm {id}");
        self.call(&["report-metadata"], &["--title", &title]);
        self.agent("working", "started");
    }

    /// One step line, with the text that follows `hm: `.
    pub fn step(&mut self, text: &str) {
        self.agent("working", text);
    }

    /// The thread finished approved at `commit`.
    pub fn approved(&mut self, id: &str, commit: &str) {
        self.finished = true;
        let short: String = commit.chars().take(10).collect();
        self.agent("idle", &format!("approved {short}"));
        self.send(
            ["notification", "show", &format!("hm {id}: approved")],
            &["--sound", "done"],
        );
    }

    /// The thread finished stalled, for `reason`.
    pub fn stalled(&mut self, id: &str, reason: &str) {
        self.finished = true;
        self.agent("blocked", &format!("stalled: {reason}"));
        self.send(
            ["notification", "show", &format!("hm {id}: stalled")],
            &["--body", reason, "--sound", "request"],
        );
    }

    /// `hm` is leaving with an error. Does nothing once the thread finished.
    pub fn stopped(&mut self) {
        if !self.finished {
            self.agent("unknown", "hm stopped");
        }
    }

    fn agent(&mut self, state: &str, message: &str) {
        self.call(&["report-agent"], &["--state", state, "--message", message]);
    }

    /// A `herdr pane <sub> <pane> --source hm --agent hm <extra> --seq N` call.
    fn call(&mut self, sub: &[&str], extra: &[&str]) {
        let Some(target) = &self.target else { return };
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        self.last_seq = ms.max(self.last_seq + 1);
        let mut args: Vec<OsString> = vec!["pane".into()];
        args.extend(sub.iter().map(OsString::from));
        args.push(target.pane.clone());
        args.extend(["--source", "hm", "--agent", "hm"].map(OsString::from));
        args.extend(extra.iter().map(OsString::from));
        args.push("--seq".into());
        args.push(self.last_seq.to_string().into());
        self.enqueue(args);
    }

    fn send(&mut self, head: [&str; 3], extra: &[&str]) {
        let mut args: Vec<OsString> = head.iter().map(OsString::from).collect();
        args.extend(extra.iter().map(OsString::from));
        self.enqueue(args);
    }

    fn enqueue(&self, args: Vec<OsString>) {
        if let Some(jobs) = self.target.as_ref().and_then(|t| t.jobs.as_ref()) {
            let _ = jobs.send(args);
        }
    }
}

const PANEL_FILES: [(&str, &str); 2] = [
    ("main.js", include_str!("../herdr/mod/main.js")),
    ("mod.json", include_str!("../herdr/mod/mod.json")),
];

/// `hm herdr install`: copy the compiled-in panel to `<mods dir>/hm`, then
/// run `herdr-app check` on it. Returns the exit code.
pub fn install(mods_dir: &Path, force: bool) -> anyhow::Result<u8> {
    use anyhow::{Context, bail};
    if !mods_dir.is_dir() {
        bail!(
            "{} does not exist; is the Herdr app installed?",
            mods_dir.display()
        );
    }
    let target = mods_dir.join("hm");
    if target.exists() {
        if is_current(&target) {
            println!("hm: Herdr panel already installed at {}", target.display());
            return Ok(0);
        }
        if !force {
            bail!(
                "{} differs from this build's panel; pass --force to replace it",
                target.display()
            );
        }
    } else {
        std::fs::create_dir(&target).with_context(|| format!("creating {}", target.display()))?;
    }
    for (name, text) in PANEL_FILES {
        let path = target.join(name);
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    }
    if !on_path("herdr-app") {
        println!(
            "hm: installed the Herdr panel at {} (not checked: herdr-app not found)",
            target.display()
        );
        return Ok(0);
    }
    match Command::new("herdr-app").arg("check").arg(&target).output() {
        Ok(out) if out.status.success() => {
            println!("hm: installed the Herdr panel at {}", target.display());
            Ok(0)
        }
        Ok(out) => {
            print!("{}", String::from_utf8_lossy(&out.stdout));
            print!("{}", String::from_utf8_lossy(&out.stderr));
            Ok(1)
        }
        // Found on PATH but could not start (for example, its interpreter is missing).
        Err(e) => Err(e).context("running herdr-app"),
    }
}

/// Whether a file called `name` is in a directory of `PATH`.
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|dir| dir.join(name).is_file()))
}

/// Whether both panel files in the folder hold these bytes.
fn is_current(target: &Path) -> bool {
    PANEL_FILES
        .iter()
        .all(|(name, text)| std::fs::read(target.join(name)).is_ok_and(|b| b == text.as_bytes()))
}

impl Drop for Reporter {
    /// Let queued reports go out, but never hold `hm` up for long.
    fn drop(&mut self) {
        let Some(mut target) = self.target.take() else {
            return;
        };
        drop(target.jobs.take());
        // Each call is limited, so the queue drains in bounded time.
        let _ = target.worker.join();
    }
}

//! Herdr reporting, through the binary: `hm resume` on a stored thread, with
//! a fake `herdr` (through `HM_HERDR`) that records its arguments.

mod common;

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

use common::*;

type Call = Vec<String>;

struct Fixture {
    h: Harness,
    fake: PathBuf,
    calls: PathBuf,
}

impl Fixture {
    /// A thread that is approved (`approved`) or not started yet, which
    /// stalls at its deadline when resumed.
    fn new(approved: bool, fake_exit: i32) -> Fixture {
        let mut h = Harness::new();
        if approved {
            let rr = h.first_request();
            let g = h.claim(rr);
            h.accept(approval("rev1", rr, g, "c1"));
        }
        let dir = h.dir().to_path_buf();
        let (repo, worktree, base) = thread_repo(&dir);
        std::fs::write(
            dir.join("run.json"),
            serde_json::json!({
                "id": TID, "repo": repo, "worktree": worktree,
                "branch": "hm/t1", "base_commit": base, "task": "Implement the thing.",
                "gate": "true", "allow": [], "model": "sonnet",
                "builder": "b1", "reviewer": "rev1", "lease_secs": 100, "deadline": DEADLINE,
            })
            .to_string(),
        )
        .unwrap();
        let calls = dir.join("herdr-calls");
        let fake = dir.join("fake-herdr");
        // One argument per line, a `--` line after each call.
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{0}'; done\n\
                 echo '--' >> '{0}'\nexit {fake_exit}\n",
                calls.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        Fixture { h, fake, calls }
    }

    fn command(&self, args: &[&OsStr], env: &[(&str, &OsStr)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hm"));
        cmd.args(args)
            .env_remove("HERDR_ENV")
            .env_remove("HERDR_PANE_ID")
            .env("HM_HERDR", &self.fake);
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }

    fn resume(&self, env: &[(&str, &str)]) -> Output {
        let env: Vec<(&str, &OsStr)> = env.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        self.command(
            &[
                OsStr::new("resume"),
                OsStr::new("--run-dir"),
                self.h.dir().as_os_str(),
            ],
            &env,
        )
    }

    fn calls(&self) -> Vec<Call> {
        let bytes = std::fs::read(&self.calls).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        let mut calls = vec![];
        let mut current = vec![];
        for line in text.lines() {
            if line == "--" {
                calls.push(std::mem::take(&mut current));
            } else {
                current.push(line.to_string());
            }
        }
        calls
    }
}

/// The argument after `name`.
fn flag<'a>(call: &'a Call, name: &str) -> &'a str {
    let at = call.iter().position(|a| a == name).expect(name);
    &call[at + 1]
}

fn is_agent(call: &Call, state: &str) -> bool {
    call[..2] == ["pane", "report-agent"] && flag(call, "--state") == state
}

const IN_PANE: [(&str, &str); 2] = [("HERDR_ENV", "1"), ("HERDR_PANE_ID", "p7")];

#[test]
fn not_called_outside_herdr() {
    let f = Fixture::new(true, 0);
    for env in [
        vec![],
        vec![("HERDR_ENV", "1")],
        vec![("HERDR_ENV", "1"), ("HERDR_PANE_ID", "")],
        vec![("HERDR_ENV", "true"), ("HERDR_PANE_ID", "p7")],
        vec![("HERDR_PANE_ID", "p7")],
    ] {
        let out = f.resume(&env);
        assert_eq!(out.status.code(), Some(0));
    }
    assert!(f.calls().is_empty());
}

#[test]
fn approved_thread_is_reported() {
    let f = Fixture::new(true, 0);
    let out = f.resume(&IN_PANE);
    assert_eq!(out.status.code(), Some(0));
    let calls = f.calls();
    let n = calls.len();
    assert_eq!(
        calls[0][..8],
        [
            "pane",
            "report-metadata",
            "p7",
            "--source",
            "hm",
            "--agent",
            "hm",
            "--title"
        ]
    );
    assert_eq!(flag(&calls[0], "--title"), "hm t1");
    assert!(is_agent(&calls[1], "working"));
    assert_eq!(flag(&calls[1], "--message"), "started");
    assert!(calls[2..n - 2].iter().all(|c| is_agent(c, "working")));
    assert!(n > 4);
    assert!(is_agent(&calls[n - 2], "idle"));
    assert_eq!(flag(&calls[n - 2], "--message"), "approved c1");
    assert_eq!(
        calls[n - 1],
        ["notification", "show", "hm t1: approved", "--sound", "done"]
    );
    assert_eq!(calls.iter().filter(|c| c[0] == "notification").count(), 1);
    for c in &calls[..n - 1] {
        assert_eq!(flag(c, "--source"), "hm");
        assert_eq!(flag(c, "--agent"), "hm");
    }

    // Each step message is exactly the text of a stderr step line.
    let err = String::from_utf8_lossy(&out.stderr);
    let steps: Vec<&str> = err.lines().filter_map(|l| l.strip_prefix("hm: ")).collect();
    let messages: Vec<&str> = calls[2..n - 2]
        .iter()
        .map(|c| flag(c, "--message"))
        .collect();
    assert!(!messages.is_empty());
    assert_eq!(messages, steps);
    assert!(messages.iter().any(|m| m.contains(' ')));

    // Strictly increasing sequence numbers.
    let seqs: Vec<u128> = calls[..n - 1]
        .iter()
        .map(|c| flag(c, "--seq").parse().unwrap())
        .collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
}

#[test]
fn stalled_thread_is_reported() {
    let f = Fixture::new(false, 0);
    let out = f.resume(&IN_PANE);
    assert_eq!(out.status.code(), Some(2));
    let calls = f.calls();
    let n = calls.len();
    assert!(is_agent(&calls[n - 2], "blocked"));
    assert_eq!(flag(&calls[n - 2], "--message"), "stalled: deadline_passed");
    assert_eq!(
        calls[n - 1],
        [
            "notification",
            "show",
            "hm t1: stalled",
            "--body",
            "deadline_passed",
            "--sound",
            "request"
        ]
    );
}

#[test]
fn a_failing_herdr_changes_nothing_and_warns_once() {
    for (approved, code) in [(true, 0), (false, 2)] {
        let f = Fixture::new(approved, 1);
        let out = f.resume(&IN_PANE);
        assert_eq!(out.status.code(), Some(code));
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            err.matches("herdr reporting failed; continuing").count(),
            1,
            "{err}"
        );
        assert!(f.calls().len() > 2);
    }
}

#[test]
fn a_missing_herdr_changes_nothing_and_warns_once() {
    let f = Fixture::new(true, 0);
    let out = f.resume(&[
        ("HERDR_ENV", "1"),
        ("HERDR_PANE_ID", "p7"),
        ("HM_HERDR", "/nonexistent/herdr"),
    ]);
    assert_eq!(out.status.code(), Some(0));
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(err.matches("herdr reporting failed").count(), 1);
}

#[test]
fn an_error_before_the_loop_is_reported_as_stopped() {
    let f = Fixture::new(true, 0);
    let missing = f.h.dir().join("no-such-run");
    let out = f.command(
        &[
            OsStr::new("resume"),
            OsStr::new("--run-dir"),
            missing.as_os_str(),
        ],
        &[
            ("HERDR_ENV", OsStr::new("1")),
            ("HERDR_PANE_ID", OsStr::new("p7")),
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    let calls = f.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(is_agent(&calls[0], "unknown"));
    assert_eq!(flag(&calls[0], "--message"), "hm stopped");
}

#[test]
fn a_pane_id_that_is_not_utf8_is_passed_through() {
    let f = Fixture::new(true, 0);
    let pane = OsStr::from_bytes(b"p\xff7");
    let out = f.command(
        &[
            OsStr::new("resume"),
            OsStr::new("--run-dir"),
            f.h.dir().as_os_str(),
        ],
        &[("HERDR_ENV", OsStr::new("1")), ("HERDR_PANE_ID", pane)],
    );
    assert_eq!(out.status.code(), Some(0));
    let raw = std::fs::read(&f.calls).unwrap();
    // The pane is the third argument of the first call, byte for byte.
    assert!(
        raw.starts_with(b"pane\nreport-metadata\np\xff7\n"),
        "{raw:?}"
    );
}

#[test]
fn an_option_error_is_reported_as_stopped() {
    let f = Fixture::new(true, 0);
    let out = f.command(
        &[OsStr::new("resume"), OsStr::new("--run-dir")],
        &[
            ("HERDR_ENV", OsStr::new("1")),
            ("HERDR_PANE_ID", OsStr::new("p7")),
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    let calls = f.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(flag(&calls[0], "--message"), "hm stopped");
}

#[test]
fn queued_reports_are_all_sent_before_exit() {
    let f = Fixture::new(true, 0);
    // A slow herdr: every call takes a moment.
    std::fs::write(
        &f.fake,
        format!(
            "#!/bin/sh\nsleep 1\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{0}'; done\n\
             echo '--' >> '{0}'\n",
            f.calls.display()
        ),
    )
    .unwrap();
    let out = f.resume(&IN_PANE);
    assert_eq!(out.status.code(), Some(0));
    let calls = f.calls();
    assert_eq!(calls.last().unwrap()[0], "notification");
}

// `hm herdr install`.

const MAIN_JS: &str = include_str!("../herdr/mod/main.js");
const MOD_JSON: &str = include_str!("../herdr/mod/mod.json");

#[test]
fn panel_shows_the_review_count_of_a_plan() {
    assert!(MAIN_JS.contains("function reviewCount(plan)"));
    assert!(MAIN_JS.contains("`review ${plan.reviews.count} of ${plan.reviews.limit}`"));
}

#[test]
fn panel_shows_the_base_branch_of_a_plan_after_its_id() {
    let start = MAIN_JS.find("  planBlock(t, plan) {").expect("planBlock");
    let end = MAIN_JS[start..].find("\n  }\n").expect("end of planBlock") + start;
    let block = &MAIN_JS[start..end];
    assert!(block.contains("const onBase = typeof plan.base_branch === \"string\";"));
    // Both the head row and the finished row show it, right after the id.
    let shown = "el.child(div().text_size(12).text_color(t.dim).child(`on ${plan.base_branch}`))";
    let finished = "el.child(div().child(`on ${plan.base_branch}`))";
    let head = block.find(shown).expect("head row");
    assert!(block.find("child(plan.id))").unwrap() < head);
    let row = block.find(finished).expect("finished row");
    assert!(block.find(".child(div().child(plan.id))").unwrap() < row);
}

#[test]
fn panel_looks_at_the_queue_after_cancel_and_pr() {
    assert!(
        MAIN_JS.contains(
            "p.dialog === \"cancel\" || p.dialog === \"pr\") await this.startIfNeeded(p);"
        )
    );
}

#[test]
fn approve_dialog_lists_the_criteria_between_the_forecast_and_the_tasks() {
    let at = |needle: &str| {
        MAIN_JS
            .find(needle)
            .unwrap_or_else(|| panic!("main.js lacks {needle}"))
    };
    let context = at("\"Context (not part of what you approve):\"");
    let forecast = at("lines.push(d.forecast.summary, d.forecast.note, \"\")");
    let heading = at("lines.push(\"Criteria (what you approve):\")");
    let tasks = at("lines.push(\"Tasks:\")");
    assert!(context < forecast && forecast < heading && heading < tasks);
    let block = &MAIN_JS[heading..tasks];
    assert!(MAIN_JS[forecast..heading].contains("Array.isArray(d.criteria) && d.criteria.length"));
    assert!(block.contains("`  ${c.id}  ${c.text}`"));
    assert!(block.contains("`    tasks: ${c.tasks.join(\", \")}`"));
    assert!(block.contains("`    already: ${c.already}`"));
    assert!(block.contains("lines.push(\"\")"));
}

struct Install {
    dir: TempDir,
}

impl Install {
    fn new() -> Install {
        let dir = TempDir::new("install");
        std::fs::create_dir(dir.0.join("mods")).unwrap();
        std::fs::create_dir(dir.0.join("bin")).unwrap();
        Install { dir }
    }

    fn mods(&self) -> PathBuf {
        self.dir.0.join("mods")
    }

    fn target(&self) -> PathBuf {
        self.mods().join("hm")
    }

    /// A `herdr-app` that records its arguments and exits `code`.
    fn stub(&self, code: i32) {
        let path = self.dir.0.join("bin/herdr-app");
        let log = self.dir.0.join("app-calls");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\necho check-output\nexit {code}\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn app_calls(&self) -> String {
        std::fs::read_to_string(self.dir.0.join("app-calls")).unwrap_or_default()
    }

    fn run(&self, extra: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_hm"))
            .args(["herdr", "install", "--mods-dir"])
            .arg(self.mods())
            .args(extra)
            .env("PATH", self.dir.0.join("bin"))
            .output()
            .unwrap()
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn install_writes_the_panel_and_checks_it() {
    let i = Install::new();
    i.stub(0);
    let out = i.run(&[]);
    assert_eq!(out.status.code(), Some(0));
    let target = i.target();
    assert_eq!(
        stdout(&out),
        format!("hm: installed the Herdr panel at {}\n", target.display())
    );
    assert_eq!(
        std::fs::read_to_string(target.join("main.js")).unwrap(),
        MAIN_JS
    );
    assert_eq!(
        std::fs::read_to_string(target.join("mod.json")).unwrap(),
        MOD_JSON
    );
    assert_eq!(i.app_calls(), format!("check {}\n", target.display()));
}

#[test]
fn install_twice_says_already_installed() {
    let i = Install::new();
    i.stub(0);
    assert_eq!(i.run(&[]).status.code(), Some(0));
    let out = i.run(&[]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        stdout(&out),
        format!(
            "hm: Herdr panel already installed at {}\n",
            i.target().display()
        )
    );
    assert_eq!(i.app_calls().lines().count(), 1);
}

#[test]
fn install_refuses_a_changed_file_without_force() {
    let i = Install::new();
    i.stub(0);
    i.run(&[]);
    let main = i.target().join("main.js");
    std::fs::write(&main, "edited").unwrap();
    let out = i.run(&[]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        format!(
            "hm: {} differs from this build's panel; pass --force to replace it\n",
            i.target().display()
        )
    );
    assert_eq!(std::fs::read_to_string(&main).unwrap(), "edited");
}

#[test]
fn install_force_replaces_a_changed_file() {
    let i = Install::new();
    i.stub(0);
    i.run(&[]);
    let main = i.target().join("main.js");
    std::fs::write(&main, "edited").unwrap();
    std::fs::write(i.target().join("other"), "keep").unwrap();
    let out = i.run(&["--force"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(&main).unwrap(), MAIN_JS);
    assert_eq!(
        std::fs::read_to_string(i.target().join("other")).unwrap(),
        "keep"
    );
}

fn add_app_files(i: &Install) {
    std::fs::write(i.target().join("jsconfig.json"), "{}").unwrap();
    std::fs::write(i.target().join("gpui-kit.d.ts"), "declare").unwrap();
}

fn app_files_kept(i: &Install) {
    let t = i.target();
    assert_eq!(
        std::fs::read_to_string(t.join("jsconfig.json")).unwrap(),
        "{}"
    );
    assert_eq!(
        std::fs::read_to_string(t.join("gpui-kit.d.ts")).unwrap(),
        "declare"
    );
}

#[test]
fn files_written_by_the_app_do_not_count_as_a_difference() {
    let i = Install::new();
    i.stub(0);
    i.run(&[]);
    add_app_files(&i);
    let out = i.run(&[]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).contains("already installed"));
    app_files_kept(&i);
}

#[test]
fn a_changed_file_is_still_refused_beside_the_app_files() {
    let i = Install::new();
    i.stub(0);
    i.run(&[]);
    add_app_files(&i);
    let main = i.target().join("main.js");
    std::fs::write(&main, "edited").unwrap();
    assert_eq!(i.run(&[]).status.code(), Some(1));
    assert_eq!(std::fs::read_to_string(&main).unwrap(), "edited");
    assert_eq!(i.run(&["--force"]).status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(&main).unwrap(), MAIN_JS);
    app_files_kept(&i);
}

#[test]
fn install_exits_1_when_the_check_fails() {
    let i = Install::new();
    i.stub(3);
    let out = i.run(&[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("check-output"));
    assert_eq!(
        std::fs::read_to_string(i.target().join("main.js")).unwrap(),
        MAIN_JS
    );
}

#[test]
fn install_without_herdr_app_is_not_checked() {
    let i = Install::new();
    let out = i.run(&[]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        stdout(&out),
        format!(
            "hm: installed the Herdr panel at {} (not checked: herdr-app not found)\n",
            i.target().display()
        )
    );
}

#[test]
fn install_needs_the_mods_dir() {
    let i = Install::new();
    let missing = i.dir.0.join("nope");
    let out = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["herdr", "install", "--mods-dir"])
        .arg(&missing)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        format!(
            "hm: {} does not exist; is the Herdr app installed?\n",
            missing.display()
        )
    );
}

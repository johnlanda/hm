//! Shared test harness: a store in a temporary folder and a manual clock.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use hm::invariants;
use hm::model::*;
use hm::store::Store;

/// Hand-edit a file of an approved plan: make it writable, then write it.
pub fn write_editable(path: impl AsRef<std::path::Path>, contents: impl AsRef<[u8]>) {
    use std::os::unix::fs::PermissionsExt;
    let path = path.as_ref();
    if path.exists() {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    std::fs::write(path, contents).unwrap();
}

/// Poll `f` every 10 ms until it returns `Some`, for at most 30 s; then panic naming `what`.
pub fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let start = std::time::Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(30),
            "{what}: not within 30 s"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

pub const TID: &str = "t1";
pub const LEASE: i64 = 100;
pub const DEADLINE: i64 = 10_000;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("hm-test-{label}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One thread with the model's Phase 1 bounds: 2 rounds, 2 gate failures,
/// 2 claims per message.
pub struct Harness {
    pub store: Store,
    pub now: i64,
    pub task: i64,
    dir: TempDir,
}

pub fn config() -> ThreadConfig {
    ThreadConfig {
        id: TID.to_string(),
        builder: "b1".to_string(),
        reviewer: "rev1".to_string(),
        task: "Implement the thing.".to_string(),
        deadline: DEADLINE,
        max_rounds: 2,
        max_gate_fails: 2,
        max_claims: 2,
    }
}

/// A repository in `dir/repo` with one commit and the thread's branch
/// `hm/t1` checked out in `dir/worktree`, as `hm run` leaves them. Returns
/// the repository, the worktree and the base commit. Signing is off.
pub fn thread_repo(dir: &std::path::Path) -> (PathBuf, PathBuf, String) {
    let repo = dir.join("repo");
    let worktree = dir.join("worktree");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "commit.gpgsign", "false"],
    ] {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["commit", "-q", "--allow-empty", "-m", "first"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let base = hm::git::create_worktree(&repo, &worktree, "hm/t1", "HEAD").unwrap();
    (repo, worktree, base)
}

impl Harness {
    pub fn new() -> Self {
        let dir = TempDir::new("store");
        let mut store = Store::open(dir.0.join("run.db")).unwrap();
        let task = store.create_thread(&config(), 0).unwrap();
        Harness {
            store,
            now: 1,
            task,
            dir,
        }
    }

    /// The folder holding `run.db`.
    pub fn dir(&self) -> &std::path::Path {
        &self.dir.0
    }

    /// Drop the connection and open the database again, as after a crash.
    pub fn restart(&mut self) {
        let path = self.dir.0.join("run.db");
        self.store = Store::open(&path).unwrap();
    }

    pub fn thread(&self) -> Thread {
        self.store.thread(TID).unwrap()
    }

    pub fn msg(&self, id: i64) -> Message {
        self.store.message(id).unwrap().unwrap()
    }

    pub fn outstanding(&self) -> Message {
        self.store.outstanding(TID).unwrap().unwrap()
    }

    pub fn notices(&self) -> Vec<Message> {
        self.store
            .messages(TID)
            .unwrap()
            .into_iter()
            .filter(|m| m.kind == Kind::Notice)
            .collect()
    }

    pub fn claim(&mut self, id: i64) -> i64 {
        self.store
            .claim(TID, id, "worker", self.now, LEASE)
            .unwrap()
            .unwrap()
    }

    /// Let every current lease run out.
    pub fn expire(&mut self) {
        self.now += LEASE + 1;
        self.store.expire_claims(TID, self.now).unwrap();
    }

    pub fn submit(&mut self, reply: Reply) -> Outcome<()> {
        self.store.submit(TID, &reply, self.now, true).unwrap()
    }

    pub fn accept(&mut self, reply: Reply) {
        assert_eq!(self.submit(reply), Ok(()));
    }

    pub fn reject(&mut self, reply: Reply, why: Rejection) {
        assert_eq!(self.submit(reply), Err(why));
    }

    pub fn gate(&mut self, gate_id: i64, pass: bool) -> Outcome<()> {
        self.store
            .gate_result(TID, gate_id, pass, "gate output", self.now)
            .unwrap()
    }

    /// Every invariant of the model that can be read from stored state.
    pub fn check(&self) {
        let bad = invariants::check(&self.store, TID).unwrap();
        assert!(bad.is_empty(), "invariants violated: {bad:#?}");
    }

    // ----------------------------------------------- shared scenario prefixes

    /// b1 claims the task and requests review of c1; gate attempt 1 is running.
    pub fn gating(&mut self) {
        let g = self.claim(self.task);
        self.accept(request("b1", self.task, g, "c1"));
    }

    /// The gate passes: returns the review request for c1 (round 1).
    pub fn first_request(&mut self) -> i64 {
        self.gating();
        assert_eq!(self.gate(1, true), Ok(()));
        self.outstanding().id
    }

    /// rev1 answers with feedback: returns the feedback message to b1.
    pub fn first_feedback(&mut self) -> (i64, i64) {
        let rr = self.first_request();
        let g = self.claim(rr);
        self.accept(feedback("rev1", rr, g, "c1"));
        (rr, self.outstanding().id)
    }

    /// b1 answers with c2 and gate attempt 2 passes: returns the first review
    /// request and the second (round 2).
    pub fn second_request(&mut self) -> (i64, i64) {
        let (rr1, fb) = self.first_feedback();
        let g = self.claim(fb);
        self.accept(request("b1", fb, g, "c2"));
        assert_eq!(self.gate(2, true), Ok(()));
        (rr1, self.outstanding().id)
    }
}

fn reply(from: &str, re: i64, generation: i64, kind: Kind, commit: &str) -> Reply {
    Reply {
        from: from.to_string(),
        in_reply_to: re,
        claim_gen: generation,
        kind,
        commit: commit.to_string(),
        body: format!("{} for {commit}", kind.as_str()),
    }
}

pub fn request(from: &str, re: i64, generation: i64, commit: &str) -> Reply {
    reply(from, re, generation, Kind::ReviewRequest, commit)
}

pub fn feedback(from: &str, re: i64, generation: i64, commit: &str) -> Reply {
    reply(from, re, generation, Kind::ReviewFeedback, commit)
}

pub fn approval(from: &str, re: i64, generation: i64, commit: &str) -> Reply {
    reply(from, re, generation, Kind::ReviewApproved, commit)
}

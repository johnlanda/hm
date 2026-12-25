//! The few Git operations the engine needs. Git is the authority on which
//! commit a worktree is at; the engine never takes an agent's word for it.

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::proc;

const LIMIT: Duration = Duration::from_secs(60);

fn git(dir: &Path, args: &[&str]) -> Result<proc::Finished> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    // The directory decides the repository, not the environment.
    clear_repo_env(&mut cmd);
    proc::run(cmd, LIMIT).with_context(|| format!("git {}", args.join(" ")))
}

fn git_ok(dir: &Path, args: &[&str]) -> Result<String> {
    let done = git(dir, args)?;
    if !done.success() {
        bail!("git {} failed: {}", args.join(" "), done.stderr.trim());
    }
    Ok(done.stdout.trim().to_string())
}

/// The full hash of the commit the worktree is at.
pub fn head(dir: &Path) -> Result<String> {
    git_ok(dir, &["rev-parse", "HEAD"])
}

/// Resolve any commit name to a full hash, or `None` if it is not a commit.
pub fn resolve(dir: &Path, name: &str) -> Result<Option<String>> {
    // A leading dash would be read as an option.
    if name.is_empty() || name.starts_with('-') {
        return Ok(None);
    }
    let done = git(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{name}^{{commit}}"),
        ],
    )?;
    Ok(done.success().then(|| done.stdout.trim().to_string()))
}

/// Remove the variables that make Git pick a repository other than the one
/// in the command's working directory.
pub fn clear_repo_env(cmd: &mut Command) {
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_CEILING_DIRECTORIES",
        "GIT_PREFIX",
    ] {
        cmd.env_remove(var);
    }
}

/// The repository's common Git directory, absolute. Every worktree of one
/// repository reports the same directory. `path` may be any folder or file
/// inside the repository or one of its worktrees.
pub fn common_dir(path: &Path) -> Result<PathBuf> {
    // A directory is searched from itself. Anything else is searched from the
    // folder that holds it, named as given: a symlink must not carry the
    // search into the repository its target lives in.
    // A link whose target is missing is still a path in the repository.
    let is_dir = match std::fs::metadata(path) {
        Ok(meta) => meta.is_dir(),
        Err(e) => {
            std::fs::symlink_metadata(path)
                .with_context(|| format!("{} does not exist ({e})", path.display()))?;
            false
        }
    };
    let start = if is_dir {
        path.to_path_buf()
    } else {
        match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        }
    };
    let dir = std::fs::canonicalize(&start)
        .with_context(|| format!("{} does not exist", start.display()))?;

    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(&dir)
        .args(["rev-parse", "--git-common-dir"])
        .stdin(Stdio::null());
    // The caller's path decides the repository, not the environment.
    clear_repo_env(&mut cmd);
    let out = cmd.output().context("git rev-parse --git-common-dir")?;
    if !out.status.success() {
        bail!(
            "{} is not inside a Git repository ({})",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    // Raw bytes: a path need not be UTF-8. Only Git's final newline goes.
    let mut raw = out.stdout;
    if raw.last() == Some(&b'\n') {
        raw.pop();
    }
    if raw.is_empty() {
        bail!("git gave no Git directory for {}", path.display());
    }
    // Relative output is relative to the directory git ran in.
    let common = dir.join(std::ffi::OsStr::from_bytes(&raw));
    std::fs::canonicalize(&common).with_context(|| format!("Git directory {}", common.display()))
}

/// The one push URL of the remote `name`: the output of
/// `git remote get-url --push --all`, which must be exactly one line.
/// `git push` sends to every push URL of a remote, so more than one is an
/// error, as is a remote that does not exist.
pub fn push_url(repo: &Path, name: &str) -> Result<String> {
    let mut urls = push_urls(repo, name)?;
    match urls.len() {
        1 if !urls[0].trim().is_empty() => Ok(urls.remove(0)),
        0 => bail!("remote {name} has no push URL"),
        1 => bail!("remote {name} has an empty push URL"),
        _ => bail!(
            "remote {name} has more than one push URL: {}",
            urls.join(", ")
        ),
    }
}

/// Every push URL of the remote `name`, one per line of
/// `git remote get-url --push --all`. A URL that is not valid UTF-8 cannot be
/// recorded exactly and is an error.
pub fn push_urls(repo: &Path, name: &str) -> Result<Vec<String>> {
    if name.is_empty() || name.starts_with('-') {
        bail!("{name:?} is not a remote name");
    }
    // Read as bytes: the decoding below must be exact, not lossy.
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(["remote", "get-url", "--push", "--all", name])
        .stdin(Stdio::null());
    clear_repo_env(&mut cmd);
    let done = cmd.output().context("git remote get-url --push --all")?;
    if !done.status.success() {
        bail!(
            "{name} is not a configured remote ({})",
            String::from_utf8_lossy(&done.stderr).trim()
        );
    }
    let text = String::from_utf8(done.stdout).map_err(|_| {
        anyhow::anyhow!(
            "a push URL of remote {name} is not valid UTF-8 and cannot be recorded exactly"
        )
    })?;
    Ok(text.lines().map(String::from).collect())
}

/// Hash `bytes` as a Git blob with `git hash-object --stdin`; writes nothing.
pub fn hash_bytes(repo: &Path, bytes: &[u8]) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo);
    hash_stdin(cmd, None, bytes)
}

/// Like `hash_bytes`, but always a SHA-1 Git blob hash (40 hex characters)
/// whatever object format any repository uses: Git runs in the temporary
/// directory with discovery stopped there, so it finds no repository and
/// uses its default format.
pub fn hash_bytes_sha1(bytes: &[u8]) -> Result<String> {
    let dir = std::env::temp_dir();
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(&dir);
    hash_stdin(cmd, dir.parent(), bytes)
}

fn hash_stdin(mut cmd: Command, ceiling: Option<&Path>, bytes: &[u8]) -> Result<String> {
    use std::io::Write;
    cmd.args(["hash-object", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    clear_repo_env(&mut cmd);
    if let Some(c) = ceiling {
        cmd.env("GIT_CEILING_DIRECTORIES", c);
    }
    let mut child = cmd.spawn().context("git hash-object --stdin")?;
    let mut stdin = child.stdin.take().expect("stdin was piped");
    // Written from another thread so a large input cannot block on the pipes.
    let input = bytes.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child
        .wait_with_output()
        .context("git hash-object --stdin")?;
    let _ = writer.join();
    if !out.status.success() {
        bail!(
            "git hash-object failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// No staged, unstaged or untracked changes.
pub fn is_clean(dir: &Path) -> Result<bool> {
    Ok(git_ok(dir, &["status", "--porcelain"])?.is_empty())
}

/// Whether `ancestor` is reachable from `descendant`.
pub fn is_ancestor(dir: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    Ok(git(dir, &["merge-base", "--is-ancestor", ancestor, descendant])?.success())
}

/// Whether `head` is a local commit reachable from `tip` whose tree is the tree of `approved`.
pub fn same_content_in(dir: &Path, head: &str, approved: &str, tip: &str) -> Result<bool> {
    if !git(dir, &["cat-file", "-e", &format!("{head}^{{commit}}")])?.success() {
        return Ok(false);
    }
    if !is_ancestor(dir, head, tip)? {
        return Ok(false);
    }
    let tree = |c: &str| git_ok(dir, &["rev-parse", "--verify", &format!("{c}^{{tree}}")]);
    Ok(tree(head)? == tree(approved)?)
}

/// The commit a local branch points at, or `None` if there is no such branch.
pub fn branch_tip(repo: &Path, branch: &str) -> Result<Option<String>> {
    resolve(repo, &format!("refs/heads/{branch}"))
}

pub fn update_ref(repo: &Path, name: &str, commit: &str) -> Result<()> {
    git_ok(repo, &["update-ref", name, commit])?;
    Ok(())
}

pub fn delete_ref(repo: &Path, name: &str) -> Result<()> {
    git_ok(repo, &["update-ref", "-d", name])?;
    Ok(())
}

/// The local branch a worktree has checked out, or `None` when its HEAD is
/// detached or Git cannot read it.
pub fn worktree_branch(worktree: &Path) -> Result<Option<String>> {
    let done = git(worktree, &["symbolic-ref", "-q", "HEAD"])?;
    if !done.success() {
        return Ok(None);
    }
    Ok(done
        .stdout
        .trim()
        .strip_prefix("refs/heads/")
        .map(String::from))
}

/// Refuse a branch name Git would not accept.
pub fn check_branch_name(repo: &Path, branch: &str) -> Result<()> {
    let full = format!("refs/heads/{branch}");
    if !git(repo, &["check-ref-format", &full])?.success() {
        bail!("{branch} is not a valid branch name; change the thread id");
    }
    Ok(())
}

/// Create the local branch `branch` at `commit`. Fails if it exists.
pub fn create_branch(repo: &Path, branch: &str, commit: &str) -> Result<()> {
    git_ok(repo, &["branch", branch, commit])?;
    Ok(())
}

const FETCH_LIMIT: Duration = Duration::from_secs(300);

/// The ref a destination is fetched into: `refs/hm/fetch/<hex>`, the hex
/// digest of the push URL and the branch only, so that every process that
/// fetches the same destination writes the same ref and different
/// destinations never share one.
pub fn fetch_ref(push_url: &str, branch: &str) -> Result<String> {
    // A NUL cannot occur in either, so the pair is unambiguous.
    let digest = hash_bytes_sha1(format!("{push_url}\0{branch}").as_bytes())?;
    Ok(format!("refs/hm/fetch/{digest}"))
}

/// Counter that makes the private fetch ref unique within the process.
static FETCHING: AtomicU64 = AtomicU64::new(0);

/// Fetch the destination's branch from its recorded push address into its own
/// ref and return the exact commit that fetch brought. The same fetch also
/// writes a private ref, `refs/hm/fetching/<pid>-<n>`, that no other call
/// writes; the commit is read from it, so a concurrent fetch of the shared ref
/// cannot change the answer. The private ref is deleted before returning.
pub fn fetch_destination(repo: &Path, push_url: &str, branch: &str) -> Result<String> {
    let fetch_ref = fetch_ref(push_url, branch)?;
    let private = format!(
        "refs/hm/fetching/{}-{}",
        std::process::id(),
        FETCHING.fetch_add(1, Ordering::Relaxed)
    );
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args([
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-recurse-submodules",
            "--",
        ])
        .arg(push_url)
        .arg(format!("+refs/heads/{branch}:{fetch_ref}"))
        .arg(format!("+refs/heads/{branch}:{private}"));
    clear_repo_env(&mut cmd);
    let done = proc::run(cmd, FETCH_LIMIT).with_context(|| format!("git fetch {push_url}"));
    let commit = match &done {
        Ok(d) if d.success() => resolve(repo, &private),
        _ => Ok(None),
    };
    // A failed delete is ignored.
    let _ = git(repo, &["update-ref", "-d", &private]);
    let done = done?;
    if !done.success() {
        bail!(
            "cannot fetch branch {branch} from {push_url}: {}",
            done.stderr.trim()
        );
    }
    commit?.ok_or_else(|| anyhow::anyhow!("fetching {branch} from {push_url} gave no commit"))
}

/// Add a worktree for an existing branch. With `force`, Git accepts a
/// registered worktree whose directory is gone.
pub fn add_worktree(repo: &Path, worktree: &Path, branch: &str, force: bool) -> Result<()> {
    let path = worktree.to_string_lossy();
    let mut args = vec!["worktree", "add"];
    if force {
        args.push("--force");
    }
    args.extend([&*path, branch]);
    git_ok(repo, &args)?;
    disable_signing(repo, worktree)
}

/// Turn commit signing off for one worktree only. A headless commit cannot
/// answer a passphrase prompt, and the merge by a person is the signed step.
/// The global Git configuration is not touched. Repeatable.
pub fn disable_signing(repo: &Path, worktree: &Path) -> Result<()> {
    git_ok(repo, &["config", "extensions.worktreeConfig", "true"])?;
    git_ok(
        worktree,
        &["config", "--worktree", "commit.gpgsign", "false"],
    )?;
    git_ok(worktree, &["config", "--worktree", "tag.gpgsign", "false"])?;
    Ok(())
}

/// Create the thread's branch and worktree from `base`; returns the commit.
pub fn create_worktree(repo: &Path, worktree: &Path, branch: &str, base: &str) -> Result<String> {
    let base_commit = resolve(repo, base)?.with_context(|| format!("{base} is not a commit"))?;
    create_branch(repo, branch, &base_commit)?;
    add_worktree(repo, worktree, branch, false)?;
    Ok(base_commit)
}

/// Run Git and return its standard output as raw bytes.
fn git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    clear_repo_env(&mut cmd);
    cmd.stdin(Stdio::null());
    let out = cmd
        .output()
        .with_context(|| format!("git {}", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

/// The files that `commit` changes from `base`, renames counted as a removal
/// and an addition. An error when a name is not valid UTF-8.
pub fn changed_files(repo: &Path, base: &str, commit: &str) -> Result<Vec<String>> {
    let raw = git_bytes(
        repo,
        &["diff", "--name-only", "--no-renames", "-z", base, commit],
    )?;
    raw.split(|b| *b == 0)
        .filter(|n| !n.is_empty())
        .map(|n| {
            String::from_utf8(n.to_vec())
                .map_err(|_| anyhow::anyhow!("a changed file name is not valid UTF-8"))
        })
        .collect()
}

/// The tracked regular files of a commit as (path bytes, blob hash). Links
/// and submodules are left out. Reads the tree only, so no attribute applies.
pub fn tracked_files(repo: &Path, commit: &str) -> Result<Vec<(Vec<u8>, String)>> {
    let commit = resolve(repo, commit)?.with_context(|| format!("{commit} is not a commit"))?;
    let raw = git_bytes(repo, &["ls-tree", "-r", "-z", "--full-tree", &commit])?;
    let mut files = Vec::new();
    for entry in raw.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let tab = entry
            .iter()
            .position(|b| *b == b'\t')
            .context("malformed ls-tree entry")?;
        let meta = std::str::from_utf8(&entry[..tab]).context("malformed ls-tree entry")?;
        let mut parts = meta.split(' ');
        let (mode, kind, oid) = (parts.next(), parts.next(), parts.next());
        let (Some(mode), Some(kind), Some(oid)) = (mode, kind, oid) else {
            bail!("malformed ls-tree entry");
        };
        if kind == "blob" && mode != "120000" {
            files.push((entry[tab + 1..].to_vec(), oid.to_string()));
        }
    }
    Ok(files)
}

/// The exact bytes of a blob, with no filter or attribute applied.
pub fn blob_bytes(repo: &Path, oid: &str) -> Result<Vec<u8>> {
    if oid.is_empty() || oid.starts_with('-') {
        bail!("not a blob hash: {oid}");
    }
    git_bytes(repo, &["cat-file", "blob", oid])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) -> String {
        git_ok(dir, args).unwrap()
    }

    #[test]
    fn fetch_ref_depends_only_on_url_and_branch() {
        let a = fetch_ref("/r/one", "main").unwrap();
        assert!(a.starts_with("refs/hm/fetch/"));
        assert_eq!(a, fetch_ref("/r/one", "main").unwrap());
        assert_ne!(a, fetch_ref("/r/one", "dev").unwrap());
        assert_ne!(a, fetch_ref("/r/two", "main").unwrap());
        assert_ne!(a, fetch_ref("/r/onem", "ain").unwrap());
    }

    #[test]
    fn two_destinations_keep_their_own_tips_in_either_order() {
        let root = std::env::temp_dir().join(format!("hm-git-fetch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut urls = Vec::new();
        let mut tips = Vec::new();
        for n in ["a", "b"] {
            let d = root.join(n);
            std::fs::create_dir_all(&d).unwrap();
            run(&d, &["init", "-q", "-b", "main"]);
            run(
                &d,
                &[
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-q",
                    "--allow-empty",
                    "-m",
                    n,
                ],
            );
            tips.push(run(&d, &["rev-parse", "HEAD"]));
            urls.push(d.to_str().unwrap().to_string());
        }
        assert_ne!(tips[0], tips[1]);
        let local = root.join("local");
        std::fs::create_dir_all(&local).unwrap();
        run(&local, &["init", "-q", "-b", "main"]);
        for order in [[0, 1], [1, 0]] {
            for i in order {
                assert_eq!(
                    fetch_destination(&local, &urls[i], "main").unwrap(),
                    tips[i]
                );
            }
            for i in 0..2 {
                let r = fetch_ref(&urls[i], "main").unwrap();
                assert_eq!(resolve(&local, &r).unwrap().as_deref(), Some(&*tips[i]));
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    fn commit(d: &Path, msg: &str) -> String {
        run(
            d,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                msg,
            ],
        );
        run(d, &["rev-parse", "HEAD"]).trim().to_string()
    }

    /// A remote with two commits on `main` and an empty local repository.
    fn remote_and_local(name: &str) -> (PathBuf, PathBuf, String, String) {
        let root = std::env::temp_dir().join(format!("hm-git-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let remote = root.join("remote");
        let local = root.join("local");
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        run(&remote, &["init", "-q", "-b", "main"]);
        let first = commit(&remote, "one");
        let second = commit(&remote, "two");
        run(&local, &["init", "-q", "-b", "main"]);
        (root, local, first, second)
    }

    #[test]
    fn no_private_ref_remains() {
        let (root, local, _, tip) = remote_and_local("private");
        let url = root.join("remote").to_str().unwrap().to_string();
        assert_eq!(fetch_destination(&local, &url, "main").unwrap(), tip);
        assert!(fetch_destination(&local, &url, "nope").is_err());
        assert_eq!(run(&local, &["for-each-ref", "refs/hm/fetching/"]), "");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shared_ref_changed_by_hand_does_not_change_the_answer() {
        let (root, local, first, tip) = remote_and_local("shared");
        let url = root.join("remote").to_str().unwrap().to_string();
        assert_eq!(fetch_destination(&local, &url, "main").unwrap(), tip);
        let shared = fetch_ref(&url, "main").unwrap();
        run(&local, &["update-ref", &shared, &first]);
        assert_eq!(fetch_destination(&local, &url, "main").unwrap(), tip);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_change_of_shared_ref_does_not_change_the_answer() {
        use std::os::unix::fs::PermissionsExt;
        let (root, local, first, _) = remote_and_local("race");
        let url = root.join("remote").to_str().unwrap().to_string();
        // Make `first` available locally.
        run(&local, &["fetch", "-q", &url, "main"]);
        let real = std::env::var_os("PATH")
            .and_then(|p| {
                std::env::split_paths(&p)
                    .map(|d| d.join("git"))
                    .find(|c| c.is_file())
            })
            .unwrap();
        let real = real.display();
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script = bin.join("git");
        let text = format!(
            "#!/bin/sh\n'{real}' \"$@\"\nrc=$?\n\
             if [ \"$rc\" = 0 ] && [ \"$3\" = fetch ] && [ \"$2\" = \"$HM_FAKE_REPO\" ]; then\n\
             \x20 '{real}' -C \"$2\" update-ref \"$HM_FAKE_REF\" \"$HM_FAKE_COMMIT\"\nfi\nexit $rc\n"
        );
        std::fs::write(&script, text).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let shared = fetch_ref(&url, "main").unwrap();
        let old_path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![bin.clone()];
        paths.extend(std::env::split_paths(&old_path));
        // The changed environment reaches only the child process.
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "git::tests::concurrent_change_child",
                "--exact",
                "--nocapture",
            ])
            .env("PATH", std::env::join_paths(paths).unwrap())
            .env("HM_FAKE_REPO", &local)
            .env("HM_FAKE_REF", &shared)
            .env("HM_FAKE_COMMIT", &first)
            .env("HM_GIT_RACE_DIR", &root)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stdout}{stderr}");
        assert!(stdout.contains("1 passed"), "{stdout}{stderr}");
    }

    #[test]
    fn concurrent_change_child() {
        // Only meaningful in the child process started above.
        let Some(root) = std::env::var_os("HM_GIT_RACE_DIR").map(std::path::PathBuf::from) else {
            return;
        };
        let local = std::path::PathBuf::from(std::env::var_os("HM_FAKE_REPO").unwrap());
        let shared = std::env::var("HM_FAKE_REF").unwrap();
        let first = std::env::var("HM_FAKE_COMMIT").unwrap();
        let url = root.join("remote").to_str().unwrap().to_string();
        let tip = run(&root.join("remote"), &["rev-parse", "main"]);
        let got = fetch_destination(&local, &url, "main");
        // The fake did move the shared ref after the fetch.
        assert_eq!(resolve(&local, &shared).unwrap().as_deref(), Some(&*first));
        assert_eq!(got.unwrap(), tip);
    }
}

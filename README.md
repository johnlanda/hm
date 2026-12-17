# hm

## What it is

`hm` turns a goal into reviewed, gated pull requests. A Claude builder writes the code, a read-only Codex reviewer checks it, and a gate command (your tests) must pass before a commit counts as approved. `hm` is a command-line program in Rust that runs this loop for you, one task at a time or several in parallel. A person approves the plan and merges the pull requests.

## Background

Agents are good at writing and reviewing code, and poor at keeping their own rules. An agent that runs itself can skip the tests, review forever, overrun its time or return a reply nobody can parse.

So `hm` is an ordinary, deterministic program, and the agents are its workers. `hm` runs the gate, counts review rounds, enforces deadlines and validates every reply. The agents supply only the code and the verdict. A thread that cannot finish stalls and goes to a person instead of carrying on. The protocol is specified and model-checked in `spec/`.

Two decisions stay with a person:

- approving a plan (`hm plan approve`);
- merging pull requests.

## How it works

- **Plans and tasks.** A plan is a YAML file of tasks, at most `work.max_tasks` of them, that a person can read and edit. `hm plan` gives a goal to a planner (Claude), which writes a plan for you and stores it under an id such as `p1`.
- **Threads.** Each task runs as a thread: a Claude builder and a read-only Codex reviewer work in their own Git worktree, on a branch named `hm/<id>`, until the reviewer approves a commit that passed the gate or the thread stalls.
- **The gate.** The gate is the command named in `.hm/config.yaml`. This repository uses `sh hm/gate.sh`.
- **The supervisor.** `hm work` starts the tasks of approved plans as threads, up to a configured limit at once, waits for them and records what happened.
- **Publishing.** An approved commit becomes a pull request through `gh`. Run `hm pr` yourself, or set `publish.auto` so that `hm work` does it.
- **The panel.** `hm herdr install` installs a panel for Herdr that shows the queue and offers the common actions as buttons.

## Requirements

Programs that `hm` runs:

- `cargo` (the Rust toolchain), to build `hm`
- `git`
- `gh`
- `claude`
- `codex`

Optional:

- `herdr-app`, for the panel
- a secret scanner, run as the command in `publish.scan` before a push (this repository's `.hm/config.yaml` uses `gitleaks`)

## Install

Build from the `hm/` directory:

```sh
cd hm
cargo build          # produces target/debug/hm
```

Or install from the root of this repository:

```sh
cargo install --path hm
```

Then, in the repository you want `hm` to work on, write its configuration:

```sh
hm init --gate <command> --publish-repo <owner/name>
```

This writes `.hm/config.yaml`. Commit it.

## Basic usage

One goal, from start to merged pull request:

```sh
hm init --gate <command> --publish-repo <owner/name>
hm plan --goal goal.md
hm plan preview p1
hm queue
hm plan approve p1
hm work --watch
hm pr --run-dir <dir>
# a person merges the pull request on GitHub
hm work
```

A repository may commit its own `hm/docs/writing-tasks.md`, which the planner reads from the latest commit of the publish branch; otherwise the rules built into `hm` are used. A copy of the built-in rules is in this repository's `hm/docs/`.

1. `hm init` writes `.hm/config.yaml` with your gate and the repository to publish to.
2. `hm plan --goal goal.md` gives the goal to the planner. It prints a plan id such as `p1`, or prints questions and stores nothing.
3. `hm plan preview p1` prints the plan as JSON; `hm queue` lists each plan with its tasks and their states. Read the plan before you approve it.
4. `hm plan approve p1` records your approval of the plan, the configuration and the publish destination. Nothing runs without it.
5. `hm work --watch` runs the plan's tasks as threads and stays up while pull requests are open.
6. `hm pr --run-dir <dir>` pushes an approved task's commit and opens its pull request. You need this only when `publish.auto` is false; with it true, `hm work` does it. `<dir>` is the thread's run folder.
7. A person reviews and merges the pull request on GitHub.
8. `hm work` sees the merge, records it and runs `hm clean`, which removes the thread's worktree and branches. If the earlier `hm work` is no longer running, start it again after the merge.

## Where to read more

- [`hm/README.md`](hm/README.md): every command and option, the configuration file and the plan format.
- [`hm/docs/`](hm/docs/): the design, including how to write tasks and the Herdr panel.
- [`spec/`](spec/): the protocol model, in Quint: `hm_v2.qnt` and `hm_work.qnt`.

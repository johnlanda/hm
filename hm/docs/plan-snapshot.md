# The plan snapshot

`hm::plan_snapshot::read` gives a caller one typed, read-only view of a stored
plan. It keeps three kinds of fact apart, and a caller must not merge them:

- **structure**: what the plan says (`tasks`, `needs`, `criteria`);
- **current waits**: what the queue says each task waits on right now (`wait`);
- **recorded acceptance**: what a finished acceptance run stored (`acceptance`).

## Signature

```rust
pub fn read(repo: &Path, id: &str, run_root: Option<&Path>) -> Result<PlanSnapshot>
```

`repo` is the repository, `id` a stored plan id, `run_root` is passed on to
`queue::gather` (`None`: the default run root).

## The id

An id is a lowercase `p` followed by one or more ASCII digits (`p1`, `p75`).
Two refusals, with different texts:

- a text that is not of that form (empty, `P1`, `p`, `x1`, `../p1`, `/tmp`) is
  refused with `"<id>" is not a plan id`, the id shown in quotes as Rust debug
  text, before any file is looked at;
- a well-formed id whose folder `hm/plans/<id>` of the repository's common Git
  directory has no `plan.yaml` is refused with `<id> is not a stored plan`
  (for example `p99`).

A plan that exists but does not load is an error too; no snapshot is returned.

## `revision`

A hash (`plan_review::key`) of the bytes of the stored `plan.yaml` and the state
of `goal.md`: its bytes, or "no goal" when the plan has none, or "goal missing".
It changes when either file changes, and for nothing else: task states, waits
and acceptance records do not move it. A record's `plan_key` is compared with it
to tell whether the record is `stale`.

## Structure: `tasks` and `criteria`

`tasks` lists the plan's tasks in planner order: `key`, `title`, `paths` and
`needs`, all as stored. `criteria` is `None` when the plan has none, else the
criteria in plan order, each with its `id`, `text` and a `mapping`: `Tasks(keys)`
or `Already(reason)`. `goal_first_line` is the first line of `goal.md`, if any.

`needs` is structural. It is the list in `plan.yaml`, in stored order, and
never changes with state: a merged, running or cancelled dependency leaves it
as it is.

## `wait`: the current queue explanation

`wait` is `Some` only when the task has a row in the work database and
`queue::gather` gives it a `waits_on` text. `text` is that text copied as it is;
`waits_for` is the queue's structured form of it, copied too.

The text is not only a dependency. It can also be a pull request URL, a stored
reason, a stop request or a conflict message. So a `wait` does not always mean
the task is blocked, and `waits_for` can be absent while `text` is present.

When `waits_for` is present, its `until` is one of `pull_request` (stacked work
waits for the dependency's pull request), `merged` (waits for a merge) or
`all_but_one`, and a holder in another plan is named by `waits_for.plan`.

`wait` is `None` for a task without a row, for a task the queue reports no
wait for, and when the work database could not be read. Nothing is invented.

## `live`, `status`, `orphans`

`live` is the task's row as the queue reports it (state, reason, attempt, pull
request, parent, conflicts), `None` without a row. `status` is the plan-level
facts of the queue (approval, finished, halted), `None` when the queue lists no
such plan. `orphans` are rows the stored plan does not list; each is also an
`OrphanRow` diagnostic.

## `acceptance`: the stored record only

`acceptance` is what the plan folder holds, never derived from task states:
merged tasks do not imply an acceptance. It is one of `NotRun` (no record),
`Running` (the lock is held), `DidNotRun { reason }`, or `Recorded`.

A `Recorded` value has one `CriterionResult` per criterion in plan order, each
with the record's `parts` for that id. **Empty `parts` means missing**: the
record has no evidence for that criterion. `unmatched` holds parts with no id or
an id the plan does not have. `stale` is `Some(true)` when the record's
`plan_key` differs from `revision`, `Some(false)` when equal, and `None` when
the record has no `plan_key`; stale evidence is still returned. `review_did_not_run`
is `Some(reason)` when the review did not run, and then `criteria` is empty.

## Diagnostics

`diagnostics` collects what could not be read, without failing the read:

- `OrphanRow { key, state }`: a row with no task in the plan.
- `LiveUnreadable { reason }`: the queue could not be read, or reading it could
  create files beside the databases (a `-wal` without its `-shm`). Then `live`,
  `wait` and `status` are all absent.
- `AcceptanceUnreadable { reason }`: the record or the lock entry cannot be read;
  `acceptance` is `DidNotRun`.

## What the read does not do

It writes no file, runs no migration, creates no database, no `-wal` and no
`-shm`, does no `git fetch`, calls no GitHub, and starts no agent. It leaves the
repository, `.git` included, byte for byte and time for time as it found it;
the tests `read_leaves_repository_unchanged` and
`read_without_work_db_creates_nothing` check this. (`git hash-object` may use
the system temporary directory, which is not part of the repository.)

# Statistics

## The usage table

Token and cost figures of agent runs are kept in the `usage` table of `hm/work.db`, because the logs they come from are removed by `hm clean`. The module is `hm/src/usage.rs`. Builder and reviewer runs record into it (see "Builder and reviewer rows").

Columns: `id`, `at` (seconds since the epoch), `role` (`builder`, `reviewer`, `planner`, `plan_reviewer` or `acceptance_reviewer`), `model`, `plan_id`, `task_key`, `attempt`, `round`, `thread_id`, `planner_run`, `input_tokens`, `cache_read_tokens`, `cache_write_tokens`, `cache_write_5m_tokens`, `cache_write_1h_tokens`, `output_tokens`, `reasoning_tokens`, `cost_usd`, `duration_ms`, `turns` and `note`.

NULL means the figure was absent or unreadable; 0 means the agent reported 0. A token count, duration or turn count is stored only when it is a JSON integer from 0 to i64::MAX; a non-integer such as 12.5 is NULL with no note. Cost is stored when it is a finite, non-negative JSON number (0.1795257 as given), else NULL. No price table is used and no cost is computed.

Recording opens its own connection with a deadline: it waits for a lock at most the time given and then gives the row up, printing `hm: usage not recorded: <error>` on stderr.

### Claude

Read from the `result` event's `modelUsage`, never its top-level `usage`. One row per model key, sorted by key, with `model` = the key: `inputTokens` is `input_tokens`, `cacheReadInputTokens` is `cache_read_tokens`, `cacheCreationInputTokens` is `cache_write_tokens`, `cacheCreationEphemeral5mInputTokens` and `cacheCreationEphemeral1hInputTokens` are the 5m and 1h columns, `outputTokens` is `output_tokens`, `thinkingTokens` is `reasoning_tokens` and `costUSD` is `cost_usd`. `duration_ms` and `num_turns` go on the first row only.

Notes: `no result` (no result event; one row without figures), `no modelUsage` (missing, not an object or empty; one row with only duration and turns), `no figures` (a model object with no readable figure).

### Codex

Summed over the stream's `turn.completed` lines of `usage`; lines that are not JSON (blank lines included) are skipped and counted. `turns` is the number of such lines (NULL when none). `cache_read_tokens` is the sum of `cached_input_tokens`, `cache_write_tokens` of `cache_write_input_tokens`, `output_tokens` of `output_tokens` and `reasoning_tokens` of `reasoning_output_tokens`. `input_tokens` is the sum of `input_tokens` minus the cache-read sum (as reported when no line has `cached_input_tokens`). A field missing from every such line is NULL. `model` and `duration_ms` are stored as given. Cost, 5m and 1h are always NULL.

Notes, joined with `; `: `no turn.completed usage` (no such line carries a readable token figure), `sum overflow` (a sum passes i64::MAX; that field is NULL, and so is `input_tokens` if either of its sums overflowed), `<n> malformed lines skipped`, `cached_input_tokens exceeds input_tokens; stored as reported`.

## Builder and reviewer rows

Each `claude` run of the builder and each `codex` run of the reviewer leaves its rows (the Claude rows of "Claude", one Codex row) as soon as the run ends, whether it was stopped, timed out, failed or finished. A run that could not be started, or whose wait failed, leaves one row with every figure NULL and the note `run failed: <first line of the error>` (the reviewer's row keeps its model and duration).

The row is attributed through the thread. The recording looks in `attempts` for the row with this `thread_id` and this run folder (the folder's path bytes); if there is one, `plan_id`, `task_key` (the attempt's `key`) and `attempt` (its `number`) are set. Both must match, so a `hm run` by hand that reuses an attempt's thread id in another folder is not charged to it. With no such row, or no `attempts` table (a `hm run` by hand), those three are NULL; `thread_id` and `round` are always set. A database that does not exist is created.

`round` is the number of review rounds the thread has used when the run starts. A builder row has round 0 for the first build and r for the turn that answers review r (a gate-feedback turn after review r keeps r). A reviewer row has the number of the review it makes, from 1.

The owner lookup and the insert share one connection and one deadline of 500 ms for locks, inside the 2 s the engine keeps in hand before a claim expires. A failure prints `hm: usage not recorded: <error>` on stderr (a supervised thread's `supervisor.log`) and never changes the turn's result.

## Planner and plan reviewer rows

Each try of the planner leaves its own rows (one per model, as in "Claude"; tries are not summed), taken from the `result` event when the try returns, whether it finished, timed out or failed. A try that timed out gets its figures from a result it printed, else one row with the note `no result`. A `claude` that could not be started, or whose wait failed, leaves one row with every figure NULL and the note `run failed: <first line of the error>`. The time recording takes is added to the planner's limit.

A planner run of `hm plan --goal` has `role` `planner` and its run id in `planner_run`. Its `plan_id` is filled once the plan is stored, for all its rows that have none; for questions, a rejection or a failure it stays NULL. A planner row of an amendment proposal has the stalled plan's `plan_id` and the stalled task's `task_key`, and no `planner_run`.

The plan reviewer's one `codex` run leaves one row, `role` `plan_reviewer`, with the plan's `plan_id`, summed as in "Codex"; a run that could not be started leaves the `run failed` row.

Each planner recording and the `plan_id` update wait at most 250 ms for locks, the plan review's recording 500 ms. A failed recording prints `hm: usage not recorded: <error>` on stderr and changes nothing else. So does a database path that cannot be found: no row is recorded for that run. A failed `plan_id` update prints `hm: usage not attributed to <plan id>: <error>`; the rows already recorded stay, and the rows whose `plan_id` could not be set stay unattributed (NULL).

## `hm stats`

`hm stats [--repo <dir>] [--plan <id>] [--json]` prints outcome figures per plan and task. The module is `hm/src/stats.rs`; options are parsed as for `hm queue`.

It only reads. With no `work.db` it prints `no work database` (JSON: empty `plans`, zero totals) and exits 0, also with `--plan`. The work database is opened as `hm queue` opens it and the run databases as it opens those, so rows a live supervisor has committed are read. All work database reads share one read transaction, each run database is read in one transaction. None of hm's locks is taken, no migration is run and hm writes no file (SQLite may create `-wal` and `-shm` files beside a database it opens read-only). The only optional columns are `tasks.merged_at` and `attempts.number`; when the first is absent, `approval_to_merge_secs` is null, and when the second is, no usage row is matched to an attempt (`attempts_recorded` is 0 and builder and reviewer rows are `open`, or `did_not_merge` for a cancelled task). The `usage` table may be absent altogether (no rows), but if it exists it must have the columns of "The usage table" that are read. Any other missing table or column is an error: exit 1 with `work database lacks <table>.<column>` (`<table>` alone for a missing table).

The report covers what the work database holds: a plan that was stored but never approved, and a task of an approved plan with no `tasks` row yet, are not listed. `approved` means only that the plan has an approvals row; it is not re-verified.

### Definitions

- Plans are the ids with rows in `tasks`, `approvals` or `actions`, ordered by number. With `--plan` only that plan; an id with no rows exits 1 with `plan <id> has no rows in the work database`. With `--plan`, `total` equals that plan's figures: no other plan and no action without a plan is counted.
- Tasks by state: `merged`, `cancelled`, `needs_person`, and `open` (any other state).
- Attempts: total, `approved`, `stalled` and `open` (no outcome yet).
- `rounds` of a task: the sum of `threads.round` from each attempt's `run.db` (the row whose id is the attempt's thread id). A round counts a review request, also one that got no verdict.
- The verdicts of a thread are the bodies of its `review.feedback` messages and `notice` messages, in order, that parse as `engine::Verdict`.
- `blocking_rounds`: the verdicts with at least one issue of severity `blocking`, of either scope. `outside_blocking`: the distinct issue ids with scope `outside` and severity `blocking`. `blocking_rounds` is counted per attempt and summed over the attempts. `outside_blocking` is counted once per task: the ids are collected across all of the task's attempts, so an id that a retry names again counts once. The plan and total figures sum the per-task counts.
- `rounds`, `blocking_rounds` and `outside_blocking` are null (unknown) when the `run.db` of any attempt cannot be read.
- `first_round`: true when the task has exactly one attempt, it is approved and its round is 1; null when that cannot be known; false otherwise. In a plan's figures, `first_round.of` is the number of tasks that have attempts and `approved` those among them that are true.
- `approval_to_merge_secs`: `tasks.merged_at` minus `approvals.approved_at` of the approval named by the newest approved attempt; null if either is missing.
- Plan and total figures of rounds, blocking rounds and outside findings are over the known tasks; `unknown_tasks` counts the others.
- `actions`: rows of `actions` counted by name (the total also counts rows with no plan).

### JSON

One object:

```
{"version":1,"plans":[{"id":"p54","approved":true,
 "tasks":{"merged":3,"cancelled":1,"needs_person":1,"open":0},
 "attempts":{"total":6,"approved":4,"stalled":2,"open":0},
 "first_round":{"approved":2,"of":5},
 "rounds":{"total":11,"unknown_tasks":2},"blocking_rounds":4,"outside_blocking":1,
 "actions":{"continue":2},
 "task_lines":[{"key":"a","state":"merged","attempts":1,"approved":1,
   "stalled":0,"rounds":1,"blocking_rounds":0,"outside_blocking":0,"first_round":true,
   "approval_to_merge_secs":12600}]}],
 "total":{...}}
```

`total` has the plan keys except `id`, `approved` and `task_lines`.

### Acceptance figures

Per plan, from the latest `acceptance.json` of its stored plan folder (`hm/plans/<id>` in the common Git directory), read directly and not through `acceptance::status`: a readable record counts also while `acceptance.lock` is held, because the run keeps the lock while it files backlog entries. A missing or unreadable record counts nothing. Any readable record counts the plan as having a result (`results` 1), also when the reviewer did not run; the parts of a record whose review is done are counted by verdict, and a record with no done review adds no parts. A rerun replaces the record, so these are figures about plans and not a count of runs; the cost of every run is in the usage rows.

Each plan object and `total` have `"acceptance":{"results":0|1,"met":n,"partly":n,"missing":n}`; in `total` they are summed (with `--plan`, that plan's). Text: under a plan with a result, `acceptance: <m> met, <p> partly, <x> missing` or `acceptance: review did not run`; under `total`, `acceptance: <r> plans with a result, <m> met, <p> partly, <x> missing`, shown when r > 0.

### Usage figures

A usage object sums rows of the `usage` table (a missing table means no rows):

```
{"rows":5,"input":40,"cache_read":454657,"cache_write":22335,
 "cache_write_5m":0,"cache_write_1h":22335,"output":4464,"reasoning":null,
 "tokens":481496,"cost_usd":0.18,"cost_rows":3}
```

Each figure is the sum of the non-NULL values and null when no row has one. `tokens` is input + cache_read + cache_write + output, null counting as 0. `cost_rows` is the number of rows with a cost. Sums use checked addition in Rust: a sum past i64::MAX is null in JSON and `overflow` in text, and so are `tokens` and any share that uses it; a dollar sum that is not finite is treated the same way. No price table is used and no cost is computed.

Each task line has `usage` (every row with its plan id and task key: builder, reviewer and the planner rows of an amendment proposal) and `attempts_recorded` (its attempts with at least one row). Each plan has `usage` (every row with its plan id), `attempts_recorded`, `roles` (`builder`, `reviewer`, `planner`, `plan_reviewer`, `acceptance_reviewer`: a usage object plus `share_tokens` and `share_cost`, the role's tokens and dollars divided by those of the five roles, 0 to 1, null when the denominator is 0 or null or the role has no figure of that kind) and `spent`. `total` has the same over all rows. `unattributed` is a usage object for rows with plan id NULL (planner runs that stored no plan, and threads started by hand). With `--plan`, `total` covers only that plan's rows and `unattributed` is null. A plan id found only in `usage.plan_id` has no plan block; its rows count in `total` and in `planning_unapproved`.

`spent` buckets, each a usage object, matching a row to its attempt by plan id, task key and attempt:

- `merged`: rows of an approved attempt of a merged task.
- `did_not_merge`: rows of a stalled attempt, or of any attempt of a cancelled task.
- `open`: other builder and reviewer rows.
- `planning_approved`: planner, plan_reviewer and acceptance_reviewer rows of a plan with an approvals row (amendment proposal rows too, which are also in their task's `usage`).
- `planning_unapproved`: planner, plan_reviewer and acceptance_reviewer rows of a plan without one, and planner rows with plan id NULL (in the total only). That can include a run whose plan was stored but whose plan id could not be set.

Limits: a stalled attempt whose commits a later attempt continued is still `did_not_merge`. Runs from before recording have no rows and read `not recorded`; there is no backfill and no log is read. An attempt counts as recorded with one row, which does not show that every run of it was recorded. Token totals and shares cover only the figures that were reported. `share_cost` is a share of the reported dollars only.

### Text

One block per plan, then `total`: the task states, the attempts with first-round approvals, the review rounds, the actions, the usage, each role with its share of tokens and of reported dollars (`n/a` when null), each `spent` bucket, and a table with one row per task (state, attempts with approved and stalled counts, first round `yes`, `no` or `unknown`, rounds, blocking rounds, outside findings, the approval-to-merge time in hours with one decimal, then in, cache read, cache write, of which 5 m, of which 1 h, out, reasoning and dollars). Unknown figures read `unknown`; a null token figure reads `-` and an overflow `overflow`. Dollars read `$0.84`, with ` (partial: 3 of 5 rows)` when `cost_rows` is below `rows`, `no dollar figure` when it is 0 and `not recorded` when there are no rows. Where `attempts_recorded` is below the attempts, the task, plan or total adds ` (2 of 3 attempts recorded)`. Without `--plan` the text ends with an `unattributed` block, left out when it has no rows.

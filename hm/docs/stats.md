# Statistics

## The usage table

Token and cost figures of agent runs are kept in the `usage` table of `hm/work.db`, because the logs they come from are removed by `hm clean`. The module is `hm/src/usage.rs`. Builder and reviewer runs record into it (see "Builder and reviewer rows").

Columns: `id`, `at` (seconds since the epoch), `role` (`builder`, `reviewer`, `planner` or `plan_reviewer`), `model`, `plan_id`, `task_key`, `attempt`, `round`, `thread_id`, `planner_run`, `input_tokens`, `cache_read_tokens`, `cache_write_tokens`, `cache_write_5m_tokens`, `cache_write_1h_tokens`, `output_tokens`, `reasoning_tokens`, `cost_usd`, `duration_ms`, `turns` and `note`.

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

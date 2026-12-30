# The planner, the plan review and the session hook: specification

Status: draft for review, fourth revision. Nothing here is built yet.

## Summary

Today a plan is written by the session agent by hand, checked only for
form, and read by nobody but the person before approval. The session agent
is free to run any command, so "only a person approves" is a rule it
follows, not one that is enforced.

This document adds three things:

- `hm plan --goal <file>` turns a goal into a stored plan. A headless
  planner that may read one commit of the repository writes the tasks.
- A reviewer reads each plan before approval. Its findings are shown with
  the plan and never block approval.
- A hook holds the session to a fixed list of commands, which becomes
  possible once the session no longer has to read code and write plans.

`hm` stays the only thing that decides. The planner and the plan reviewer
are called by `hm` at fixed points, answer in a schema, and produce
something a person approves.

**What this replaces.** `orchestrator-design.md` gives the planner no
tools and lists the session's commands as `hm log` and `hm work <id>`
among others; `automation-plan.md` asks for a plan review without tools.
Both give the session one goal file it may write. Parts 2, 3 and 5 here
replace those passages: the planner and the plan reviewer read the
repository, the table in G20 is the session's whole list, and the session
writes no file at all (G3).

## Part 1. The goal

G1. A goal is UTF-8 Markdown of at most 8192 bytes: what the person wants,
    in their words, and what was agreed with the session. `hm` treats all
    of it as prose except the line of G2.

G2. A goal may have one line of the form `Backlog: 21, 24`: the word, a
    colon, a space, then whole numbers from 1 to 4294967295 in decimal,
    separated by a comma and a space. It names backlog entries. `hm`
    refuses the goal, before the planner runs, when two lines start with
    `Backlog:`, when a line starts with `Backlog:` and is not of that
    form, when two numbers are equal, or when an entry does not exist or
    is closed.

G2a. A goal may have a numbered requirements section. Its heading is a
     line that is exactly `Requirements`, or one to six `#` characters, a
     space and `Requirements` (`## Requirements`); the first such line is
     the section's. Blank lines may follow it; the section exists only
     when the next non-blank line is an item, `<digits>. <text>` with no
     white space before the digits. A heading with no item after it is
     not a section.

     - Items are numbered 1, 2, 3, ... in order, in decimal.
     - An item continues on the lines after it that are blank or start
       with a space or a tab. Its text is its non-blank lines, trimmed
       and joined with one space.
     - The section ends at the first line that is not an item, blank or
       indented, or at the end of the goal. `\r\n` counts as `\n`.
     - `hm` refuses the goal, before the planner runs, with one of these
       messages (numbering is checked first, then the rest over the whole
       section): `G2a: requirement <n> is the first; it must be 1`;
       `G2a: requirement <n> follows requirement <m>`;
       `G2a: requirement <n> is empty`;
       `G2a: requirement 21: at most 20 requirements are allowed`;
       `G2a: requirement <n> is <b> bytes, more than 600`.
     - The text of an item is never judged. A goal without a section is
       read as before.
     - A plan made from such a goal is marked `criteria_from: goal`
       (G9) and its criteria are the items: `C1`, `C2`, ... in order,
       each with the item's text. `hm plan check` and loading a stored
       plan read `goal.md` from beside the plan file and refuse a marked
       plan whose criteria differ from the items, naming the first
       difference: `criteria: goal.md has requirement C<n>, the plan does
       not`; `criterion <id>: goal.md has no requirement <n>`;
       `criterion <id>: expected C<n>`; `criterion C<n>: text differs
       from requirement <n> of goal.md`; or, when the section is gone,
       `goal.md has no requirements section`. An unmarked plan is not
       checked this way.

G3. A goal is given in one of two ways: `--goal <file>`, for a person, or
    `--goal-text <text>`, where the goal is one argument of the command.
    The session uses the second, so it never writes a file and there is no
    goals folder. Exactly one of the two is given.

## Part 2. `hm plan --goal <file> | --goal-text <text> [--repo <path>]`

G4. **One snapshot.** `--repo` names the worktree whose repository and
    effective configuration are used (default: the current folder), as
    for `hm plan import`. `hm` reads the goal's bytes once and that
    configuration once. It resolves
    the publish destination as `hm work` does and fetches the destination
    branch from the push URL, as `hm work` does before a start. That one
    commit is used for everything below: what the planner reads,
    `writing-tasks.md`, and `planned_at`. The rules, which include rule 11
    on shaping a plan for parallel work, are
    `hm/docs/writing-tasks.md` at the commit when the commit has it,
    otherwise the text built into `hm` from this repository's
    `hm/docs/writing-tasks.md` at build time. A configuration without
    `publish` or a fetch that fails ends the run with exit 1 before the
    planner is called. No file of the person's checkout is given to the planner.

G5. **Where the planner reads.** `hm` makes a new folder under
    `planning/` in the run root and, inside it, a folder `source/` that
    holds the tracked regular files of that commit with exactly the bytes
    of their blobs. No `export-ignore` or `export-subst` attribute is
    applied, a tracked link is not written, and there is no Git metadata.
    The lock file and the agent's support files are beside `source/`, not
    in it. `hm` removes the whole folder when it ends, normally or on an
    error it handles.

    Each such folder has a lock file its process holds. One lock,
    `planning/setup.lock`, is held while a folder is made and its own lock
    taken, and while abandoned folders are removed: a later
    `hm plan --goal` or `hm plan review` takes it and removes every folder
    in `planning/` whose lock is not held. Thread run folders are
    elsewhere and are never touched by this.

G6. **What the planner may do.** It is Claude, headless, started in
    `source/` and allowed only Claude Code's `Read`, `Grep` and `Glob`
    tools. `hm` writes its settings and a hook with this profile and not
    the builder's: every other tool is refused, except `StructuredOutput`,
    with which Claude hands in its answer, and so is a `Read`, `Grep`
    or `Glob` whose path, with links resolved, is outside `source/`, or a
    `Glob` `pattern` or `Grep` `glob` that is absolute or has a `..`
    component. Since
    `source/` holds no link, a search inside it returns only tracked
    content of the one commit. "No network" means the agent's tools; the
    model is still called.

G7. **What it is given**, as fixed text put together by `hm`: the goal;
    the number, title and detail of each backlog entry the goal names;
    the writing-tasks rules of G4 (`hm/docs/writing-tasks.md` at the
    commit when it has one, otherwise the built-in rules); and the plan format with its
    limits (`work.max_tasks`, 72 bytes for a title, 6144 bytes for a
    rendered task).

G8. **What it answers.** One JSON object that is either a plan, `"tasks"`
    together with `"criteria"`, or `"questions"` alone:

    - `"tasks"`: a list of one or more tasks, each with the fields of a
      plan task (`key`, `title`, `why`, `change`, `limits`, `done_when`,
      `paths`, and optionally `needs` and `backlog`);
    - `"criteria"`: one to 20 numbered criteria (`id` `C1`, `C2`, ...,
      `text`, and either `tasks`, the keys of the tasks that serve it, or
      `already`, why no task is needed). Every planned goal has them, so
      that the person approves them with the plan. An answer with `tasks`
      and no `criteria`, `criteria` and no `tasks`, or `questions` with
      either is refused with one line. Which criteria a goal has is the
      planner's judgement: `hm` checks the form (the rules of the plan
      format), and the plan review covers the rest. When the goal has a
      requirements section (G2a), `hm` writes the criteria itself, `C<n>`
      being item `n` word for word, and the planner gives only `id` with
      `tasks` or `already` for each, no `text`; a criterion with a text,
      an id the goal does not have, an id twice or a missing id is
      refused with one line; or
    - `"questions"`: a list of one to five strings, each with some text
      that is not white space and no line break, when the goal does not
      say enough to write tasks a reviewer could check.

G9. **Validation.** `hm` writes the plan file itself from `tasks` and
    `criteria`: it sets `version`, `planned_at` and `goal: goal.md` (and
    `criteria_from: goal` when the goal has a requirements section), and applies every check
    `hm plan check` makes. Two more checks apply to a planner's answer:

    - a task names only backlog entries the goal names;
    - a backlog entry is named by at most one task (a merged task closes
      the entries it names, which would stop a second task from starting).

    An answer that is not JSON, has both keys or neither, or fails a check
    is a rejection: it is sent back with the reasons. After the third
    rejection the run ends. The planner process failing or timing out is
    not a rejection and ends the run at once. `paths` is not checked
    against the commit: it stays advisory.

G10. **Storing.** `hm` writes `plan.yaml` and `goal.md` (the bytes read in
     G4) into a folder inside `hm/plans/` whose name starts with a dot,
     then renames it to the next free `p<n>`. A rename that finds the name
     taken tries the next number. `hm queue` and every reader of plans
     ignore names that are not `p<n>`. `hm plan import` stores this way
     too. The plan is stored when the rename succeeds; `hm` prints the id
     at that moment, before the review of Part 3 starts.

G11. **Outcomes.**

     | Outcome | Stored | Printed | Exit |
     |---|---|---|---|
     | A valid plan | the plan and `goal.md` | the id, the summary (which ends with the `criteria:` lines), the backlog entries of the goal that no task names, then the review's outcome | 0 |
     | Questions | nothing | the questions, one per line | 2 |
     | Three rejections | nothing | the reasons of the last one | 1 |
     | The planner failed or ran out of time, or G4 failed | nothing | why | 1 |

     Nothing is approved and nothing starts. A plan from the planner is an
     imported plan like any other. Two runs at once are allowed; each
     stores its own plan.

G12. **Time.** `plan.minutes` (default 15) is one limit for the planner,
     shared by its retries and counted from the first call. Fetching and
     writing the folder are not counted.

## Part 3. The plan review

G13. `hm plan review <plan id> [--repo <path>]` runs a reviewer on a
     stored plan: Codex, headless, with `--sandbox read-only` as the task
     reviewer has, and `--skip-git-repo-check` because it is started in
     the `source/` of a folder made as in G5, which is not a repository. `hm plan --goal`
     runs it after storing a plan; a person or the session may run it for
     any stored plan.

     For a plan marked `criteria_from: goal` the criteria are the goal's
     items, not the planner's, so the criteria questions (a requirement
     no criterion covers, a criterion the goal does not ask for, a
     criterion that is an instruction) are not asked. Plans stored before
     the mark existed have none and are reviewed as before.

G14. **What is reviewed.** The commit is the plan's `planned_at`. Only
     when the plan has no `planned_at` is the destination tip fetched,
     once, as in G4, and used instead. The reviewer is given the stored
     `plan.yaml`, the goal, and the writing-tasks rules of G4 (the file at that commit
     when it has one, otherwise the built-in text). It is also given the
     tasks that wait for a merge on shared paths alone, with those paths
     (`forecast::shared_waits`, with `work.stack` of the configuration).

     Whether a plan has a goal is what its `plan.yaml` declares. Without
     `goal: goal.md`, a `goal.md` left in the folder is ignored
     everywhere: in the review, in the key and in the preview. With it,
     the file is read once and the same bytes are given to the reviewer
     and used for the key.

     The review's key is a hash of the plan's bytes and of the goal: its
     bytes, or one fixed marker when the plan declares no goal, or another
     when it declares one and the file is missing. The commit is not part
     of the key.

G15. **What it answers.** `{"findings": [...]}`, each finding with `task`
     (a key of the plan, or null for the plan as a whole), `severity`
     (`blocking` or `minor`) and `text`. An empty list is a completed
     review that found nothing. A `task` that is not a key of the plan
     makes the answer invalid. It is asked for what a person approving
     cannot easily see: a task that asks for something the code makes
     impossible, two tasks that change the same thing, a `done_when` that
     cannot be checked, a limit the task does not state, a part of the
     goal that no task does (reported with `task` null, `blocking` when the
     goal plainly asks for that part and `minor` otherwise). For a task
     that waits on shared paths alone it is also asked, as a `minor`
     finding and never `blocking`, whether the task's change could be in
     a file of its own or the shared part in a scaffolding task.

G16. **Storing.** One record per key, in the plan's folder, in a file
     named by the key, written to a temporary name and renamed, so a later
     review of the same plan and goal replaces an earlier one. It holds
     the commit (or null when none was resolved), the time, and either the
     findings or `did not run` with a reason: a time-out, Codex missing,
     an invalid answer, a `planned_at` that names no commit of the
     repository, a fetch that failed, or a declared goal that is missing.
     `plan.review_minutes` (default 10) limits one review. A review
     holds an exclusive lock on `review-<key>.lock` in the plan's folder
     while it runs, and deletes any earlier record of the key when it
     starts; a second review of the same key is refused while it holds.

G17. **Advisory.** A review never changes what `hm plan approve` accepts.
     `hm plan review` exits 0 when a review completed, with or without
     findings, and 1 when it did not run. `hm plan --goal` exits 0 once
     the plan is stored, whatever the review did, and if the record itself
     cannot be written it says so after the id.

G18. **Preview.** `hm plan preview <id>` adds three members to its JSON,
     and a forecast (below). None of them is part of a hash the person
     confirms; the existing checks of repository, plan, configuration and
     destination stay as they are.

     - `forecast` (top level, and `forecast` on each task): how each task
       will start, from `forecast::forecast`, a simulation that calls
       `work::next_ready` and copies none of its rules. Every task starts
       `planned`; each pass starts what `next_ready` names (a task is
       started on its one unmerged need when `work.stack` is on and that
       need is `pr_open`); when tasks remain, every `pr_open` task is
       merged, counted, and the next pass begins. Per task `text`,
       `starts` (`at_once`, `stacks`, `after_merge` or `unknown`) and `on`
       (the parent, or for `after_merge` the keys it waits for). The top
       level has `summary`, `note`, `at_once`, `stack`, `after_merge`,
       `max_merges`, `most_at_once` and `shared_paths_only`. `max_merges`
       is the number of merges by the person before the last
       task starts if every open pull request is merged each time the plan
       waits; `most_at_once` is the most tasks started in one pass;
       `shared_paths_only` is the number of tasks that wait for a merge on
       shared paths alone. The text of such a task ends with up to three
       of the shared paths, then `and <n> more` (`starts after a is merged:
       same files: x, y`), and the summary ends with `; at most <n> start
       at the same time; <k> wait for a merge on shared paths alone`. That is the count for this one order, not a bound. It looks
       at this plan alone, not at other plans, `max_parallel`, stalls or
       cancels. `hm queue` shows each task's text for a plan that loads, is
       not finished and is not approved.

     - `goal`: the declared goal's text, or null when the plan declares
       none, the file is missing or it is not UTF-8.
     - `backlog`: when exactly one line of the goal starts with
       `Backlog:` and that line passes every check of G2 on form, range
       and repeated numbers, one object per number on it; in every other
       case one per distinct number the tasks name. Titles and `open` are
       read after the numbers are chosen, so a closed entry stays in the
       list. Each has `id`, `title` (null when the entry cannot be
       read), `open` (true, false or null) and `tasks` (the keys of the
       tasks that name it, possibly none; a hand-written plan may name one
       entry in two tasks).
     - `review`: `{"state": "none"}` when neither a record nor the file
       `review-<key>.lock` exists for the current key;
       `{"state": "running"}` while a review holds `review-<key>.lock`;
       `{"state": "did not run", "reason": ...}` for such a record, when
       the record with that key or the lock cannot be read, or, with the
       reason `the review ended without a record`, when the lock file
       exists, no review holds it and there is no record;
       `{"state": "done", "commit": ..., "findings": [...]}` otherwise.

     Nothing about these three members makes the preview fail. A plan or
     goal that was edited has another key, so it has no review.

## Part 4. The panel

G19. The Approve dialog shows, above the tasks and marked as context: the
     goal; the backlog entries with their titles, and which have no task;
     and the review (findings, blocking first; or none; or that it did not
     run and why). Nothing in the dialog is disabled by them. The panel
     does not start the planner and shows no goal that has no plan.

## Part 5. The session and its hook

G20. `hm hook pre-tool --repo <dir>` is run by Claude Code before every
     tool call of the session, with the call as JSON on its input. It
     answers in the form Claude Code defines for this hook: a decision of
     `allow` or `deny` with one line of reason. Anything it cannot read
     as a known tool with the expected fields is denied.

     It allows Claude Code's `Read`, `Grep` and `Glob` tools, and a `Bash`
     call whose command passes both of these checks, in this order:

     1. Split into words as a shell would, with quotes honoured, it is one
        simple command: no operator, substitution, expansion or
        redirection anywhere outside single quotes.
     2. Its words are one of the forms below, or are equal, word for word,
        to an entry of `session.allow`.

     In the table `hm` stands for the absolute path of the executable
     recorded at installation; a bare `hm` is denied, since the shell
     might find another program. `<repo>` must resolve into `<dir>`'s
     repository and `<run>` into its run root. No other argument is
     accepted.

     | Form |
     |---|
     | `hm plan --goal-text <text> --repo <repo>` |
     | `hm plan check <file> --repo <repo>` |
     | `hm plan import <file> --repo <repo>` |
     | `hm plan render <plan id> <key> --repo <repo>` |
     | `hm plan preview <plan id> --repo <repo>` |
     | `hm plan review <plan id> --repo <repo>` |
     | `hm queue --repo <repo>`, optionally `--json` |
     | `hm work --repo <repo>`, optionally `--watch` |
     | `hm status --run-dir <run>` |
     | `hm peek --run-dir <run>` |
     | `hm notice --run-dir <run>` |
     | `hm pr --run-dir <run> --dry-run`, optionally `--json` |
     | `hm backlog list --repo <repo>` |
     | `hm backlog show --repo <repo> --id <n>` |
     | `hm backlog add --repo <repo> --severity <word> --title <text> --detail <text>` |

     Everything else is denied, including every tool that writes a file.
     A command whose first word is that executable, or whose first word's
     last path component is `hm`, and that is not in the table is denied
     even if `session.allow` lists it, so no configuration can allow
     `hm plan approve`, `hm cancel`, `hm stop`, `hm continue`, `hm hold`,
     `hm release`, `hm clean` or `hm pr` without `--dry-run`.

G21. **Configuration.** `.hm/config.yaml` gains two optional blocks:

     - `plan`: `model` (text; absent means the builder's default),
       `reviewer_model` (text; absent means `thread.reviewer_model`),
       `minutes` and `review_minutes` (whole numbers from 1 to 120).
     - `session`: `allow`, a list of commands, each a list of words.

     Neither block is part of the configuration text that an approval
     hashes, so adding or changing them invalidates no approval, and a
     configuration without them renders byte for byte as today.

G22. **Installation.** `hm session install [--repo <dir>]`, which a person
     runs:

     - records the absolute path of the `hm` executable that is running,
       and prints it;
     - adds two entries to `.claude/settings.local.json` in the folder
       `<dir>` names: the hook of G20 for every tool, and a session-start
       hook that runs `hm queue --repo <dir>`. Both name that executable
       and `<dir>` by absolute path, given as the entry's `command` and
       `args`, so no shell splits a path with a space. The first entry has
       `"onFailure": "block"` and a `timeout` of 30 seconds, so a hook
       that cannot start, fails, times out or prints something invalid
       refuses the call. That field needs Claude Code 2.1.295 or later;
       `hm session install` refuses to install when `claude --version`
       reports an older one.

     It changes only its own two entries, keeps everything else in the
     file, writes through a temporary file and a rename, and may be run
     again without adding a second copy. A settings file that is not
     valid JSON is left alone and the command fails. `hm session remove`
     takes out exactly those two entries, by the same rules.

G23. **What this guarantees and what it does not.** A session that loads
     those settings (one started in that folder, or forked from one that
     was) cannot run a person-only `hm` command as a tool call, alone or
     inside a compound command. A session started in another folder or
     another worktree is not covered. Builders are not affected: they run
     in their own worktrees with the settings `hm` writes for them.

     Three limits remain, and they are stated, not closed:

     - `session.allow` is the person's own trust. A command listed there
       can do whatever its program does; a command that rebuilds the
       executable the hook names changes the hook.
     - The gate runs a builder's code as the person.
     - The person can remove the hook. It guards against a mistake by the
       agent, not against the person.

## Not in this document

- Amendments: asking the planner for smaller tasks when a task stalls at
  the round cap. That follows once the planner has written real plans.
- Telling a person which unfinished plans touch the same files. The
  supervisor's overlap rule already keeps two such tasks from running at
  once.
- Sending the review's findings back to the planner for a revision.
- Making the review a condition of approval.
- Starting the planner from the panel.
- Limiting what the plan reviewer can read beyond Codex's read-only
  sandbox, which is what the task reviewer has today.

## Build order

1. `hm plan --goal`: the goal, the planner, validation, questions, the
   backlog line and storing (G1 to G12, and `plan.model` and
   `plan.minutes` of G21). The session passes the goal with
   `--goal-text` from the start.
2. The plan review and the three new members of the preview (G13 to G18).
3. The panel's Approve dialog (G19). This changes
   `hm/herdr/mod/main.js`, so a person tries it in Herdr before it is
   merged.
4. The hook and its installation (G20, `session` of G21, G22, G23). A
   person checks once, in a real session, that a call is refused while
   the recorded executable is missing; the gate cannot run Claude Code.

Slices 1, 2 and 4 are plans for `hm work`. Until slice 4 is merged the
session goes on working as it does today.

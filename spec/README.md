# Specifications

Quint models of `hm`, checked with the simulator and with TLC.

- `hm_v2.qnt`: one thread, from assignment to approval or a stall.
- `hm_work.qnt`: the work of one repository above the thread: the person,
  the supervisor and GitHub. Read its header first; rules R1 to R9 are the
  design. `review-1-codex.md` to `review-4-codex.md` are the four review
  rounds it went through; paths in them are relative to `hm/`, where the
  module then lived as `spec/hm_work.qnt`. Rules S1 to S8 are stacking (a
  task starts on the open pull request of the task it needs);
  `review-5-codex.md` to `review-10-codex.md` are its six rounds, the last
  of which lists the Git-level tests the build owes.

- `hm_accept.qnt`: the acceptance review of one plan, after its last task
  ends: the finish record, the claim, the detached automatic run, a run by
  hand, the lock and the stored result, with a supervisor that can die at
  any step. Rules A1 to A6 in its header are the design. It was written
  before the plan that builds it, so that crash and race arguments are
  settled by the checker. Each `hm_accept_bug_*` module weakens one rule and
  must be reported as violated; each `never*` value is a witness that must
  be violated too, showing a stated limit is reachable.

- `hm_super.qnt`: the supervisors of one repository: the lock, the record,
  a second `hm work` that waits for one that is leaving, the wake counter,
  and what `hm queue` and the panel do after a command. Rules H1 to H6 in its
  header are the code as it is; it was written after the code, to check it.
  `hm_super_ok` is the design and holds. `hm_super_today_cancel` and
  `hm_super_today_one_plan` are hm as it is and are reported as violated:
  findings F1 and F2 in the header.

```
npm ci
npm test          # the scenarios
npm run verify    # exhaustive, needs Java
npm run verify:stack3   # three stacked tasks, as a chain and as siblings: about 35 minutes
```

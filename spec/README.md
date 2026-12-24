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
  any step. Rules A1 to A7 in its header are the design; A7 says a result never
  has verdicts on acceptance criteria that were not approved. It was written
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
  findings F1 and F2 in the header. `hm_super_one_plan_waited` is the fix
  for F2 (rules H2a and H3a), checked before it is built, and holds.

- `hm_start.qnt`: the start of one task while the person acts on its plan:
  the supervisor's reads and its one transaction, against an amendment
  being approved, a new approval, a cancel, a continue and a hold. Rules T1
  to T7 are the code as it is. `hm_start_ok` is the design and holds;
  `hm_start_today` is hm as it is and is reported as violated: finding F3.

`hm_work.qnt` was compared with the code on December 21, 2026. Its header
says what the code does differently; `hm_work_today_squash` is hm as built
for a pull request merged by squash, and is reported as violated (`wayOut`):
finding F5.

```
npm ci
npm test          # the scenarios
npm run verify    # exhaustive, needs Java
npm run verify:stack3   # three stacked tasks, as a chain and as siblings: about 35 minutes
```

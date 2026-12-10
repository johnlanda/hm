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

```
npm ci
npm test          # the scenarios
npm run verify    # exhaustive, needs Java
npm run verify:stack3   # three stacked tasks, as a chain and as siblings: about 35 minutes
```

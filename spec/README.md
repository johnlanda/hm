# Specifications

Quint models of `hm`, checked with the simulator and with TLC.

- `hm_v2.qnt`: one thread, from assignment to approval or a stall.
- `hm_work.qnt`: the work of one repository above the thread: the person,
  the supervisor and GitHub. Read its header first; rules R1 to R9 are the
  design. `review-1-codex.md` to `review-4-codex.md` are the four review
  rounds it went through; paths in them are relative to `hm/`, where the
  module then lived as `spec/hm_work.qnt`.

```
npm ci
npm test          # the scenarios
npm run verify    # exhaustive, needs Java
```

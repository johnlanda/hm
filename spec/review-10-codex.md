APPROVED as the basis for planning the stacking build

**Finding 6 is closed.** In the round 9 trace, B carries A’s approved commit into the destination. C remains parked because `joinedIn` is false. The positive regression credits C after a preserving merge of A’s updated branch.

**One new counterexample concerns the model’s picture of Git history.**

1. Open a chain with B targeting A and C targeting B.
2. Run `ghMergeLower(B)`. A’s branch now contains B’s approved commit. Keep B’s branch and C’s pull request open.
3. Run `ghMergeLower(C)`. C lands on B’s branch **after** B merged into A. A’s branch still lacks C.
4. Run `ghMerge(A)`. Its `joined` closure follows both misplaced pull requests and marks C landed. `observe(C)` can now credit C, although the destination lacks C’s approved commit.

This is a build-test condition. S7’s exact-commit ancestry rule already gives the correct result. Add a real-Git test with that merge order and assert that hm credits A and B while C stays parked. Reverse the first two merges and assert that all three receive credit. In both tests, check each pinned approved SHA against the current destination tip. I reviewed the transitions and regression definitions and relied on the supplied exhaustive-run results.
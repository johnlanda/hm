NOT APPROVED

**Finding 6 remains partially open.** Draft 5 closes all three specific round 7 traces. S4 now explains why B must wait while C is pushing. `joined` propagates a preserving merge through C → B → A. A fresh dependent can start after hm verifies a carried commit whose own PR stayed closed.

**A new three-task trace still gives false merge credit.** Open A against the destination, B against A, and C against B. Then:

1. Run `ghMergeLower(C) → observe(C)`. C is parked. Its approved commit is on B’s branch.
2. Run `ghRetarget(B) → ghSquash(B)`. B’s squash result reaches the destination. C’s changes may be present, but its approved commit is absent.
3. Run `baseCatchesUp(C)`. The guard accepts C because its PR is merged, `destOk` is true, and its only need B has `landed == true` from the squash. This action is enabled even without a destination move.
4. Run `reconcile(C) → verifyBase(C)`. hm can now credit C and release its dependents without C’s approved SHA ever reaching the destination.

The reported exhaustive run is consistent with this trace because `baseCatchesUp` sets the same `landed` bit that reconciliation trusts. **Require independent evidence of C’s approved SHA in the current destination before allowing a misplaced C to catch up.** Add this trace as a regression and keep C parked until that evidence exists.

**Finding 7 is closed for the reported race and multiple-need precision issue.** `on` identifies the actual start parent. Build tests should check that parent’s pinned SHA on direct PR creation, crash recovery that creates a PR, and retarget. The changed-head comparison can also remain a build condition, with separate checks for the approved tree and each credited SHA’s ancestry. The out-of-order squash itself now preserves the lower tasks, but the catch-up transition above leaves its aftermath unsafe.
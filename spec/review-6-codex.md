NOT APPROVED

1. **Closed for the reported late-merge race.** If A has reopened or merged before `dropStacked(B)`, `canDrop` preserves B. For the build, treat an unreadable PR status as a reason to defer the drop.

2. **Partially closed.** Both PR-opening actions now block creation during cancellation and can recover an existing PR. The three-task case is covered. But `below` follows only three edges. Open A ← B ← C ← D, start E on D, put E in `Pushing`, then cancel A. S4 requires refusal, yet `above(A)` omits E. Close A and `push(E)` also succeeds. The push flag uses the same bounded traversal and misses the violation. Use the full pinned parent chain.

3. **Closed for the reported destination move.** After `destinationMoves → reapprove`, A’s old open PR cannot qualify B to start, and an already-started B cannot publish until A is verified in the new base. The ancestry gap in finding 7 still applies.

4. **Closed as a build rule.** S1 identifies both commits for each ancestry test. With A open and X merged, B waits if X’s merge is absent from A’s pinned SHA, even when present in the destination. This is precise enough for a Git fixture and safe to leave outside the state model.

5. **Closed.** `needsReady` requires the live PR and branch. S1 requires exact equality between its live head and the approved SHA at the start decision, and B starts from that SHA. A test that changes only the head while leaving the PR open exercises the written-only check.

6. **Partially closed.** Normal retarget and cleanup ordering is explicit. Manual merges still lack a disposition. Open B against A, merge B into A’s branch by hand, then close A unmerged. B’s PR says “merged,” but its work never reached the destination. Reporting A’s changed head leaves B’s cleanup and dependent starts unspecified. Model this outcome and manual retarget-to-destination separately. Preserve work and block dependent starts until hm reconciles the actual merge destination and ancestry.

7. **Open.** The ancestry check is precise but applies only before `retarget`. Start B on A, squash-merge A before B opens its PR, then `observe(A) → verifyBase(A) → openPr(B)`. Because A is recorded `Merged`, `stacksNow(B)` is false. B opens directly against the destination without checking A’s pinned SHA. Require that check on **every path that first targets the destination**, including direct creation after a parent merge. Model the distinction between “merge result present” and “pinned parent present.” The Git ancestry operation itself can remain an implementation test.
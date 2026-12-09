NOT APPROVED

**2 — Closed.** `below` now reaches every ancestor in the finite task graph. The cancellation guard, automatic drop guard, and push check all use that closure. The depth-five counterexample from round 6 is blocked.

**6 — Partially closed.** The two-task manual-merge cases are covered. Three tasks expose three problems.

- Open A, open B against A, and let C reach `Pushing` on B. Run `ghMergeLower(B) → observe(B)`. B is `Parked/Misplaced`. S4 correctly refuses `cancel(B)` while C is pushing, but `wayOut(B)` fails because it omits that temporary wait. Preserve S4 and represent the wait.
- Open A ← B ← C. Run `ghMergeLower(C) → ghMergeLower(B) → ghMerge(A)`. If both lower-branch merges preserved ancestry, C’s approved commit reached the destination. `ghMerge(A)` marks only its immediate misplaced child B as landed. C can remain parked despite its commit being present.
- Open A ← B, close and observe A, then manually retarget and merge B. Run `reconcile(A) → verifyBase(A) → start(C)`, where C is a fresh dependent of A. `canStart` accepts A, but `start` flags a violation because A’s own PR is still `Closed`. The start invariant must accept independently verified carried commits.

**7 — Closed for the reported squash race.** When B started on A, squashing A blocks both fresh PR-creation actions and hm’s retarget. One precision issue remains for multiple needs. If X was already squash-merged and verified before B started on open A, `needRewritten(B)` still sees X and blocks B. Record which parent SHA B actually started from.

**Written exclusions.** The changed-head comparison can remain a written Git check if hm verifies the approved tree and separately checks each pinned SHA’s ancestry before crediting a merge. Tree equality alone cannot establish S7. A squash that carries lower work is unsafe to omit as specified. Manually retarget B and squash it into the destination while A is open. B’s changes can land while A’s approved SHA remains absent. Model that outcome explicitly so hm records B’s destination merge, preserves A’s disposition, and holds dependents whose pinned SHA is missing.
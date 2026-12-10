NOT APPROVED

**Finding 6 remains open.** The new guard closes the round 8 squash trace. A preserving merge can still credit a misplaced task whose approved commit is absent from the destination.

1. Open A against the destination. Open B and C against A, both from the same A commit. B and C each need only A.
2. Run `ghMergeLower(C) → observe(C)`. C is parked. A’s branch now contains C, but B still points to the history it had before C merged.
3. Run `ghRetarget(B) → ghMerge(B)`. B’s preserving merge carries A’s original commit into the destination. The model sets `A.landed` and leaves `A.rewritten` false. C’s commit is still absent.
4. Run `baseCatchesUp(C) → reconcile(C) → verifyBase(C)`. The revised guard passes because A is C’s only need. hm credits C.

The reported three-task run checks a chain. This trace uses two siblings. **Give the model a way to distinguish A’s original commit landing from the later A branch tip containing C landing.** Add the sibling trace as a regression that keeps C parked alongside the existing positive chain test.

For the build, require an ancestry check for C’s exact approved SHA against the current destination before granting carried or misplaced merge credit. Test the sibling case with real Git commits.
# Meaningful behavior testing

Users may extend or waive recommended checks for a named candidate.
Record omitted checks, failures and residual risk separately. A waiver
cannot establish coverage, erase failures or authorize new test machinery.

Apply this reference with the workflow’s installed coverage profile and
expansion limits in every writer and accepted-finding repair prompt.
Before selecting or expanding test machinery, apply the baseline’s
[verification infrastructure rules](engineering-baseline.md#keep-verification-infrastructure-proportional).
Use the existing complexity-expansion gate for substantial support systems.
Tautological tests and tests that detect only incidental implementation changes
are harmful. Do not create a bug-fix regression test without a genuine
behavior-coverage gap. This guidance does not mandate TDD for every task.

For test-driven development, write a failing test only for an accepted
observable behavior or invariant that existing coverage does not adequately
protect. Confirm that its failure comes from the missing or incorrect behavior,
then implement and verify the behavior. Do not manufacture a failing assertion
merely to satisfy a red-green sequence.

A tautological test restates its own setup or proves a mock's configured answer
rather than exercising the production behavior. Derive expectations
independently from the accepted contract; do not copy the implementation
algorithm into the expected result. A test that fails when the guarded behavior
is bypassed is a useful causal check, but does not alone establish that the
asserted behavior is meaningful.

A change-detector test fails on incidental implementation changes while accepted
behavior remains correct, such as an arbitrary private helper sequence or
internal representation. Assert stable observable outcomes and relevant
invariants. Exact output, ordering, or interaction assertions remain justified
when those details are themselves part of the accepted contract; not every
snapshot or interaction test is inherently invalid. Examples include accepted
persisted formats and migrations, wire formats, public API contracts, and
accessibility semantics. Their expected values must still come from the
contract, not merely the current implementation.

Before adding a bug-fix regression test, identify the genuine behavior-coverage
gap and the observable defect the test would catch. A defect observed while
tests pass is a reason to investigate verification coverage, not automatic proof
that another automated test is appropriate. Check whether relevant tests ran on
the affected candidate, whether their inputs or assertions miss the behavior,
and whether the defect requires native or device evidence. Reuse or repair an
existing meaningful test where sufficient. Do not add one test per bug as a
ritual, duplicate existing coverage, or preserve erroneous expectations after an
intentional behavior change. A new test may be justified when a distinct
boundary, input, or ordering reveals a real uncovered contract, even if the
feature already has tests.

If no new automated test is chosen, state why existing coverage, an appropriate
existing-test repair, or the shortest meaningful manual/platform check addresses
the verification need. Mark unperformed checks as pending; do not claim coverage
merely from a checklist. Deleting or loosening an existing assertion requires
explaining the accepted behavior, why the old assertion does not represent it,
and the replacement or existing evidence that protects it. Such edits follow the
normal authorized implementation and review path; this creates no extra per-test
approval gate and does not authorize removing valid coverage.

Keep the selected coverage profile, test-expansion limits, existing-seam
preference, and manual/platform boundaries intact. This guidance does not
require TDD for every task, weaken accepted behavior, authorize a new harness,
or permit dismissing a valid failing test as a change detector without evidence.

## Causal evidence

Every test must protect a distinct causal guarantee. Accept an automated test
as causal evidence only when it would fail if the guarded production behavior
were bypassed. This necessary check does not by itself make the asserted
contract meaningful.

For a permission or early-return path, one case may assert both the outward
result and zero downstream effects using an existing counter, spy, or fail-fast
fake. Do not count a mock that independently returns the expected denial, a
compile-only check, or an assertion disconnected from the production path. This
rule does not authorize a new integration harness, server fixture, simulator,
emulator, or device run.

## Installed test coverage policy

Honor `testing.coverage` for every task and accepted review repair:

- `minimal`: New automated tests default to zero. Name the shortest exact
  manual validation path and add at most one cheap causal test only for a
  meaningful deterministic app-owned risk that existing evidence does not
  protect and that reuses existing seams.
- `moderate`: require focused causal coverage for meaningful deterministic
  changed behavior or accepted defects using existing seams. Reuse or repair
  sufficient tests; add tests only for genuine behavior-coverage gaps.
  Cover the primary success path plus the most relevant failure or boundary;
  document why any meaningful behavior remains manual-only.
- `extensive`: plan comprehensive automated coverage for relevant success,
  failure, boundary, regression, and interaction paths across affected
  app-owned layers and platforms wherever deterministic existing seams permit.
  Explicitly identify any remaining manual, device, or external-system boundary.

The selected profile governs the plan matrix, every writer and repair prompt,
manager integration, independent code review, verification receipts, and final
conformance. It is an expectation level, not a line/branch percentage promise
or a mechanical test-count quota. Apply [meaningful behavior testing](#meaningful-behavior-testing)
for test selection, TDD, bug fixes, existing-test changes, and causal evidence.

Under `minimal`, pause before a second new test for one bounded outcome, more than
three across a program-sized task, or roughly 100 test/support lines for one
outcome. Under every profile, pause before adding a test-only production seam,
new fake/helper framework, scheduler model, dependency, integration/server/
device harness, duplicated bootstrap, exhaustive low-value permutations, or
test growth materially disproportionate to the selected profile and risk.
Report the unmet coverage expectation, smallest adequate approach, projected
footprint/runtime/maintenance, and recommendation. The coverage selection never
authorizes a device run or permanent support system; obtain separate approval
or report the accepted gap. Reviewer severity never bypasses this gate.

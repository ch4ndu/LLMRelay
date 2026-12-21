# Review budgets and dispositions

## One lineage and three counts

Bind each gate to the task's stable report, canonical scope, logical role and
lane. Normalize scope and path aliases to the same owned outcome before looking
up prior attempts. Resume, generations, spelling changes, candidate revisions
and expressly authorized profile changes carry the same lineage and counters.
Use distinct invocation IDs and artifact paths. Reconcile a receipt and its
result at most once under that identity, including after a resume.

Record delivery, substantive assessment and gate closure separately:

- A verified host dispatch or a successful provider spawn is a delivery.
  Missing observations, unresolved identity, a killed launcher, incomplete or
  failed persistence, and potentially live provider work leave recovery ambiguous.
  Charge an ambiguous attempt to the delivery ceiling and stop replacement.
  Never infer pre-dispatch failure from silence, a launcher exit, or elapsed time.
- A positive pre-dispatch rejection after validated output paths, with a matching
  runner receipt and intact persistence, establishes that the provider never
  started. It uses no ordinary delivery. A missing marker or legacy receipt
  leaves the delivery observation unknown. For final review, an initiated attempt
  still counts toward the final ceiling.
- Count a substantive assessment when the response contains usable engineering
  judgment about the actual candidate, including findings returned with a failed
  runner status. Inspect the original result, provenance and scope. An exit code,
  nonempty file, token-looking verdict or an exit-zero report that could not read
  the source is insufficient. Keep useful findings from a delivery failure and
  charge the substantive round; a failed delivery cannot close the gate.
- Close only on a valid explicit judgment from the configured independent role
  for the candidate and verified required evidence. For a failed gate, preserve
  the assessment, manager disposition, evidence and unresolved requirement.

For risky transitions, identify the property at stake, failing sequence,
nearest adjacent case and cheapest check that distinguishes them. If two
repairs fail on the same property, revisit the design and ownership before
another attempt. Stay within authority and preserve the counts. Reviewers
honor only documented deferrals under the [compile pilot](engineering-baseline.md#optional-compile-pilot).

## Ordinary plan and code review

**Plan review.** Each task may use up to **five plan-review deliveries**
without further permission. After the initial review, consolidate accepted
findings, revise the plan and ask the retained reviewer to recheck it as
needed. Stop on approval. If the fifth delivery leaves the plan unapproved,
report the open findings and stop. Plan review has its own budget separate
from code review.

**Code review.** Each task may use up to **five code-review deliveries**
without further permission. Start with one integrated review. For each
in-scope change request, consolidate the accepted findings, repair the
candidate, run the affected checks and give the retained reviewer a focused
recheck. Continue through calls three, four and five as needed. Stop on
approval. If the fifth delivery leaves the gate unresolved, report the open
findings and stop. Keep one task-wide `code_round` across lanes, generations,
resumes and profiles. Count any code recheck after final repair in the same
five. All five are available during ordinary review.

**Infrastructure recovery.** Each gate permits one replacement after a proven
terminal infrastructure failure with no usable assessment and a corrected
cause. A proven pre-dispatch rejection can use that same replacement allowance.
Count any delivered replacement or ambiguous delivery against the role's
ceiling. Ambiguity stops replacement. A nonzero exit or malformed response
alone gives no retry authority. Continue only within the approved scope.

## Verdicts and final disposition

Use the same prompt contract in plan, code, and final reviews, including focused
rechecks. Require exactly one terminal verdict from
`APPROVED`, `REQUEST_CHANGES`, or `NEEDS_REWORK`, with findings and evidence.
Check the prompt before launch and validate the returned judgment against the
reviewed candidate. Specify candidate identity, scope, evidence and exclusions.
The final verifier is fresh, exact-profile, read-only and limited to verification.

The final lineage allows **three attempts total**, including initial delivery,
ambiguous attempts and any terminal infrastructure replacement. Within the
ceiling allow **one** confirmed terminal infrastructure replacement with no
usable assessment, and **one** substantive follow-up, for either evidence
reconsideration or a repaired candidate. Reserve the applicable allowance
before launch or repair. A replacement of a failed follow-up stays within both
ceilings. Ambiguous delivery stops replacement until the original is reconciled
and never authorizes another launch of that ambiguous work.

- An authoritative `APPROVED` proceeds to manager conformance. Malformed,
  unauthenticated or non-assessing responses leave the gate incomplete except
  for a qualifying terminal infrastructure replacement. Structural
  `NEEDS_REWORK` ends the gate incomplete and returns any changed decision to
  planning. It does not open a dedicated repair.
- On an authoritative `REQUEST_CHANGES` limited to an evidence dispute, pilot a
  single fresh, focused reconsideration only with an unchanged frozen candidate
  and contract, the original finding and judgment, decisive corrected primary
  evidence, and still-valid checks. A ledger-only correction can reuse evidence
  while its inputs still match. Genuine defects use the repair path. If the
  evidence cannot be obtained or the reconsideration fails to approve, close
  incomplete. Record elapsed time, the disposition, candidate changes and any
  later reversal.
- On an authoritative `REQUEST_CHANGES` requiring a candidate repair, consume
  the single substantive follow-up before one dedicated, consolidated configured
  writer repair. First check that a code-review delivery remains. If all five
  were used, report the final finding and stop before starting the repair.
  Track the repair in `final_repair_round` and its code recheck in `code_round`.
  Rerun invalidated focused checks and the aggregate
  only when its actual inputs are invalidated. Require the single dedicated
  retained code-review recheck to explicitly approve. Nonapproval, malformed
  output, failed delivery or ambiguity ends incomplete. Refresh invalidated
  conformance before the fresh verifier sees the repaired candidate, prior findings
  and accepted fixes. Its nonapproval ends incomplete. There is no second
  substantive follow-up after either path.

If the final provider is unavailable, report whether waiting, an explicitly
authorized prequalified profile within the remaining budget, or expressly
permitted direct manager closure is available. Label direct closure as such.
Only an authentic independent verdict can establish independent verification.

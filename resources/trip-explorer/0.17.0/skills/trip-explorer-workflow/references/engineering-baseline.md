# Default engineering baseline

Apply this baseline to engineering work, proportionately to uncertainty, cost,
and impact. A small understood change needs only a brief assessment and focused
verification. No separate document, experiment, review, agent launch, or approval
is required solely to satisfy this baseline. Use existing task records.

This reference can be adopted by project instructions independently of TRIP.
Reading it does not activate TRIP, its delegated roles, live preflight, or review
ceremony. When TRIP is invoked, its configured roles and authority gates still
apply. Project and user constraints remain authoritative.
Within TRIP, [explicit user decisions](review-budgets.md#user-decisions)
can vary any recommended step. Report all unverified claims and preserve
actual results and authority boundaries.

## Request and evidence

- Reconcile the latest request, added constraints, existing decisions, relevant
  guidance, current source, and existing authorization. Clarify only consequential
  ambiguity that available evidence cannot resolve.
- Define the observable outcome and evidence needed to establish it. Distinguish
  source inspection, build checks, behavior tests, runtime/integration checks,
  and external or human acceptance. One category does not silently prove another.
- Identify critical assumptions: those whose failure prevents completion,
  changes the approach, or wastes substantial dependent work. Separate established
  evidence from assumptions and state the consequence of unresolved ones. Do not
  inventory every hypothetical risk.

## Feasibility before dependent work

- Establish both the required capability and the ability to obtain acceptance
  evidence in the intended environment. Naming a test is insufficient: check
  relevant access, interfaces, data, tooling, and observability.
- At plan review, name the actual user action and downstream observation, the
  artifact and environment that exercise it, and the result that changes the
  decision. Record any unavailable prerequisite and when it becomes obtainable.
  Keep useful independent work moving. Leave later device/operator proof open
  until it is authorized and observed.
- Reuse evidence that applies to the relevant version, configuration, authority,
  and execution path. Otherwise use the smallest authorized representative check.
  Before running it, state the question, results that support or change the
  approach, bounded scope, and next decision. Avoid building a general harness.
- Resolve fundamental capability, access, compatibility, and proof uncertainties
  before substantial dependent implementation. Independent work may continue if
  it remains useful when the assumption fails. Make material speculative
  investment explicit and apply existing scope/authority rules.
- Order coherent increments by prerequisite dependencies. Exercise a representative
  end-to-end path early when integration is a material uncertainty. Final
  verification should confirm feasibility, not first discover a critical blocker.
  When a prerequisite can only be checked later, make that dependency and the
  exposure explicit before investing in dependent work.

## Justify complexity

Introduced complexity must support a requested behavior, an established project
need, or a concrete relevant failure. For a substantial new mechanism, identify
the simplest adequate alternative, the specific constraint that makes it
insufficient, and the chosen approach's ongoing maintenance obligations. Reuse
existing project mechanisms when they meet the requirement.

Do not add generality solely for hypothetical future consumers. Current
duplication, a shared invariant, or an unstable boundary can justify an
abstraction; state that justification. Apply this assessment to implementation,
verification, recovery, review steps, and evidence infrastructure alike.
Reassess material growth through existing scope and authority gates. File/line
counts, test counts, and task duration are signals to investigate, not verdicts.
No separate document, review round, or routine permission gate is added.

## Keep verification infrastructure proportional

Define the acceptance claim before choosing test machinery. Consider applicable
existing evidence, existing fixtures, focused tests at established seams, and
bounded disposable probes or authorized manual checks before proposing a new
permanent harness. This is an order of consideration, not a requirement to run
every option. Preserve the installed coverage policy and acceptance criteria:
manual checks do not replace required regression coverage, and unit tests do
not establish external enforcement or runtime behavior they cannot observe.

New permanent test infrastructure requires a concrete recurring need and an
explanation of why simpler options cannot establish the required evidence.
Account for setup, execution, cleanup, dependencies, failure diagnosis, and
maintenance. "More coverage" or "future reuse" alone is insufficient.

Treat substantial verification infrastructure as part of the solution and apply
the existing complexity-expansion gate. New process/service orchestration,
duplicated bootstraps/configuration, persistent state, dependencies, retry or
recovery systems, and generic testing frameworks are reassessment triggers,
not automatically defects. In the existing plan or scope discussion identify:
the claim, simpler checks considered, their specific insufficiency, the smallest
proposed addition, and ongoing cost. Do not silently classify a support system
as routine testing; existing scope authority determines any required decision.

If verification machinery grows materially or repeatedly fails independently
of product behavior, reassess the method before extending it. Distinguish a
product defect, an environmental limitation, and unnecessary infrastructure.
Check whether the evidence is obtainable at all; more machinery cannot resolve
an observability limitation by itself. Keep one-off probes disposable and
promote them only when recurring value justifies maintenance. Disposable probes
still respect existing runtime, scope, and permission boundaries.

## Execution and reassessment

- Implement within established ownership, coding standards, and authorization.
  Distinguish a bounded defect from evidence that the approach cannot satisfy an
  accepted requirement. Revisit the affected decision before more dependent work.
- Before another failed experiment or review cycle, state what changed and why
  the next attempt can yield different or more decisive evidence. An unchanged
  retry needs a concrete transient-failure hypothesis and a bounded retry policy;
  existing stricter retry limits still apply. Review counts and approval are not
  feasibility evidence.
- Pause only affected work. Use existing scope and authority rules for a new
  mechanism, material expansion, or changed acceptance criteria. Never silently
  weaken completion criteria. Do not restart the whole plan or repeat valid
  checks merely because execution became difficult.
- Reuse existing authorization. This baseline adds no routine permission gate
  and does not bypass sandbox/tool boundaries. Explain actual blockers and
  continue unaffected authorized work.

## Request verification and completion

Re-read the request and constraints; verify each named behavior, screen, flow,
and platform path. For UI work trace relevant user actions through their wiring.
Build success alone is insufficient. Check whether subsequent changes invalidate
prior evidence and repeat only affected checks when needed.

State incomplete or descoped work and continue useful authorized work. Claim
completion only when the request is satisfied or the user has accepted the gap.
Separate request verification from build/test verification in the final report,
including material evidence limits. Preserve existing Git identity, attribution,
commit/release authority, and completion-driven waiting rules.

## Role handoffs and review

The manager owns overall prerequisites and completion. Every delegated role
receives the relevant outcome, owned/protected scope, established assumptions
and evidence, unresolved prerequisites/stop conditions, required verification,
and existing authority. Workers apply this baseline within their scope, report
contradictory evidence, and do not restart program planning or redesign silently.
A worker's passing checks do not replace manager request verification.

During an already-required plan review, assess:

1. Which unresolved assumption could invalidate substantial work, and where is
   it resolved before dependent investment?
2. Can the proposed verification establish the claim in the intended environment,
   and can the required evidence actually be obtained?
3. What result changes or stops the approach rather than triggering more repairs
   or retries?

4. Does each substantial mechanism earn its complexity? What simpler adequate
   alternative was considered, which constraint rules it out, and what ongoing
   maintenance does the chosen approach introduce?
5. Are we verifying the requested behavior with the simplest adequate method,
   or creating a second system that needs its own engineering and verification?

During existing code and final reviews, check whether introduced or materially
changed mechanisms still serve the accepted outcome. Complexity findings must
name the unnecessary or duplicated responsibility, a concrete maintenance or
correctness consequence, and a simpler approach preserving accepted behavior.
Do not report over-engineering from size, style preference, or unfamiliarity
alone. Remove unnecessary mechanisms within scope; do not turn this check into
an unrelated refactor or an additional review round.

For consequential changes, trace changed values through the actual consumer,
including alternate platforms and lifecycle or concurrency interleavings that
can bypass the fix. Identify the observation that fails when the fix is bypassed.
Keep meaningful negative controls and reuse existing test seams. Report any
native path that remains unobserved. A narrow diff or green aggregate can still
leave a consumer unverified.

Use the existing plan/report for substantial work: outcome and evidence;
critical assumptions and consequences; prerequisite checks and decisions;
dependency order; remaining evidence limits. No new ledger schema is required.

## Complexity expansion decision gate

Implementation authorization covers the approved outcome and described
solution shape. It does not authorize an unplanned permanent framework,
analyzer, linter, parser or compiler surrogate, code generator, background
subsystem, module, dependency, integration harness, test framework, duplicated
bootstrap, or other support system. Apply this gate while planning and again
before implementation or review-driven repair. Treat support or test
infrastructure with a maintenance surface materially larger than the behavior
it protects as the same kind of expansion. Profile-appropriate causal tests
using existing seams do not trigger this complexity gate, though the separate
test-expansion rules below still apply.

Before editing an expansion, stop the affected writer or repair and present the
user with:

- the required outcome and evidence for the gap;
- the smallest adequate solution and its focused verification;
- the proposed expansion and why the smaller solution is insufficient;
- the expected permanent footprint in files, approximate code and test size,
  dependencies, build or CI runtime, and ongoing maintenance; and
- a recommendation.

Wait for an explicit choice. When planning proposes the expansion, obtain that
choice before plan review or approval and record it in the plan. When the need
emerges later, pause the affected edits. Plan approval, general implementation
authority, assigned ownership, or reviewer severity does not approve an
expansion that was not presented this way. A reviewer may identify a gap but
cannot authorize new scope. Require every implementation and accepted-finding
repair prompt to return `scope-expansion-request` with this comparison before
editing the expansion. Continue only non-overlapping approved work that cannot
prejudice the decision. When classification is uncertain, pause and ask.

## Verification pacing and conformance

During implementation and ordinary repair, the named build owner runs focused
behavior checks and affected module/source-set/platform compiles from project
configuration. Reuse evidence only while relevant files, contracts, build
inputs, and configuration are unchanged; record every invalidation. Never
repeat a broad matrix solely because a review round is new.

Order checks by how cheaply they can distinguish a material failure. Check
changed schema/restore consumers, affected compiles, causal branches and
packaging inputs as applicable before expensive aggregation or independent
code review. Inspect package-bound docs for stale claims before the candidate
freeze. A packaging README edit can invalidate package evidence; a shared
dependency or consumer contract can invalidate multiple platforms. Recover
each remaining dimension after a failed aggregate and keep evidence for
unaffected dimensions when its real inputs still match.

Write a verification receipt for every completed check: candidate Git/diff
identity, command or inspection, covered acceptance rows/platforms, relevant
inputs, result, elapsed time, and invalidation conditions. Before any later
gate—including an authorized release—reuse every still-valid receipt and rerun
only missing or invalidated dimensions. A release-metadata-only change gets
lightweight consistency and diff hygiene; rebuild only artifacts whose embedded
metadata changed. Record a reason whenever a full gate is repeated, and count
unnecessary conservative duplication separately in the final timing report.

Once the independent code reviewer approves the integrated candidate, run exactly one
post-review final matrix for the stable integrated candidate entering final
verification. Bounded work uses the configured proportionate plan matrix.
Broad/project-wide work uses configured broad checks.
Sliced program outcomes use bounded matrices; a consolidated program uses one
aggregate plan-specific matrix across all affected outcomes/platforms. Run a
broad check earlier only when a broad contract itself changed and name why
focused evidence is insufficient. Empty/missing applicable configuration blocks
verified completion.

Then the manager checks every conformance dimension before final verification:
exact module/source-set/platform placement,
visibility, named docs/contracts, the essential code readability contract,
the selected test coverage profile, owned/protected paths, prohibited
dependencies or abstractions, preservation
constraints, one documentation owner/no-doc disposition, and
presence/location/boundary coverage for every named test. All must pass.
Candidate defects use ordinary repair only while budget remains;
material plan divergence returns to plan authority. An unresolved manager
divergence at exhaustion needs a user decision. Keep the conditional
final repair and dedicated retained recheck separate from ordinary review.

Workflow structure or verification speed alone does not justify a module split.
Use existing module/source-set boundaries first. Any actual split requires a
separately approved measured architecture plan proving cohesive ownership,
acyclic direction, measured current scope, and material reduction.

## Reversible diagnostic pilot

Use the pilot only for an expressly authorized, reversible diagnostic with a
trustworthy representative target and a proven or directly verifiable
restoration method. The reviewed plan records the hypothesis, control,
representative target, build inputs, exact observed action or workload,
success/stop conditions, owner, and promotion boundary. Establish which binary
and workload ran, compare the control and candidate under attributable inputs,
and capture restoration evidence. A negative result can complete the experiment.

For that diagnostic only, the reviewed plan may use a targeted build and
observation in place of the production code review and aggregate/final-verifier
gates. Require independent review of measurement logic when instrumentation
or event ordering could change the conclusion. The manager still verifies the
authorized diagnostic, result and restoration. If the narrowed path cannot
observe the failure, restoration is uncertain, or shared consumers or
higher-risk production behavior are affected, use the ordinary gates. Any
promotion to production requires authorization and full production gates with
current applicable evidence. Preserve device and external authorization.

Record elapsed time to a trustworthy outcome, invalid results and promotion
rework. Compare similar risks, artifact types and review effort; stop or amend
the pilot if artifact attribution, restoration or promotion quality degrades.

## Optional compile pilot

The default above stands unless the user explicitly selects the pilot and
project policy allows it. Keep every mandated check. Before review still
compile shared interfaces, dependency changes and unresolved integration
risks. For other expensive compiles, the manager can defer to the stable
post-approval matrix. Record the reason, exact check, inputs and invalidation
conditions in the handoff. Keep focused behavior checks. Stop deferring on
a required evidence gap or compile-only rejection caused by deferral. Run
the complete applicable matrix after approval. Reuse only current evidence
and route any code repair through retained review within the remaining budget
before fresh verification.

Use existing reports to evaluate ten comparable eligible tasks by project
and scope. Count tasks separately from report directories. Record permission
pauses, hand-written helpers, time to substantive review excluding user wait,
repeated build minutes, repeated-property findings, compile-only rejections
and fresh final findings. Report missing observations. Do not infer savings
or expand the pilot automatically.

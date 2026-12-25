---
name: trip-explorer-workflow
description: Run an opt-in engineering workflow with deterministic conditional Explorer assistance, repository-grounded planning, exact independent review roles, explicit approval before edits, proportional exact-ownership implementers, verification pacing, per-task timing, and a manager-owned completion gate. Use only when the user invokes $trip-explorer-workflow or explicitly requests this workflow.
---

# TRIP Explorer Workflow

For an explicitly requested guidance audit, follow [the read-only audit entry](references/guidance-quality.md#guidance-drift-audit)
and return its report; do not enter the engineering or role-preflight flow below.

## User control

Read the [progression policy](assets/progression-policy.json) and
[user decisions](references/review-budgets.md#user-decisions) before planning or dispatch.
Apply these rules throughout this skill and its references. Explicit user choices govern
every advisory stage, including unavailable roles and final disposition.
Honor explicit [session role overrides](#session-role-overrides) before
checking profiles or preparing a launch.
Record exceptions separately. Preserve launch, ownership and permission
requirements for all work actually performed.

## Preparation

Before the first authorized task write, including a preflight record, report
or prompt, the manager [prepares local storage](references/reports.md#first-use-storage)
for the new or resumed task. Skip setup for read-only work.

Apply [correction guidance](references/guidance-quality.md#corrections-and-durable-lessons) whenever user input corrects the active task.
Apply the [engineering baseline](references/engineering-baseline.md) before planning and in every role handoff.
Use existing gates; baseline checks do not automatically activate Explorer or add approval rounds.
Run one continuous planning-to-verified-implementation workflow. Keep the
manager as the only user-facing orchestrator and completion owner.

When the user selects a trusted global installation, follow
[global setup and discovery](references/maintenance.md#global-setup-and-discovery)
before any role call. Use its qualified roles and resolved preferences.
Throughout this skill and its references, replace the project bin prefix
with the trusted absolute workflow bin path. Pass the selected state explicitly
to the doctor, runner and observer launch. Never switch modes on a missing file.

Otherwise use the project installation. Read the installed `.agents/trip-explorer/config.json`, `adapters.json`,
`preflight.json`, the repository's configured guidance, and only task-relevant
documents. A missing or stale required path or
verification matrix is a project-adaptation gap; do not invent a substitute.
Read [report preferences](references/reports.md) and `testing.coverage` before planning.
If coverage is not `minimal`, `moderate`, or `extensive`, ask the user to select one.

Resolve each delegated role through its active override or the saved `roles.<role>.profile` default. The active host agent remains manager.
Require current [capability evidence](references/maintenance.md#optional-provider-qualification) for the selected adapter, provider, model, tier, authority and session mode. Check requested effort support separately. Never store or expose credentials.
At task start, recheck adapter availability and compare canonical CLI executable/version and adapter fingerprint with receipts using the optional doctor or equivalent checks (custom CLIs use their safe identity check). The AGY runner also checks runtime identity before dispatch. For native profiles compare available host identity and fingerprint, disclosing absent stable identity as described in [preflight](../trip-explorer-init/SKILL.md#invocation-preflight).
Missing or stale evidence for the selected profile or runtime, or unestablished native continuity, requires affected live preflight under existing authorization. An absent stable native identifier alone is not drift; version drift invalidates proof, not eligibility.
CLI versions are tested snapshots, not an allowlist or range; apply [capability-based selection and preflight](../trip-explorer-init/SKILL.md#delegated-role-selection) to unlisted versions too.
Use the existing configuration process for a qualified native-agent/custom adapter if the built-in interface is incompatible. Never silently drop authority flags or substitute profiles. Follow the recovery rules before replacing a failed call.

When cmux is active and the selected profile uses a CLI adapter, run roles through the provider-aware
`.agents/trip-explorer/bin/cmux_observer.py launch`. Keep the manager on the
left and all role terminals in separate tabs of one shared right split in
the same workspace. Never create a split per role or spawn hidden duplicates.
Invoke native-agent profiles through the host's configured native
agent mechanism. Without cmux, invoke CLI profiles through the installed runner.
**Approval reuse is required for every CLI launch**, including repairs and
retained resumes. Follow the [direct launch contract](references/cmux-recovery.md#direct-launch-and-approval-reuse).
Submit one installed launcher command in the prescribed order. Keep expectation
preparation, digest checks, waits and logging in separate unprivileged calls.
Preserve native trust prompts and all consent, authority and review gates.
Never launch a workflow role through `TRIP-*`, `codex-*`, or another orchestration
skill/script: that hides its console and can recursively create another worker.
Every role prompt must say it is already the assigned role and must work directly
without delegating or launching another Codex/agent process.

## Entry and authority

1. Re-read the latest request and constraints. Inspect repository guidance,
   status, relevant source, current docs, and an approved plan when present.
2. Choose new-task planning or recover an existing grant under the
   [consent and resume contract](references/reports.md#consent-and-resume).
   Keep production work read-only until authorized.
3. After review or an explicit exception, present the revision, scope and verification
   limits and ask once: “Approve and implement revision N within this scope?”
   A clear affirmative authorizes the exact plan, writer, integration and
   ordinary in-scope checks and repairs. Honor an explicit existing grant on
   its actual terms and any plan-only choice, hold or revocation. Editing never
   implies commit, push, merge, tag, version, publish, release, device,
   destructive or external authorization.
4. Preserve unrelated/user changes. Record `HEAD` and the complete changed-path
   inventory once at entry. For each implementation or inspection unit, declare
   exact owned, reviewed, shared, and protected paths and compare scoped hashes
   plus changed-path deltas at handoff. Outside-scope drift is preserved and
   reported but does not invalidate the unit; owned/shared/protected drift or
   unsafe attribution pauses it. Freeze the complete candidate diff identity
   once at integration and final review. Never repeatedly hash the whole tree
   merely because control passes between roles.

## Configured roles

Block dispatch if the selected adapter, provider, model, effort, authority
or session mode is unavailable. Offer the user a qualified alternative or
an explicit exception for the affected work.

| Role | Required authority | Required session | Purpose |
| --- | --- | --- | --- |
| Explorer | `read-only` | `retained` | Conditional repository evidence specialist, retained only while an activated uncertainty remains open. |
| Plan reviewer | `read-only` | `retained` | Five automatic plan reviews per task. |
| Implementer/fixer | `workspace-write` | `retained` | One writer per independent exact-ownership lane; never integration or completion owner. |
| Code reviewer | `read-only` | `retained` | Five ordinary reviews plus a separate conditional final recheck. |
| Final verifier | `read-only` | `fresh` | Fresh verifier of the frozen final candidate. |

Use the exact user-selected profile for each role. The same provider/model may
serve several roles only through distinct logical sessions. A final verifier
never resumes another role. Read-only prompts prohibit edits, write-producing
commands, builds, tests, generators, Git/config mutation, workflow invocation,
and delegation; the adapter must enforce read-only authority rather than rely
on prose alone. Missing or mismatched capability blocks that launch.

Never inspect while a writer is active.

## Session role overrides

When the user says “use Astra High for plan review this session”, apply
that choice across tasks in the current manager conversation until changed
or cleared. Honor narrower limits. Carry active choices and their scope in
the host's conversation handoff through compaction. Never rewrite saved
defaults. A new conversation starts with defaults even on a resumed task.
Each task report records the effective role, profile and scope as history.

Resolve the user's choice to a compatible profile in the trusted installation.
For identical profiles prefer the ID for that role. Keep the same ID on resume.
Apply a clear choice without asking again or waiting for a
capacity failure. Keep other roles unchanged. Recheck exact proof and sharing
permissions for each project. If ambiguous, missing or incompatible, explain
the gap and offer clarification, qualification or another explicit decision.
Never silently substitute a default or fallback. Selection grants no new
access, data sharing, live probes or retries.

The launcher accepts qualified built-in CLI profiles. Use the host's
verified native procedure for native roles. Custom CLI overrides need a
manual adapter procedure outside this selector. Explain that limitation
before dispatch. Never route a native or custom role through a built-in CLI.

Pass `--session-profile ROLE=PROFILE` for explicit profiles and
`--session-effort ROLE=EFFORT` for explicit effort to the doctor. On a
supported built-in model, “use Medium for plan review this session” can
reuse [matching capability evidence](references/maintenance.md#optional-provider-qualification).
Keep tested, requested and reported effort separate. Treat missing provider
metadata as unknown. Changing or clearing effort follows the same fresh
generation and resume rules as changing the profile.
Use the logical role and selected profile in expectations and follow the
[launch contract](references/cmux-recovery.md#direct-launch-and-approval-reuse).
When a binding changes, including on reset, reconcile outstanding attempts,
then start a new generation and provider session. Preserve ownership,
findings, verdicts and consumed review counts. Before any retained resume,
including after a reset or a new conversation, compare the prior receipt and
reported generation with the current task, lane, role, profile and effort. Start a
new session if they differ. Keep provider sessions separate across roles and tasks.

## Identity and accounting

Native-agent delivery applies only to native profiles. Preserve logical roles,
generations, counters, findings, and full handoffs in cmux. Use host-observed
native delivery or runner-observed provider dispatch; a launcher acknowledgment
only confirms launch handling. After exit,
resume built-in CLIs with `--resume-session <UUID>` from the same role/profile/lane's
receipt through the runner or `cmux_observer.py launch`. Never select the latest
session or resume fresh verifiers. Use distinct result/completion paths per call
and record native IDs separately from logical identity.
For [Google Antigravity](../trip-explorer-init/SKILL.md#google-antigravity), use
the validated JSON conversation ID. Check requested file effects independently
and keep command-based checks with the manager. A quota error or missing
result cannot authorize a retry or a provider change.
For older or custom output, establish whether usage is per invocation or cumulative before interpreting totals; keep unproven metrics unknown.

Normalize one workflow base, role labels, and optional lane labels to lowercase
`[a-z0-9_]+`. Name roles `<base>_<role>[_<lane>]_g<generation>`, omitting the
lane suffix for the default single-writer path. Begin at generation one and
never reuse a generation. Reuse retained roles while provenance is available;
rehydrate a lost role at its next generation with exact tuple, authority,
counters, findings, ownership, and authoritative context.

Use [review budgets and dispositions](references/review-budgets.md) for plan,
code, and final review. Count deliveries (including ambiguity) separately from
substantive assessments and closure. Plan review and code review each allow
five automatic deliveries per task without round-by-round permission.
Stop on approval. Count dedicated final rechecks separately. Charge every
delivered or ambiguous review against any user task cap. Never relaunch
an ambiguous attempt.

Use one ignored [task report](references/reports.md#durable-context-timing-and-acceptance)
for current scope, status, acceptance, approval, evidence and timing. Use
[role consoles and recovery](references/cmux-recovery.md#role-consoles-and-recovery)
for dispatch and partial-write recovery. Keep the manager turn active and use
[blocking waits](references/maintenance.md#completion-driven-waits). Do not queue
completion messages into the conversation. For optional helpers see
[evidence checks](references/evidence-format.md) and
[maintenance](references/maintenance.md).

## Deterministic Explorer activation

By default Explorer is conditional, never a routine relay. Read [the activation reference](references/explorer-activation.md), complete its census, and launch only under its planning, rescue, or final conditions.
Otherwise record `Explorer not invoked`. Never request routine capsules,
post-wave deltas, or repair checks; apply the reference's output, measurement,
retention, and second-rescue approval rules to every invocation.

## Planning and size

1. Follow [discovery recommendations](references/guidance-quality.md#discovery-recommendations), then conduct the bounded census. Apply the deterministic gate; ask
   Explorer only its activated evidence question or plan directly from current
   repository evidence.
2. Interpret evidence and draft the file-level plan yourself with scope,
   critical assumptions, obtainable evidence, prerequisites, dependency order, architecture, edge cases, docs, verification, the installed test-coverage
   level and resulting test matrix, platforms, completeness criteria, and exclusions.
   Present it using [explanation guidance](references/guidance-quality.md#explanations-the-user-can-assess).
   Before handoff, verify referenced commits, commands, direct callers and
   tests, exact ownership, permitted environments and reviewer access. Recheck
   the [review packet](references/maintenance.md#review-inputs) at integration.
   At review, name each consequential user action, the representative artifact
   and environment that can exercise it, and the result that would stop or
   change the plan. Show any unavailable prerequisite, when it can be resolved,
   and which dependent work waits. Surface an empty applicable verification
   matrix at plan review as a project-adaptation gap. Apply the [complexity
   expansion gate](references/engineering-baseline.md#complexity-expansion-decision-gate)
   before selecting any expansion and obtain the user's decision if it applies.
3. Before plan review, identify the immediate purpose (exploration, expressly
   reversible diagnostic, or production work) and classify the delivery scope:
   - **bounded:** one tightly coupled outcome; ordinary multi-file/layer
     traversal is not automatically broad;
   - **broad:** one coherent outcome with materially wide ownership/blast
     radius across platform, shared/public, build, release, or verification
     contracts;
   - **program-sized:** multiple independently reviewable outcomes or major
     subsystem/platform slices with materially long work.
4. For every task, create a concise ownership/dependency map. Bounded work uses
   one owner without lane ceremony. When two or more independent outcomes can
   materially shorten the work, identify exact owned paths, shared/protected
   seams, dependency edges, focused checks, integration order, and one manager
   integration/documentation owner. Identify the smallest interface each next
   consumer needs and group changes that must stay coupled. Complete mutable
   shared seams first, then
   run only disjoint lanes concurrently. If safe ownership or separable inputs
   cannot be proven, use one writer.
5. For program-sized work, expose coherent slices, ownership, verification,
   rough elapsed range, uncertainty, and cost. Obtain an explicit sliced versus
   consolidated choice. Slices use bounded outcome matrices. Consolidated work
   uses the same dependency-aware lanes: finish blocking seams, run independent
   exact-ownership lanes concurrently, integrate once, and use one aggregate
   plan matrix. A one-go choice means one approved program and integration
   cycle, not one monolithic writer. Never silently create branches, releases,
   or workflows or override that choice. Reclassify after substantive scope
   change.
6. Include the baseline [review questions](references/engineering-baseline.md#role-handoffs-and-review) in the reviewer handoff. Have the retained plan reviewer return exactly `APPROVED`,
   `REQUEST_CHANGES`, or `NEEDS_REWORK`. Preserve every finding/disposition and
   repeat focused rechecks after consolidated revisions until approval or
   exhaustion of the current allowance. If unresolved, present user choices. After
   approval or explicit override, apply the combined consent decision
   under Entry and authority.

## Authorized implementation and review

1. Build the implementation capsule from outcome, classification, constraints,
   plan/snapshot, contracts, acceptance checks, docs, artifacts, risks, and
   ownership. Reconcile Explorer evidence against source; it is not authorization.
2. Launch the single retained configured writer for
   bounded work or one retained configured writer per proven disjoint lane. Give
   every writer exact owned and protected paths, shared-seam state,
   dependencies, the [essential code readability contract](references/guidance-quality.md#essential-code-readability-contract),
   [installed test coverage policy](references/behavior-testing.md#installed-test-coverage-policy),
   planned test matrix, manual boundaries, approved test support and integration order.
   Writers preserve concurrent
   changes, never edit another lane or shared integration/docs surface, and
   return `scope-expansion-request` instead of redesigning the approved plan.
   Multiple lanes may write concurrently only while their mutable inputs and
   output paths remain disjoint; otherwise use one writer or a shared-seam
   barrier. Writers never own integration or completion.
3. Name exactly one build owner and one build slot for the checkout. Concurrent
   writers return requested checks and yield at a coherent source checkpoint;
   only the build owner runs write-producing builds, tests, compiles,
   formatters, generators, or shared-daemon cleanup. Batch compatible checks.
   A check may overlap another writer only when that writer cannot mutate any
   input to it; otherwise pause writers for the check or use an authorized frozen
   input copy and limit the evidence to that copy. A shared build can read another
   lane's output even when the writers' edit paths are disjoint.
4. After all relevant writers yield, the manager integrates once, inspects
   effective behavior and the complete candidate diff, applies documentation
   policy and the essential code readability contract, and runs diff hygiene
   plus focused checks through the build owner.
   Only an explicitly selected [compile pilot](references/engineering-baseline.md#optional-compile-pilot)
   may defer eligible compiles. Identify deferred inputs in the handoff.
   Consolidate routine failures using [repair decisions](references/guidance-quality.md#repair-or-revisit-a-decision)
   and [proportionate execution](references/guidance-quality.md#proportionate-execution).
   For difficult investigations, apply [explanation guidance](references/guidance-quality.md#explanations-the-user-can-assess).
5. Except for a qualifying [reversible diagnostic pilot](references/engineering-baseline.md#reversible-diagnostic-pilot),
   start one independent integrated code review. Initialize `code_round=0` only
   for a new task and recover the existing counter on resume. Require
   exactly one terminal `APPROVED`, `REQUEST_CHANGES`, or `NEEDS_REWORK`.
   Apply [completion criteria and review scope](references/guidance-quality.md#completion-criteria-and-review-scope) across handoffs and rechecks.
   The reviewer applies project documentation rules and the essential code
   readability defaults to changed comments and documentation, then checks the
   selected test coverage profile against every acceptance row. The manager
   decides whether each finding is a current defect separately from whether its
   proposed remedy is proportionate.
   Consolidate accepted findings
   into one repair batch, parallelizing only still-disjoint ownership, then run
   focused invalidated checks through the build owner and give the same reviewer
   a retained recheck. Repeat within the current task allowance when
   accepted in-scope findings remain. Stop on approval. Repeated findings that
   expose disputed ownership, design or product tradeoffs return to the affected
   plan decision before another repair.

Do not add permanent integration/server/bootstrap/UI/screenshot/device harnesses
without explicit user authorization. Prefer source tracing, existing coverage,
affected compilation, and reported manual boundaries. Do not run a device,
emulator, simulator, or live runtime path unless the current request explicitly
authorizes it.

## Verification and final gate

For production promotion and other ordinary or higher-risk work, apply
[verification pacing and conformance](references/engineering-baseline.md#verification-pacing-and-conformance)
before freezing the integrated candidate and follow steps 1 and 2. For an
eligible [reversible diagnostic](references/engineering-baseline.md#reversible-diagnostic-pilot),
complete the approved measurement and restoration checks and proceed to step 3.

1. Invoke no-verdict final Explorer traceability only for an explicitly
   repository-wide request, three or more production modules, or unresolved
   source-evidence conflict. Otherwise record `Final Explorer not invoked`.
2. Launch the configured fresh exact final verifier with authoritative frozen
   candidate evidence, installed preflight match and enforced read-only
   authority. Use the [three-verdict prompt and disposition rules](references/review-budgets.md#verdicts-and-final-disposition)
   for every pass. One initial review and one conditional fresh follow-up
   are automatic. A repair includes a separate retained code recheck.
   Return unresolved decisions to the user.
3. The manager rereads request/plan/diff, traces every requested behavior and
   platform, consumes fresh evidence, and runs only missing/invalidated
   configured dimensions. Apply project documentation policy and separate
   request verification, builds, tests, manual/device evidence, docs, and risk.
   Use [explanation guidance](references/guidance-quality.md#explanations-the-user-can-assess); show accepted requirements,
   delivered behavior, evidence type, and uncertainty from existing records.
4. The manager owns ordinary completion. Record direct user acceptance separately. Stop at verified implementation by
   default. Require separate authority for Git integration or release.
5. Report an implementer-quality assessment from observed ownership, review rounds,
   finding severity/repetition, repair regressions, manager corrections,
   documentation compliance, and retained-context behavior. Classify corrections
   using [correction guidance](references/guidance-quality.md#corrections-and-durable-lessons) before treating them as failures.

Pause affected work for unsafe ownership or missing authority. Present
[user decisions](references/review-budgets.md#user-decisions) for unavailable
roles, exhausted allowances, failed repairs or unresolved verification.

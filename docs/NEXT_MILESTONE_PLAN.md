# AgentPane roadmap and next task

## Product priorities

[Shared project memory](TASKDECK_SHARED_MEMORY_PLAN.html#delivery) landed
in `673ba39` and `275bf33`.

[Full access for this task](MILESTONES.md#after-shared-memory) is complete
for prepared separate workspaces on supported Codex and Claude builds.
The [December 20 checks](provider-qualification-20261011.md#december-20-compatibility-checks)
cover Single agent, TRIP and a mixed team. Provider trust can still require
input when a new folder opens. Original folder and Antigravity retain the
usual prompts.

[Task Reports and Documents](MILESTONES.md#task-reports-and-documents)
brings report links, the reader and retained revisions together. Use the
[native walkthrough](#task-reports-and-documents) for both workflows.

The current [follow-up milestones](MILESTONES.md#follow-up-milestones)
cover [unattended work and requirement evidence](WORKFLOWS.md#manage-unattended-work),
[continuing with another agent](OPERATIONS.md#continue-with-another-agent)
and [preserving reviews](OPERATIONS.md#review-a-saved-result).
**Connect native tools** is next.

## Native release walkthrough

- Repeat the [original folder, parallel work and overnight checks](../PRD.md#hands-on-regression-checklist).
  Leave one task waiting from before departure. Look for its status,
  recorded reason and a route back to the task even if no status changed.
  Confirm an eligible independent task can still use a free slot.

- Open **Queue preview**, set run limits and hold new tests. Reopen the
  project and verify that running work and manual preparation keep their
  own rules. Review **While away** after a status change.
- Link a run and local media to a requirement. Check what remains
  unverified. Draft a regression task and review its selected tests.
- Save progress, preview a separate question, then verify a stopped
  Implementer's checkpoint. Check that file changes block a stale switch.
- Reopen a saved review after restart. Request a revision and compare it
  with the prior result. Confirm old notes stay with their original files.

- Start the beta with an empty workspace. Reopen that same workspace after
  a restart and check task links, drafts, approvals and the local ledger.
  Verify service shutdown and recovery from a current backup. The
  [initial beta database](MILESTONES.md#initial-beta-database) uses schema 1.
  Older upgrade plans below are historical.
- Import a repository and check a team preset under **Finish setup**.
  With a TRIP team qualified for **Original folder**, queue two tasks
  in **Manual** mode. Switch to **Automatic**, review the first and
  check that the next waits until completion. Exercise an unexpected
  edit before the handoff. Confirm Single agent uses a separate workspace.
- Verify a separate workspace can run alongside the original. Test
  [Apply, Undo and interrupted delivery](TASKDECK_LEDGER_DELIVERY.md).
- Exercise the [Manager transport](TASKDECK_MANAGER.md) with each qualified
  provider. Verify keyboard handback, approvals, a resumed role and a fresh
  verifier. Recheck a structured Codex team on the 0.178.0 profile, including
  CLI 0.179.0 with the signed Manager entry. Exercise text
  questions between turns, steering during a turn and terminal closure at
  handoff. Check that tool and permission requests stay with the original
  bridge and that older structured sessions remain activity-only.
- Before reclaiming development storage, inventory live worktrees, running
  services, release receipts and unfinished evidence. Keep local drafts, active
  checkouts, recovery records and installed binaries.


## Native usability verification

- Import a disposable project with standalone TRIP files. Confirm the board
  opens directly. Choose **Finish setup → TRIP team**. Verify the step count,
  reused results, test suggestions, explicit approval and cost summary.
  Interrupt a check and return through **Project settings → Setup**.
- Set up Single agent in the same project. Visit **Providers** and return.
  Confirm only explicit approval can start a paid test. Exercise **Return
  to setup**, cancellation and a separately authorized retry.
  Use **Review permission** for a matching request and **Open session** for
  a terminal prompt. Change the request or replace the session before
  opening it and confirm AgentPane refuses the stale selection.
- Save a team for a recipe, edit the preset and verify the recipe still
  points to the original team. Confirm draft schedules start no agents.
- Trace a waiting permission, an unavailable terminal, review of a saved
  change and recovery after an uncertain response. Keep approvals separate.
- Check History scope and local dates across a clock change. Confirm that a
  schedule preview preserves the service’s elapsed cadence.

## Next after the redesign

Qualify [Claude Code and AGY Neon as TRIP Managers](MILESTONES.md#next-after-the-redesign--claude-and-agy-managers)
independently. Verify unattended operation separately for each supported
configuration before offering it for that team.

1. Check the installed CLI, the signed compatibility catalog and the exact
   Manager profile. Keep sign-in in the normal CLI. Show when the user is
   signed in but the installed version still needs Manager verification.
2. Use a disposable project and a saved team with a different provider as
   Implementer. Start from **New task**. Exercise fresh and resumed sessions,
   AGY folder trust and tool availability, and recovery from an interruption.
3. Open the running task in **Watch**. Ask a question, redirect active work,
   return keyboard control and confirm the same conversation continues.
   Verify automatic handoffs after Explorer, requested plan changes, a revised
   candidate and final review. Preserve approval and permission boundaries.
4. Review the saved result and diff. Confirm another original-folder task
   waits for completion before starting. Independently review the evidence
   for each version and enable only the Manager profiles that passed.
   Sign-in, a writer check or a standalone CLI review cannot clear this role.

## Pending native workspace work

Exercise the [separate change review window](MILESTONES.md#native-change-review-in-a-separate-window)
in the installed app. Check [provider updates](OPERATIONS.md#check-a-cli-update)
before changing CLIs.

## Task Reports and Documents

Verify [phases A–C](MILESTONES.md#task-reports-and-documents) with
disposable tasks.

1. Open a Markdown link from a Single agent result and an HTML report from
   a TRIP task. Find both in their respective **Reports** tabs. Confirm that
   the TRIP plan and reviews still open from **Overview**.
2. Read a table and a code block, find text, inspect the source and compare
   the report with **View changes** in separate windows. Save a copy, reveal
   it in Finder and open it externally.
3. Submit a revised report with the same filename. Restart the app and
   remove the disposable workspace through normal cleanup. Reopen both
   versions from History and verify the original link still shows the
   original content, authoring role and revision.
4. Check a missing file, a link into another project, an escaping symlink
   and HTML with scripts and remote resources. Verify that previews cannot
   run code, fetch resources or change task permissions or approvals.

## Provider qualification

AGY 1.5.32 and 1.6.0 passed separate [writer and six-role checks](provider-qualification-20261011.md#antigravity-1532-single-agent-writer)
on macOS. CLI updates require fresh verification for each affected project.
Claude Code 2.1.351 passed independent review for [isolated writing](provider-qualification-20261011.md#claude-21351-single-agent-writer)
and [all six TRIP roles](provider-qualification-20261011.md#claude-21351-trip)
with Opus 5.5 at high effort. Projects need fresh checks for this version.

Codex 0.178.0 passed independent review for [isolated writing](provider-qualification-20261011.md#codex-01780-structured-writer)
and [six TRIP roles](provider-qualification-20261011.md#codex-01780-supervised-trip)
on macOS. These earlier checks do not cover interactive Manager input.
New structured Codex Managers require the 0.178.0 profile and a rechecked
team. A [signed mapping](PROVIDER_COMPATIBILITY.md) can select that profile
for 0.179.0 with the updated app and service.
Existing 0.177.4 Manager sessions show activity only. Use the complete package
for [local upgrade checks](BUILDING.md#check-a-codex-candidate-locally).
After upgrading the installed CLI, verify the affected project profiles
and check the native app with the new installation.

## Historical engineering record

The October checkpoints and earlier plans below describe prior releases.
Dashboard, web transport and old setup instructions are historical. Follow
[Building](BUILDING.md) and [Project setup](PROJECT_SETUP.md) for the native app.

## Qualification update — October 15, 2026

The dated records below preserve earlier releases and their evidence.
For current steps, use the [native walkthrough](#native-release-walkthrough).

Provider-independent functional-v2 qualification is implemented through backend
admission, Main resume/publication, web transport and dashboard projections.
The integrated verification suite passes: 118 frontend tests and 490 Rust tests,
with two live-provider tests intentionally ignored. The all-Codex task
AJ-B0B87291 and all-Claude task AJ-E58677BC are accepted and done. The Claude
Main journey required stopping its completed read-only Manager before acceptance;
this is evidence of completion through supported recovery, not seamless automation.
The ordinary Claude continuity task AJ-7F5AE750 is also accepted and done.
Its Implementer paused after an edit, exited quiescent, survived dashboard reload
and resumed the same app/native session before submitting its candidate. Both
service checks and independent code and fresh final reviews passed. The completed
Manager lacked a recorded Stop event before final review and needed a supported
stop. A later authenticated Stop advanced its handoff before process exit;
acceptance still required all sessions stopped. This exercise does not establish
unattended completion. Fresh engineering final
verification approved the candidate. The refreshed local package passed its
release build and archive-integrity check. Nothing was published. After this bounded task, continue the authorized engineering/refactor
pipeline before optional distribution work. Earlier dated evidence below remains
historical and does not qualify the new contract.

## Claude Manager idle-boundary follow-up

The completed diagnostic found no recorded Stop event for the stalled ordinary
Claude Manager turn in AJ-7F5AE750. The service correctly kept that turn busy;
these records cannot distinguish provider non-emission from hook-forwarding
loss. A later authenticated Stop was admitted, and the handoff advanced before
the Manager exited. Acceptance separately required all sessions quiescent.
Elapsed time and terminal appearance must not become proof of readiness.

The verified bounded repair marks the exact eligible Manager handoff report
consumed in the existing transition transaction. The diagnostic found that the
task advanced without recording consumption. It preserves candidate, generation,
review and native readiness guards. Focused verification and independent code
review and fresh final verification passed. The local package refresh includes
this repair.

Missing Stop evidence remains an operational follow-up. Investigate the exact
provider/forwarder boundary only with a supported way to capture that evidence;
do not add a speculative readiness fallback. Acceptance for any future readiness
fix requires a native completed Manager handoff progressing without a manual
stop plus a causal regression for the confirmed app-owned cause. Existing
explicit stop controls remain the recovery path.

## October 14 completion checkpoint

The finite stabilization/refactoring queue has delivered the draft cleanup fix,
revision-bound task content/report extraction and coordinator failure-containment
extraction. Source through `17e6be4` is included in the refreshed local package.
The package matrix passed 586 tests (118 frontend, 203 library, 262 contract,
3 runtime), with two live-provider qualification tests intentionally ignored.
Formatting, compilation, release build and archive integrity passed. All 32
packaged browser smoke checks passed, including 900px/390px layouts, 200% root
text size, 407px/193px role settings and the narrow task dialog. The disposable
service was drained and the process inventory found no application instances.
Final evidence/documentation verification approved the checkpoint; no publication is planned.

| Disposition | Scope |
| --- | --- |
| Completed local engineering | Provider recovery and Claude hook projection within documented signal coverage; draft preservation; saved history, failure notices, session access, task dialogs, task content/reports and coordinator containment refactors. |
| Completed package/browser checks | Matching local archive and 32 smoke checks; details and evidence limits in [Stabilization checklist](STABILIZATION_CHECKLIST.md). |
| Provider-dependent qualification | Live allowance delivery, missing-hook detection and one complete native stop/release/resume journey remain unqualified. Existing deterministic tests do not establish these provider facts. |
| Optional/future product scope | Menu-bar/LaunchAgent integration, signing/notarization, publication/updater and additional product features are outside this finite queue. No further speculative refactor is selected. |
| Historical record | The sections below preserve earlier plans and checkpoint evidence. Their “next” wording and package counts describe those dates, not the current queue. |

Report-specific Refresh and Open Activity wiring was verified by source trace
and the existing DOM suite. The packaged smoke uses an unstarted task and does
not exercise a populated live report or native recovery controls. Browser
coverage is the current dark appearance and root text scaling, not light
appearance or browser page zoom. These limits remain explicit.

## Historical checkpoints and planning record

## Verified stabilization checkpoint — recovery escape paths and local build

Selected October 14: harden unclassified-failure navigation and vanished-hold
release reconciliation; verify the recovery journey across UI, authenticated
HTTP and owned-process boundaries; then produce a verified local package and
[acceptance checklist](STABILIZATION_CHECKLIST.md) before refactoring.
The two UI fixes and HTTP regression passed independent review and the package
verification matrix. Packaged login/navigation and core browser flows passed;
remaining responsive checks stopped on a cmux JavaScript timeout. All application
instances were drained and absence verified. Fresh final verification approved
the checkpoint; the checklist records the exact evidence boundaries. The next
step is the bounded saved-output history extraction below.

## Saved-output history refactoring

The existing history reader moved from `SessionTree.tsx` to `SessionHistory.tsx`,
separating transcript paging, decoding, search and export from live-session and
recovery controls. The moved body and remaining parent body match the prior
source, apart from exports/imports. Parent request-map ownership, mounting keys
and uncertain-request behavior are preserved. Independent code review, three
focused history tests, frontend typecheck/build and all 113 frontend tests
passed; fresh final verification approved the checkpoint. The local packaged stabilization
build remains the prior `76d0b29` checkpoint and has not been rebuilt for this
source-only refactor.

## Failure-notice refactoring

Failure-stop and provider-hold presentation and saved-request reconciliation
moved into `SessionFailureNotices.tsx`. Native prompt dismissal, public labels,
recovery-row construction and component keys remain in `SessionTree.tsx`, now
912 lines. Both moved blocks and the remaining parent body match their prior
source apart from exports/imports. Independent code review, five focused recovery
tests, frontend typecheck/build and all 113 frontend tests passed; fresh final
verification approved the checkpoint. This source-only checkpoint does not rebuild the local
packaged stabilization build.

## Session-access refactoring

The unchanged `useSessionAccess` hook and its interfaces now live in
`frontend/src/useSessionAccess.ts`. `SessionTree.tsx` keeps direct compatibility
exports for existing consumers and is now 670 lines. Durable-surface precedence,
keyboard control, discard-request identity and local close behavior are unchanged.
Independent code review, three focused tests, frontend typecheck/build and all
113 frontend tests passed; fresh final verification approved the checkpoint. The local
packaged stabilization build remains unchanged.

## Task-dialog refactoring and package refresh

The shared focus hook and its single private dialog stack moved to
`frontend/src/useDialogFocus.ts`; the read-only viewer moved to
`frontend/src/components/PlanViewer.tsx`. Parent task state, request handling,
approval ownership, inertness, mounting and focus targets are unchanged.
Independent code review, five focused dialog/plan tests and frontend typecheck/
build passed. The refreshed local package passed 581 tests (2 ignored), release
build and archive integrity checks; fresh final verification approved the checkpoint.
The package incorporates all four refactoring slices above;
previous package/browser evidence remains historical, not a new browser run.

## Newer draft preservation

TaskForm now removes saved draft and operation records only when their current
stored bytes still match the values captured by the settling request. Older
create/edit successes and exact-create reconciliation cannot clear newer content
written during their pending response. Definitive create/refusal cleanup likewise
preserves a newer operation record. Exact replay identities and edited-draft
preservation remain intact; this does not introduce cross-tab synchronization.
Five races failed before the fix and passed afterward with unchanged tests;
independent review, seven focused cases, frontend typecheck/build and all 118
frontend tests passed. Fresh final verification approved the checkpoint. The local package
predates this fix and will be refreshed at the final completion checkpoint.

## Provider error recovery checkpoint

Selected by the user on October 13, 2026 as essential. Start after the current
isolated provider-validation task, ahead of further refactoring and feature work.
Implementation, independent code review and fresh final verification completed on 2026-10-14. Verification passed: 203 library tests (2 ignored), 262 contract tests, 3 runtime tests and 109 frontend tests, plus typecheck/build and formatting checks. Native signal coverage remains bounded as recorded in PERMISSION_SIGNAL_MATRIX.md.

Claude follow-up: allowance rejection can reach the existing `rate_limit` hook,
without exposing a specific quota or reset. Shared recovery wording and focused
projection/UI coverage passed focused verification, independent code review and
fresh final verification on 2026-10-14.
Missing-hook detection and live allowance-delivery qualification remain open.

The pre-implementation audit found uneven provider coverage: Codex's structured
capacity observation is informational and does not provide a complete retry or
resume flow; its usage-exhaustion recovery is incomplete. Supported failure-hook
handling already supplies durable role/lane holds, a 60-second app cooldown for
rate limits/overload, explicit hold release, and eligible failed-session stop
controls. Hold release does not itself resume a provider turn, establish safe
idle, or prove that provider limits have reset. Reuse these mechanisms instead
of introducing competing task states or retry paths.

Required behavior and acceptance:

- Classify supported, attributable provider errors: model capacity/overload,
  rate limiting, exhausted usage, billing/account/authentication failures,
  unavailable models, transient service failures, and unknown or ambiguous
  outcomes. Prioritize Codex capacity and usage exhaustion; document exact
  provider/version coverage and retain an honest fallback for unsupported signals.
- Show a durable task-level explanation naming the affected role/provider/model,
  whether work is paused, what progress is retained, and what the user can do.
  Put IDs, hashes and raw diagnostics in technical details. Avoid a generic
  Resolve issue action with no explanation.
- Provide actionable recovery: Try again when eligible, choose a different
  model/provider through explicit selection and existing validation, pause,
  cancel, or resolve account/sign-in/billing and resume. Preserve the task,
  worktree changes, reports, and accepted checkpoints; do not require deletion
  and recreation as the normal escape route.
- Prefer the retained session when safe and supported. If replacement is needed,
  explain it, verify the previous process has stopped, and bind the replacement
  to the current task checkpoint. Distinguish clearing a hold from actually
  resuming; show the resulting state and prevent duplicate submissions.
- Only positively identified transient failures may receive bounded retries
  under explicit applicable policy. Preserve retry accounting across restart;
  no endless usage/billing/auth retries, silent model fallback, or resubmission
  after ambiguous delivery. A cooldown is an app delay, not a provider reset;
  show provider reset times only with attributable evidence.
- Test capacity, exhausted usage, account/auth failure and uncertain request
  outcomes; repeated clicks and reconnect/restart; retained resume, safe
  replacement, and cancellation. Trace the actual UI actions through their
  backend effects, including disabled controls and unavailable native signals.
  Native error characterization, host tests, UI verification and human acceptance
  are separate evidence gates.

Produce a repository-grounded plan and independent review before implementation.
The existing session's autonomous-work authorization applies; this queue entry
neither qualifies a provider nor changes running-task permissions.

Planning baseline: `f8c7e29` (initial LLMRelay implementation).
Status: M4A, M5, approved M4B and the M6 live-state/attention slice completed;
M7 engineering implementation passed ordinary and fresh final review plus integrated
verification; its engineering slice is locally packaged. M8A passed ordinary and
fresh final review and the integrated verification matrix; local packaging is complete. M9 passed ordinary and fresh final review; local packaging is complete.
The AJ-1701EE4D permission visibility, recovery and dashboard-consistency work
was delivered in commit `350555c`. Later hardening and local H2/H12 alternatives
were delivered in `923f9c3`. These engineering deliveries do not change the
historical managed TaskFocus attempt's acceptance state or imply personal acceptance.
Fresh-install scope supersedes historical migration work. On 2026-09-23 the user
authorized autonomous completion of finalized in-scope plans and necessary review
and test increases, then deferred milestones and checks requiring their intervention.

The user selected the Herdr/Jinn milestone work as the next product scope and
will defer personal hands-on acceptance until the selected features are present.
Engineering verification continues at each checkpoint. The earlier implementation
is a verified foundation, not acceptance of the complete desired product.

## Completed task — scheduled in-service verified backups

Selected October 5 after the verified TRIP upgrade was committed as `f546237`.
The independently reviewed plan r2 is approved for implementation: default-off
`serve --backup-every-hours` scheduling for each invocation, one separate
read-only WAL snapshot worker, safe instance-lock ownership through shutdown,
explicit publication outcomes and the existing verification/retention policy.
Restore remains offline. Persistent dashboard scheduling and downtime catch-up
are outside this slice. Independent code review and its focused retention repair
recheck approved the implementation. The full configured matrix passed 423 tests
(63 frontend, 153 library, 205 contracts, 2 runtime), with no failures or ignored
tests; type-checking, formatting, compilation and asset builds passed. Fresh
Fable Medium final verification approved on October 5. This is verified source
delivery. The user authorized a local checkpoint commit after verification; no
packaging, release or live user-instance backup is claimed. Local evidence is under
`.local/trip-explorer/scheduled_backups_20261005/`.

## Completed task — Codex observed usage

The user selected Codex-first scope and approved independently reviewed plan r2
on October 5. Implementation supplies bounded current-turn/session observation,
durable task totals and partial/unavailable dashboard presentation. Schema 38 adds
response observations while preserving supported startup upgrades from 31–37.
Independent Sol 6.1 xhigh code review approved the integrated source. The
reconciled configured matrix passed 430 tests (64 frontend, 159 library, 205
contracts, 2 runtime), with zero failures or ignored tests after an exact retry
of one unchanged signal fixture. The original failure is retained in local
evidence. Fresh Fable Medium final verification approved on October 5. This is verified
source delivery, with live native delivery and provider accuracy still unverified. Local evidence is under
`.local/trip-explorer/usage_limits_20261005/`.

Execution, approvals, models, readiness and failure holds retain their authority.
Source/static evidence supports exact Codex 0.157.1 parsing; live native delivery
and provider accuracy are unverified. Claude usage, quota/reset windows and costs
are deferred. No live user database/service operation, commit or release is
included. The remaining feature queue is richer role handoffs, queued-guidance
editing/cancellation, comments/activity, persistent drafts and task search.

## Next-task status — installed TRIP update completed

Completed October 3: upgraded the installed TRIP Explorer tooling from 0.9.0 to
0.11.0 using local upstream `c7b360b` at
`trip-explorer-workflow`. The supported staging and
manual three-way reconciliation preserved project configuration, adapters,
guidance and role assignments: Astra High Explorer, Fable High plan reviewer,
separate Sol 6.1 xhigh implementer/code reviewer sessions, and fresh Fable Medium
final verifier. Upstream includes the previous local launcher fixes.

All 90 upstream tests and installed validation passed; the workflow doctor is
healthy. All five selected profiles received fresh preflight evidence on Codex
0.160.0 / Claude Code 2.1.287, including exact retained-session resumes and an
isolated implementer write. Comparison, rollback snapshots and verification
receipts remain in ignored `.local/trip-explorer/upgrade/0.11.0/`. The reminder
feature and its completed review/test evidence were not reopened. No commit,
push or release was part of this upgrade.

Completed October 4: LLMRelay's separately embedded workflow now uses 0.11.0.
The upgrade preserves setup configuration, binds preflight evidence to the
current workflow, and adds schema 37 migration receipts. The user-approved
migration policy requires a quiescent attempt with a reviewed plan and no prior
final-repair authority; other attempts retain their history and use a fresh task.
Exact workflow-file replacement and explicit interruption recovery preserve
source edits, approved guidance, historical evidence and spent review budgets.

The retained independent code recheck approved the migration repair. The
reconciled matrix passed 410 tests (63 frontend, 140 Rust library, 205 contract,
2 runtime), plus type-checking, formatting, compilation and asset build checks.
Initial matrix failures were stale schema expectations in tests; their exact
reruns passed. The original failed receipts remain recorded. Fresh final
verification approved after reconciling the host manifest's preflight hash.
Fable host profiles were revalidated on Claude 2.1.289 after external CLI drift;
models, role assignments and adapters stayed unchanged. Application provider
pins remain unchanged and are separate from host-tool preflight.

No live user database migration, native-provider or browser acceptance, commit,
push or release is claimed. Evidence remains under
`.local/trip-explorer/internal_trip_011_20261003/`.

This tooling task precedes scheduled in-service backups and the other
features-after-hardening candidates. LaunchAgent, menu-bar, installed updates,
provider qualification and personal acceptance retain their existing deferrals.

## Latest completed feature — missing-report reminders

The default-off reminder feature passed independent code review, its focused
repair recheck, final traceability and fresh final verification. The reconciled
matrix passed 63 frontend and 342 Rust tests. Contract/runtime checks used the
retained reviewed provider binaries; host socket/process access was required.
No live provider acceptance or live authenticated browser execution is claimed.
See [verified behavior](MILESTONES.md#opt-in-missing-report-reminders--verified),
[workflow semantics](WORKFLOWS.md) and [operation](OPERATIONS.md#missing-report-reminders).
Packaging this feature is separate from its verified source delivery.

## Completed engineering work — October 1–2 hardening

The user selected the H1–H16 hardening findings in
[the Jinn comparison](MILESTONES.md#september-30-hardening-first-jinn-comparison-latest-release)
and approved the reviewed implementation plan. The approved hardening scope is
now implemented and verified: independent code review and fresh final verification
approved it, and all 343 automated tests passed along with the build checks. H2
is the accepted follow-up below; evidence-gated dispositions and verification
limits remain recorded in MILESTONES. No release is included.
The subsequent continuation is verified complete within the selected boundaries,
including the October 2 local H2/H12 alternatives. Its delivery state is recorded
[below](#october-1-deferred-hardening-continuation). The original automatic H2/H12
outcomes remain provider-dependent; the local alternatives do not claim them.
The final integrated suite passed 62 frontend and 335 Rust tests, with independent
code review and fresh final verification approved. That hardening work was committed
as `923f9c3` and locally packaged; 31 packaged-browser checks plus a separate
light-mode board/sidebar check passed. That package predates report reminders.
The separate features-after-hardening list requires its own scoped plans.
The older milestone proposals below retain their historical scope and do not
authorize additional work.

Existing LLMRelay data may be purged under the user's explicit instruction;
backup and restoration of that data are not prerequisites for this task. This
does not remove the existing offline backup/restore features or authorize
unrelated deletion. Automatic pre-migration restore-point orchestration was
subsequently selected as the fourth continuation slice and is now verified
complete within its documented recovery and retention boundaries.

### Accepted follow-up: H2 failed-turn automatic readiness

On October 1, the user accepted completing the current hardening task with
conservative failed-turn recovery preserved. Automatic readiness remains
unimplemented and is a separate follow-up, not a completion blocker for this task.
Before enabling it, establish trustworthy evidence from the application's
admitted CLI version that the exact failed turn has ended and no background work
remains. Readiness must remain separate from authority to start another call;
authentication, billing, rate-limit and unknown failures must not trigger automatic
new work. Process liveness, elapsed time, normal completion observations and a
different CLI version do not establish that evidence. Further investigation and
implementation need their own scoped plan; no compatibility upgrade or new
provider probe is authorized by this disposition.

## Scope and delivery policy

### Initial v1 scope decision — September 23, 2026

The user explicitly removed deferred milestones from initial-v1 completion.
Initial v1 targets the delivered core, M4A/M4B, M5, the M6 dashboard live-state and
attention slice, M7 engineering compatibility contracts, M8A client protocol, and
M9 recipes/profile sets/scheduled intake while the foreground service is running.
M2 LaunchAgent, M3 menu-bar companion, M8B signed distribution/update activation,
and M6 native notifications are post-v1 work and do not block that engineering
finish. Historical migration support remains excluded. M7's engineering slice is complete.

This changes the feature boundary, not the truthfulness of verification: native
qualification remains separately pending where deferred, and no unsupported
provider may be advertised as usable. Final hands-on acceptance remains pending.
The capability path-normalization defect recorded under M5 is resolved and passed
independent ordinary and fresh final review on September 25. Consolidated automated
verification passed 29 DOM, 67 library, 103 contract and 2 runtime tests plus
formatting, typechecking and builds. All agreed initial-v1 engineering work is
complete; see [the delivery record](V1_ENGINEERING_DELIVERY.md) for package and
remaining acceptance boundaries.
No live installation, signing, publication or service restart is implied.

Cover the adopted features in milestones 4–9 and the already selected background
service/menu-bar direction in milestones 2–3. This does not adopt every feature
of either upstream product: the exclusions in MILESTONES.md remain in force.
LLMRelay retains its engine, SQLite state, TRIP gates, provider supervision,
approval authority, and cmux presentation model. No provider API dependency.

Use one product roadmap with small implementation checkpoints. Each checkpoint
has a reviewed file-level plan, implementation, focused regression checks,
independent review, and a checkpoint commit. Run aggregate verification at real
integration boundaries. Do not reopen closed areas without a concrete regression
or changed dependency. No user click-testing is required between checkpoints.
Final user acceptance remains explicitly pending; absence of testing is not approval.

## Historical milestone sequence

| Step | Milestone mapping | Deliverable and exit evidence |
| --- | --- | --- |
| 1 | 4A | Explicit database-open authority, verified current-schema restore points, offline recovery; backup/restore interruption tests pass. |
| 2 | 5 | One authoritative explanation for waits, exact next actions, read-only restart preview, bounded bulk resume and retry guards; explanation matches the actual coordinator decision. |
| 3 | 4B | Complete the crash-boundary matrix across worktrees, provider launch, permissions, reports, reviews, cmux, drain and restart; each interruption has a deterministic recovery outcome without duplicate effects. |
| 4 | 6 | Revisioned committed events using existing Notify plus long polling, reconnect/gap reconciliation and polling fallback; grouped attention rail with exact links and optional deduplicated native notifications. |
| 5 | 7 | Bundled immutable provider compatibility packs, proof binding and actionable failure explanations; changed effective contracts invalidate the correct evidence. |
| 6 | 8A | Versioned local client protocol and capability negotiation for browser, CLI and attachment clients; incompatible mutating clients are rejected explicitly. |
| 7 | 2 | Per-user LaunchAgent, stable installation, intentional-stop semantics, optional login startup, clean dashboard authentication and graceful recovery; closing Terminal leaves the service available. |
| 8 | 3 | Menu-bar companion for the same service; quitting the companion does not stop tasks. |
| 9 | 8B | Signed release metadata, mandatory digests, verified staging, rollback and restart-aware update activation; package-manager ownership preserved. |
| 10 | 9 | Reviewable task recipes, reusable project profile sets and opt-in idempotent scheduled intake; no schedule grants implementation approval or human acceptance. |

This ordering deliberately puts storage safety and restart explanation before
automatic service restarts, and a client protocol before another client.
The LaunchAgent must also resolve the current cmux-startup provenance requirement:
a background service cannot simply pretend it was launched inside cmux. Its plan
must specify authenticated local cmux discovery/connection without weakening
process or terminal ownership.

Completion batching remains a measured optimization: preserve immutable receipt
order and user-action fences; add batching only if actual backlog measurements
justify it. Conditional/parallel recipe extensions require a concrete TRIP use
case. Neither means adopting Jinn's organization model or a workflow canvas.
Track these conditional decisions explicitly rather than silently marking them done.

### Unattended sequence and deferred intervention (2026-09-23)

The September 23 execution order was **finish M4B → M6 → M7 → M8A → M9**.
Those selected engineering slices are complete; this section preserves their
authority and deferral decisions, not the current next task.
Finalize and independently review each in-scope plan under the user's standing
authorization; routine plan confirmation and review/test budget increases do not
require another user prompt. Preserve engineering gates and record any increases.

**M2 and M3 are deferred in full** until the user returns to them. M8B may receive
independent planning, implementation, and fixture verification where those do not
depend on M2, but real signing, publication, installed-service activation, and
LaunchAgent-dependent update acceptance are deferred. Do not claim M8B complete
without its dependency and acceptance evidence.

Defer other steps that need new user action: authentication/account interaction,
unavailable exact-role resolution, extra paid product qualification outside existing
authority, OS/UI permission decisions, live installation/restart, and hands-on
acceptance. Continue independent authorized work and list deferred checks precisely.
For M7, compatibility implementation and fixture coverage do not substitute for
deferred native requalification. For M6, native notification permission checks can
remain deferred while dashboard/event behavior is verified. M9 scheduled intake
can be verified while the foreground service runs; execution after Terminal closes
depends on deferred M2. Do not widen host access or silently substitute models.

## Historical completed plan: milestone 4A — protect durable state

### Why first

`Store::open` in `src/store.rs` enables WAL/FULL durability and runs all migrations.
`serve` in `src/server.rs` holds the instance lock before calling it, but
`src/export.rs` also calls it for diagnostics export. The code therefore does not
yet express the roadmap's rule that observation cannot grant migration authority.
There are 28 migration steps; their existing per-step transactions are preserved.
The existing rusqlite dependency has bundled SQLite but not its backup feature.

### Proposed user-visible behavior

Command names below are proposals, not current usage:

| Command | Behavior |
| --- | --- |
| `llmrelay database inspect` | Report schema/application compatibility and database metadata without migration. |
| `llmrelay database check` | Run read-only SQLite integrity and foreign-key checks; report stable failure categories. |
| `llmrelay database backup` | Offline, lock-protected consistent database snapshot with verified manifest. |
| `llmrelay database verify <backup>` | Verify manifest, hashes, SQLite integrity and schema compatibility without restoring. |
| `llmrelay database restore <backup>` | Offline replacement only, preserve displaced state, establish a durable post-restore recovery hold. |

The current milestone targets fresh installations and current-schema databases.
Historical/intermediate-schema compatibility tests, legacy upgrade repairs and
automatic pre-migration backup orchestration are removed by the user's scope
correction. Preserve existing migrations for fresh initialization without
undertaking a migration-system rewrite. Reject unsupported existing schemas
clearly. Future upgrade support receives its own reviewed plan.

### Revised implementation units

1. **Explicit open authority.** Read-only inspection/export uses SQLite read-only
   flags and query-only mode; it neither creates nor migrates a database. Export
   requires the current supported schema. Reuse the stable instance lock inode
   for initialization, backup, restore and hold release. Existing initialization
   remains explicit; no generic observation path may invoke it.
2. **Verified restore points.** Enable the pinned rusqlite backup feature. Use
   SQLite backup so committed WAL data is included. Validate capacity, integrity,
   schema, private ownership and path boundaries. Publish a versioned manifest
   with length/SHA-256 using fsynced staging, same-filesystem rename and parent
   sync. Hash verification proves integrity, not authenticity against an actor
   who can modify both manifest and database. No signing framework is added.
3. **Interruption-safe offline replacement.** Verify the selected restore point
   before mutation. Stage beside live state, journal operation/digest and exact
   per-file moves outside the replaced DB, preserve displaced DB/WAL/SHM in
   quarantine, and never combine a new main file with old sidecars. Journal
   phases distinguish verified, displacing, installing, hold-pending and completed;
   ambiguous boundaries fail closed with an exact recovery action. No quarantine
   deletion is authorized. Before displacement, preserve known process/check,
   claim, worktree and cmux bindings for reconciliation even if absent in the
   selected older snapshot. If the displaced database opens but inventory capture
   fails, stop before displacement. If it is unreadable, persist
   `inventory_unavailable` and a valid current OS boot identity in the journal
   before any displacement; unavailable boot identity refuses replacement.
4. **Durable restore fencing.** Establish a restore hold before any listeners or
   coordinator can act and reapply it on every boot. Prefer an existing nullable
   recovery record only after checking every consumer; a small dedicated current
   schema field is the fallback, not historical compatibility work. Revoke old
   role credentials, permission/check rules including project rules, pending
   deliveries, input leases and launch permits; disable auto-resume and desired
   running state. Cover direct role authentication, permission decisions, selected
   checks, guidance delivery, scheduler claims and launch/resume entrypoints—not
   only the coordinator's in-memory dispatch flag.
5. **Explicit recovery exit (approved).** Add offline
   `llmrelay database release-hold` under the same exclusive instance lock. It
   requires completed reconciliation and verified resolution of process and claim
   uncertainty, and leaves affected projects/tasks paused for explicit normal
   recovery. It never launches an agent, revives a credential/rule, or enables
   automatic resume. If displaced inventory is unavailable, acknowledgment alone
   cannot substitute for positive evidence; report the concrete missing evidence
   and recovery prerequisite. For `inventory_unavailable`, release requires the
   existing `boot_identity_proves_reboot` check to prove a different valid OS boot
   identity from the one recorded before displacement, plus the remaining
   reconciliation checks. Same-boot release and acknowledgment-only release fail.
   No automatic reboot is performed. A subsequent service start reads the durable
   result. Listeners may bind under the hold for observation and safe recovery;
   every execution entrypoint remains fenced.

This restores the database only. Repository files, native CLI history, worktrees,
transcripts and external effects are not rewound. Missing or changed references
remain recovery prerequisites, never evidence that work is safe to resume.

### Storage and retention proposal

- Default backup directory: a private sibling of the canonical instance root,
  named `<instance-directory>.backups`; configurable via an absolute path.
- Reject destinations inside the live instance tree or registered repositories;
  validate symlinks and ownership. Snapshot files contain sensitive state and
  must have owner-only permissions. Encryption at rest is not claimed.
- Proposed retention: at most 10 verified snapshots, 30 days and 5 GiB, preserving
  the newest verified snapshot even if it alone exceeds the size target. Prune
  only app-owned verified snapshots after a replacement snapshot is published;
  never prune unrelated files, incomplete evidence or displaced live quarantine.
- Quarantine is preserved for deliberate operator cleanup. Quota pressure that
  cannot be resolved within these rules blocks backup with a specific reason.

These storage/retention choices and the restore journal are explicit parts of
the proposed solution for approval, not implied authorization to delete data.

### Ownership and size

Expected owners: `src/store.rs` (open modes/migration entry), `src/server.rs`
(lock lifecycle/startup), `src/export.rs` (read-only open), `src/cli.rs` (commands),
`src/config.rs` (backup paths), `src/recovery.rs` (restore hold),
`src/operations.rs`, `src/permissions.rs`, `src/checks.rs`, `src/roles.rs`,
`src/scheduler.rs` (direct authority fences), `Cargo.toml`
(existing dependency feature), `src/lib.rs`, and one bounded `src/database.rs`
module for lock-protected backup/restore orchestration. Existing tests and owning
docs complete the scope. A migration is conditional on evidence that existing
recovery state cannot represent the post-restore hold; no schema change is assumed.

Planning estimate: approximately 700–1,300 production lines and up to 1,000 test/support
lines, using existing test seams. The user approved this bounded verification scope.
One writer owns storage authority first; do not run overlapping store/recovery
writers. Independent docs work can proceed after the command contract is frozen.
No refactoring the large store module merely to make this milestone look cleaner.

### Verification proposal

Up to eight causal scenarios in the existing harness, parameterized where useful:

1. Read-only export/inspection neither creates nor migrates an old/missing database.
2. Instance-lock contention refuses migration/restore without downstream writes.
3. Backup includes committed WAL data; hash or truncation failures are rejected.
4. Corruption, unsupported schema, insufficient space and failed verification prevent replacement.
5. Fresh initialization and current-schema restore succeed; unsupported existing
   schemas fail without historical migration or implicit alteration.
6. Each backup/restore journal boundary survives interruption with exactly one
   explicit recovery state and preserves the displaced live state.
7. Restoring older rows cannot resume agents, replay permission delivery or grant
   old authority; missing external artifacts remain blocked with guidance.
8. Retention respects all three limits while preserving newest verified backup,
   unrelated files and quarantine.

Use disposable app-owned data only. No live provider sessions are needed for this
storage milestone. Use existing synthetic process/permission/recovery fixtures.
Run focused storage checks during work and one aggregate matrix after review
convergence. No new test framework and no computer-use requirement.

### Exit and next handoff

Complete only when the commands are documented, read-only paths cannot migrate,
a verified current-schema backup/restore rehearsal passes, all named interruption states have
safe actions, independent review approves, and the checkpoint is committed.
The historical next step was milestone 5 planning, now completed. Personal
acceptance remains deferred.
The complete milestone 4 crash matrix is step 3 above, not silently included in
the storage task or dropped from the roadmap.

## Effort and decisions

Rough engineering effort, not a promised autonomous wall-clock ETA: milestone 4A
is 3–6 working days; steps 2–5 together 2–4 weeks; protocol/background/menu-bar
work 2–4 weeks; verified distribution and recipes/schedules 2–4 weeks. Sequential
planning range is roughly 7–13 weeks with meaningful uncertainty. Re-estimate
after 4A using actual completed throughput. Signing credentials, macOS packaging,
provider changes and new external requirements can alter the schedule.

Before 4A implementation, approve the concrete storage/restore/retention design
and verification scope, then run the configured independent TRIP plan review.
No earlier milestone's exhausted counters or test budgets silently carry over or
reset; record a new task allowance explicitly. Later milestones receive their
own concrete plans, while routine fixes stay inside a standing milestone scope.

The full product is complete only after all unconditional roadmap deliverables
are implemented and verified, conditional items have an explicit disposition,
and the user completes final hands-on acceptance. Public release signing and
publication remain separately authorized actions.

## Plan review 1 disposition

Fable/medium returned REQUEST_CHANGES. Accept durable hold, direct-entrypoint
fences, pre-listener revocation, displaced inventory, explicit release, per-file
crash boundaries, integrity/authenticity distinction, and read-only open flags.
Reject human acknowledgment as a substitute for process quiescence. Historical
schema upgrade findings are superseded by the user's fresh-install scope.
Keep eight causal scenarios; the user approved up to 1,000 support lines and the explicit offline release
command. Implementation follows successful retained plan recheck.

## Plan review 2 disposition

All eight initial findings closed. The remaining unreadable-displaced-database
ambiguity is resolved by the user-approved verified-reboot prerequisite above,
using existing OS boot proof rather than accepting missing-process risk. User
approved one additional focused Fable/medium plan recheck (call 3). Cover release
refusal/success and unavailable/same/changed boot within scenario 7, not a new
scenario or harness. All current scope and access restrictions remain intact.

## October 1 deferred hardening continuation

Continue the original proposal in four sequential slices: provider behavior
(H2/H4/H11/H12), durable anomaly/repeated-block attention (H3/H15), existing PTY
fixture extensions and a conditional structured capacity reader (H9/H16), then
verified pre-upgrade restore points with free-space checks and recovery. Do not
count the later feature list as part of these slices.

The independently approved H4 plan delivers durable role/lane failure holds and
an exact human release action. Its implementation passed integration checks,
independent code review and fresh final verification. This bounded app-owned H4
increment satisfies H4 through its bounded-default branch. It does not implement
provider reset parsing, and release never grants idle readiness. Pinned Claude
2.1.283 lacks failed-turn registry snapshots and unique notification/request
correlation, leaving H2 and H12 open; its cached quota windows also cannot supply
an attributable failure deadline. H11's ordinary retry-delay premise is not
supported by pinned source: query retries precede the failure hook. The resulting
notice-wording correction passed focused checks, independent code review and
fresh final verification, with timing and execution authority unchanged. The
confined native observation remains inconclusive and is not proof of retry
ordering. These are evidence boundaries, not pending user permissions.
See [Milestones](MILESTONES.md#deferred-hardening-continuation-october-1)
and the current [workflow behavior](WORKFLOWS.md).

H3/H15 now delivers verified classify-only durable observations and bounded
recurring-block attention. Focused checks, independent code review, the full
verification matrix and fresh final verification passed. It uses the existing cycle and attention routes, with no automatic
recovery, retry, readiness or lifecycle change. The approved thresholds and exact
conservative scope are in [Workflows](WORKFLOWS.md) and
[Operations](OPERATIONS.md#durable-attention-observations). H9's four existing-PTY fixture cases are complete, with focused checks, the
post-review runtime suite, independent code review and fresh final verification
passed. Corrected native characterization now reproduces Claude 2.1.283
attachment conversion with a stranded Enter; the separate encoded-guidance
observation also shows that encoding does not guarantee acceptance. H16's
structured-history prerequisite is demonstrated by pinned Codex 0.157.1 local
capacity and noncapacity faults. Its managed-session attribution and
attention-only reader passed focused checks, independent code review, the final
Rust matrix and fresh final verification. The H9/H16 slice is complete within
these finite characterization and observation-only boundaries. Exact evidence and cleanup are in
[Permission and provider signals](PERMISSION_SIGNAL_MATRIX.md). The pre-upgrade
restore-point slice is complete: focused checks, independent code review, the
final Rust matrix and fresh final verification passed. Verified publication and capacity checks precede migration, and
older snapshots can be restored under the existing execution hold. Its recovery
limits and bounded retention exceptions are in
[Operations](OPERATIONS.md#database-restore-points). The earlier removal of
automatic backup orchestration described above is historical, superseded by the
user's selection of this fourth slice.

The H3/H15 review repairs preserve exact invocation targets, positive activity
clearing and independent provider holds, isolate recoverable recurrence errors,
and index report lookups. All verification gates for that increment passed.
The subsequent H9/H16, restore-point and local H2/H12 slices are also verified
complete within the boundaries recorded here. Original automatic H2/H12
capabilities remain dependent on provider contracts.

### H2/H12 local recovery and notice dismissal (October 2)

The user selected local controls: an exact graceful stop with a durable task
pause, and shared durable dismissal of generic native notices. Independent code
review, the configured verification suite and fresh final verification passed;
all six acceptance criteria for these local alternatives are complete. The task
pause requires verified exit and a
successfully applied explicit Continue or Run next. Dismissal covers only the
displayed notifications, preserves raw wait and exact approval evidence, and
shows any later notification again, including in the same turn.

Publication of the two provider enhancement requests is cancelled; drafts remain
local and not submitted. These controls do not implement automatic failed-turn
readiness or exact permission-notice resolution. Related research and the
provider contracts needed for those original outcomes are maintained in
[Permission and provider signals](PERMISSION_SIGNAL_MATRIX.md#h2-and-h12-local-controls-and-provider-contract-dependencies).

After a supported provider contract becomes available, verify its documented
semantics and exact version, qualify it through the existing focused runtime
and contract seams, then plan the bounded adapter/state changes. Keep H2 and H12
independent so qualifying one does not imply the other. Conservative native
state remains in place until each passes admission and acceptance. No further probe
of unchanged payloads, speculative parser, polling daemon or execution-transport
replacement is selected.

## Revision-bound task content and reports

Task content loading now lives in `useTaskContent.ts`, and report rendering lives
in `TaskReports.tsx`. The moved bodies and remaining `TaskDetail.tsx` body match
the prior source apart from imports and exports. Revision matching, stale-result
protection, exact current-input selection, reply eligibility and report actions
are preserved. Independent code review, six focused tests, frontend typecheck/build
and all 118 frontend tests passed. Fresh final verification approved the checkpoint. This
source-only checkpoint does not refresh the local package; the final roadmap
verification step owns that refresh and the remaining browser checks.

## Coordinator failure-containment refactoring

Failure attribution, durable failure holds and settlement, and tick deferral
records now live in the private `coordinator/failure_containment.rs` module.
Direct reexports preserve existing caller paths and error type identity. Moved
bodies and transaction ownership are unchanged; phase and control execution
remain in the coordinator. Independent code review, formatting, compilation,
three focused unit tests and eight recovery contracts passed. The full Rust
suite passed 468 tests with two live-provider qualification tests intentionally
ignored. Fresh final verification approved the checkpoint. The final roadmap step still
owns package refresh and remaining browser checks.

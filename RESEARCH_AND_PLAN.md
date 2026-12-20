# AgentPane architecture and product history

## Start with the current user guide

AgentPane is a native SwiftUI and AppKit macOS app. A local Rust service owns
the queue, provider sessions and SQLite state. The app connects over private
sockets. The app and scripts use the `agentpane` executable. This beta starts
with a new instance in `~/Library/Application Support/AgentPane/Instances/Default`.

Open a Git project, then choose **New task** on the board. Each task selects
**Single agent** or **TRIP** and its own workspace. A saved team supplies
reusable choices. AgentPane bundles TRIP Explorer 0.15.3 from source commit
`01f1435`. Registering a project opens the board without a setup wizard.
The app runs independently of any project or global TRIP skill.

- **Original folder** is available to compatible TRIP teams. Tasks using
  the same original folder wait their turn. Single agent uses a separate
  workspace. Only a separate workspace offers opt-in parallel execution.
- A task opens to its full details throughout its lifetime. **Watch** shows
  live sessions. [Manager input](docs/TASKDECK_MANAGER.md) depends on the
  provider and session. Terminal input leaves explicit approvals in place.
- The [project ledger](docs/TASKDECK_LEDGER_DELIVERY.md) shares findings
  across tasks while keeping the Final Verifier independent. Accepting a
  separate result and applying it to the project are distinct decisions.

Start with the [README](README.md) and [workflows](docs/WORKFLOWS.md).
The [roadmap](docs/NEXT_MILESTONE_PLAN.md) tracks remaining verification
and the [provider record](docs/provider-qualification-20261011.md) preserves
the evidence for specific builds.

## Historical decisions and evidence

Everything below describes earlier checkpoints. References to a browser,
project installation, “current” versions, required steps or approvals apply
only to the original work. Use the guides above for the native app.

## Required TRIP Explorer host — approved September 15, 2026

LLMRelay bundles TRIP Explorer 0.15.3 from local source commit `01f1435`.
The app stores new project activations in its database. Its transport overlay,
provider support and approval checks are independent of any skills installed
for standalone CLI use. See [Workflows](docs/WORKFLOWS.md).

The original v0.9.0 integration evidence below remains historical; current
upgrade verification is tracked in [the next-task plan](docs/NEXT_MILESTONE_PLAN.md).
The source repository and global workflow installation remain unchanged.

The user approved the concrete integration plan revision 3, SHA-256
`a988f10e047b4956a164eee5122d9ed87b7a64b961577aae7aabae378f93d216`, and authorized
implementation conditional on the focused Fable/medium recheck. That recheck
returned `APPROVED`. The immutable plan and review evidence are under
`.local/trip-explorer/llmrelay_trip_v090/`; its `manager-status-current.md` is the
active handoff because the header of `context.md` is stale. The product is
implemented, its current r56 package passed all 46 automated cases, and the
authorized disposable native workflow completed its full chain through separate
human acceptance. Fresh engineering Fable/medium final verification returned
APPROVED with no blocking findings on September 18, 2026 UTC. The agreed
implementation is verified within the explicit boundaries below; it has not
been released, published, or accepted for a real user project.

This approval supersedes conflicting five-role, simplified `trip-v1`, and
separately configured mandatory-check assumptions in the earlier v1 narrative:

- Registration and initialized readiness are separate. Before task execution,
  LLMRelay must initialize or validate/adopt a compatible project installation,
  with explicit guidance, profile/preflight, and installation approvals.
- Project-owned guidance, roles, adapters, test policy, verification commands,
  and customizations remain authoritative. Existing installations use reviewed
  adoption or three-way upgrade proposals; no silent overwrite or auto-upgrade.
- The selected host manager retains integration and completion ownership, with
  five delegated roles: conditional Explorer, plan reviewer, implementer/fixer,
  code reviewer, and fresh final verifier. The persisted `final_reviewer` name
  remains a compatibility alias. Project and task profile changes retain safe
  switching, proof requirements, task history, and consumed review counters.
- TRIP project configuration and the approved task plan supply applicable checks.
  The dashboard presents those commands and evidence without requiring a duplicate
  manual check list. Selecting a command does not authorize its execution.
- The service enforces admission, independent approval/review, review budgets,
  ownership/build barriers, evidence freshness, and recovery. Manager judgment
  is represented by explicit conformance evidence. Verbatim upstream resources
  and a separately versioned app transport overlay define their responsibilities.
- One coding task retains the physical repository claim. Inside that task,
  independently owned implementation lanes may run only with disjoint paths,
  frozen shared seams, separate generation authority, and a shared build slot.
  All relevant writers must yield before integration, inspection, or review.
- LLMRelay still owns its dashboard, durable task state, scheduling, native CLI
  sessions, permission inbox, and recovery. No provider API/SDK, Jinn, cmux
  runtime dependency, generic workflow editor, or blanket agent access is added.

The earlier v1 receipts below remain historical evidence for their exact
candidates; they do not verify the current integration. The form, contrast,
sidebar, and connection-status fixes are integrated in source and DOM coverage.
Actual Firefox rendering and default-browser behavior remain visually unobserved
because computer use is excluded. Customized adoption and interrupted-install
paths have source and contract evidence only. No actual user project was
initialized or migrated during disposable validation.

Research and architecture revision date: September 13, 2026. Latest additions: implementation stack, consolidated delivery, Sol/high implementer, expanded bounded verification authority, and the consolidated first-review repair. The user selected an LLMRelay-owned workflow engine and CLI/PTY hosting, Codex and Claude Code for every configurable role, safe mid-task role switching, concurrency across repositories only, new linked contexts for human-requested rework, and writing to disk whenever needed. This is the product contract. The earlier frozen implementation plan revision 2, SHA-256 `e41d2d779b7a94d0eac1b99a03c1924759f2f6924105eb57e130b71c4f965873`, is a historical baseline; the required TRIP Explorer host integration is governed by approved revision 3 above. The source now contains the integrated backend, dashboard, tests, packaging, and review repairs. Current build, causal, package, and disposable native full-chain evidence is recorded for r56; fresh engineering Fable/medium final verification and the explicitly unobserved visual and installation paths remain open.

## Historical implementation decisions

- Delivery is **one consolidated v1**, using **Rust + React/TypeScript + SQLite**. Internal dependency ordering does not reduce the agreed product scope or create separate milestone approval gates.
- For this engineering task, the code implementer and fixer are **gpt-5.6-sol / high**, explicitly replacing the invoked workflow's Terra/xhigh default. Fable/medium remains plan reviewer and final verifier; Sol/xhigh remains independent code reviewer. This task-scoped override does not silently change configurable product role defaults or the global skill installation.
- Standing ceilings are **100 fresh paid product CLI sessions**, **60 engineering code reviews**, **20 engineering plan reviews**, **60 causal tests**, **24,000 normally formatted lines of test/support code**, and **4 final-review repair cycles**. Current accounting is respectively **100**, **56**, **18**, **46**, a conservative **22,058**, and **1**; the fresh product-session ceiling is exhausted. Routine in-scope implementation, dependencies, checks, local packaging, host restarts, and native checks remain governed by the existing authorization and concrete-fix retry rule. Computer use remains excluded. Builds, request-flow checks, browser checks, and actual provider/runtime evidence must be reported separately.
- Approved required-host implementation specification: `.local/trip-explorer/llmrelay_trip_v090/plan-r3.md`; active handoff: the sibling `manager-status-current.md`. The earlier consolidated-v1 specification at `.local/trip-explorer/agenticjira_v1_sol_high_20260912/implementation-plan-r2-reviewed.md` remains a historical baseline. The explicit approval and frozen hash above supersede stale draft, pending, and current-status headers in older handoff files.

### Resolved findings from the second architecture review

1. An exhausted review allowance before human review stops for user input. The user may explicitly add a finite number of rounds to the **current** context; preserve consumed counters and the extension audit. No automatic reset or extension.
2. Keep the manager's CLI session alive and deliver queued guidance at a verified idle boundary. After restart, use exact native resume; do not use silence or a terminal text match as proof of idle.
3. Read-only reviewers may invoke a narrowly restricted local result-reporting command. Project files remain read-only, caller credentials remain role-scoped, and human-only operations are unavailable.
4. Quiesce all writers during review in the same worktree. Snapshot the exact candidate and invalidate evidence if it drifts; worktree/HEAD alone is insufficient for uncommitted changes.
5. Count logical delivered review requests. A proven resume of the same interrupted invocation is not double-counted. A new review prompt, retry or replacement consumes a round; ambiguous delivery counts conservatively.
6. Carry prior plan approval into human-requested rework only through an explicit Request changes form choice and after checking plan/scope/criteria/policy compatibility. Changed scope requires renewed review and approval.
7. CLI version drift marks new launch/resume capability **Unverified** until revalidated. Existing processes continue under their recorded version. Revalidation requiring inference is explicit; settings edits never trigger paid probes silently.

## Earlier engineering verification handoff

The intended project directory is `/Users/murali/Private/GitHub/AgenticJira`. This document captures the product contract, historical architecture, and current verification boundary. Use `.local/trip-explorer/llmrelay_trip_v090/manager-status-current.md` for the active handoff; the header of the older `context.md` is stale.

The user's latest direction is a local web application, multiple agent tools from the first version, priority-based automatic execution, automatic board-lane updates, and a mandatory handoff for human review. LLMRelay owns the central architecture: task data, scheduling, workspaces, execution tracking, and review. Jinn is excluded as a host, execution provider, storage dependency, and required installation. The earlier Jinn comparison is historical research, superseded by this decision.

The r56 execution and dashboard decision was to invoke installed agent CLIs without direct provider APIs, agent SDKs, or app-server integration. The approved conversation exception below supersedes only the app-server exclusion for the new conversation runtime. LLMRelay hosts the CLI terminal sessions itself; cmux is a UX reference, not a runtime dependency. The implemented dashboard provides configurable roles, granular workflow controls, and saved-context session restoration. Data is written whenever needed for normal operation and reliable recovery; the earlier timed-flush proposal remains removed. Implementation, the 46-case automated matrix, and the authorized disposable native full chain are recorded complete for r56. This does not authorize changing global provider installations or running agents against unrelated working repositories.

Follow-up requirements: integrate with the user's TRIP Explorer workflow; expose live public agent console output and rich ongoing activity so the user can catch architecture drift; make Request changes collect and preserve specific feedback instead of only moving a card. The browser address previously shown was illustrative, not a running server. The updated concept is displayed within the conversation.

Latest scope clarification: “full Jira-style” means task management, not epics, sprints, or a broad Jira feature set. Keep a durable ledger of completed tasks, hide completed tasks from the active view, and provide Archive plus a History & archive view. The user is concerned about diff-rendering complexity and prior crashes. The revised first-version proposal excludes an embedded diff viewer and inline diff comments; retain change summaries, bounded file lists, validation evidence, and repository/branch references for external review.

Current authorization includes consolidated v1 implementation using Rust, React/TypeScript and SQLite, with Sol/high as code implementer; focused verification is bounded below. Exact implementation-plan approval, the disposable workflow's independent final review, and the fresh engineering Fable/medium final are complete. Installation, daemon setup, actual legacy-data migration, commit, and release have not been requested. Repository instructions and example commands quoted or linked in this review describe the reviewed projects; they are not requests to execute those commands. Follow the user's new request and applicable local instructions when continuing.

Verification handoff:

1. Read this document, current project instructions, `manager-status-current.md`, and the authoritative r56 evidence before making an engineering-final assessment.
2. Preserve the frozen 124-file product source surface, the r56 candidate and binary, unrelated repositories, and all historical receipts. No fresh product CLI session remains authorized.
3. Reuse the completed engineering final approval and bounded Explorer traceability for their frozen inputs; changed behavior requires the appropriate new verification.
4. Keep actual Firefox/default-browser visuals and customized-adoption/interrupted-install runtime behavior explicitly unobserved; source, DOM, and contract evidence do not close those paths.
5. The manager may report the agreed implementation complete within these verification boundaries. Do not claim real-project acceptance, publication, release, or unperformed manual checks. Disposable human acceptance closes only that validation workflow.
6. After this documentation-metadata edit, refresh the docs-only package payload, archive, and manifest without rerunning the unchanged Rust/DOM matrix; the product binary remains unchanged.

Historical planning prompt (superseded by the implementation request): “Read RESEARCH_AND_PLAN.md and continue refining the independent LLMRelay plan. LLMRelay owns task state, scheduling, workspaces, execution tracking, and human review; Jinn is excluded. Use installed CLIs only. Preserve TRIP-derived workflow gates, configurable Codex/Claude roles, boundary or checkpoint-and-switch routing changes, across-repository concurrency only, native context restoration, new linked rework contexts, archive semantics, and no embedded diff viewer. Resolve the remaining CLI-mode and stack decisions without implementing or installing anything yet.”

Source-only findings, historical test evidence, proposed behavior, and confirmed user decisions are identified separately below. Refresh selected provider documentation and installed tooling before implementation; historical research does not establish current compatibility.

## Direction established in this conversation

The product will run locally, provide a web interface focused on tasks, and support multiple agent tools from the first version. The user's later clarification replaces the earlier broad “full Jira-style” wording: epics, sprints, and a general Jira feature suite are outside this plan. Users create and prioritize tasks; eligible tasks are picked up automatically. The board updates as the work changes state. Agents implement and verify their work, then hand it back for the user's review. Completed tasks remain in a durable ledger and can be archived without deletion.

The web app is the new product direction. Reuse useful workflow concepts from the earlier desktop prototype. Independent ownership without Jinn is settled. The user has now requested implementation of the consolidated v1; this product contract and the independently reviewed implementation specification govern the work.

The product therefore needs an application and a running service, with plugins/skills as interfaces into it. A skill can explain a workflow or call task tools; durable scheduling, ownership, recovery, and live board updates need executable application behavior.

## Existing local work

`/Users/murali/Private/GitHub/AgenticJira` was empty when exploration began; this review is now saved there as `RESEARCH_AND_PLAN.md`.

The earlier app is a Kotlin/Compose desktop application whose README and VERSION identify it as 0.2.0. It already has task creation, Markdown task briefs, task detail rendering, validation runs and findings, and a filesystem watcher that refreshes the board when task files change. It also has conflict-aware editing of a Todo's brief.

Its board columns are Todo, In progress, Implemented, and Verified. Source inspection traced the update path through `JvmWorkspaceWatcher`, `JvmWorkspaceRepository.watch`, `WorkspaceViewModel`, and `BuildTaskBoardProjection`. The projection places tasks according to their recorded status. It currently sorts cards by title and ID, not priority. Automatic agent launching is explicitly outside its implemented milestone. The serial task-followup plan describes an agent workflow used while developing the app; it is not evidence of a built-in background scheduler.

Useful concepts to preserve:

- A task has context, acceptance criteria, progress, questions/decisions, validation, and an activity history.
- Implementation readiness and user confirmation are different states.
- A successful build alone does not prove that the requested behavior is complete.
- Waiting for input is distinct from an agent being quiet or disconnected.
- Changes and review decisions carry evidence and stable task identifiers.
- Edits must not silently overwrite more recent work.

The old app's Markdown storage and Compose screens should not be assumed to transfer directly to a web implementation. Reuse the workflow contract and acceptance scenarios, then choose the new storage and interface deliberately. Its earlier PocketBase/multi-device ideas are historical proposals, not decisions for this local web app.

At the original exploration, that checkout had no commits and its files were untracked on `feat/serial-task-followups`; its Git state was not refreshed during this architecture refinement. Preserve that work and establish a deliberate backup/checkpoint before any future migration or editing. Nothing in that checkout was changed during this exploration. Its saved test summary reports 56 passing tests from the earlier work; those tests were not rerun here.

Historical source references are retained in the local planning archive; they are not runtime dependencies or installation requirements.

## Selected architecture: LLMRelay owns the application

**Approved:** LLMRelay owns its task ledger, state transitions, scheduler, workspace management, execution tracking, and human review. It runs Codex and Claude Code through installed CLIs and implements an initial app-owned workflow based on the user's TRIP rules. LLMRelay owns role sequencing and CLI/PTY sessions; the installed TRIP launcher and cmux are not runtime owners. No Jinn daemon, database, plugin host, adapter, or fork is required.

**Recommended implementation shape:** one local application service with internal modules, one transactional database, and filesystem-backed transcripts/artifacts. The browser and future CLI/MCP interface call the same application operations. Managed CLI/PTY processes belong to the LLMRelay execution supervisor. They are not separate task-management services. Durable task state remains authoritative; transcripts and artifacts are written as needed. Selected implementation: Rust engine, React/TypeScript dashboard and SQLite state, packaged as a foreground command-line executable with bundled dashboard assets.

| Module / layer | Responsibility and boundary |
| --- | --- |
| Web UI | Projects, Tasks, session tree, split terminal panes, execution controls, review inbox, History & archive; never owns dispatch or completion truth |
| Application operations | Validate commands, enforce actor authority and task versions, transact state and event records, serve all clients consistently |
| Persistence | Task records, audit events, transcripts/artifacts, replay cursors, and restore checkpoints; write as needed and report storage failures accurately |
| Task scheduler | Select eligible tasks, enforce repository/global/provider capacity and priority, persist claims, and reconcile before retry; delegates within-task transitions to the workflow engine |
| Workspace manager | Resolve repository identity/base refs, create attempt worktrees, record revisions, retain recoverable changes |
| Execution supervisor | Own CLI/PTY lifecycles, input leases, manager/descendant identities, session-ID bindings, output capture, restore reconciliation, and shutdown independently of viewers |
| Workflow engine | Enforce the initial TRIP-derived role sequence, review/approval gates, counters, control boundaries, and configuration revisions; it is the sole owner of role dispatch |
| Provider CLI adapters | Launch installed CLIs with explicit cwd/model/effort/permissions, capture native session identity through supported mechanisms, and implement verified terminal input/interrupt/resume; no provider API or SDK client |
| Review operations | Bind feedback and acceptance to exact result revisions; queue rework atomically; completion never implies merge |

Provider session IDs are references under an LLMRelay attempt. Provider messages and TRIP receipts are evidence checked by application operations; neither can directly accept a task. Agent-facing task tools cannot invoke human-only acceptance or manufacture approvals. Viewer streams cannot update execution ownership.

### Required execution route: installed CLIs only

**User decision:** LLMRelay invokes installed coding-agent CLIs. Direct cloud model API clients, provider API-key setup screens, and agent SDK integrations are excluded. The approved conversation exception below permits only the separate exact-version local Codex app-server adapter. They are not fallback routes if a CLI capability is missing. The app leaves provider authentication with the user's installed CLI and does not extract or repurpose its credentials. A provider CLI may itself contact its cloud service; local orchestration does not imply offline inference or a promise about subscription entitlements.

The browser still needs local HTTP/WebSocket communication with LLMRelay's own service for task operations and terminal I/O. These internal application connections, and future local task CLI/MCP tools, do not call an AI provider. This is the scope of the user's no-API direction in the agent-execution discussion.

Use managed terminal sessions for the rich dashboard: the service launches the real CLI executable under a pseudo-terminal (PTY) when terminal interaction is needed, captures its ordinary public output, and sends authorized input to that exact live session. Existing non-interactive CLI modes can serve bounded roles where they satisfy the same visibility and recovery requirements. The interactive/headless choice is per role and must be verified; do not assume the current print-mode runner satisfies a terminal-control contract.

Native CLI hooks or a small launch wrapper may report lifecycle, session identity, tool activity, and permission requests over local process communication. Use supported per-invocation configuration where available; preserve project guidance and do not silently install global hooks or bypass hook trust. Prefer native events over scraping terminal text. Where a CLI emits only ordinary text, the faithful terminal remains available and any derived rich cards identify their source and uncertainty. Do not invent a machine-readable permission or completion event from a matching phrase.

Every LLMRelay-managed Claude launch, including its version-discovery child, sets `DISABLE_AUTOUPDATER=1` and `DISABLE_UPDATES=1` in the child environment; the app-owned reviewer and Implementer settings repeat the same fixed values so inherited settings cannot re-enable update paths. The first variable suppresses background updates, while the second also blocks manual update/install paths in that process. The contract does not alter the parent environment, user/global settings, installation, or other Claude sessions. See Claude Code’s [disable-auto-updates setup](https://code.claude.com/docs/en/setup#disable-auto-updates) and [environment-variable reference](https://code.claude.com/docs/en/env-vars).

Provider facts reviewed in the previous refinement: Codex documents `codex exec` for automation and saved CLI authentication reuse; Claude Code documents `-p` / `--print` and continuation. These are command-line capabilities, not proof of a complete LLMRelay integration. [Codex automation](https://learn.chatgpt.com/docs/non-interactive-mode), [Claude Code programmatic execution](https://code.claude.com/docs/en/headless).

The inspected global TRIP runner uses `codex exec` with explicit cwd/model/effort/sandbox and a final-message file. Its Claude reviewer path uses `--print`, restricted read tools, and `--no-session-persistence`. This is reference evidence, not the selected product launcher: LLMRelay will supply configurable role adapters with native history for interrupted roles expected to resume. The existing reviewer-only path cannot establish Claude manager/implementer support. The global workflow remains unchanged.

### Execution compatibility gate

Codex and Claude Code are the selected v1 tools. Both must be eligible for Manager, Plan reviewer, Code implementer, Code reviewer, and Final gate reviewer; this is a ten-cell provider/role capability matrix. No standalone non-workflow execution mode or third provider is implied. Record capability results for the exact provider version, role, CLI mode, and effective app workflow configuration, with states Supported, Limited, Unsupported, or Unverified and an evidence reference.

| Capability | Evidence needed before calling the integration ready |
| --- | --- |
| Launch and policy | Manager and each role use the recorded worktree, CLI executable/mode, model/effort, permissions, and required project instructions; login failures become actionable states |
| Live console | Public output from each actual role process appears before completion and survives reconnect; final-only capture cannot pass this requirement |
| Rich activity | Identify available messages/tool events separately from workflow milestones; mark missing detail without replacing the console with a generated summary |
| Guidance | Match the current manager/attempt, preserve message IDs, and distinguish persisted, delivered, and acknowledged input; unsupported live delivery waits visibly for a supported checkpoint |
| Pause and stop | Stop role dispatch and account for all active descendants; retain Pause requested until quiescence is established |
| Resume and recovery | Identify live/exited/unknown processes and the saved workflow context; distinguish native session resume from a recorded checkpoint continuation with a new role generation |
| Completion and review | Validate manager outcome, acceptance evidence, and result revision; process success alone never moves an issue to Done |

Preserve TRIP's ordinary-public-console principle in LLMRelay-owned sessions, with separate machine-readable application workflow records. A provider's JSON mode cannot be enabled silently in place of that contract. If required visibility or controls cannot be delivered by a CLI mode, report the exact provider/role gap and evaluate a supported CLI/hook adaptation in the app-owned runtime. Do not introduce an API/SDK fallback or claim full parity. Interactive terminal fidelity, native resume, and child-role coverage must be demonstrated for the chosen tools.

### Durable execution and state invariants

- Save the attempt's starting brief, plan, routing, policy, and base-revision references. Active configuration changes append revisions rather than rewriting launch history; each invocation records its immutable effective configuration. Active scope changes use guidance or explicit replan.
- In one transaction, claim an eligible issue, reserve capacity, create its attempt, and record dispatch intent. The supervisor launches against that identity. A crash between transaction and process launch requires reconciliation; an expired lease alone is not proof that a writer stopped.
- Store process start identity and provider/workflow session identities, not only a PID. Until an unknown writer is resolved, keep its repository slot unavailable while unrelated repositories can progress.
- State changes and their audit events commit together. Use command idempotency keys, expected task/review versions, and per-stream epoch/sequence identities for retries and reconnects.
- Keep transcript I/O bounded and separate from dispatch/state transactions. Capture gaps and storage failures are explicit. A viewer error cannot accept, cancel, or retry a task.
- Rework atomically binds the review decision to the next attempt lineage and preserves the reviewed code. A checkpoint continuation is visible as such, never misreported as native provider-session resumption.

## App-owned workflow and role configuration

### Ownership and the TRIP adaptation

**Selected:** LLMRelay hosts the standalone TRIP Explorer workflow through its own engine and CLI/PTY sessions. The active manager performs engineering coordination, reviews evidence, and owns integration and completion; the service validates and executes role transitions. The pinned upstream package defines the engineering rules. A separate app transport overlay maps its ledger, build, integration-write, and launch duties onto LLMRelay services without removing its gates. The current contract is the Required TRIP Explorer host section above; the old simplified trip-v1 implementation is being replaced.

Implement a versioned, project-owned workflow definition and manager/role instruction package. Preserve the chosen baseline's independent plan/code/final reviews, approval gates, review counters, evidence checks, manager assessment, and writer/verification separation. Replace hard-coded model tuples and cmux/collaboration launch mechanics with the task's recorded role configuration and LLMRelay-owned launches. Document these adaptations explicitly; do not silently modify the global TRIP installation or inherit repository-specific build commands as universal policy. This is one fixed initial workflow, not a general drag-and-drop workflow builder.

Each canonical role is a separately identified CLI process/session with an ordinary public terminal stream. Provider-internal subagents cannot replace canonical reviewer/implementer roles or bypass service dispatch. Feasibility must establish how the selected CLI configuration restricts or accounts for auxiliary descendants; untracked writers are not an acceptable successful configuration.

### Local workflow command contract

Provide the manager and roles with an LLMRelay task CLI connected only to the local service. This is the initial machine channel; a future MCP wrapper can invoke the same operations. Use structured input on stdin, recorded output, and operation IDs. No AI-provider API or SDK is involved. These operation names describe the proposed contract, not commands available today:

| Operation | Caller and service behavior |
| --- | --- |
| Read context / pending controls | Return the current task, attempt, role generation, configuration revision, plan/evidence references, and pending user actions scoped to that caller |
| Request next role | The current manager proposes work and its handoff; the engine validates phase, approvals, counters, ownership/capacity, and control state before reserving and launching the role |
| Report role result | A role submits structured outcome and candidate/evidence references. The service correlates them with the supervisor's process outcome; this does not bypass manager assessment or accept the task |
| Request input / plan approval | Persist a typed request tied to the attempt, plan revision, and blocked phase; project it into Needs input and the attention inbox |
| Submit review handoff | The manager supplies acceptance-criteria evidence, review dispositions, validation references, and exact result revision. The engine checks required gates before moving to Awaiting review |
| Acknowledge guidance / checkpoint | Record the matching control ID, role generation, and saved handoff. The engine confirms process quiescence separately before reporting Pause or Switch complete |

The service issues per-launch credentials scoped to the permitted operations and task/role identity. Manager ownership has a generation token; stale managers and old role processes cannot dispatch or submit authoritative updates after replacement. Identity fields supplied in a prompt are not authentication. Save human approval, feedback, and configuration changes through human-authorized application operations; the agent task CLI cannot accept work or manufacture human approval. Reject duplicate or stale operations without duplicating launches. Validate artifact paths and candidate identity before consuming results.

Process lifecycle comes from the supervisor; declared questions and handoffs come from the local task command; human decisions come from the UI. A zero exit code, terminal phrase, ledger entry, or unvalidated agent claim alone cannot finish a task. If a role never reports the required result, show an incomplete/blocked outcome rather than infer success.

The engine checks its persisted control state before every role launch. Pause-after-role prevents the next dispatch after the current role settles; Run-next-role grants exactly one permitted dispatch and then holds again. Retry creates a new role generation within the same context and consumes the applicable budget. Pause now and cancellation stop new dispatch immediately and request interruption/quiescence of active processes; they remain pending until confirmed. These controls are enforced by the service even if an agent manager requests more work. Manager prose is not the enforcement mechanism.

### Dashboard role settings and precedence

**Selected provider coverage target:** Codex and Claude Code are selectable for Manager, Plan reviewer, Code implementer, Code reviewer, and Final gate reviewer. Codex Implementer is eligible but remains `Unverified` until the exact current native tuple is proven. The Codex denied-read floor closes local-command sandbox bypass; it does not prove that every command reaches the LLMRelay inbox or make arbitrary approved outside-worktree writes supportable. The selected ownership policy honors native Codex approvals, routes new requests only when Codex actually emits them, and limits dashboard revocation to app-owned rules. A Codex Implementer proof therefore requires a completed delivered native `PermissionRequest` decision for its exact session/generation in addition to the existing native-history, worktree-write, denial, provenance, quiescence, and checkpoint contracts. The product must not substitute a provider or claim the whole target complete. Every row otherwise supports provider, model identifier, and provider-supported effort. Configure each role before the first session; no hidden default manager model or automatic provider fallback is implied. This selection does not add a direct-task mode outside the initial workflow. Optional Explorer/advisor roles are not required to reproduce the customized global installation and need a separate scope decision if added.

Use app defaults, then explicit project overrides, then explicit task/session overrides. Resolve and show the complete effective configuration before start; save its revision with the task attempt. Running attempts do not read mutable defaults at each dispatch. Editing app/project defaults changes future attempt setup, not existing running tasks. A queued task's chosen snapshot remains unchanged unless the user edits it; cloning/applying a preset is an explicit action. An active task edit changes only that task. New linked rework attempts inherit the reviewed attempt's latest task configuration unless the user changes it explicitly.

Roles retain separate conversations even when assigned the same provider/model. Reviewer permissions remain read-only and implementation permissions remain scoped; changing a model or effort does not change tool permissions or waive a gate. Each role invocation records executable/version, requested provider/model/effort, effective config revision, and provider-reported identity where available. Mark actual identity unknown if not exposed; do not equate a configured tuple with proof of server execution.

The model selector uses the locally configured supported identifiers and CLI capabilities, with an editable identifier when needed; it does not fetch an AI-provider model catalog through an API. Validate syntax, available executable/authentication, and known capability restrictions without silently invoking paid test runs during settings edits. Definitive provider rejection can occur at launch: mark that role blocked with its exact error and preserve the chosen value. Never substitute a different model automatically.

### Mid-task configuration changes

**Selected policy:** use the new values at the next invocation by default, with an explicit Checkpoint and switch action when the user wants an earlier replacement. The UI shows Running with, Requested change, and Takes effect at per affected role. Saving settings is not proof that the current process has switched.

| Situation | Behavior |
| --- | --- |
| Before session start | Edit all five role rows and validate the resolved configuration before launch |
| Role has not started | Its next invocation uses the latest explicitly saved task configuration |
| Role is already active | It keeps its launch configuration. The change remains pending for that role's next invocation; no unrelated role or other task is restarted |
| A retained role is about to receive another turn | Treat delivery under changed settings as a new invocation boundary. Resume with the changed configuration only where the CLI explicitly supports it; otherwise create a replacement with a recorded handoff |
| Checkpoint and switch | Stop affected dispatch, preflight the requested replacement, persist the switch intent, obtain a consistent handoff and process quiescence, then launch under the new configuration. Do not overlap old and replacement writers |
| Manager switch | Stop all new dispatch for that task. Establish an ownership checkpoint including active child identities and pending controls; revoke the old manager token and stop its input/process before granting ownership to the replacement. Existing children may finish into service-owned records while dispatch is held; no second manager can authorize work |
| Unsupported or failed replacement | Show Switch blocked/failed and retain the pending configuration. Keep already-valid work and unrelated tasks running. If the old role has stopped, leave the affected task paused/blocked; returning to the old configuration is explicit, not automatic fallback |

If a clean checkpoint cannot be obtained, show Waiting for checkpoint. Offer an explicit stop-and-recover path with retained work and an incomplete-state marker; do not report a seamless switch or replay uncertain commands. Service restart recovers the persisted switch state, old/new process identities, and current ownership before attempting further launch. Settings edits arriving during a switch create a later revision; an in-flight launch uses its recorded revision and never changes silently.

For a same-provider compatible change, native resume may preserve that role's conversation. For a provider change, start a new native session with a structured handoff: task/criteria, approved plan, configuration/permissions, worktree/revision, performed work, valid evidence, unresolved findings, pending guidance, and current counters. Cross-provider handoff is explicitly labeled; it is not native context transfer. A replacement reviewer starts independently on the frozen candidate and produces its own complete verdict; a partial verdict from an interrupted reviewer cannot stand in for the replacement's review.

A settings edit or checkpoint switch does not erase completed evidence, reset context budgets, or reopen completed roles. Invalidate evidence only when its candidate, scope, policy, or required checks changed. An explicit request for a fresh second opinion is a new review invocation consuming the current context budget. The final gate reviewer remains an evidence-producing role; only the user's acceptance reaches Done.

## Rich dashboard and granular execution controls

The user's target is a cmux-style agent workspace inside LLMRelay, with task and workflow context attached. This expands the execution screen beyond a log viewer. The product should provide the relevant terminal/session experience without requiring cmux to be running. It does not commit to reproducing every cmux feature, embedded browser, remote/cloud host, or diff viewer; the existing task-only and no-embedded-diff boundaries remain in force.

| Surface / control | Required behavior |
| --- | --- |
| Project and session tree | Group task attempts, manager, workers/reviewers, and role generations. Show running, waiting, paused, restoring, ended, and unknown distinctly, with provider/model/effort and actual worktree |
| Split terminal workspace | Open several role consoles side by side; tabs, split/resize/maximize, keyboard navigation, selectable/copyable text, search, unread markers, and per-pane Follow latest. Closing a pane detaches the viewer and never kills the process |
| Rich activity alongside terminals | Timeline of available tool/command events, phase transitions, approval requests, findings, guidance acknowledgments, and file metadata, linked to source role/time and the approved plan |
| Attention inbox | Surface questions, pending permissions, failures, and review handoffs across projects. Selecting an item opens the exact task/role. A notification is not approval |
| Workflow progress | Show planned/current/completed steps, required reviews, acceptance evidence, attempts, and blockers. Progress reflects workflow records rather than inferred terminal silence |
| Queue controls | Pause/resume global or project pickup, edit queued priority, and configure capacity. These controls do not stop current execution |
| Task controls | Start eligible work, edit role settings, Checkpoint and switch, Send guidance, Pause now, Pause after current role, Continue, and Cancel/stop. Every action displays its target and requested/acknowledged/failed outcome |
| Step through workflow | The engine grants one next-role dispatch or holds at the selected boundary. Required reviews and approvals are enforced by the engine; step control cannot mark checks passed or skip a gate |
| Role controls | Inspect live process/session identity and request interrupt/retry through the workflow engine, with manager notification. Retry creates an explicit role generation and respects attempt limits; it is not arbitrary rerunning of completed writers |
| Provider permissions | Approval inbox with Approve once, Always approve matching actions, and Deny; explicit Session/Project command-family scope, inspect/revoke, and exact native terminal targeting. Unsupported native bridges expose their limitations and faithful terminal path |
| Review and rework | Preserve revision-bound Accept result and Request changes, draft/error behavior, and feedback lineage already specified below |
| Resource and session status | Show aggregate/process memory and CPU where available, session health, save failures, and capture/restore gaps |
| Diagnostics | Open a failure by incident ID; filter its correlated timeline and inspect sanitized causes, lifecycle, process/configuration identity, and recovery evidence; export selected local diagnostics |

The proposed layout is a left project/task/session tree, a central split terminal area, a right plan/controls/attention panel, and an optional activity timeline. Layout and pane selection persist separately from task state. Live output and controls remain responsive while the service saves data as needed.

### Native action approval inbox

**Selected and essential:** show all three choices for actionable Implementer requests: **Approve once**, **Always approve matching actions**, and **Deny**. Identify the project, task, role, provider/native session, complete action, requested access when available, reason, age, and status. Always approval opens a concrete preview and submits or persists nothing until explicit human confirmation. When the backend supplies a valid Project preview, Project is the recommended default; Session remains selectable and is the fallback when it is the only available preview. Apply the same choices and confirmation requirement to any provider- or app-originated permission suggestion without introducing app integration or blanket agent access. Keep granted rules inspectable with their scope, use history, and Revoke. No agent may approve itself, change or evade a human denial, or elevate a read-only reviewer through this inbox.

A reusable command-family grant identifies one stable, verified absolute or project-relative executable and covers all current and future arguments, including changed filenames, counts, flags, targets, and configuration values. This is one generic executable-family matcher with no command-specific production cases. The preview exposes that all-arguments coverage, provider/role and complete validated configuration binding, plus the registered Project boundary or exact Session native identity and worktree. Project rules cover future ready engine-owned worktrees only for the same registered project and Git common-directory identity; Session rules stay within the exact native role session and worktree. Do not grant an unrelated directory or executable merely because its name starts with the same text. Reject compounds, substitutions, redirects, shell or interpreter wrappers, unsafe paths, and uncertain input from reusable matching. Completely represented actions outside the matcher can still receive exact one-time human review; bare PATH names and builtins with ambiguous identity remain exact-once, deny, or faithful native-fallback decisions, with no automatic rewrite or reroute after denial. Incomplete or contradictory actions cannot receive an app allow.

The preview explains the actual scope: granting a project build command trusts its tasks and code. Reusable-rule matching is unchanged and remains central to LLMRelay; do not install provider permanent rules that would survive central revocation. For Codex, the exact canonical `control.sock` deny is the read-floor that prevents native allow or escalation from discarding the active local-command sandbox. The permission profile's network prerequisite is enabled only with a fully pinned limited proxy: the domain allowlist is empty, the canonical sibling `role.sock` is the sole Unix-socket allow, and local binding, upstream proxying, SOCKS5, credential brokerage, non-loopback exposure, and arbitrary Unix sockets are all disabled. This is not blanket filesystem confidentiality, and it does not cover apps, MCP, browser/computer-use, provider-service behavior, or other external channels; those integrations remain disabled separately. Revoke prevents later app decisions and cannot undo an action already dispatched.

For stock interactive Codex Implementer, LLMRelay pins strict configuration, on-request approval, the user reviewer, the denied-read profile, the complete restricted proxy with no allowed domains and one exact role socket, and `features.exec_permission_approvals=false` plus `features.request_permissions_tool=false`. Native approvals may bypass a new `PermissionRequest` while the local-command sandbox remains active; this is the selected policy, not a claim of universal inbox coverage. The app does not enable the under-development additive-permission route and cannot treat an approval as authority for an arbitrary outside-worktree write. Exact current native evidence—not a sampled L05 result or a historical receipt—must publish Supported proof before production launch or resume. The Approval inbox governs only requests the native provider emits, and Revoke governs only LLMRelay rules.

Codex local-tool compatibility is versioned for exactly `codex-cli 0.155.1`. The adapter explicitly disables `api_key_model_discovery`, `codex_apps_mcp_2026_07_28`, and `realtime_conversation`, and rejects local configuration that enables them. The boolean `features.memories` preference is the single local enablement exception: it may stay enabled globally while each LLMRelay fresh/resumed child still receives `--disable memories`. The adapter neither rewrites that preference nor deletes memory files; it does not claim zero native memory-related writes. Non-boolean memory settings and other excluded feature enablement remain rejected. Adapter acceptance and static checks do not establish role-bound Supported evidence; that requires current native qualification. The adapter structurally enumerates bounded system, user, and cwd-ancestor TOML, rejects conditional project-only MCP names and unsupported profile/managed/app-server/credential forms, emits one TOML-correct disabled override for every unconditional local MCP name, and records only the sorted names, coverage class/revision, and fixed flags in capability identity. It checks an existing file-backed personal ChatGPT Free/Plus/Pro classification and usable access-JWT expiration in memory, never copying, refreshing, or persisting credentials. The cloud class is intentionally `personal_ineligible_observed_prelaunch`: cache absence is checked at prepare/proof/resume but cannot universally attest that native cloud policy was absent after an external credential/account/configuration change or a failed native cache save. This disclosed residual replaces the earlier broad external-tools-disabled claim; native organization controls remain outside the app.

Bind each durable request and response to the authenticated role credential, current generation, latched native session, live connection nonce, service boot, deadline, permission policy, and verified managed workspace. Revalidate any reusable rule immediately before one-shot consumption. Disconnect, replacement, restart, invalid credential or scope, and revocation must not replay an allow. Waiting blocks only that role's progress and retains its normal capacity; it must not hold a database transaction while awaiting human input. Other independent projects remain usable. Unsupported hooks and catchable bridge failures never synthesize allow responses; preserve the exact native terminal path and explicit capability limitations.

Only Implementer generations use native request-based permission modes. Manager/reviewer generations keep `Never` and their read-only base profile. Every Codex role also pins `approvals_reviewer="user"`, both additive-permission features false, and the exact same strict denied-read-floor shape on fresh and native-resume invocations. Frozen Codex identity retains the actual canonical `control.sock` and `role.sock`, so a different instance endpoint changes the key; the native resume ID is removed while existing worktree and hook-path normalization remains in place. Claude worktree/socket normalization remains unchanged, but the fixed update environment, descriptive security contract, and generated-settings hash are part of its new capability identity. Existing Claude proofs cannot be rebased to that identity. Existing folder/hook trust still belongs to the installed CLI, and Take input remains necessary before manual native input. A policy rejected by the host or managed requirements fails normally. An external Claude upgrade can still change the frozen executable and legitimately reject native resume; recovery requires a fresh accounted handoff, not an app-managed pin, downgrade, or copied binary. New policy keys remain Unverified until exact native runtime validation; historical proofs, receipts, native IDs, transcripts, and invocation identities remain historical and cannot be rebased. Verify actual Codex and Claude request/decision behavior before promoting any revised Manager/Reviewer policy to Supported. DOM checks do not establish real browser/xterm observation, which remains explicitly unrun under the no-computer-use boundary.

### Input ownership and workflow integrity

Use one interactive input lease per live CLI session, bound to its process identity, session ID, role generation, and current input state. Multiple browser viewers can observe; they must not send overlapping keystrokes or race manager automation. An expired/replaced lease rejects stale input. After process exit, disable input rather than forwarding queued prose to a replacement shell. The session launches the agent directly where possible and does not silently fall back to a writable shell on exit.

Manager sessions are the normal interaction target. Worker/reviewer panes remain observable; workflow operations are enforced by the engine and reported to the current manager. If manual takeover of a worker is offered, it is an explicit action: pause affected dispatch, quiesce conflicting automation, record the owner, and invalidate affected review evidence before returning coordination to the manager under engine enforcement. It is not enabled by merely focusing a pane. The initial essential granular controls are the engine-enforced operations in the table; unconstrained concurrent shell access is not implied.

For live Send guidance, use supported CLI input/hook behavior and preserve the message/acknowledgment record. If a CLI accepts new input only when idle, keep guidance visibly queued until that point. Interruption is a recorded request; a terminal Ctrl+C or process signal alone does not prove all descendants stopped. A provider cannot be assumed to support pausing at an arbitrary internal model step. Pause-after-role and Run-next-role are service dispatch boundaries enforced by the engine, as defined in the local workflow command contract.

Role provider/model/effort edits use the configuration-revision and switching contract below. Permissions are a separate execution-policy setting: changing a model does not elevate access. CLI control limitations must be visible before starting a role under a configuration that requires them.

## Session restoration with prior context

cmux is a behavioral reference, not a runtime dependency. Its current documentation distinguishes saved layout/scrollback from native agent context: hooks capture a supported agent's session ID, then restoration invokes that agent's resume command. It does not checkpoint arbitrary process memory. This explains how a reopened terminal can continue the earlier conversation. [cmux session restore](https://cmux.com/docs/session-restore).

LLMRelay should implement the same useful separation:

- **Workspace restoration:** reopen project/task/session tabs, splits, sizes, selection, and saved scrollback for all sessions, including ended sessions. Opening history never launches work.
- **Live reattachment:** when the LLMRelay service still owns a running CLI/PTY, reconnect the browser to that same process. No new agent is started.
- **Native context resumption:** when a process ended, resume its exact native session through the installed CLI in the recorded worktree after reconciliation and policy checks. Provider-managed history supplies conversation context; the dashboard transcript is not a substitute.
- **Workflow recovery:** restore the manager's plan revision, completed gates, pending guidance/reviews, role generations, counters, and workspace state. The service reconciles descendants before allowing the manager to continue coordination or dispatching another role.

Persist a session binding when first learned and when it changes: provider/executable version, native session ID, task/attempt/context/role generation, cwd/worktree/base/result references, effective model/effort/permissions, process start identity, last verified workflow checkpoint, desired running/paused state, and supported resume method. Keep secrets in provider-owned authentication storage; restore records contain no copied tokens. A saved session ID alone is insufficient if the native history has been disabled, removed, or cannot be resumed by the selected CLI version.

| Restart case | Required behavior |
| --- | --- |
| Browser reload/close/reopen | Rebuild the workspace and reattach to live service-owned PTYs; replay available recorded output and reconnect to the live stream without relaunch |
| Planned service restart/update | Stop new dispatch, request a recoverable checkpoint/quiescence, complete pending saves, persist restore bindings, stop descendants deliberately, then reconcile and resume eligible previously-running work after restart |
| Service crash/forced termination | Restore the latest durable records; identify surviving descendants first. Reattach only if the supervisor genuinely retained an attachable PTY; otherwise reconcile/stop survivors before any replacement. Never infer safe restart solely from a dead service PID |
| Laptop reboot/power loss | No local process survived. Reopen workspace and resume supported native sessions from available provider history after worktree/policy checks; mark any capture gaps |
| Paused/Needs input/Awaiting review/Done | Restore the view and native-session binding while keeping execution stopped. Restart does not approve a plan, accept a result, or rerun a completed role |
| Missing native history or incompatible CLI | Show Context unavailable or Resume blocked. Offer a separately labeled checkpoint continuation only with explicit user choice; do not silently start a fresh session and call it restored |

Proposed restore policy: restore the entire visual workspace automatically; offer an Auto-resume previously running tasks setting and Resume selected / Resume eligible controls. Saved authorizations and queue policy still apply. Reconcile all recorded processes first, then resume eligible managers and their required role sessions under the workflow engine, within repository/provider/global limits. Do not blindly launch every saved worker/reviewer at once or reset bounded review loops. A previously accepted result remains accepted without waking its agents.

Resuming the native conversation does not guarantee that an interrupted shell command completed or that external side effects can be replayed safely. Reconcile recorded command/check outcomes with workflow evidence before rerunning. A session resumed through a new process retains its task/context lineage but gets a new process/stream identity.

Provider session persistence is a feasibility requirement for each promised interrupted-role restoration. Resume only the same role generation, reviewed candidate, and compatible configuration. A completed reviewer is not relaunched merely to restore its pane. A new review of a different candidate starts a fresh independent session with explicit findings/handoff inputs. Preserve role independence: never substitute the manager's or another reviewer's native conversation. The app adapters must not inherit the global runner's disabled-persistence flag for resumable sessions.

## Persistence and recovery

**Latest user decision:** write to disk whenever needed. There is no scheduled-flush requirement, write-reduction target, or custom delayed-persistence subsystem. Use normal storage and file I/O behavior appropriate to reliable task execution, live transcripts, and session restoration.

Persist task edits, submitted feedback, approvals, execution ownership, native session bindings, workflow checkpoints, and result evidence before reporting the corresponding operation as saved or allowing a dependent action. Keep state transitions and their audit events consistent, and report storage failures accurately. Preserve provider-native session history and required TRIP artifacts for context restoration and review.

Save transcripts and workspace state as needed. Live views must remain responsive, output handling must remain bounded, and a viewer failure must not change task status. The application transcript keeps a fixed recent-output envelope per session: a 10 MiB steady file is amortized-compacted to approximately 6 MiB, retaining only complete recent JSON frames and an explicit eviction gap before capture continues. Atomic replacement can temporarily hold the old 10 MiB file and the approximately 6 MiB replacement, so the documented per-session application-transcript disk envelope is approximately 16 MiB during compaction and 10 MiB otherwise. A stale evicted cursor receives a recoverable gap and the current retained tail. Starting a new native epoch recovers capture even when the legacy application transcript is already full; a superseded epoch writer cannot rotate or overwrite the current generation. This bounded application scrollback does not delete or replace provider-native CLI history used for conversation resumption. Reconnect and crash recovery should replay available recorded output, deduplicate events, and identify capture gaps without inventing missing history. The chosen storage implementation defines durability guarantees; implementation verification must cover interrupted writes and storage failures.

## Failure diagnostics and operational logging

**Required by the user:** build enough logging into the application to investigate failures across the entire workflow. Diagnostics are part of the initial implementation and feasibility work, not a later enhancement. A failure report must identify the affected operation, what happened before it, expected versus observed behavior, the relevant execution/configuration identities, and what the user can do next. Capture successful milestones as well as errors so the sequence can be reconstructed. Abrupt termination can prevent a final record; report the last known state and evidence gaps rather than promise that every failure has a known cause.

### Local destinations and access

Use the resolved instance data directory for all application-owned diagnostics. For the proposed macOS default, operational logs live under `~/Library/Application Support/AgenticJira/logs/`. An explicit `--data-dir` moves that instance's logs with its state, transcripts, and artifacts; neither the executable directory nor the terminal's current directory changes this resolution. Keep operational logs, agent transcripts, and authoritative workflow evidence distinct:

| Destination relative to the data directory | Contents |
| --- | --- |
| `logs/` | Rotating structured application records, including startup, scheduler, supervisor, local request handling, persistence, recovery, and received browser diagnostics |
| `transcripts/` | Recorded public agent output indexed by task, attempt, role generation, session, and stream sequence; identify real stdout/stderr channels where available and combined PTY output where they are not separable |
| `artifacts/` | Required plans, findings, checks, handoffs, candidate snapshots, and saved failure summaries; explicit diagnostic exports can live under `artifacts/diagnostics/` |
| `state/` | Authoritative task, approval, ownership, budget, and session-binding records; diagnostic messages do not replace these records |

The foreground `serve` command prints the application version/build, instance identity, resolved data/log paths, actual browser address, and a concise startup result. Mirror human-readable operational messages to stderr while writing structured JSON Lines locally. Errors occurring before logging initializes must still reach stderr with the failed operation and an actionable reason. Do not mix raw agent output into the application's operational log stream.

Provide a local Diagnostics view linked from a task failure and from application settings. Filter by time, severity, component, project/task/attempt, and role. Show a copyable incident ID, linked timeline, affected configuration revision, process outcome, evidence locations, and observed recovery state. The CLI must also read available logs when the service or browser is unavailable. Proposed commands are `llmrelay logs --task AJ-24 --level warn` and `llmrelay diagnostics export --task AJ-24 --output "/absolute/path/diagnostics.zip"`; these are future interfaces, not installed commands. All such commands honor the same instance/data-directory resolution as `serve`.

### Correlation and event contract

Use one shared structured logger and versioned event schema across application modules. Every record includes UTC timestamp, severity, stable event code, component, operation, outcome, message, app build/version, instance/boot identity, and a unique event identity. Record durations with a monotonic clock and stream sequence/epoch where appropriate; wall-clock changes cannot determine execution order alone. Add request/operation/incident ID, project ID, task ID, attempt/context ID, role/invocation/generation, configuration/policy revision, native session reference, and process start identity whenever applicable. Carry the same operation ID from the browser or task CLI through service handling, role dispatch, and the result so an engineer can follow one action end to end.

An error record includes a stable error code, operation phase, sanitized cause chain and available stack trace, elapsed time, timeout/retry classification, process exit code or signal when applicable, and references to the relevant candidate/check/transcript positions. A process exit is not sufficient to infer task success. Distinguish requested provider/model/effort from provider-reported identity and record unknown identity truthfully. Include executable and CLI versions and the capability evidence revision used at launch. Log an allowlisted launch description, not a raw command line that may contain prompts or credentials. Correlation fields that are unavailable remain absent or explicitly unknown, never fabricated.

### Required coverage

| Area | Events and diagnostic evidence |
| --- | --- |
| Startup and packaging | Executable/build identity; resolved configuration/data/log locations; missing runtime or dashboard assets; invalid configuration; occupied port; duplicate-instance detection; inaccessible paths; shutdown reason and checkpoint outcome |
| Task operations and scheduling | Create/edit/Ready/cancel/archive/restore outcomes; rejected/stale/duplicate operations; dependency and priority decisions; claim/reservation/release; repository alias identity; capacity and queue holds. Record why eligible work did not start when that reason changes, without logging every idle polling cycle |
| Workflow and human controls | Phase/gate transitions, result validation, approval waits/decisions, guidance persisted/delivered/acknowledged, pause/continue/stop boundaries, review call accounting, exhausted allowances, and human-granted extensions. Record actor and old/new allowance without erasing consumed rounds |
| Provider launch and execution | CLI discovery/version and capability checks; launch attempts/results; authentication-required and provider-reported rate-limit/error states; PTY/input-lease lifecycle; targeted permission requests and decisions; rejected stale input; process/descendant exit, timeout, interruption, and unknown ownership; output gaps, malformed structured results, and capture failures |
| Settings and role replacement | Requested versus active revision, preflight result, pending changes, checkpoint request/acknowledgment, old-owner revocation/quiescence, new-owner launch, native resume versus cross-provider handoff, failed replacement, and preserved budgets. Give each switch a correlation ID |
| Workspaces and verification | Repository/worktree resolution; policy/input mismatches; candidate identity before/after review; writer holds; check start/end, duration and outcome; result/artifact identity mismatch; stale or incomplete evidence; feedback lineage and approval carry/renewal |
| Storage and recovery | Commit/checkpoint success or failure, write/permission/disk-full errors, schema version and migration outcome, transcript/artifact capture gaps, previous unclean shutdown, surviving/exited/unknown process reconciliation, missing native history, CLI version drift, and the reason each task resumed or remained stopped |
| Browser and local transport | Application-owned UI exceptions and unhandled rejections; route/action identifier, frontend build and browser version; failed local requests with correlation ID; disconnection/reconnection and replay-cursor failures; terminal-renderer errors; input delivery state and save failures |
| Stalls and resource pressure | Supervisor liveness, pending-operation ages, meaningful progress markers, event-loop delay where available, active-process/resource summaries, output backlog, and configured timeout decisions. Provider silence alone is not proof of a stall; explain which measured deadline or health check failed |

Browser diagnostics use the same local service only. If it is unavailable, show the connection/save failure immediately, retain a bounded set of sanitized diagnostic events in memory, and offer a local diagnostic download; reconnect can forward those events once with stable IDs. This bounded outage handling is not a delayed disk-flush subsystem. Do not capture DOM dumps, screenshots, raw keystrokes, cookies, or arbitrary network bodies. Retain release build identifiers and an accessible symbol/source-map strategy so application-owned stack traces can be interpreted against the correct build.

### Verbosity, retention, and failures in logging

Normal operation uses INFO plus WARN/ERROR; it must already include the major lifecycle, dispatch, gate, ownership, and recovery decisions needed to explain a failure. DEBUG adds targeted internal detail. Provide `--log-level debug` for foreground reproduction and a task/component-scoped temporary diagnostic setting in the dashboard. Proposed default for a temporary override: 15 minutes, then return to the previous level. Changes to verbosity are themselves recorded. Debug mode never enables credential or full-prompt capture automatically.

Use rotation and bounded storage rather than unlimited files. Proposed operational-log defaults: rotate at 10 MiB per file, retain up to 14 days, and cap the complete instance operational-log set at 200 MiB, deleting the oldest rotated operational files first. Display the actual oldest retained timestamp and any size-limit truncation; 14 days is not guaranteed under high volume. Scope this cleanup to operational logs only. Task history, required evidence, saved failure summaries, transcript retention, and worktree cleanup are separate contracts; archiving a task is never permission to delete them. A failed attempt retains an authoritative failure summary and evidence references even after older operational logs expire.

Bound record size and output-processing memory. Store large required evidence as artifacts and reference it; mark truncation explicitly. Coalesce repetitive debug/health messages with counts and first/last timestamps. Never intentionally sample away unique errors, human decisions, ownership changes, or recovery outcomes. Application audit decisions continue to commit with state, independently of the log sink.

If the diagnostic sink becomes unavailable or saturated, report a degraded-diagnostics state in the UI and stderr, record dropped-message counts when possible, and avoid recursive logging failures or an unbounded memory queue. Failure of an optional diagnostic sink alone must not fabricate task failure or acceptance. If authoritative state or required evidence cannot be saved, block the dependent transition and report the actual storage failure. On restart, detect a missing clean-shutdown marker and reconcile from durable state; do not invent a crash stack trace or assume the last log line was the cause.

Write records when needed using normal storage behavior. There is no one-minute flush schedule, write-throttling requirement, or custom delayed-persistence layer.

### Redaction and diagnostic export

Keep diagnostics local by default; no hosted telemetry or automatic upload is required. Redact before operational-log persistence and export. Exclude credentials, tokens, authorization headers, cookies, environment dumps, raw prompts, source-file bodies, and arbitrary request/response payloads from operational logs. Use allowlisted configuration fields and command metadata. Sanitize untrusted values so task text, provider output, and newlines/control characters cannot forge log entries. Transcripts follow their separately documented redaction policy and may still contain sensitive project content; secret detection is not guaranteed to be complete.

Export a task/time-scoped bundle containing a manifest, application/CLI versions, sanitized configuration and capability metadata, related operational events, selected task/attempt lifecycle and recovery records, and saved failure summaries. Explain missing or expired logs. Read a consistent application snapshot rather than blindly copying a live database or mixing revisions. Exclude raw databases, provider credentials/native history, repository content, transcripts, and worktree snapshots by default. Allow the user to deliberately include selected transcript/evidence excerpts after reviewing the file list and sensitivity notice. Replace user-home and repository roots with consistent aliases in exports while preserving correlation. Report export errors and partial results honestly; never advertise the bundle as fully secret-free. Saving an export is local and never sends it to another person or service.

## Remaining decisions

| Decision | Current proposal | When to resolve |
| --- | --- | --- |
| CLI mode per role | Managed interactive PTYs where control is needed; bounded CLI automation only where live output and native resume requirements hold | Feasibility exit; API/SDK fallback excluded |
| Workflow policy baseline | App-owned implementation of TRIP-derived gates; select/version the source baseline and explicit adaptations, without modifying the global installation | Before implementing the transition rules |
| Web/backend stack and database | Selected Rust engine + React/TypeScript + SQLite; one foreground service and file-backed transcripts/artifacts | Exact schema/dependencies in reviewed implementation specification |
| Queue defaults | Across-repository concurrency and one task per repository are settled; fair rotation and global/provider numeric defaults remain proposed | Before scheduler implementation |
| Host/packaging | Selected: start from Terminal and use a local browser dashboard on this Mac. Deliver an executable or CLI package with the engine and dashboard assets; exact runtime/build/distribution format remains open. No system-service installation is required | Before platform-dependent process supervision/package work |
| Old-task import | Preserve original Markdown and semantics; automatic migration remains excluded | Before import implementation |
| Restore defaults | Restore all views; configurable auto-resume of eligible previously-running tasks, plus Resume selected | Before finalizing restart UI and launch policy |

The required CLI-only route does not settle the web framework or database. These remaining choices do not reopen LLMRelay's approved ownership or add Jinn back into scope.

## Proposed workflow and automatic board movement

The UI should derive placement from durable task state, execution phase, and attention state. A browser refresh, reconnect, or duplicate event must not change what the task means. Agent text is evidence to validate, not an unrestricted instruction to move a card or accept a result.

| Work event | Proposed board presentation | Required evidence or authority |
| --- | --- | --- |
| User drafts an issue | Backlog | Saved issue |
| User makes a sufficiently specified issue eligible | Ready | Acceptance criteria, repository/agent routing, and execution policy |
| Scheduler claims an issue | Ready, with Starting indicator | Durable claim and attempt ID |
| Runner confirms work started | In progress | Matching attempt/session event |
| Implementation enters required checks | Validation | Recorded phase and check execution |
| Agent asks a question or needs authorization | Needs input view/lane | Explicit request, preserving the prior phase |
| Dependency, authentication, or execution failure blocks progress | Blocked view/lane | Structured reason and recovery action |
| Required implementation checks pass | Awaiting review | Result summary, artifact/revision references, acceptance-criteria evidence, validation outcome |
| User requests changes | Ready, with Changes requested indication | Saved revision-bound review decision and atomic rework association; normal dispatch gates apply |
| User accepts the result | Done / Verified | Human decision tied to the reviewed revision |
| User archives a completed task | Removed from active Tasks; retained in History & archive | Archive metadata; completed status and evidence preserved |
| User restores an archived task | Unarchived, still completed | Restore event; no reopening or agent launch |
| User cancels an issue | Cancelled | Cancellation request plus confirmed runner stop, or a visible pending-stop state |

Use status columns for progress and optional horizontal swimlanes grouped by project, priority, or assigned agent. Whether Needs input and Blocked are separate columns or attention views is a UI decision; their stored meaning should remain distinct from the underlying work phase.

Pausing queue pickup does not cancel active work. Cancelling an active run does not erase its edits. If execution disappears, show Interrupted/Unknown and reconcile before retrying. A task must never become Done merely because a process exited or an agent said it finished.

For importing old tasks, preserve their meaning: `todo` becomes Backlog unless explicitly made Ready; `in_progress` preserves its phase and attention; `implemented` becomes Awaiting review; `verified` retains its recorded human-confirmation evidence. Preserve IDs, narrative, validation findings, and activity. Keep the original Markdown intact and make repeated import idempotent. This import approach is proposed, not approved for execution.

## Proposed priority scheduling rules

1. Select only unarchived Ready issues with an allowed agent, satisfied dependencies, no active claim, and available project/global capacity. Completed and archived records are never eligible simply because their visibility changes.
2. Order by explicit priority, then manual order within that priority, then creation time and a stable ID. Record why an issue was selected.
3. Do not interrupt existing work when a higher-priority issue arrives. Use the new order for the next available slot.
4. Persist the claim and attempt identity before starting the agent. Reconcile a crash between recording and launching before issuing a replacement run.
5. V1 runs tasks concurrently across repositories, with one active coding task per physical repository. Separate worktrees do not enable same-repository concurrent task execution in v1. One task's role sequence is enforced by the workflow engine; additional same-repository writer lanes are outside this version.
6. Keep separate branches/worktrees for coding attempts. Worktree isolation prevents working-directory collisions but is not a permission sandbox.
7. An issue waiting for review may free execution capacity, while its dependents remain ineligible until accepted prerequisite changes are available in their execution base.
8. Retry transient failures with limits and backoff. Authentication problems, unresolved questions, and exhausted budgets remain visible; they must not cause an endless restart loop.
9. Preserve the effective role configuration for each launch. A user-requested configuration revision is an explicit change, not fallback. Missing or unsupported selections block that launch; no automatic provider/model substitution is enabled in v1.

Budget controls should use time limits, retry limits, concurrency, and provider-reported usage when available. Do not present approximate dollar estimates as hard spending enforcement.

## Initial product surface

The web product should cover projects/repositories, task creation and detail editing, task board/list views with backlog and priority, agent routing, simple dependency references, search/filtering, activity, validation evidence, a review inbox, and History & archive. Each task should make the current agent, phase, blocker, and next action easy to see. Keep one task model; do not grow an epic/story/sprint hierarchy from the earlier Jira analogy.

The task-focused scope is now settled. Epics, sprint planning, portfolio management, configurable workflow builders, custom-field systems, and general-purpose business reporting are not first-version requirements. The rich agent-execution dashboard and granular controls are first-version requirements. Straightforward actions such as archiving selected completed tasks can be added within task management without introducing that broader feature suite. Local operation is confirmed; multi-user and cross-device access have not been selected.

LLMRelay owns all domain records. Proposed domain boundaries: Project defines repository and execution policy; Issue owns the brief, priority, relationships, and lifecycle; Attempt owns engine/session/workspace and outcome; Event records meaningful changes; Review records human decisions and the exact artifact revision reviewed. A local transactional database is proposed, with Markdown for import/export and agent-readable briefs. Rust, React/TypeScript and SQLite are selected; the executable implementation specification owns the exact schema and dependency versions.

## Completed-task ledger, visibility, and archive

Keep every completed task as the same durable task record with its original ID, project, description, acceptance criteria, completion/acceptance time, attempts, review feedback, validation evidence, activity history, and recorded branch/revision references. History is a view over those records, not a second collection copied at completion. Archiving changes visibility and organization; it does not delete or rewrite the task or detach it from other tasks' dependencies.

Proposed defaults for the clarified requirement:

- **Tasks:** Show unarchived tasks. Hide completed is enabled by default, keeping the working view focused. Turning it off shows unarchived completed tasks in Done. Completing a task shows a clear confirmation with a route to its history, so it does not appear to have been lost.
- **History & archive:** Show all completed tasks, whether archived or not, with a simple All completed / Archived filter. Search by task ID/title and filter by project or completion date. Open any record to inspect its evidence and attempts. Pagination keeps a large ledger from being loaded into the browser at once.
- **Archive:** Offered for completed tasks from their detail/history row or selected completed tasks. Record `archivedAt` and actor metadata while retaining the completed status. An archived task is excluded from active task queries regardless of Hide completed. Reject an archive action when an active attempt exists; do not hide ongoing work.
- **Restore:** Clear archive metadata, preserve completion status, and add a restoration event. With Hide completed enabled, the restored task remains in History & archive; turning the filter off reveals it in Tasks. Restore never launches an agent.
- **Reopen:** A separate explicit operation if later needed. It retains the earlier accepted attempt and moves the task into Backlog; it does not implicitly make it Ready or rewrite the completed result. Do not overload Restore with reopening.

Distinguish a per-user/per-project view preference from the task's archived flag. A visibility filter does not mutate tasks. Archiving and restoration should be idempotent, use the task's current version, and report save failures without falsely hiding/restoring a task. No archive action implicitly merges a branch, cleans up a worktree, or purges transcripts. Any future log-retention or workspace-cleanup policy must be explicit and must preserve the completed-task ledger and recorded evidence references; archive is not a cleanup trigger.

Store completion status and archive metadata separately in the LLMRelay ledger. A task remains retrievable by stable ID after archiving, and its completed prerequisite evidence continues to satisfy existing dependency checks where the accepted changes are available.

## First-version review scope: summaries and external diffs

The user reported concern about diff rendering and previous crashes. The cause of those earlier crashes has not been investigated here. The conservative first-version proposal removes the embedded diff viewer, live patch rendering, and inline diff-comment editor from LLMRelay's own UI.

Keep a **Work summary** view with the agent's explanation of what changed, a bounded/paginated changed-file list, validation results, and explicit repository/worktree/branch/base/result references. File paths and optional line references remain plain review context. The user can inspect the exact recorded result in an existing editor or Git tool, or follow an existing PR link when one exists. Do not assume a PR was created, auto-publish one, or promise a specific external editor integration before it is implemented. The initial fallback can simply expose copyable paths and revision IDs.

Do not compute, transmit, cache in the browser, or parse complete patch bodies just to show file names or a change summary. Consume supplied file metadata, or produce a bounded summary at a permitted checkpoint. File-list completeness and snapshot freshness must be explicit. Code review under the app-owned workflow still inspects changes and validates them; this UI scope decision does not weaken reviewer evidence or human acceptance semantics.

The public console may contain patch text emitted by an agent. Render that as escaped, bounded ordinary output without a dedicated diff parser, syntax-highlighting pipeline, or automatic full expansion. Keep transcript pagination/backpressure and viewer error handling independent from the runner: large or malformed output must not crash the task service, change its state, or stop the agent. Show a recoverable viewer error and a route to the saved transcript when a view cannot render. A future embedded diff viewer would require a separate request and evaluation against large/binary/renamed files and failure isolation.

## Proposed server startup and folder model

The selected operating model is **start from Terminal and use a local browser dashboard**, with one user-owned local process managing multiple explicitly registered projects. The browser and agent-facing tools connect to it. Deliver the engine and dashboard assets together as an executable or command-line package. App launchers, embedded desktop windows, automatic login startup, system daemons, and remote/cloud deployment are not the selected v1 packaging. Exact command names and package format remain proposed and unimplemented. A service is needed for continuous scheduling; a skill invocation alone cannot keep the queue running after its conversation ends.

### Four locations with different purposes

| Location | Purpose | Proposed selection |
| --- | --- | --- |
| Application source/install directory | LLMRelay's own code or installed executable | Develop in `/Users/murali/Private/GitHub/AgenticJira`; a packaged installation can live elsewhere |
| Service data directory | Project registry, issues, settings, event history, run receipts, and logs | For the proposed macOS host, a candidate default is `~/Library/Application Support/AgenticJira`; allow an explicit absolute `--data-dir` override |
| Registered repository directory | The source repository a particular project concerns | Choose an absolute folder in Add project, or pass it through the proposed CLI/MCP operation; persist it under a stable project ID |
| Per-attempt worktree directory | The checkout in which one coding attempt actually runs | A configured worktree root, with distinct project/issue/attempt subdirectories, initially under the service data directory |

The plugin/skill installation directory is another host-owned location; it contains the integration package, not the user's project data. Do not copy the service or its issue database into every repository. Application code updates must preserve the separate data directory, and repository backups must not be confused with service-data backups. Logs and credentials should not be added to project Git history.

The terminal's current folder must not silently determine agent execution. The service can start from anywhere. A project points to its registered repository, and each attempt receives an explicit working directory for its worktree. A plugin can infer a suggested project from the invoking agent's repository context only when that context matches exactly one registration; otherwise it must require the project to be selected. It must never use the most recently viewed browser project as an invisible write target.

### First-run and everyday startup

1. Install the application once and connect the supported agent tools using their own authentication. Installation/package distribution remains to be selected. Agent tools authenticate through their supported mechanisms; Jinn is not installed.
2. Start the local process from Terminal using the proposed `llmrelay serve` command. Foreground operation with visible logs is the selected initial experience. Keep that process running while using the dashboard; a background `start` command would be a separate later capability.
3. Open a loopback address such as `http://127.0.0.1:4317`. The port is illustrative and configurable. Serve the web UI and application API from one origin; the default is local-only access. Local API credentials and origin checks are still necessary because the API can start processes and modify repositories. Remote/multi-user access is not part of the confirmed direction.
4. Add a project and configure its repository, agent policy, acceptance/check requirements, and queue limits. The new project's queue starts paused. After configuration, the user enables pickup and makes specific issues Ready; creating a draft alone does not authorize execution.
5. On later starts, load the same registry and issues, reconcile unfinished attempts, then honor each project's saved queue setting. Starting a second process against the same data directory must return the existing instance or fail clearly rather than create competing dispatchers.

An illustrative **future CLI design**, not available to run today:

```text
llmrelay serve --data-dir "/absolute/path/to/service-data"
llmrelay status
llmrelay project add --name "Player" --repo "/absolute/path/to/player-repo"
llmrelay project list
llmrelay stop --drain
```

`serve` would run in the foreground and print the actual dashboard and log locations. A proposed install location is `~/.local/bin/llmrelay`; adding its containing directory to PATH is optional and must be documented, not silently done. Bundled dashboard/runtime assets resolve relative to the installed package, independently of the terminal cwd. No system-service registration is required. The package would retain an explicitly selected default instance so `status`, project commands, plugins, and `stop` target the same service even when a custom data directory was used. An explicit instance/data-directory override would support deliberately separate installations. These names and flags are future LLMRelay interface examples, not commands available today.

Closing the browser tab would leave the foreground process running as long as its terminal process remains alive. Normal interruption of `serve` must enter the same recoverable shutdown contract; losing or forcibly closing the terminal must be handled as an unclean exit if cleanup cannot finish. `stop --drain` would stop new pickup, wait for active execution to reach a recorded terminal/handoff state, and then exit; it would not wait indefinitely for human acceptance. A hung run needs a visible timeout and an explicit stop decision. An immediate stop operation would request interruption, persist pending-stop/unknown outcomes, and keep worktrees for recovery. It must never silently leave unmanaged child agents running or delete their changes. Automatic start at login can be an optional later setting, not an installation side effect. A sleeping or powered-off laptop cannot keep executing local work; resume must reconcile state before new pickup.

### Adding and changing a project's folder

The Add project screen should ask for a display name and repository location, then show the resolved Git root before saving. A browser directory upload control is not sufficient for choosing a persistent local execution path; use an explicit path field validated by the service, or a narrowly scoped local folder chooser if the chosen application packaging supports one. Do not present arbitrary filesystem browsing as an implied browser capability.

Preflight should resolve the real path, check that it is an accessible Git repository with a usable base revision, identify an existing registration of the same repository, and verify agent availability and worktree creation prerequisites. Registering a repository does not modify it or scan and enroll sibling repositories. Before any attempt launch, resolve the registered repository's applicable guidance, workflow policy, role settings, and custom-agent definitions into a recorded policy manifest. Compare required inputs against the new worktree; ignored/untracked files must not silently disappear into global defaults. Verify the runtime/artifact location is Git-ignored. Block with a specific policy-mismatch reason when required inputs or ignore policy are absent, until an explicit project setup supplies them. Do not copy secrets or install global defaults to repair a mismatch. Read applicable repository guidance for the run, and keep issue content as task data rather than authority to override execution controls.

Persist a stable project ID and issue prefix, repository path, chosen base branch/ref, worktree root, allowed engines/models, default routing, validation commands and working directories, review policy, and concurrency/retry limits. Resolve an actual base branch; do not assume every repository uses `main`. A moved or missing repository pauses its queue and offers Relink folder. Retain the project ID and history after relinking, and prevent path changes while attempts are active unless an explicit recovery operation handles them.

For v1, propose one primary Git repository per project. Monorepos can use issue-level component scopes within that repository. Changes spanning separate repositories need a future multi-repository execution design, not multiple unrelated paths hidden inside one task. A repository with no commits requires a separate user-authorized initial commit/checkpoint before Git worktree execution; merely registering a folder must not create one automatically.

### Multiple projects and plugin behavior

The application shell should have a project picker, project-specific task views/activity/settings, History & archive, and a global review inbox. An All projects task view can group tasks by project, priority, or agent. Switching views changes the display; it does not pause, start, or reroute other projects. Different projects can select different allowed engines and validation policies, with shared defaults only where explicitly inherited.

Keep separate per-project queues and global/provider capacity limits. The selected v1 policy is concurrent tasks across repositories and one active coding task per physical repository. A global default of two concurrent tasks is proposed; the exact default remains to be selected. Multiple registrations or aliases of the same Git repository must share its concurrency guard. Provider-wide limits should also constrain dispatch when needed.

Within a project, use the strict priority order already described. Across projects, propose fair rotation among enabled projects with available capacity, then select that project's highest-priority eligible issue. This prevents one large backlog from monopolizing the laptop. A globally strict priority order or explicit project weights would be an alternative user-selected policy; do not claim both strict global priority and fairness simultaneously. A blocked or paused project must not prevent other projects from progressing.

Example: a high-priority Player issue runs through Codex, while a ready Tasks issue runs through Claude Code if global capacity allows. Another Player coding issue waits for the repository slot. Once the first Player result reaches review, unrelated Player work can proceed, while dependent tasks wait for accepted prerequisite changes in their execution base. Human acceptance and merge/integration are separate: Done means accepted work, while integrating a branch requires its own explicit operation/policy.

Install the agent-facing integration once per host. Task operations should carry a stable project ID and issue ID; natural-language creation should echo the selected project. The web app and plugins use the same local service, records, and state-transition rules. If the service is unavailable, report that clearly; do not silently invent a second local queue. Explicit invocation of a future start operation can be supported, but adding a plugin alone should not enroll repositories or launch their tasks.

### Startup under the selected independent architecture

Start the LLMRelay service once for the selected data directory. It owns the local browser connection, ledger, dispatcher, and supervised CLI sessions. It resolves installed provider tools and the selected app workflow policy and role configuration during preflight. CLI/PTY processes are launched only for authorized work and recorded under the appropriate attempt. There is no Jinn lifecycle, endpoint, credential, or database to configure.

The session-restoration contract above owns restart behavior. Planned restarts checkpoint/quiesce, complete pending saves, and preserve native resume bindings. A hard crash can leave unknown descendants; startup reserves their capacity and reconciles them before replacements. Browser closure only detaches views. Surviving PTY ownership across service death is not assumed; native resumption recovers ended sessions where supported.

## Visual comparison and proposed interaction

The conversation comparison uses Jinn's actual published task-detail screenshot beside a proposed LLMRelay issue detail, followed by an interactive proposed board. The Jinn image is a task-detail reference, not proof of a Jira-style board or of the proposed automation. [Screenshot source at the reviewed revision](https://github.com/hristo2612/jinn/blob/62f026aa6cb740c807ac74c350a356538ba6eea8/assets/todos.png).

Jinn's visible framing emphasizes company context, employees, Todos, workflows, and chat. The proposed LLMRelay framing emphasizes repositories/projects, priority, current execution, evidence, and the user's review. The sample board includes a project picker and Ready, In progress, Validation, Awaiting review, and Done columns. Stepping through the simulation moves an issue through execution and validation, then stops for Request changes or Accept result. A second agent can take the next issue after the first reaches review. Request changes queues rework if the repository slot is occupied. Acceptance never implies merge.

The sample project names, paths, issue IDs, and validation outcomes are illustrative. Project switching preserves each sample project's run and archive state in memory; Replay workflow explicitly resets the current simulated run. Sample history records allow archive/restore exploration before completing a new run. The initial five-column board now hides Done by default through Hide completed. Other sidebar destinations indicate proposed screens, not implemented navigation. Board density and sidebar visibility are exploratory presentation options. The fragment is conversation content, not a running app or implementation prototype; the durable product decisions are captured here so CLI continuation does not depend on viewing it.

### Preview correction

On the user's follow-up, a local listener check found no service on port 4317. No LLMRelay server had been implemented or started. Consequently, opening `http://127.0.0.1:4317/` could not display the concept. The in-conversation comparison is independent of that hypothetical address. Its board now also has initial static content before its interaction script runs. Do not describe the localhost page as a working application preview.

The updated simulation includes Rich activity, Console output, and Work summary views; an approved-plan reference; Send guidance and Pause task controls; and a Request changes form. Tasks and History & archive demonstrate Hide completed, archive, and restore without reopening. All activity, acknowledgments, revisions, and role results in that simulation are sample data. It does not connect to any agent, execute console commands, write review feedback to an issue service, or save form inputs across reloads. Other illustrative sidebar destinations are still not product navigation.

## Live execution visibility and TRIP Explorer integration

This is a core user requirement: the user has previously caught architecture drift by watching agents work and wants that same visibility in LLMRelay. A board status and a final summary are insufficient. Each issue needs an execution page that can be opened while work is running and revisited after the run ends.

### What exists in the inspected local workflow

Historical integration reference: the global installation is `/Users/murali/.codex/skills/trip-explorer-workflow`. Its launch mechanics and fixed provider assignments are superseded for the product by the selected app-owned workflow and configurable roles. Its entry skill identifies it as a customized mirror of JellyScope's workflow, with separate project configuration and portable fallback. The upstream source repository also exists at `/Users/murali/Private/GitHub/trip-explorer-workflow` and reports version 0.9.0; do not assume the global customized mirror and that upstream package are identical. Version the workflow rules and resolve effective project instructions explicitly for each run; do not invoke the global installation as a competing dispatcher. This follow-up reviewed the installed mirror and its runner; it did not launch the workflow or change either installation.

The mirrored workflow makes the manager responsible for user interaction and completion. Its optional cmux view provides a manager pane and passive role consoles. The public output is kept in the provider's ordinary console mode, without substituting summaries or switching those consoles to `--json`. The workflow ledger and result/receipt evidence remain authoritative even when cmux is unavailable. [Installed entry skill](/Users/murali/.codex/skills/trip-explorer-workflow/SKILL.md), [console contract](/Users/murali/.codex/skills/trip-explorer-workflow/references/workflow.md:725).

Source inspection identified a concrete capture distinction. The Codex branch invokes `codex exec` with inherited console output and `--output-last-message` for its result file. That file is the final message, not the complete live transcript. The Claude branch uses print mode, combines standard error into standard output, and mirrors each emitted line to the console and result file. That preserves whatever the provider emits in that mode, but does not prove rich tool-by-tool streaming for every provider. The completion receipt records role/provider/model/effort, timestamps, exit code, and the result pointer; it is not a live event stream. [Runner source](/Users/murali/.codex/skills/trip-explorer-workflow/scripts/cmux_role_runner.py:155), [Codex launch and receipt](/Users/murali/.codex/skills/trip-explorer-workflow/scripts/cmux_role_runner.py:257).

### Proposed execution page

| View | Content and purpose |
| --- | --- |
| Rich activity | Provider-emitted messages rendered as readable text/Markdown, tool calls and results, commands and their output, explicit phase transitions, questions, reviewer findings, and manager decisions |
| Console output | Faithful public console stream from the same role process, retaining useful formatting and timestamps, with search, copy, and follow-latest controls |
| Work summary | Explanation of changes, bounded changed-file metadata, and repository/worktree/branch/revision references for external inspection; no embedded diff renderer |
| Plan and constraints | The approved plan revision, acceptance criteria, allowed ownership/scope, selected workflow, and current role/attempt identity |
| Review | Result/artifact revision, verification evidence, outstanding findings, external review references, acceptance, and a form for requested changes with optional plain file/line context |

Expose the manager and each worker/reviewer as selectable streams. Every event carries project, issue, workflow context, role, role generation, attempt, and source identities; interleaving must not make two agents look like one. Show actual provider/model/effort when recorded, and an explicit unknown when not available. Do not hard-code the current mirror's model pins as a new LLMRelay policy. A later engine/model change remains visible and must obey the configured routing contract.

Rich output means visible agent messages, explanations, plans, tool activity, and public provider output. It does not promise access to private internal reasoning or fill absent output with invented explanations. Label unavailable provider capabilities directly. An activity summary may supplement the original stream but must not replace it. The user's need to inspect concrete actions is the reason to keep both views.

Preserve scroll position when the user reads older output, show an unread-event count, and offer an explicit Follow latest toggle. A browser reconnect should replay available recorded events using epoch/sequence IDs and deduplicate displayed events; identify any capture gaps after service loss. A quiet agent, a disconnected viewer, and a blocked run must have different indicators; elapsed silence alone must not claim an architecture problem or a failed task. Console capture gaps, truncation, and incomplete history must be visible.

### Integration boundary and capture plan

LLMRelay claims an issue, creates one workflow context, and starts its configured manager through its own CLI/PTY supervisor. The app-owned workflow engine is the sole owner of role dispatch and enforces the versioned TRIP-derived gates, counters, and configuration revisions. The manager requests transitions and submits engineering assessments through the local task command; roles cannot launch canonical peers directly. All canonical role sessions are service-owned and observed. A child's success does not finish the issue, and human acceptance remains separate from manager verification.

For the app-owned CLI adapters, capture the same launched process's terminal/output stream, with live output and transcript storage. cmux is not required; avoid duplicate transcript mirrors by default. Keep ordinary provider output intact and store machine-readable workflow events separately. Do not start a second agent just to display its console, repeatedly scrape cmux as the only history store, or claim that tailing `--output-last-message` provides a live transcript. Full terminal rendering may require a PTY; separate stdout/stderr identity is possible only when the transport preserves it. Never invent that distinction after streams have been merged.

Use supported CLI hooks and manager workflow events for structured activity, with ordinary PTY output as the faithful terminal source. Task terminal rendering retains its existing CLI path. The separate conversation runtime uses the approved local app-server exception below; provider SDK integration remains excluded. If native events are unavailable, show the CLI output and explicit capability limits; richer rendering cannot be fabricated by launching a second agent or polling source while a writer is active.

Console and rich event delivery remain observation channels. Store durable run ownership and completion evidence independently so closing a viewer or losing a connection cannot spawn duplicate work or mark it complete. Escape/sanitize rendered output, handle terminal control sequences safely, and apply documented secret redaction to transcripts and exported logs. Keep ordinary visible content faithful while marking redactions and capture limitations. Redaction cannot be advertised as perfect secret detection.

### Catching and correcting architecture drift

Keep the approved plan and constraints alongside the output. A reviewer should be able to compare a proposed new abstraction, dependency, or changed module with that plan while the work is underway. File-scope changes and dependency additions can be evidence-based review signals; they are not proof of a bad architecture. A semantic warning must cite the relevant plan and emitted change evidence and remain distinguishable from a verified policy violation.

Do not launch a new code inspector, extra Git polling, or diff commands inside the existing TRIP role console while a writer is active. The current workflow excludes that. Use the existing emitted tool/change events or wait for a permitted paused/quiescent checkpoint before inspecting source. Future automated drift checks are a separate design decision; the initial essential capability is human visibility plus intervention.

Send guidance records a user message against the current attempt and routes it through the manager. Show queued, delivered, acknowledged, or failed states; button submission alone is not delivery. If the transport lacks live steering, explain that guidance is pending for the next supported checkpoint or resume. Do not silently claim the current worker received it. Do not inject free-form prose into a role terminal: an exited agent may have returned control to a shell.

Pause task persists an engine dispatch hold and asks the supervisor to interrupt/quiesce active descendants, while notifying the manager. Show Pause requested until the relevant processes acknowledge the stop, then Paused. A provider without interruption must show that limitation. Preserve work and resume through the recorded context; resuming is not an unconditional new launch. Pausing auto-scroll is only a viewing control and must be visibly different from pausing execution. Pausing the whole project queue is another separate action.

Where TRIP requires approval of a plan before implementation, preserve that gate: the issue enters Needs input until approval exists for the relevant plan revision. Earlier authorization to run the service or create a Ready issue must not silently waive the chosen workflow's gates. A future user-approved unattended policy could define the permitted scope, but it has not been selected here. After all TRIP checks and its manager gate pass, LLMRelay still waits for the user's final acceptance, as requested in this conversation.

## Request changes: feedback and rework contract

The first board concept only moved an issue back to Ready when Request changes was clicked. That was a missing interaction, identified by the user. The updated concept opens a form first.

1. **Open form:** Keep the issue Awaiting review and display the exact attempt and result revision being reviewed. Provide a required free-text change description. Support optional references to acceptance criteria, an external review URL, or a plain file/line reference. An embedded diff-comment editor is excluded from the first version.
2. **Draft or cancel:** Typing does not change issue state. Cancel closes the form without submitting feedback, launching an agent, or invalidating the existing review. Preserve drafts per review target in the eventual product; the sample only holds local in-memory form values.
3. **Submit:** Reject blank feedback. Save a review decision, its author/time, target revision, requested changes, and attached comments. Guard against a stale revision and duplicate submission. If saving fails, retain the text and keep the existing state; do not claim rework was queued.
4. **Queue rework:** Atomically associate the saved review with rework for the same issue. Keep the previous result and evidence immutable. The next attempt receives the original issue/acceptance criteria, the reviewed plan and result, and the complete requested changes with attachments/comments. Create a new linked attempt and workflow context based on the exact reviewed result, preserving its changes. A reviewed result may contain uncommitted work, so the workspace layer must capture a recoverable result snapshot and verify the rework base; it cannot assume HEAD alone contains the reviewed code or create a commit implicitly. The new attempt gets a separate workspace/branch populated from that result snapshot. Never restart from an unrelated clean base.
5. **Honor dispatch policy:** The issue returns to Ready with a Changes requested indication until its repository slot and workflow gates permit execution. Do not interrupt another issue automatically. Default rework preserves the issue's priority and follows its queue policy. A correction materially changing the architecture/scope triggers the selected TRIP plan-review/approval rules instead of bypassing them.
6. **Return for review:** The agent addresses each requested change, validates the affected behavior, and reports addressed, unresolved, or disputed feedback. Preserve earlier findings rather than erasing them. After the relevant independent reviews and manager gate, create a new handoff tied to the new result revision. User acceptance remains required; none of these actions implicitly merges a branch.

### Review budget and approval lineage for rework

**Selected:** a submitted human Request changes after Awaiting review creates a new linked context with a fresh bounded plan/code/final-review budget. Preserve the previous context's counters, findings, approvals, result snapshot, and feedback immutably; this is a new user-requested attempt, not a reset of the old context. Automatic repair, process restart, role replacement, and mid-task settings changes remain in the current context and cannot refresh its budget. Duplicate submission creates no second context.

Carry forward a prior plan approval only through an explicit choice in the Request changes form, storing its recorded reference after checking that plan revision, acceptance criteria, authorized scope, and execution policy still apply. A material scope/architecture change requires a new plan review and human approval before affected implementation. The new context must review and verify its new result; old code/final-review evidence is history, not proof for changed code. The manager reports how each requested change was addressed and the app enforces the required gates before returning to human review. Rework inherits task priority and latest task-specific role configuration without pulling in changed global defaults.

Example feedback: “Keep focus state in the existing coordinator. Remove the new global store and verify focus after dismissing search.” The reviewer can include a file/line reference from their external review tool. The next attempt must receive this exact feedback; a generic “please fix the task” prompt would lose the reason for rework.

Request changes concerns a completed result awaiting review. Send guidance concerns work currently in progress. Both record user intent and acknowledgment, but have different state transitions and recovery behavior. Stable role/context/attempt mapping is required for both.

## Proposed implementation sequence after planning

The approved decisions are app-owned workflow and CLI/PTY hosting, Codex and Claude Code for all five configurable roles, safe boundary/checkpoint switching, concurrency across repositories only, linked human-requested rework contexts, rich dashboard controls, saved-context restoration, and writing whenever needed. The implementation mechanisms below remain proposals. Consolidated implementation and bounded live CLI verification are now requested; the following internal order is not a set of separately released milestones. Layer names describe responsibilities; the implementation specification maps them to the selected stack and exact files.

| Stage | Likely layers | Behavior / invariant | Concrete verification and exit condition |
| --- | --- | --- | --- |
| 1. Resolve CLI and workflow contracts | Codex/Claude adapters, versioned workflow definition, local task command, role/control/restore matrix | Specify CLI modes for the two selected tools and all five roles; define the app-owned transition rules, permissions, budgets, configuration revisions, and manager handoff | Record exact versions, supported input/approval/resume methods, TRIP baseline/adaptations, and ten-cell capability criteria. Select limits, state-machine contracts, and the versioned diagnostic event/correlation and redaction contract. No API/SDK/app-server, cmux dispatcher, or global-hook fallback |
| 2. Session and workflow feasibility | PTY supervisor, local task command, CLI wrappers/hooks, native session bindings, disposable recovery store | Exercise both tools in every core role in a disposable repository, including manager transitions, context retention, and safe replacement | Demonstrate live output, targeted input, all relevant dispatch holds, interruption/descendant reconciliation, native resume, cross-provider handoff, and human-review stop. Correlated operational events and process evidence must explain injected launch, interruption, and missing-result failures. A minimal disposable store may test crash ordering and recovery design; it does not establish production storage durability |
| 3. Task and persistence foundation | Transactional records, application operations, project/task/history UI, role settings | Use the selected Rust/React/SQLite stack and reviewed schema; implement one ledger, immutable invocation settings, versioned edits, durable decisions, and archive semantics | Exercise app/project/task precedence, create/edit/search, Hide completed, archive/restore, restart persistence, and sample import. Run interrupted-write, disk-full, recovery, log-rotation, and unavailable-log-sink checks against the selected production storage stack; do not carry forward feasibility-store results as production assurance |
| 4. Automatic execution and recovery | Scheduler, workspace manager, workflow engine, supervisor | Claim highest-priority eligible work once; enforce across-repository capacity and one coding task per physical repository; reconcile before dispatch | Competing dispatches, blocked high priority, queued edits, repository aliases/worktrees, ignored-policy preflight, claim/launch crashes, paused tasks, and interrupted role/manager switches preserve ownership and gates |
| 5. Rich dashboard and control | Session tree, terminal renderer, input leases, activity/attention, role settings, review/rework | Multiple real panes, granular enforced controls, safe active settings changes, and revision-bound review | Actual clicks cover split/resize/close/reopen, targeted input, notifications, next-role/pause-after-role, settings before/during a run, checkpoint-and-switch, guidance, permission handling, stop/resume, linked rework, restored layouts/context, failure-to-diagnostics navigation, browser failure capture, and local export with explicit inclusions. No gate bypass or embedded diff renderer |
| 6. Local operation and agent-facing tools | Lifecycle CLI, service packaging, shared task operations, optional MCP wrapper | All entry points use the same service, policy, and project identities; documented recovery behavior | Terminal foreground startup, package asset discovery, default/custom data and log paths, unrelated cwd, second-start guard, drain/update/forced-stop, laptop resume, moved-repo relink, session Restore/Resume selected, offline log reading, partial diagnostic export, and ambiguous plugin context verified. No automatic merge or publication |

Use deterministic fakes for claim races, event ordering, process identities/input leases, permission targeting, bounded output handling, and interrupted file writes. Within the approved live feasibility ceiling, use a small pinned-version provider matrix for terminal fidelity, role control, native resume, and recovery behavior that fakes cannot establish. UI flow checks verify behavior independently from build/typecheck/test success. The current standing ceiling is 60 causal tests, 24,000 normally formatted test/support lines, and 100 fresh paid product sessions; the product-session ceiling is now exhausted. Provider cells are bounded manager operations under the standing authorization; retries require concrete fixes. Computer-use tools remain excluded.

The feasibility stage replaces the former Jinn comparison and experiment. Missing CLI controls or native resume are explicit product gaps to resolve through supported CLI adapters or explicit workflow adaptation or a user decision; do not introduce provider APIs or silently remove the required dashboard/restore behavior. Terminal rendering, input supervision, and persistence/recovery now belong in early feasibility, before investment in a polished board.

## Verification required for the eventual product

- Highest-priority eligible issue starts; a higher-priority blocked issue does not starve ready work.
- Two dispatch requests cannot start the same issue twice.
- Priority edits while another issue runs affect the next pickup without discarding current work.
- Both Codex and Claude Code pass the required launch/state/output/control/recovery contract for each of Manager, Plan reviewer, Code implementer, Code reviewer, and Final gate reviewer; record the exact CLI versions and limitations for all ten cells.
- Configure all five roles before starting a session. Show the resolved app/project/task settings, persist the invocation revision, and verify defaults edits do not silently change queued or running snapshots.
- Change a not-yet-started role and an active role through the UI. Only the next eligible invocation adopts the new settings; the active process and unrelated tasks continue unchanged. A retained conversation uses a new invocation boundary with compatible resume or explicit handoff.
- Checkpoint-and-switch an implementer, reviewer, and manager, including Codex-to-Claude and Claude-to-Codex handoffs. Reconcile the old process before replacement, fence stale manager commands, retain valid child results, require a complete replacement-review verdict, and expose requested versus actual model identity truthfully.
- Interrupt or crash during a switch, save a second settings revision, and reject the requested model at launch. Recover the recorded state without overlapping writers, losing settings, retrying uncertain commands, or silently falling back to another provider/model.
- Automatic repair, retry, restart, and role/model/provider changes keep the same context counters. Only an explicit post-review human Request changes creates a new linked context with fresh bounded budgets and preserved prior evidence/history; duplicate feedback submission cannot create another context.
- Rework starts from the exact reviewed changes, including uncommitted content. Carry plan approval only when its scope/revision/policy still applies; changed architecture/scope requires renewed review and approval. Prior-result evidence cannot validate a changed candidate.
- Two different repositories can execute concurrently within global/provider limits. Two registrations, symlink aliases, or worktrees of one physical repository cannot run separate coding tasks simultaneously in v1. A blocked or switching task does not unnecessarily stop unrelated repositories.
- Missing ignored/untracked guidance or custom-agent definitions in a task worktree produces a specific preflight mismatch. Required runtime artifacts are Git-ignored, and no silent global-policy fallback or secret copying repairs the mismatch.
- Missing credentials, rate limits, provider errors, invalid task content, and denied permissions surface as actionable states.
- Killing and restarting the service reconciles outstanding work before retrying it.
- Duplicate/out-of-order events and browser reconnects leave the board consistent with stored state.
- Create → Ready → automatic start → implementation → validation → human review → acceptance is verified through the actual UI actions.
- A failed test, unsatisfied acceptance criterion, or human request for changes prevents final completion.
- A queued issue can be edited/cancelled; a running issue's changed scope is handled explicitly rather than silently rewriting its brief.
- Old task import preserves identifiers, history, findings, and confirmation semantics, and rejects malformed inputs without losing data.
- Start from an unrelated terminal folder, register two repositories, and verify every agent/check process uses the correct per-attempt worktree and explicit project policy.
- A second start cannot create another dispatcher for the same data directory; browser closure, graceful stop, interruption, laptop resume, and restart preserve recoverable state.
- Custom data-directory selection is consistent across the browser, CLI, and plugins. Relinking a moved repository preserves issue history and does not silently change active run paths.
- Project switching preserves other boards and running work; project/global/provider capacity limits and the selected cross-project fairness policy hold.
- Ambiguous project context requires selection; a plugin cannot create or modify an issue in a different project by relying on the browser's last viewed project.
- Live console activity appears before completion for every supported provider/role; final-only output is labeled as a capability limitation. Console text is not substituted with an agent-written summary.
- The same execution has consistent identities across board, role console, rich events, attempt files, and manager receipts. Viewing it never launches another agent.
- Scrolling old output does not jump to the end; reconnect replays available recorded events without duplication and marks capture gaps after a crash, and a missing stream does not imply run failure.
- Guidance shows actual delivery/acknowledgment, interruption propagates to active descendants, and no prose is injected into a role shell after process exit.
- Request changes opens a form; blank submission is rejected; Cancel leaves the review intact; submitting feedback persists it once and includes it in the next attempt.
- Stale-revision feedback and a failed save preserve the draft, avoid unintended rework, and tell the user what needs resolving. Rework retains the reviewed changes and returns for human acceptance.
- The versioned app-owned workflow preserves the selected TRIP-derived plan-approval, role-independence, review-budget, and manager-assessment rules. The global TRIP installation remains unchanged. No live source inspector runs contrary to the workflow's writer rules.
- Completing a task records it in History & archive and hides it from Tasks when Hide completed is enabled. Disabling that filter shows unarchived Done tasks.
- Archive removes a completed task from all active views while preserving its ID, attempts, reviews, evidence, and dependency references. An active task cannot be hidden by archiving.
- Restore preserves completed status and does not schedule execution. Archive/restore retries are idempotent; failed saves leave accurate visibility and retain history.
- Search/filter/pagination in History & archive finds completed tasks across restarts, including archived tasks; reopening, if implemented, is separate from restoration.
- The first-version task/review screens do not load a diff-rendering library or full patch bodies for a hidden Changes view. Work summary remains useful with a large change set through bounded metadata.
- Large/malformed console output or a viewer failure does not crash the task service or alter task status. External review references identify the recorded attempt/revision.

- Provider launch paths use installed CLIs only; dependencies and executable arguments contain no provider API client, agent SDK, or app-server fallback. Task operations use only the local application connection.
- Split, resize, maximize, focus, close, and reopen actual terminal panes; closing a pane leaves execution alive. Restored layout and selected roles match the saved workspace within the declared snapshot window.
- Two browser viewers cannot both acquire an interactive input lease. Exited/replaced processes reject old input; user prose never lands in a shell after the agent exits.
- Pause now, Pause after current role, Run next role, role interrupt/retry, and permission allow/deny each target the correct manager/role and preserve mandatory reviews, recorded effective role settings, and bounded attempts. Unsupported controls are explicit.
- Planned restart restores all session views and natively resumes eligible prior conversations with their exact task/worktree/role identities. Missing session history is reported; checkpoint continuation is never silently substituted for native restoration.
- Crash with a surviving child does not launch another writer. Reboot recovery uses native history; paused, waiting, review-ready, and completed work stays stopped. Auto-resume respects saved policy, repository capacity, and pending approvals.
- Kill the service during persistence: saved user/task/ownership records recover according to the chosen storage contract, missing output is marked, replay does not reuse event IDs, and stale UI cursors cannot cause duplicate work.
- Inject disk-full/storage errors and malformed/large output: output handling remains bounded, save status is truthful, critical decisions are not falsely acknowledged, required evidence gates stay closed, and capture gaps are visible.

Diagnostics acceptance scenarios:

- For each injected failure, use only the displayed incident ID and collected diagnostic evidence to reconstruct the operation, relevant preceding milestones, affected task/attempt/role, configuration and executable versions, observed cause or unknown state, and next recovery action. A bare error message without this context is insufficient.
- Inject invalid configuration, an occupied port, missing CLI executable, failed CLI authentication, process exit without a verdict, a timeout, and a malformed reviewer report. Normal INFO/WARN/ERROR output provides useful evidence without requiring a rerun in debug mode; early startup failures remain visible on stderr.
- Follow a failed browser save, stale command, guidance delivery, and role switch across UI/task-CLI operation IDs, service events, supervisor results, and task evidence. Duplicate/reordered delivery does not create conflicting authoritative outcomes. Budget exhaustion and a human extension show the prior allowance, consumed rounds, explicit grant, and new allowance.
- Force termination during a write or role switch; restart with a surviving child or missing native history. Diagnostics distinguish last-known from observed state, identify an unclean exit or capture gap, and explain why ownership stayed reserved or resumption was blocked. They do not claim an unavailable crash stack or infer the cause from the last message.
- Simulate a browser exception, terminal-renderer failure, and a disconnected service. The UI remains actionable where possible, includes its build and operation IDs, bounds offline diagnostic capture, offers local export, and forwards retained events once after reconnection without recording raw input or page contents.
- Exercise default/custom data paths and startup from an unrelated cwd. The printed paths, Diagnostics view, offline CLI reader, and export all target the same instance. Check foreground logs and safe shutdown behavior in the terminal-distributed package.
- Test operational-log size/age limits, high-volume repetitive output, temporary debug expiry, permission-denied and disk-full sinks, and an export failing partway through. Report dropped/truncated/missing data and partial exports; logging failure cannot recurse or exhaust memory. Required state/evidence failures block the appropriate gate, while ordinary log rotation preserves task history and required evidence.
- Seed credentials, authorization headers, environment values, prompt/source content, sensitive paths, and control characters into error and diagnostic inputs. Verify the operational allowlist/redaction and exported path aliases; raw transcript/native-history/database/repository files stay out of default exports, and optional excerpts require an explicit selection. No diagnostic upload or provider invocation occurs as a side effect of inspection/export.

Request-flow verification and build/typecheck/test verification must be reported separately. Passing a build is one part of the eventual completion evidence.

## Historical research: similar open-source projects

These are source/documentation comparisons from the initial exploration, not hands-on product evaluations or current dependency recommendations. “Not established” means the inspected sources did not demonstrate the requested behavior; it does not mean the project cannot support it.

| Project | Relevant overlap | Implication for LLMRelay |
| --- | --- | --- |
| [Jinn](https://github.com/hristo2612/jinn) — MIT | Local daemon and web dashboard; multiple agent CLIs; durable Todos; employee roles; workflows and review mechanisms. | Previously evaluated for runtime reuse; excluded by the independent architecture decision. |
| [Kangentic](https://github.com/Kangentic/kangentic) — AGPL-3.0 | Local desktop Kanban, multiple agents, configurable workflow columns, worktrees, status display, and agent-to-board MCP tools. | Close UX reference. A deterministic priority-based queue and browser-based deployment were not established by the inspected README. |
| [Emdash](https://github.com/generalaction/emdash) — Apache-2.0 | Multiple agent CLIs, isolated Git worktrees, external issue imports, diff review, and local/remote work. | Useful reference for the implementation/review experience. It presents itself as a desktop development environment. |
| [Vibe Kanban](https://github.com/BloopAI/vibe-kanban) — Apache-2.0 | Issue planning, multiple agents, isolated workspaces, diff comments, previews, and PR workflow. | Valuable UI/reference code. Its maintainers announced a transition to community maintenance and a fully local direction; account for that when choosing a dependency. |
| [Symphony](https://github.com/openai/symphony) — Apache-2.0 | Continuously reads an issue tracker and dispatches isolated agent runs; its specification covers concurrency, retries, and reconciliation. | Strong scheduling reference. A rich web issue tracker is explicitly outside the specification's scope. |

Vibe Kanban's status comes from its maintainer's [April 10, 2026 announcement](https://www.vibekanban.com/blog/shutdown). Symphony's scope comes from its [service specification](https://github.com/openai/symphony/blob/main/SPEC.md). Do not install several of these systems together simply to obtain individual features; each can introduce its own task and execution ownership.

## Historical research: Jinn fit and complexity

This section preserves the original source review. Its integration proposals are superseded; no Jinn compatibility exercise is required by the active plan.

The focused source review used commit [`62f026aa6cb740c807ac74c350a356538ba6eea8`](https://github.com/hristo2612/jinn/tree/62f026aa6cb740c807ac74c350a356538ba6eea8). The CLI package at this revision identifies itself as 0.33.3. This is a pinned source observation, not confirmation of an installed or published version.

Jinn could save substantial work: it already supplies agent execution, state persistence, a dashboard, workflow machinery, and task claims. Its claims implementation uses expiring ownership records and renewals to coordinate execution. That is valuable existing machinery to evaluate before designing another implementation. [Task claims source](https://github.com/hristo2612/jinn/blob/62f026aa6cb740c807ac74c350a356538ba6eea8/packages/jinn/src/work-items/claims.ts).

The complexity comes from its wider responsibilities: organization roles, chat/session management, multiple engine protocols, workflow graphs, connectors, migrations, and application extensions. Source development uses a pnpm/Turbo workspace with native dependencies such as SQLite bindings and terminal handling. The published CLI manifest requires Node 22 or later, while the repository development manifest specifies Node 24. Using a packaged Jinn installation is materially different from maintaining a fork of this workspace. [CLI package](https://github.com/hristo2612/jinn/blob/62f026aa6cb740c807ac74c350a356538ba6eea8/packages/jinn/package.json), [repository package](https://github.com/hristo2612/jinn/blob/62f026aa6cb740c807ac74c350a356538ba6eea8/package.json).

### What its extension system provides

A Jinn plugin can add dashboard pages and navigation, serve backend routes, keep plugin data, and run a supervised background watcher. This makes an LLMRelay extension feasible in principle. It is Jinn's own extension format; a Codex plugin is a separate package targeting a different host. Jinn documents that extensions run with the application's authority. [Jinn plugin documentation](https://github.com/hristo2612/jinn/blob/62f026aa6cb740c807ac74c350a356538ba6eea8/docs/plugins.md).

Its curated task interface exposes list, create, and comment, while the curated session interface exposes spawn with prompt, employee, engine, and model. Those interfaces do not expose the complete task-update, explicit working-directory, interrupt, and resume contract LLMRelay needs. Other gateway routes or an upstream extension may cover the gaps; that is not yet verified. Avoid reaching into Jinn's database or private modules to make the first prototype appear integrated. [Task interface](https://github.com/hristo2612/jinn/blob/62f026aa6cb740c807ac74c350a356538ba6eea8/packages/jinn/src/plugins/host/todos.ts), [session interface](https://github.com/hristo2612/jinn/blob/62f026aa6cb740c807ac74c350a356538ba6eea8/packages/jinn/src/plugins/host/sessions.ts).

### Execution and completion concerns to resolve

The inspected Codex runner includes `--dangerously-bypass-approvals-and-sandbox` in both fresh and resumed runs. A final human-review column does not restrict actions performed during implementation. Before using this path on working repositories, the chosen integration must demonstrate the intended execution restrictions and the review stop. [Codex runner, lines 422–447](https://github.com/hristo2612/jinn/blob/62f026aa6cb740c807ac74c350a356538ba6eea8/packages/jinn/src/engines/codex.ts#L422-L447).

Jinn supports verification policies and reviewer roles, but that is not yet proof that the human user is the mandatory final reviewer for every LLMRelay run. [Verification-policy source](https://github.com/hristo2612/jinn/blob/62f026aa6cb740c807ac74c350a356538ba6eea8/packages/jinn/src/work-items/verify-policy.ts).

Strict priority draining also remains unverified. Having a priority field, a dispatch action, and workflow triggers does not establish selection of the highest-priority eligible issue. The inspected general task-list query uses manual rank and update order. [Task-list source](https://github.com/hristo2612/jinn/blob/62f026aa6cb740c807ac74c350a356538ba6eea8/packages/jinn/src/work-items/store.ts#L620-L637).

Issue reports should be checked against the chosen revision. For example, issue #132 reports false-success cron logging, but the inspected current runner contains a settled-session failure check addressing that report's central case. It would be inaccurate to list the report as a confirmed current defect without testing. Missing session evidence still needs explicit handling in our integration. [Issue report](https://github.com/hristo2612/jinn/issues/132), [current runner](https://github.com/hristo2612/jinn/blob/62f026aa6cb740c807ac74c350a356538ba6eea8/packages/jinn/src/cron/runner.ts#L200-L242).

## Earlier planning boundary and evidence

Completed in the original exploration: located the previous implementation; traced its board projection; compared five open-source projects; inspected pinned Jinn sources and the installed TRIP console contract; recorded product scope, scheduling, lifecycle, workspace routing, visibility, intervention, review/rework, archive behavior, visual concept, and verification scenarios. Historical source/runtime limitations remain attached to those findings.

Completed in the independent-architecture refinement: recorded ownership by LLMRelay; removed Jinn from active startup, persistence, execution, and stages; established module boundaries, execution capability gates, durable state invariants, and staged verification.

Completed in the latest refinement: recorded app-owned workflow and CLI/PTY hosting, both selected tools for all five roles, app/project/task configuration precedence, immutable invocation revisions, next-invocation and checkpoint-and-switch behavior, generation fencing, structured cross-provider handoffs, and service-enforced granular controls. Concurrency is across repositories only. Human Request changes starts a linked workflow context with a fresh bounded budget and explicit approval lineage; ordinary repair/retry/restart/switch preserves the current counters. Worktree policy preflight and production-storage verification stages are explicit. No timed-flush or write-reduction requirement remains.

Independent review evidence: the first Fable-medium report and assessment are retained in `.local/reviews/fable-medium-plan-20260912/`; the completed second report, assessment, request metadata, and frozen snapshot are in `.local/reviews/fable-medium-plan-20260912-r2/`. Those reviews assessed their recorded snapshots. The current plan has subsequently gained terminal-startup and diagnostic requirements and must not be represented as matching the second reviewed hash. No further reviewer run was requested for this logging refinement. Review artifacts establish review activity, not runtime capability.

Completed in the diagnostics refinement: made correlated lifecycle/error logging an initial requirement, specified local destinations and foreground/offline access, covered failure domains and crash/unknown-state evidence, defined verbosity/rotation defaults and degraded-sink behavior, added redacted local diagnostic export, and made failure reconstruction an explicit implementation acceptance gate. Recorded the selected terminal-started local browser packaging; data-root and exact runtime/package choices retain their stated proposal status. No application logging or CLI command is implemented by this document update.

Request verification for this refinement: the selected ownership, all-role configuration and safe changes, across-repository parallel execution, and linked rework decisions are represented in the architecture, dashboard contract, stages, and eventual verification scenarios. CLI-only execution, normal write-as-needed persistence, rich controls, context restoration, priority pickup, multi-project routing, human acceptance, archive/restore, and no embedded diff viewer remain intact. Unsettled implementation choices are listed separately from these selected behaviors.

## Earlier implementation boundary

The product was renamed from AgenticJira to **LLMRelay** on September 15, 2026. The primary executable and package are `llmrelay`; the legacy `agenticjira` executable remains included. The existing default data directory, database/log names, browser-storage keys, environment variables, socket and hook identifiers, and persisted security identities remain unchanged for compatibility. No data move or reset is part of this rename. Historical pre-r56 receipts below remain bound to their named candidates and are not fresh native proof for later executable or hook changes; the current r56 identity and evidence are stated separately.

The authoritative r56 disposable validation-task candidate is `e068db36af05c2450df96426b566babdf9d00b5afdb3e649efe550e3c1da4c7d`. The current binary SHA-256 is `d3a44fe72bc3f50765d9da122a65dfb43c8255443f4629fe8cd5049d5b699817`; the pre-documentation-refresh package archive SHA-256 was `0f814c607da81ce85ca80d4dec20643dbf57b92db99a487a6226e82875d742de`, and the archived binary matches. The canonical package passed all 46 automated cases, and the independently reviewed 26-input r56 surface remained stable. The authorized disposable task `AJ-EB9651E3` completed the native Manager, plan-review, implementation, code-review, selected-check, conformance, fresh-final, handoff, and separate human-acceptance chain. All five native roles exited with positive process-group quiescence. That disposable human acceptance is validation-gate evidence only; it is not user acceptance, publication, release, or a product-completion claim.

The form, contrast, sidebar, and connection-status UI repairs are integrated in source and DOM coverage. Actual Firefox rendering and automatic default-browser behavior remain visually unobserved because no computer-use verification was authorized. Customized adoption and interrupted-install behavior have source and contract evidence only, not native end-to-end installation evidence. The bounded final Explorer traceability pass and fresh engineering Fable/medium final verification are complete; the latter returned APPROVED with no blocking findings. All native hosts are stopped, and the 124-file product source surface was frozen before this authorized documentation-metadata edit. The resulting docs-only package payload, archive, and manifest refresh is manager-owned; it does not change the product binary or require rerunning the unchanged Rust/DOM matrix.

Historical earlier-candidate receipt, not current r56 status: the workspace contains the Rust service, transactional state and migrations, local authority channels, PTY supervisor and transcript capture, Codex/Claude adapters, scheduler/worktrees, versioned workflow and prompts, review/rework/recovery/check/export/import operations, React dashboard, causal suites, runtime driver, and packaging scripts. Frozen 96-source candidate `6c354336bd9ce471f7d39f40bf16135b41d725b81165559b453e5b1116891f86` passed independent Sol/xhigh code review. Its aggregate passed all 27 cases—six Rust unit, seventeen contract, one runtime authorization, and three dashboard DOM cases—across 10,778 formatted support lines, together with typecheck, formatting, locked Cargo check, frontend build, release build, current startup/embedded-asset checks, and the recorded local package run. Final Explorer traceability found no new implementation gap, and the independent Fable/medium final review reported no material implementation defect for its frozen inputs. These are bounded engineering results for that exact earlier candidate, not a whole-product or human-acceptance claim; browser rendering was not observed.

Historical capability receipt: the local-MCP and native-approval-ownership revisions required fresh exact Codex evidence rather than rebasing historical rows. Current-policy L01, L04, L05, L07, and L09 were recorded as `Supported` for their exact local validation tuples, covering the then-current Codex 0.154.0 role identities; historical rows remain visible but do not authorize a revised policy. The manager compared all five Claude keys and hook bytes and confirmed they remained identical, while the ordinary workflow also produced a real Claude code-review approval. Proofs remain bound to the exact instance, executable, role, model, effort, effective policy, and native evidence. Native approval reuse can avoid the Approval inbox, only `PermissionRequest` callbacks the CLI actually emits can enter it, and dashboard revocation owns only app-created rules. The L05 positive reusable-rule action ran inside the verified worktree, while attempted outside-worktree effects remained denied by the native sandbox despite app approval; response delivery alone is not proof that a command ran.

Historical disposable-workflow receipt: task `AJ-341A28B2` reached `Done` at version 50 after an actual plan rejection, revision, second independent approval, and separate human plan approval; typed manager and implementer/reviewer replacements; ordinary then-current-`Supported` Codex Stage 2 implementation; real Claude code approval; the configured fixture-acceptance check; real Codex final approval; exact manager handoff; an immutable accepted snapshot; and separate human acceptance. All nine associated process groups were quiescent afterward. The earlier independent L10 task `AJ-5B9EBC3F` remains separate evidence of its own completed path and five quiescent process groups. Neither task transfers capability proof to another instance or configuration, proves that every native action reaches the inbox, or establishes universal provider behavior.

Historical M01 receipt: M01 observed normal simultaneous Codex and Claude managers on physically independent repositories, with paused queues, stepwise claim/admission, and same-repository exclusion. It did not prove that explicit **Run next** ordering is automatic priority or fairness, and it did not exercise parallel writers. The earlier real rework materialization preserved the exact candidate bytes and modes. After the host restarted from the release build with SHA-256 `f24adaf2eefc2153d097d33c7cacf0235a81dbd94013861d0bff05b6ca06256a`, replaying the unchanged public rework operation returned its successful existing receipt. This idempotent replay was not a fresh concurrency-race replay; the existing focused T09 case covers concurrent materialization. A normal live Claude manager then used the documented direct command with an operation ID, outcome, and evidence array, but first supplied object-valued `metadata.plan`; the app rejected that report, the manager self-corrected `metadata.plan` to a non-empty string, and the second report succeeded without a human-supplied report. Its provider processes were quiescent afterward, so this is corrected-host native evidence but not an error-free first-attempt result. The shared role-result contract now states the existing validator's required metadata string types. The existing focused MB10 case already parses a string plan and validates authority; no mirrored test is needed for this text-only clarification.

The lockfile and third-party notices have been reconciled to the approved TOML dependency. For the earlier recorded candidate and frozen inputs, independent code-review convergence, aggregate verification, package verification, fresh bounded current-policy Codex evidence, final Explorer traceability, and independent Fable/medium review all completed. The malformed Claude report, failed setup attempts, and live-descendant recovery hold remain preserved as bounded historical observations rather than an error-free workflow claim. The authoritative r56 evidence above supersedes those older verification counts without erasing them. Neither evidence set declares v1 a universally verified whole product. Customized adoption and interrupted-install paths retain only source and contract evidence; the exact installed/authenticated CLI sequence remains required where documented, and instance-specific `Supported` rows are not a bootstrap substitute or transferable proof. Browser rendering remains unobserved because computer use is excluded. No user legacy data was imported, no provider API/SDK/app-server fallback or computer-use tooling was introduced, and no product commit, permanent installation, or remote publication has occurred. Human bootstrap/browser credentials remain process memory in the current server; the bounded read-only native classification adds no app credential store. The ignored runtime context and acceptance-status index retain the exact current receipts and historical failures.

## Approved conversation runtime exception

The agent-workspace Stage 1 plan permits a separate local stdio adapter for exact `codex-cli 0.167.0`, using its versioned structured conversation protocol. This supersedes earlier blanket app-server exclusions only for this adapter. Existing Codex and Claude terminal adapters, qualification predicates and task workflows remain separate. Provider authentication stays with the installed CLI; no direct cloud API client or app credential store is introduced.

The foundation provides immutable conversation profiles, project-specific probe/activation admission, typed authenticated HTTP operations, owned processes, durable operation/event history and conservative recovery. Conversation identity does not borrow a task role or its admission proof. Ordinary launch remains unavailable while the separate conversation release manifest is unqualified. Compilation and source review cannot promote that manifest.

Conversation UI and promotion to tasks, workflow/provider comparisons and project knowledge with explicit provenance belong to the next slice. Bounded schedules follow separately. A full editor, general workflow builder and broad computer automation remain excluded. See SECURITY.md and OPERATIONS.md under docs for enforcement and recovery contracts.

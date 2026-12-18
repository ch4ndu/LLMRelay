# Tasks, agents, and verification

[Back to README](../README.md)

## Choose a workflow

On your Mac, select a project and choose **New ticket**. Use **Finish later**
to keep incomplete edits on this Mac. Open **Inbox → Private · On this Mac**
and choose your project to resume a draft. **Save to project** saves a ticket
without starting work. **Queue ticket** makes it eligible to start. If automatic
start is on, the service can pick it up immediately and use your account quota.

Open a ticket from **Board**. A run is one attempt to complete it. A session
connects one agent to that run. Open a waiting request from **Inbox** to reach
the matching session. Use **Browse → Decisions** to review work and **History**
to inspect earlier activity. Approving a plan,
authorizing implementation and accepting the result are separate decisions.
**Conversations** can supply a source-linked draft. **Automation** manages
knowledge, recipes and schedules. Use **Diagnostics** to inspect recovery
options. For lost responses, see [request recovery](OPERATIONS.md#background-service-and-menu-bar).

In **History → Usage and comparisons**, the dates include the entire first
and last day in the time zone shown. Totals cover all tickets in the selected
project. A ticket filter narrows the visible matches on each page of search
or evidence. Check additional pages if needed.

**Automation** shows the next two scheduled times in your local zone.
Daily schedules repeat every 24 hours and weekly schedules every seven days.
The local hour can change when daylight saving time begins or ends.

The detailed dashboard instructions below also apply to the service behind the Mac app.
Control names and page locations can differ.

| Workflow | What you do | What the app adds |
| --- | --- | --- |
| Single agent | Describe a task, select one agent, review its result. | A working copy, saved progress, optional checks and a final acceptance step. |
| TRIP | Describe a task, approve its plan and implementation, then review the final result. | A Manager and separate planning, implementation and review roles. |

For a first small task, start with [Single agent](#single-agent-workflow).
For the full planning and review process, use [TRIP](#required-trip-workflow).
A project can offer both. Neither workflow requires you to use both providers.
The unqualified **Repository research** and **Build and review** Single agent presets
are retired. Their historical records remain readable. This does not remove the
Explorer or reviewer roles in the separate TRIP workflow.

**Ready** means queued. **Your review** means the app is waiting for your decision.
**Done** means you accepted the result; it does not mean the changes were merged
or released. See the [README walkthrough](../README.md#create-a-useful-first-task)
for a first task. The sections below include detailed behavior for troubleshooting.

## Provider-independent TRIP roles

Manager, Explorer, Plan Reviewer, Implementer, Code Reviewer and Final Verifier
can each use Codex, Claude, or Antigravity. Antigravity 1.5.25, 1.5.30, 1.5.31, 1.5.32 or 1.6.0 on macOS
requires a published functional check for each selected role in the project’s
isolated worktree configuration. Each role
keeps its own session and review authority; using one provider does not merge
roles or remove the fresh Final Verifier, selected checks or final acceptance.
No fallback to a different provider is implied by failure or unavailable capacity.
The exact selected profiles require current qualification and explicit activation.
See [functional qualification](PROJECT_SETUP.md#capability-checks-and-setup-recovery)
and its [security boundary](SECURITY.md#functional-qualification-and-local-authority).

## Required TRIP workflow

**Needs your attention** groups what is waiting for you: approvals, decisions,
manual actions, setup problems, work that cannot continue yet, and results
ready for your review. Each entry names the task and, where one is involved,
the affected role, explains the reason in plain words, and has one button that
opens the exact place to act (for example **Review plan**, **Review request**,
**Answer question**, **Open agent output** or **Resolve issue**). These entries
are derived from service-owned state, not terminal output. An explanation shared
by several entries is shown once while distinct permission requests and
recovery records remain separate. Entries that open the same exact place for
the same action are shown as one item, with the others listed under it and
their own reasons kept; entries without a current destination are never merged.
Setup and instance restore holds remain
visible alongside task work, including unresolved records of a replaced
attempt. Automatic waits such as a full queue or a busy agent slot are shown on
the task rather than here. Navigation does not approve or resume anything; use
the action in the opened panel.

Task details and Needs your attention show backend-owned decision explanations:
the reason work cannot progress, the responsible owner, prerequisite evidence,
and the current control policy. Missing, stale and unobserved evidence remain
distinct. An explanation is a snapshot; every action rechecks its exact binding
and current authority before changing work. The dashboard's restart preview is
an explicit read, separate from normal state refresh. See
[restoration and recovery](OPERATIONS.md#stop-and-recover) for batch limits,
capacity delays and exact recovery-record selection.

LLMRelay bundles TRIP Explorer 0.15.3 from the local source commit
`01f14352da164d508a10432fbacfd18a49b76a3f`. The source manifest pins the
templates and optional helpers by content. A separate LLMRelay overlay
controls role launch, context, build ownership, reviews and approval gates.
Standalone workflow tools have no authority to launch or approve managed tasks.

The app binds each activated team to the bundled workflow, source and overlay.
It stores that configuration in the service database and verifies the binding
again at launch. The global skill used from the CLI can change independently.
A project-local installation is informational. Team setup reads approved
project guidance and leaves standalone files alone. Older file-based
activations and attempt history keep their original identities.

Registering a Git repository creates a project record. Running ordinary tasks additionally requires a compatible, initialized project. The app's host manager remains the engineering owner; the five delegated roles are Explorer, plan reviewer, implementer/fixer, code reviewer, and fresh final verifier. Explorer runs only when the workflow's recorded conditions require it. Existing `final_reviewer` identifiers remain a storage compatibility detail.

## Create and run tasks

Choose **New task** and provide:

1. Project, title, description, priority, and one acceptance criterion per line.
2. Review the inherited host-manager and delegated-role profiles. Make an explicit task override only when needed; changed profiles require matching preflight before dispatch.
3. **Save draft** to keep it in Backlog, or **Create and queue task** to make it eligible for dispatch. A valid saved draft can later be opened and moved with **Queue task**.

**Queued** means the task can start when an agent slot is free and the project queue is running. The service stores this state as `ready`.

A new task's workspace always starts from the project's registered commit. Before a task becomes Ready, and again when it is picked up, LLMRelay checks that such a workspace would receive the activated workflow files and approved guidance files unchanged. If they were changed without being committed, for example by running setup again, Queue task and pickup stop and list the affected files; **Create and queue task** keeps the task as a draft. Nothing is overwritten. Commit or restore the changes, then choose **Validate and relink** in Project settings so new tasks start from the current commit. The same check reports a project folder that has moved to a newer commit.

Failed saves keep the form and its role selections in local browser storage. New tasks use the selected project when available. A restored draft with a missing or unavailable project shows an explicit project choice, rather than displaying a different repository while retaining a stale ID. An uninitialized registered project can hold draft tasks; making them Ready requires initialization and valid effective profiles. Disabled actions explain what is missing and link to setup where applicable.

Each physical repository can have only one active coding task. Different repositories may progress concurrently within the displayed process limits. Within one task, the approved structured plan must declare the exact ownership of parallel implementer lanes. The service waits for the manager to admit those reviewed lanes with current source and shared-file hashes; it does not fall back to a default writer while admission is pending. The service captures missing-file, file, and directory identities at admission and rechecks them before initial dispatch; managers do not need hash utilities or broader shell permissions. Admitted lanes run through the same profile, permission, process-capacity, dependency, and ownership gates as other work. All writers must yield before integration, review, or checks, and there is one build owner. A lane's role generation remains independent of another lane's generation. Coupled work uses one writer.

Same-provider concurrency is limited to two occupied invocations, and no more than one of them may be a persistent manager so a worker or reviewer slot remains available. An unused launch permit is released and audited when preflight fails before session reservation; startup also releases abandoned unused permits. Pending launch reservations and idle, stopping, or unknown sessions still occupy capacity; a task whose manager cannot be admitted remains visibly queued for capacity while eligible work on another provider can continue.

The normal lifecycle is:

```text
Project initialization → Backlog → Ready → Planning / conditional Explorer
→ Plan review → Human plan approval and implementation authorization
→ Implementation → Integration → Code review → TRIP verification → Fresh final review
→ Manager handoff → Human accept or fresh rework lineage → Done
```

Agent terminal prose is visible output. Only authenticated structured role results, stable review requests, verified check records, and explicit human decisions change workflow state. Plan and code review begin with two calls each; explicit extensions can raise either total to at most five. Final verification starts with one fresh invocation. A second fresh invocation requires the dedicated repair cycle, retained code-review approval, and refreshed manager conformance. Retries, role switches, and recovery do not reset consumed allowances. A structural NEEDS_REWORK result leaves the task incomplete.

The final-repair recheck is a separate one-shot accounting lane. It is never an extension or reset of the ordinary five-call allowance. When the first final review requests changes, the transaction that applies that verdict also records the recheck receipt and opens the repair round. The receipt binds the final request and its authenticated structured result, the one finished code approval of the same candidate, the approved plan and configuration, and the approving code reviewer's generation, session, settings revision and profile. The coordinator and a manual verdict apply the same rule. A missing or ambiguous approval, a changed reviewer profile, an existing receipt or an earlier repair round rejects the verdict without changing anything. The repaired candidate then receives exactly one code recheck under that retained reviewer, whether the ordinary count is below or at five. The recheck never adopts a newer code-reviewer profile. A newer activation, a changed reviewer binding or stale capability evidence holds the task for input without reserving a request or spending either count. In the repair round a missing or mismatched receipt holds the same way; it never falls back to the ordinary allowance. Delivery or ambiguous delivery spends that recheck and leaves the ordinary count unchanged; a failure proven before delivery retries the same request. Only an explicit approval continues to verification, refreshed manager conformance, and the second final verification. Any other verdict, malformed output, a reviewer that exits without an accepted result, or failure after delivery closes the recheck without a replacement and leaves the task incomplete. For history recorded before receipts existed, where an ordinary code review was used on the repaired candidate instead, the TRIP human action `authorize_final_repair_recheck` opens this lane once. It requires the exact task version, attempt, prior code approval, final change request, rejected review, and retained reviewer that the service derives from history, and an ordinary code count of exactly six allowed and six spent, as the removed exception left it. It keeps every earlier verdict and the ordinary count as recorded and returns only that attempt to implementation.

The first turn of a retained setup discovery or profile probe completes at a strict provider `Stop` boundary. The coordinator accepts that boundary only for the exact current generation, credential, transcript epoch, native session, process identity, and invocation, with no pending permission, input lease, delivery, control, or recovery, and only after the supervisor verifies the managed process inventory is idle. The service then requests a one-shot completion interrupt while preserving the retained session for one later human-triggered resume. This action neither spends the resume nor creates the replacement control used by **Stop discovery manager**; no second turn is started automatically. At the durable deadline, the exact stop adjudicator observes the attached child exit before deciding and runs before the global multi-session reconciliation sweep. An attached exit or restart-time PID/start/process-group/boot proof of quiescence is persisted as the winning outcome; a proven-live or unverifiable exact generation enters explicit recovery without another signal. After the retained reporting turn is spent, the same session cannot be resumed a third time.

Ordinary reviewers receive evidence tied to their current review request: the frozen manifest, structured plan and approval receipts, lane yields, integration records, and applicable verification evidence. Missing or stale evidence remains explicitly unavailable. Reviewers inspect workspace content read-only against the manifest; a recorded hash alone is not proof of the file contents. Selected checks that await code approval remain pending. The standalone formatting restrictions for submitting a role report do not prohibit separately authorized ordinary review inspection, and do not expand setup or runtime-probe authority.

The exact approved structured plan determines ownership mode. A default single writer has no explicit lane-yield or integration receipt; those records are not applicable. Configured lanes require matching records, and missing or mismatched records remain unavailable. Candidate-writer evidence ties the review request and snapshot to a completed service freeze, its consumed candidate report, and the source generation and session. The completed freeze is a historical record. The reported exit quiescence and writer conflicts are a current evaluation of service records, not a new historical validation receipt or a live process probe. Missing correlation or false or absent recorded quiescence remains unavailable. Manager conformance prose is a submitted assertion accepted under service checks, not native-quiescence evidence.

## Single agent workflow

Besides TRIP, LLMRelay bundles a **Single agent** workflow: one admitted agent
profile writes the whole task in its own worktree, with no manager, Explorer,
review rounds, plan approval or TRIP installation. Choose the workflow for a new
task under **Workflow** in the New task form; the project's default for new
tasks is preselected. A draft or Ready task that has never started can change
its workflow on its **Roles** tab. Changing a Ready task's choice moves it back
to the drafts, and **Queue task** checks it again. Tasks with work already
started keep their workflow; use a new task to switch. Existing tasks and
tasks without a choice are TRIP. Recipes and schedules preserve their own exact
workflow and preset revisions; they create drafts and do not start agents.

A Single agent task names an execution configuration revision, one agent
profile revision and, optionally, checks from that configuration. Project
settings hold these under **Single agent profiles and configuration** (see
[Project setup](PROJECT_SETUP.md#single-agent-setup)). A profile can be used
only after its admission for the chosen configuration is activated.

The run moves through **Agent work**, **Result** (the agent submitted a
structured result and LLMRelay waits for its processes to stop before capturing
the worktree), **Checks** (only when checks were selected) and **Your review**.
The board, the task header and the run panel show the same stage and
explanation from the service. Each selected check is required and runs only
after you authorize its exact command with **Allow once**, **Allow for this
run** or **Deny**; a failed check runs again only after a newer authorization.
The result panel shows the agent's summary and per-criterion evidence, labelled
as the agent's own report. **Accept result** completes the task only when the
service offers it for that exact result and captured candidate; if the result
changes approved instruction files, accepting also accepts those changes. An
agent exit, its report text or passing checks never complete the task.
In the Mac app, choose **View changes** to compare the saved result. A line
comment stays in a draft until you send feedback. Saving a ticket note records
it in the ticket history without asking the writer to do more work.

For a separate copy, acceptance keeps the result in LLMRelay and leaves your
original folder untouched. Open **View accepted changes** to review it again.
**Save patch…** writes the full text change, including setup files added since
the starting commit, to a new file outside your projects and LLMRelay data.
Use your Git app to apply the patch to a clean copy of that commit. If the
change includes binary files, links, unsupported permission changes or exceeds
the size limits, LLMRelay explains the problem and saves nothing. For an
original-folder run, the changes are already in that folder. Record integration
on a dependent ticket only after merging the changes yourself.

**Request changes** needs your feedback and starts a linked new run with a fresh
conversation; the earlier result stays recorded and check authorizations do
not carry over. **Resume agent** continues the run's own retained conversation
once, optionally with your message, only when the service offers it; Cancel
stays in the task's Controls. Buttons appear only for decisions the service
currently offers. If a decision's outcome is unknown, the panel says so; trying
again unchanged reuses the same request, and a changed request after a refresh
is sent only after you choose it again.

Single agent is available for supported Codex and Claude writers and for AGY
1.5.25, 1.5.30, 1.5.31, 1.5.32 or 1.6.0 on macOS with `gemini-4-neon-high`, high effort, and an isolated worktree.
The [native verification record](provider-qualification-20261011.md) documents
provider checks and ordinary task execution, including a controlled Claude
restart and dashboard acceptance. Your own profile must still pass its admission
check before activation; a result from another installation does not activate it.
Follow [Single agent setup](PROJECT_SETUP.md#single-agent-setup).

### Research and independent review presets

Repository research and Build and review never completed their required native
qualification and no longer accept new tasks, profile admissions, launches,
resumes or repair runs. Stored identifiers, result reports and review receipts
remain historical evidence; they do not grant execution authority. Old clients
receive an explicit refusal rather than silently creating a different workflow.

The ordinary Single agent writer and the six-role TRIP workflow remain supported
for both Codex and Claude under their existing exact-version contracts. The
TRIP Explorer and reviewers are separate from these retired presets. Existing
processes still require truthful stop/recovery settlement before cleanup; a
retired task label is not proof that a process stopped.

## Stop or change the task manager

Open the task's workflow controls to see its requested and effective manager
profile, current session, and pending stop or change. **Stop manager** holds new
dispatch before requesting an interrupt of that manager. Running workers and
their history are preserved. **Pause now** and **Cancel** remain separate
actions that stop all task work. A requested interrupt is not a completed stop;
the service waits for a verified process-group exit and shows failures that need
attention.

To replace the manager, save the exact provider, model, and reasoning effort in
Role Settings. Complete the explicit capability verification and activation
steps if that revision lacks current evidence. Then choose **Change manager at
safe boundary**, or **Interrupt and change manager** when you want to interrupt
the current turn. The safe option waits for a verified native idle boundary or
an already verified exit. It does not infer idle from a quiet terminal. Both
paths retire the old authority and require verified exit before launching the
captured replacement; later settings edits remain future requests.

A stopped manager's hold survives service restart. **Continue manager** releases
that manager-specific hold when its prerequisites are met; it does not clear
unrelated holds or itself prove that a session resumed. Missing or stale
replacement evidence keeps the change from proceeding and is shown with the
next required action. Failed changes do not trigger automatic paid retries.

Manager replacement is supported before the first completed plan using the
actual task inputs and current workspace. It does not invent a completed plan.
When the task awaits your final acceptance, role edits apply only to future
configuration: they cannot restart the manager or rerun final review. Completed
tasks remain read-only. Setup discovery has its own
[manager correction flow](PROJECT_SETUP.md), separate from task controls.

## Dashboard workspace

The Workspace page lists what is waiting for you, Active and Completed tasks, and service-owned sessions, and opens live output in cmux. A task's details open as a dialog, full screen on narrow windows, with **Overview** (summary, why it is waiting, the next decision and controls), **Changes**, **Checks**, **Roles** (the workflow choice, every agent setting and verification control, and implementation lanes) and **Activity** (agent output, reports and history). The dialog remembers its tab, and the page behind it keeps its section, filters and scroll position. In one service boot, each task owns one cmux workspace and each current role-session binding owns one active, mode-neutral surface in that workspace. **View output** creates or focuses the exact surface in view-only mode and never changes an existing input lease. **Take control** sends a revision-bound acquire to that same authenticated attachment connection so you can answer an agent prompt; **Release control** or **Ctrl-]** releases it and lets automation continue without stopping the agent. Closing the output view never stops work. There are no separate dashboard watch and control routes. Reopening a valid route focuses its existing cmux surface. An unknown result requires authenticated discard after any live child ends. A validated loss with a live attachment first waits for `Retire`, connection-secret/lease cleanup, and durable `ended` recording (or the positive expiry of the matching bounded lease); only a later explicit View can reserve a fresh view-only surface with retained output replayed. An ended or failed attachment leaves its old pane historical and the next View creates a fresh view-only surface in the same task workspace. Workspace, Project Setup, and runtime-admission cards derive their refreshed surface state from the durable projection, showing a control-revision gap as pending before historical actual state. **View recorded output** (or **Read recorded output** while a session runs) reads one exact invocation's saved output page by page in the browser, through its final retained frame; search, download and the complete saved copy always cover all output saved for that invocation. It can also open that saved output in a separate read-only cmux pane; if LLMRelay cannot confirm whether such a pane opened, it says so and opens another only when you choose to. Reading saved output never launches an agent, sends input or takes keyboard control, and works without cmux. No cmux action restarts a provider, resumes workflow work, or resumes a native conversation. Each application transcript is a bounded recent-output record: its steady file is capped at 10 MiB and is compacted to approximately 6 MiB before more output is appended. The atomic compaction can temporarily use one additional approximately 6 MiB file, bounding per-session application transcript storage at approximately 16 MiB during compaction and 10 MiB otherwise. Compaction retains complete recent frames and inserts an explicit gap; an evicted replay cursor receives a recoverable gap followed by the retained tail. This application scrollback is separate from provider-native CLI history, which remains the source for exact native conversation resumption.

The existing attachment connection holds a short, renewed input lease for you only after its exact revision-bound acquire succeeds, and serializes bytes through the exact session and process generation. Another viewer or automatic guidance delivery cannot write through the same lease concurrently. A blocked acquire, ownership loss, or stale acknowledgement remains view-only and never silently reacquires or takes over control. Detach when finished answering a prompt so automatic guidance can proceed.

A current manager code-review transition proposal suppresses further frozen-candidate reminders while its native turn finishes. This checks the exact manager generation, source phase, task version, plan, and candidate; it does not authorize transition before verified idle or process quiescence. Stale proposals do not suppress the reminder.

Manager guidance is submitted once. It remains queued while a viewer owns input or while native work is active, and is delivered automatically after matching native submit/stop evidence and known helper descendants have exited. Claude must explicitly report empty background-task and scheduled-wakeup registries; missing or nonempty registries keep guidance queued, including after denied commands. Outstanding permission requests also prevent automatic delivery. For an exact pending service-owned Manager obligation, an otherwise current native turn whose latest real Stop has incomplete tool-hook bookkeeping may receive one service-initiated SIGINT stop request, distinct from verified native idle; the service still requires current generation, credential, invocation, candidate, permission, input, guidance, control, recovery, and whole-process-quiescence fences before it can retain-resume or transition. The atomic claim and the signal path are one-shot: another interrupt entry point does not send another signal, and drain reports the request separately as already pending. Completed checks/final-Explorer evidence and a completed final handoff are also held until the exact current Manager is either at a verified idle boundary or has exited with positively recorded whole-process quiescence; evidence recorded during a live busy turn is not consumed early. The stop has no timeout-based escalation and grants no blanket permission. If the process does not exit within the durable graceful-stop deadline, it enters explicit recovery with revoked role credentials and exact process controls; the service never fabricates idle, delivery, acknowledgement, or completion. Retained resume preserves the saved native invocation and its identity. The host-restart path adds a fixed interruption notice to its separately recorded delivered text so the agent verifies in-flight effects before repeating a command; ordinary resume does not add that notice. The Manager loads current obligations and queued notices from role context. Guidance uses a framed terminal paste and a separate Enter under the same input lease. Only matching native submission evidence advances it to submitted; only the role acknowledgement advances it to acknowledged. The dashboard shows queued, written, submitted, and acknowledged states separately.

Queued ordinary user guidance for the current Manager offers **Edit** and **Cancel** until delivery is reserved. Both actions check the task version and message revision; edits retain the existing nonblank and encoded submission-size validation. If an edit wins before reservation, delivery defers the stale prepared text and a later ordinary evaluation can use the new revision. If reservation wins, the change is refused. Submitted or uncertain text, generated reminders, and historical generations cannot be changed through these controls. Cancelled guidance remains recorded.

In **Activity**, **Add comment** saves a human note, including on completed tasks. Comments do not send agent instructions, approve work, or advance a workflow. A draft with comments is retained as task history and cannot be deleted; use Archive when available. The task timeline reads durable records across attempts, independently of the recent global activity window; **Load older** retrieves earlier pages. Events retain their actor, time, and attempt, with links when a corresponding report, check, or review is available. Events without a recorded task association are omitted rather than assigned by inference, and the view discloses that historical limitation.

Guidance edits, cancellations, and comments keep an exact saved request identity while the result is uncertain, including across a reload. Refresh and inspect the task before using **Retry saved request**; it resubmits that same request. A definite refusal of a first submission permits a correction. Refusing a replay does not resolve the original request’s unknown outcome, so its saved identity remains until a confirmed result settles it. Two separately submitted identical comments remain separate notes.

Ordinary authenticated role context exposes the newest activated Explorer decision
for the exact attempt and current candidate as `current_explorer_evidence`, with
its reporting generation and a `pending` or `quiescent` state. The full recorded
summary and up to 256 KiB of evidence text accompany that decision. An explicit
`evidence_truncated` flag and `evidence_total_count` identify omitted items, which
remain available to the human in the dashboard. Roles must disclose the omission,
avoid claiming complete consumption, and request the missing evidence through
supported human guidance. Dashboard inspection belongs to the human; roles must
not access the human-control channel. The bounded historical decision list retains
metadata without outcome text; older or different-candidate findings do not
satisfy the current obligation.

During planning, after the reporting Explorer generation has exited and every
one of its sessions has positively recorded process-group quiescence, LLMRelay
queues one findings notice per decision and current effective running Manager
generation through the existing guidance path. A submitted current plan takes
precedence, and an absent or exited Manager keeps its existing dispatch or resume
path. The notice does not bypass input ownership, native readiness, permissions,
holds or recovery. Availability, notice delivery and acknowledgement do not prove
consumption or approval: the Manager must read the available findings, disclose
any omitted evidence and request human guidance, and cite the relevant findings
and their consequences in a new structured `plan_ready` report without claiming
complete consumption of evidence it has not received. Plan review,
human approval and implementation authorization remain separate gates.

Projects can opt in to **Remind agents to submit reports** in project settings. The default is off. An eligible planning manager, activated Explorer, plan/code reviewer or default-lane implementer may receive a reminder after a trusted, safely ended native turn if its required structured report is still missing. Final verification, setup/probe sessions, other manager phases and non-default implementation lanes are excluded. A blocked or other admitted current report satisfies the obligation; a guidance acknowledgement does not replace a report.

Each role generation has two reminder reservations for its entire lifetime, including resumed sessions. Reservations are durable and remain spent after cancellation or uncertain delivery; duplicate observations of the same accepted turn do not reserve again. Reminders use the existing guidance path and respect pauses, holds, permissions, input ownership and current report/turn identity before both paste and Enter. A definite refusal before writing cancels the reminder and restores only its unchanged idle reservation so later ordinary guidance can proceed. After a possible write, delivery remains uncertain and is never retried automatically. This feature neither fabricates native readiness nor makes failure recovery automatic.

For a draft or Ready task that has never started, open **Roles → Use project defaults** to copy all six current project role choices into the task. This replaces task role choices and keeps prior setting revisions for history. It neither starts agents nor makes a draft Ready. A Ready task whose new choices lack current runtime authority returns to backlog. An uncertain save keeps its operation identity: choose **Check whether it was saved**, which reads the current state and reports whether the choices were saved or not applied; retry explicitly only if needed.

Verification, checkpoint switches and manager changes for a role wait while its
session has exited but LLMRelay has not yet confirmed that the role's whole
generation stopped; the affected controls explain the wait.

Use **Continue**, **Run next**, **Pause after this step**, **Pause now**, **Retry**, or **Cancel** from task details. These are versioned requests. A draining control remains visible until owned process state is reconciled. **Run next** arms one coordinator action and then pauses again.


For the admitted Claude Code 2.1.289 contract and the isolated Claude Code
2.1.347 and 2.1.351 Managers, automatic guidance uses a
JSON-encoded text envelope so slash commands, mentions, shell prefixes and image
paths remain guidance text instead of native terminal actions. The original
body remains unchanged in the dashboard and audit. Before writing, the service
records the exact submitted form and its digest with the session, transcript
epoch and resume invocation; the encoded form must fit the existing input limit.
A matching native submission advances only that delivery, and acknowledgment
requires the same current invocation. A recorded submitted form is immutable.
Older deliveries without an encoded snapshot still match their original raw
body; uncertain deliveries are never transformed and resent. Unsupported Claude
bindings fail before writing; Codex retains its existing raw-paste behavior.

When an agent asks a question or reports that it is blocked, the task waits for you. **Answer question** appears only when the service has matched the question to the manager session that asked it, and your reply goes to exactly that session; a wait that is not a question has no reply form. If the same agent then sends a newer, usable report, for example a finished plan, LLMRelay releases the wait by itself exactly once and continues from that report; you do not also need to choose **Continue**. The wait stays in place while a permission request, keyboard control, an unconfirmed guidance delivery, a recovery, a pending control, or another unread blocked report still needs you. Only an agent's newest report can hold its task: older questions it has already moved past are retired once and recorded, so **Retry** or **Continue** never brings an answered question back, and a report made while the task waited stays available afterwards instead of being treated as stale.

A supported, attributable provider failure places a durable hold on automatic work for the affected
role and lane. Claude may report subscription allowance rejection as `rate_limit`;
that hook does not identify the quota or reset time. Rate-limit and overload
failures use a 60-second app cooldown, not a provider reset or availability promise;
other failure kinds require you to fix the cause and choose **Release provider
hold** on the agent's session. The hold remains visible after the session exits.
It does not turn into a generic coordinator-failure recovery item, and unrelated
eligible work can continue.

**Continue** and **Run next** retain their pause behavior but do not clear this
hold. **Retry** and rework cannot create another attempt to escape it. Releasing
a hold does not start an agent, send input or establish that a session is idle;
automatic work that was already authorized may become eligible at a later step.
If the release response is uncertain, refresh and check the current state before
retrying. An accepted newer turn supersedes that session's older holds, and an
explicit human role replacement retires the replaced role's holds. Stop and tool
activity alone do not clear them. Failure attribution and identifiers appear in
**Technical details**. The cooldown is LLMRelay's own restriction, not a claimed
provider reset time.

The attention inbox also records observations that may need investigation. These
notices describe missing acceptance, a quiet turn, a task waiting without a live
session, unaccepted guidance, a permission request left on an exited session,
a resume hold inconsistent with accepted input, or busy state after an unexpected
exit. They do not pause work, retry it, send input, change readiness or settle a
result. Open the linked task or session to inspect the evidence and decide what
to do. An unavailable original target, including a replaced invocation of the same
session, offers **Refresh**, not a replacement agent.

Acceptance and guidance observations use a 30-second bound. A quiet-turn notice
requires a turn at least 10 minutes old and 5 observed minutes without activity;
a missing-session notice requires 60 seconds. Possible stalls and state
inconsistencies require two qualifying observations at least one second apart.
These are app observation thresholds, not provider failure or completion claims.
Permission waits suppress new quiet-turn detection; confirmed new activity can
still clear an open quiet notice while you control the terminal. A provider
failure hold for the same role and lane remains an independent restriction and
prevents a notice claiming that nothing explains a resume hold.
Unavailable process inventory or
capture cannot establish a stall or clear an existing notice. Restarting the
service resets candidate quiet history while preserving open observations.

Repeated blocking attention appears after two effective **blocked** or **needs
input** episodes from the same role and lane within an attempt. Duplicate reports,
**Continue**, a new prompt and changing models do not reset the count. A positively
published plan or candidate from that role resets it; visibility still follows
the current blocking reason. Matching existing notices are combined, while
independent permission and recovery reasons remain visible. Older sessions named
by an open observation are included beyond the usual newest-200 list and can also
appear in Workspace's past sessions.

A Codex manager turn sometimes ends without a completion hook for every tool it started. LLMRelay then treats the turn as finished only after the service has checked, for the manager's exact current session, credential, invocation and hooks, that nothing else is pending (permission, keyboard control, uncertain guidance, control, switch, restart, recovery, capture or check) and the process inventory shows the manager idle. A completion hook that arrives late for a tool from that turn counts as bookkeeping; any new work keeps the turn busy. Elapsed time or a quiet terminal is never used. Queued guidance, such as your answer, is delivered only after that boundary, and it counts as submitted only when the manager's own prompt-submit event carries exactly its text.

Each task card in Tasks and in Workspace, and the task's header, shows the same next step as the Workspace inbox, for example **Review plan**, **Review request**, **Answer question**, **Open agent output**, **Open agent settings** or **Resolve issue**, and opens the same exact item. When a task has more than one waiting item, the card shows how many more there are and the task header lists each of them with its own button. If an item changed before it could open, nothing is opened or run and the latest state is requested. An item with no current page to open offers **Refresh**.

On a Ready task, **Prepare task** creates its workspace and pauses before any
agent starts. The paused task offers **Open task**; choose **Continue** in its
controls to start its work. This does not change project pickup; if pickup is
paused, other tasks stay queued. **Resume project queue** is the separate action that
lets queued tasks start automatically.

The task's Overview explains why it is waiting, who it is waiting on (you, LLMRelay, a named agent role or another task), when the wait began and when the last workflow step was recorded. Reports, decisions, deliveries, reviews, recoveries and phase changes count as steps; an agent that is only running, or is producing output without reporting anything, is shown as such and never counts as progress.

If one workflow step fails on every try, Workspace shows **Automatic progress is paused**. When the failure belongs to one task, the item names the task and opens it; otherwise **Open service details** opens the Service details page, which lists the recorded failure. The raw error is under **Technical details**. LLMRelay keeps retrying and records each distinct failure once, not on every retry; the item clears by itself when the step succeeds.

Role settings retain requested revisions separately from the effective generation and running session. Codex Implementer shows its backend-owned current `Unverified` validation requirement on both the requested row and edit selection before a capability row exists; historical capability rows keep their recorded status. Each active-session record identifies its task, attempt, role, generation, configuration revision, and immutable launch settings. A task-specific profile requires explicit activation against the current reviewed project configuration and exact capability evidence. Missing replacement evidence leaves the current role active and exposes the runtime-check path. A provider/model switch also requires a complete checkpoint and typed handoff. Once replacement eligibility is established, LLMRelay revokes the old credential before interrupting the old process, verifies process-group quiescence, and only then makes the captured settings revision dispatchable. A later settings edit remains requested for a future invocation and does not alter the captured replacement.

The Explorer and the reviewers never write, and each exploration or review starts a new session, so an activated settings change for one of them applies at the next session boundary without a switch. That boundary requires every earlier session of the role to have exited with a verified quiet process group, the task to be at that role's step, and nothing that could still use the old settings: no review of its kind in flight, and no pending switch, permission request, keyboard control, uncertain guidance, control, restart hold, recovery, capture, running check or other writer or reviewer. The service then rechecks the activation, settings revision, adapter, capability evidence and the ready workspace's reviewed policy files, updates the attempt's settings and workspace policy together, and records the change; the next review request and its launch are bound to the new settings revision. Until then the task shows that the new settings are waiting, and no review is launched with the replaced settings. If the new settings need their profile verified again, the task shows **Open agent settings**, which opens that role on the task's **Roles** tab without changing anything. An earlier review that went to replaced settings stays spent and never counts as approval. An activation made for a different project configuration does not apply to an attempt, which keeps the configuration it was reviewed with.

The plan and final acceptance panels are human-only. **Open plan** in the Workspace attention item or beside the plan preview shows the complete plan in a larger read-only window above the task. Plan approval and implementation authorization identify the task and explain which whole-plan decision is waiting. **Open approved plan** shows the plan for implementation authorization; **Allow file changes** is unavailable if its request names a different plan than the one displayed. Escape closes only the plan window and returns focus to the control or decision panel that opened it. If the plan changes while open, the earlier text is withdrawn and **Show the current plan** reopens the new one. If the decision ends while the plan itself stays unchanged, the window removes the decision label and explains that the plan is now shown only as context. Reading never approves. Requesting rework records feedback in a new attempt lineage. Plan approval carries only when task scope and the complete role configuration are unchanged.

When a plan selects no required verification check, the dashboard warns before plan approval. If that plan reaches Checks with an approved code review, open the task, enter feedback under **Return to planning**, and choose **Request rework**. If the project needs a new check, configure it in Project Setup first. The linked attempt starts from the reviewed files and needs a fresh plan, check selection, reviews, and human approvals.

A terminal review ends the attempt incomplete: an ordinary code or final `needs_rework`, or a closed final-repair recheck. Such an attempt can continue only through an explicit replan (see [Operations](OPERATIONS.md#replan-after-a-terminal-review)). The replan stages a new planning attempt whose workspace starts from the exact rejected candidate. That candidate is only the new attempt's source; it never becomes an accepted snapshot. The new attempt carries no plan, plan approval, checks, conformance or verdicts, and starts with fresh default review allowances. The old attempt's requests, results, allowances, recheck receipt and snapshots stay as recorded. Its workspace is created only after every role generation of the old attempt is terminal, every launched session has exited with proven process-group quiescence, and nothing else still owns it. An exited session does not release a role generation that is still stopping or held for recovery.

## TRIP verification

Project verification commands belong to the initialized TRIP configuration. A task's reviewed plan selects the applicable checks, their acceptance coverage, relevant inputs, working directories, timeouts, and invalidation rules. There is no second mandatory checklist to configure in LLMRelay. An empty project matrix is allowed during setup, but missing applicable evidence prevents a task from being declared verified.

The verification view shows inherited commands, the task's selected matrix, approval state, and current or stale evidence. Editing project commands creates a configuration revision. Historical configured suites and receipts remain available as migration inputs; their presence never grants permission to run them under a new plan.

A check executes only after its actual command and scope are approved. Its permission controls offer **Allow one check**, **Always approve matching actions**, and **Deny**. A reusable rule is available only when the structured executable and arguments can be represented safely; its preview explains the executable family, argument coverage, and scope. Shell syntax and unsupported wrapper forms require exact approval. Rules can be revoked, and a matching rule never selects a new check or bypasses the reviewed command, current candidate, working directory, or input-freshness requirements.

Service-run check grants are separate from native agent grants. An approval made for a sandboxed Codex or Claude action does not authorize LLMRelay to execute that command itself. The service holds the one build slot, checks writer quiescence and the frozen candidate, and records command, inputs, configuration, elapsed time, and result. Unaffected evidence can be reused; changed inputs invalidate the relevant checks. A passing build or review alone cannot satisfy the manager's request-verification gate.

During implementation, ordinary implementer role context includes the current
manager's latest `needs_input` repair feedback when it names the same approved
plan and candidate. This lets an exact retained resume read the handoff without
changing its frozen invocation. The feedback is guidance, not scope approval or
verification evidence; source candidate readiness can retain explicit pending
checks for the later service verification phase.

A default-lane candidate report bound to the current approved plan remains
eligible across a pause. Freezing still requires the current implementer
generation, an unconsumed report, and verified process quiescence. Reports with
a different plan are rejected; legacy reports without a plan binding retain
the timestamp freshness check. Publication consumes the exact eligible report.

## Human gates and continuation authority

Open a task's **Changes** tab to add or remove dependencies while it is still a
draft or Ready and has never started. Removing a dependency means the task can
proceed without waiting for that task's accepted changes. Dependencies are fixed
after an attempt starts; archived drafts must be restored before editing them.

Unused drafts offer **Delete draft** in task details. Review the confirmation
before deleting; deletion removes the draft and its settings permanently while
retaining the command audit. If other tasks depend on it, remove those links in
their Changes tabs first. Drafts with saved verification or scheduling history
retain that history and explain why deletion is unavailable; use **Archive**
when available to hide them without deleting history.

Plan approval and implementation authorization are separate decisions. After
approving a plan, use **Authorize implementation of this exact plan** when
shown; generic Continue cannot grant that authorization. The request binds the
current task version and approved plan identity.

An active attempt requiring workflow migration exposes **Migrate this active
attempt to the current workflow** after its current configuration and quiescence
checks. A second rescue-Explorer call exposes its own bounded authorization
with a required justification. Neither action can be replaced by generic Retry.

Resume preserves the exact native conversation. **Start fresh accounted
session** creates new work only under the current role-specific authority:
manager/implementer dispatch, an activated Explorer decision, or a current review
request with remaining allowance. A final verifier always starts fresh.
Ambiguous or observed review delivery remains spent; a replacement cannot reset
the budget. Missing authorization is shown as a prerequisite rather than an
unusable resume button. See [recovery actions](OPERATIONS.md#recovery-actions-and-bounded-waits).

A permanent resume rejection gates only its current effective role or lane
generation. Preparing a provisional replacement does not clear that gate. Once
replacement authority becomes effective, the old rejection remains historical
evidence and no longer blocks current controls; direct requests against the old
authority still reject.

Imported `in_progress` or `implemented` tasks without managed attempt history
retain their original metadata but enter backlog with input required. **Start a
fresh managed attempt** normalizes eligible older imports before normal Ready
admission. It does not fabricate a completed plan, workspace, review or acceptance.

A changed provider compatibility contract invalidates the affected evidence.
Matching replacement proof can authorize the existing fresh-session recovery route;
it does not make the old frozen session eligible for exact resume. Follow the
current compatibility explanation and existing review/approval gates. A reviewed
contract candidate alone is not a qualified role profile.

## Recipes and reusable project profiles

Select a project, then open **Task templates** and choose its workflow. For TRIP,
save a profile set containing the six role configurations, then a recipe with
task content, acceptance criteria, priority, an exact profile revision and
required checks. For Single agent, select the execution
configuration, writer profile and required checks. Saved configurations are not capability
proofs; ordinary task-specific activation and Ready admission still apply. Templates
are literal editable text, with no executable substitution language.

**Create draft** creates an ordinary backlog task and opens its detail view. Inspect
and edit it before making it Ready. Its provenance retains the exact recipe/profile
revision. TRIP recipe checks constrain the Manager's later selection without
impersonating that selection. Single agent recipes pin the definition, execution
configuration, primary and reviewer profile revisions and selected check IDs;
they copy no check authorization or acceptance authority. Revisions of recipes and profile sets
do not silently change existing tasks or schedules.

Schedules create drafts only; they never start agents or authorize checks.
Former automatic execution schedules remain paused with revoked authority and
historical mode/grant references. They are not converted into active draft
schedules. Create a new supported recipe/schedule when needed. See
[foreground schedules](OPERATIONS.md#foreground-recipe-schedules) for retirement
and recovery behavior. Comparison evidence retains historical recipe revisions,
occurrences and grants through recorded attempt lineage; held or missed
occurrences do not create fictional runs or usage.

If project reactivation supersedes a recipe's configuration pin, re-save its profile
set and recipe using the active configuration and explicitly select current checks.
Copy any needed draft edits, archive the stale draft, and create a new draft. An
archived recipe can be replaced by a new recipe. Never-started backlog drafts may be
archived from task detail and listed in History. Restore
returns them to backlog; it does not repair stale pins or make them Ready.

A plan/code reviewer stopped before a native session identity was recorded cannot be exact-resumed. A resume inspection can record current prepared runtime identity without reserving or launching a provider. Once the stopped session, unchanged profile, current frozen review, supported runtime proof, and remaining review allowance all match, the dashboard offers an explicit fresh accounted replacement. Missing proof or an existing native identity does not use this startup-replacement route. The original delivered call remains spent; final verification and other roles are excluded. A later inspection may append the missing runtime observation to rejection history without rewriting the original rejection.

## Accepted turns, superseded reports and permission waits

A trusted accepted resumed turn can supersede its own prior unconsumed blocked or needs-input report only under exact session, generation, configuration, epoch and invocation fences. Supersession preserves the report and correlated audit; it does not fabricate workflow consumption. Releasing a matching resume-failed hold, advancing the task version and retiring invalidated transition proposals occur in one transaction. Independent committed controls and still-current blockers remain binding. Merely starting a process or sending input cannot perform this reconciliation.

Permission decisions, response delivery, native resolution, role report submission, verification and human acceptance remain separate. A native notification or failed turn does not consume a review call or imply a role verdict. See [operations](OPERATIONS.md#permission-notices-and-appearance) and the [signal matrix](PERMISSION_SIGNAL_MATRIX.md).

## Workflow and provider comparisons

In **History → Observed usage and comparisons**, choose task or run outcomes,
apply filters, and inspect the evidence behind a group or metric. Task/run
creation dates define separate UTC cohorts; the retained session-usage view has
its own cohort. Exact workflow/provider/model filters match one contributing run
and execution together. A selected task still retains its full mixed or
incomplete attribution, including earlier attempts and archived tasks.

Human acceptance, provider verdicts, repair authorizations, proven repair starts
and infrastructure recovery are separate facts. Selected checks use each run's
recorded matrix, with accepted Single agent receipts pinned to acceptance.
Earlier reruns remain inspectable without increasing the selected denominator.
Missing evidence stays unavailable; these observations do not rank providers or
grant execution, approval or acceptance authority.

The evidence panel opens exact historical attempts. **Open task (current context)**
opens the current task separately. Editing filters does not relabel applied
results. If saved state changes, choose **Apply again** before further evidence
reads or pagination. See [comparison scope and limits](OPERATIONS.md#workflow-and-provider-comparisons).

## Observed usage authority

Codex usage is presentation-only evidence from uniquely attributed admitted-version
response records. Counts belong to the accepted managed turn and original
invocation; replay does not reassign them. Session and task totals remain partial
observations, independently of the dashboard's bounded session list. Missing,
conflicting or unsafe evidence is unavailable, never a fabricated zero.

The existing cycle observes usage without spending a workflow action. Usage
success or failure cannot grant execution, approval, model-selection or readiness
authority, or create/release a provider hold. Native delivery and provider accuracy
remain separate acceptance boundaries. See [operation](OPERATIONS.md#codex-observed-usage).


### Explicit provider-error recovery

Task Activity shows central cause/remedy text and directs the user through an
exact failed-session stop, confirmed quiescence, separate hold release, and only
then an eligible continuation. Hold release is not a resume command. Structured
Codex history and authenticated failure hooks have separate source identities;
neither establishes idle readiness. Usage allowance or plan-access failures have
no cooldown or inferred reset deadline. Existing model changes retain their role
and checkpoint requirements. See [provider recovery operations](OPERATIONS.md#provider-capacity-and-usage-recovery)
for unsupported signals and reconnect behavior.

## Conversations and source-linked tasks

Choose a project and open **Conversations**. Select an admitted profile, or choose a saved execution configuration and explicitly Save profile, Prepare, Run probe, inspect the evidence, then Activate. A probe starts a provider; navigation and profile selection do not. Recorded admission is revalidated at execution. The experimental model and policy scope remains described in [Security](SECURITY.md#experimental-structured-conversations).

Send a first message, follow up while idle, steer the active turn, or use **Interrupt turn**. **Disconnect idle session** releases capacity only after confirmed process exit; **Resume conversation** requires a valid binding and admission. Recovery items in Attention open the exact conversation. Denied native requests remain history, without an Allow action. Textual questions can be answered in a follow-up. History is a bounded recorded projection, not a full native transcript.

Select up to 16 eligible recorded messages and 24 KiB of text, then choose **Create task from conversation**. Review the title, description, criteria and Single agent or TRIP selection in the existing task form. An empty selection saves the conversation link without excerpts. Promoted TRIP tasks use project role defaults. Save creates a draft and opens the returned task; **Queue task** is a separate explicit action with the normal setup checks. Capacity can delay an admitted Ready task; disconnecting a conversation may let queued work start when pickup is enabled.

The task’s Conversation source section shows the frozen excerpts, coverage and attribution, and links to the source conversation. The server validates selection identities and hashes and stores the bundle atomically with the task. Both workflow contexts receive the same bundle as untrusted reference material. Editing task text does not alter its evidence. Unknown create outcomes retain the original request for exact reconciliation.

## Project knowledge with explicit provenance

Knowledge is scoped to a project. Create a direct note or choose **Save as knowledge** on a supported report, finding, historical source or confirmed conversation message. Write the statement and save a draft, then approve the named revision explicitly. Direct notes are labeled user assertions. Source references identify the original record or committed file; opening an unavailable source never substitutes a newer record.

Editing creates an immutable draft revision while the current approval remains effective. Replacement approval names the previous approved revision. Archive excludes the entry from future selection and retains its history. Revalidation records a new scoped source observation; it neither changes the statement nor approves it.

For tasks, save the draft, select exact approved revisions, preview and confirm the attachment, then use the existing Queue task action. A failed attachment leaves the draft available for correction. Attempt admission freezes the selected block atomically with the attempt. Rework inherits exact selectors; changed or unavailable evidence can hold continuation. Task detail offers **Save next-run knowledge only** and **Save and continue rework** with current parent/result/version checks. Automatic review settlement remains recorded while a knowledge hold prevents child creation or allowance consumption. Material knowledge changes invalidate TRIP plan-approval carry; freshness-only acknowledgement can preserve otherwise eligible carry.

Conversation Start, Submit and Steer each require their own explicit selection and preview. Confirmation binds the original operation and input. Resume alone adds no knowledge. The displayed user message stays separate from its attachment; an uncertain operation retains its original identity and is not automatically resent.

Preview allows at most 16 selections and an 8 KiB wrapped knowledge block. Whole entries that do not fit are listed as omitted; a selection with no fitting entry is refused. Conversation input remains bounded by its existing limits, including the complete serialized mutation. Task context retains its 1 MiB limit and existing paging. **Frozen and available in context** describes retained task reference bytes, not provider receipt or understanding. Conversation reservation and confirmed delivery are also separate states.

# Tasks, agents, and verification

[Back to README](../README.md) · [Create a task](#create-and-run-tasks) · [Review a result](#review-choices) · [Watch](#task-page-and-watch) · [Reports](#task-reports-and-documents) · [Memory](#project-memory)

Open **Queue** to see decisions and running sessions across projects.
Use the **Tasks** menu for **Ideas** (drafts), **Up next** (order, limits and
waiting reasons), **Board** (all columns), **Done** and **History**. The
[delivery guide](TASKDECK_LEDGER_DELIVERY.md#delivering-a-result) covers
local commits, PR creation, updates and merge approvals.

## Choose a workflow

[Add a Git project](PROJECT_SETUP.md) or select one from the project menu.
Choose **Finish setup** if the project has no verified workflow yet.
Set up one agent or a TRIP team. You can add the other later under
**Project settings → Setup**. When both are ready, choose the workflow
for each task. Editing a preset leaves existing tasks and sessions alone.

| Workflow | What you do | What the app adds |
| --- | --- | --- |
| Single agent | Describe a task, select one agent, review its result. | Work in the chosen folder, saved progress, optional checks and a final acceptance step. |
| TRIP | Describe a task, approve its plan and implementation, then review the final result. | A Manager and separate planning, implementation and review roles. |

For a first small task, start with [Single agent](#single-agent-workflow).
For the full planning and review process, use [TRIP](#required-trip-workflow).
A single provider can fill all the roles it supports.
The unqualified **Repository research** and **Build and review** Single agent presets
are retired. Their historical records remain readable. This does not remove the
Explorer or reviewer roles in the separate TRIP workflow.

### Choose when to give permission

Use the usual prompts to review each decision as it comes up. To step away,
choose **Full access for this task** in a separate workspace. Review the exact
commands and choose **Authorize and queue**. In TRIP, AgentPane waits for
independent review before approving the plan and allowing the Implementer to
start. Routine choices and reviewer-requested repairs can proceed within the
same limits. A failed check, new access request or provider prompt can still
stop the run. Open the card for **Decisions**, **Pause** or **Revoke access**.
See [permissions and limits](SECURITY.md#full-access-for-this-task).

### Read the board

| Column | What to look for |
| --- | --- |
| **To do** | Drafts and queued tasks. A number such as **#2 in queue** means the task is queued. Check **Manual** or **Automatic** and any waits on the task. |
| **In progress** | Work underway, including tasks waiting on a plan, permission or answer. Open the card for the next action. |
| **Review** | A result is ready for your decision. Review the changes and checks, then accept or request changes. |
| **Done** | Accepted and cancelled tasks. Check the outcome. Acceptance keeps separate-workspace results local. Publication and merge need your approval. |

Open a card in any column for the [full task page](#task-page-and-watch).
To find unfinished edits saved only on this Mac, open **Drafts on this Mac** on the project board. See the
[README walkthrough](../README.md#create-a-useful-first-task) for an example.

The service calls a queued task `ready`. A queued verification starts its
five-minute window when the service reserves that task. Changes to the
authorized scope require another review.

The **Tasks** menu also includes [Templates and Schedules](#recipes-and-reusable-project-profiles), [Project notes](#project-knowledge-with-explicit-provenance) and **Sessions and permissions**. Use **Settings → Service and recovery** for [local service controls](OPERATIONS.md#background-service-and-menu-bar).

## Provider-independent TRIP roles

The Manager coordinates an Explorer, Plan Reviewer, Implementer, Code
Reviewer and fresh Final Verifier. One provider can fill multiple roles.
Each role keeps its own session and authority. A team can mix Codex, Claude
and Antigravity. AgentPane never substitutes a provider when a check fails
or capacity runs out.

For **Astra 6.3** and **Opus 5.6**, a successful Medium or High test can
cover both efforts for the same TRIP role in a separate workspace. Review
the requested effort and any saved results in setup. A per-task change
still needs approval for that task. Changing effort starts a new session
when a fresh launch is required. A resume keeps its original settings.
A different role, model, CLI build, adapter or permission policy needs its
own check. Single agent has a separate writer check. Chat has no paid
role qualification.

**Astra 6.3 Ultra** is available for TRIP in a separate workspace with
Codex CLI 0.180.0. Choose Ultra for each Codex role that should use it.
Each role needs a matching Ultra check. Medium and High results cannot
qualify Ultra, and an Ultra result cannot qualify either lower effort.

Review [supported roles and folders](PROVIDER_COMPATIBILITY.md#where-agents-can-work)
in **AI tools** and prepare the selected team for this project. A role check
alone cannot establish [interactive Manager support](TASKDECK_MANAGER.md).

See [functional qualification](PROJECT_SETUP.md#capability-checks-and-setup-recovery)
and its [security boundary](SECURITY.md#functional-qualification-and-local-authority).

## Required TRIP workflow

Open **Needs you** for tasks and service issues that need
a decision. Select a task to see why it is waiting. Open **Review plan**,
**Review file access**, **Review checks** or **Review result** when offered.
Check **Watch → Needs you** for individual permission requests.
Opening a panel grants no permission and resumes no work.

The service groups entries that lead to the same action. Separate requests
and unresolved recovery records can still appear for earlier attempts.
Automatic waits, such as a busy agent, appear on the task. Each action
rechecks the latest recorded state. If an item changes, refresh before
trying again. See [restoration and recovery](OPERATIONS.md#stop-and-recover)
for restart previews, capacity delays and recovery records.

### How AgentPane runs TRIP

AgentPane bundles TRIP Explorer 0.19.0 from commit
`1351972ddf48d1fde2e7d3f4900eb0a8a1f1aa4f`. The source manifest pins the
templates and optional helpers by content. A separate AgentPane overlay
controls role launch, context, build ownership, reviews and approval gates.
Reviewers check the evidence for the selected changes and flag missing inputs.
The Manager handles decisions through AgentPane. The app never uses standalone
workflow helpers or their saved results to launch or approve managed tasks.

The app binds each activated team to the bundled workflow, source and overlay.
It stores that configuration in the service database and verifies the binding
again at launch. The global skill used from the CLI can change independently.
A project-local installation is informational. Team setup reads approved
project guidance and leaves standalone files alone. Older file-based
activations and attempt history keep their original identities.

Project setup verifies the selected team. Use task controls to change an
assignment. A message in Watch or Chat cannot change the team or carry a
temporary role choice into other tasks.

When a plan needs non-mechanical edits in more than eight production files,
the Manager requests Explorer unless it can name each affected consumer,
the check for that consumer and any remaining uncertainty. This exception
only covers the file count. Explicit exploration requests, contract changes,
cross-module work, broad audits and unresolved ownership still apply.

The Manager asks one question at a time and includes the revision,
recommendation, evidence, risk and impact on credits. Routine reports summarize
elapsed time, decisions, calls, known costs, checks and remaining work. Ask for
timing details when diagnosing a delay. Unknown costs stay unknown.

## Chat plans and linked Ideas

[Create selected drafts](OPERATIONS.md#plan-tasks-in-a-project-chat) saves
Ideas at Normal priority. In **Tasks → Ideas**, choose **Open and edit**
or **Resume edits**. **Save for later** keeps the draft editable. Choose
**Run with…** and review the location before **Create draft**. A dependent
needs its prerequisite converted to an available task first. **Recheck
draft** shows the current prerequisite. Conversion adds the dependency
and leaves the new task in Backlog. Queue, access and Start decisions
belong to that task. **Duplicate** makes an independent Idea without the
source or prerequisite.

### Local CLI

Use the project Chat reference from **Plan tasks**. The example below
uses a zsh or Bash array for its three arguments. Keep a distinct operation UUID
for each change. Run each command separately after reviewing the previous
result. Use the exact version and digest returned by the host.

```bash
ref=(--project "$project" --chat "$chat" --epoch "$epoch")
agentpane workflow chat-plan-status "${ref[@]}"
agentpane workflow chat-plan-status "${ref[@]}" --inputs < inputs.json
agentpane workflow --operation-id "$save" save-chat-plan "${ref[@]}" < plan.json
agentpane workflow chat-plan-status "${ref[@]}" --version "$version"
agentpane workflow --operation-id "$approval" approve-chat-plan "${ref[@]}" --version "$version" --digest "$digest"
agentpane workflow --operation-id "$creation" create-chat-drafts "${ref[@]}" --version "$version" --digest "$digest"
```

Use up to 32 requests and 32 groups within 64 KiB including the reference
and version. Supply `expected_head` (initially `null`, then the current
`head`), `project_version` and `repository_digest` from status, plus two
arrays. Each `requests` entry needs a unique UUID `id` and `text`. Each
`items` entry needs its own UUID `id`, `request_ids`, `title`, `rationale`,
`scope`, `exclusions`, `finish_line`, a Boolean `selected` and a
`prerequisite_id` (another group UUID or `null`).

`--inputs` reads only what you select and saves nothing. Supply
`project_version`, `repository_digest`, `changes` (each with `path` and
`source`, `index` or `working`) and `reports` (each with `task_id`,
`attempt_id`, `result_id`, `document_id`, `revision` and `sha256`) within
32 KiB. Use empty arrays to read just the branch and commit. To compare a
saved version, leave both arrays empty and set `compare` to its `head`.

To save reviewed inputs, add `handoff` to the plan with `format`
(`chat_inputs_v1`), the returned `source` and `briefs`. Write one brief
for each new selected group with `item_id`, `constraints`, `decisions`,
`open_questions`, `changes` and `reports`. Copy each returned `change` and
`report` object exactly. Use an empty array for none. Omit `handoff` for a
text-only plan. Include up to 8 changes and 8 reports. A revision of a plan
with a `handoff` needs a newly reviewed one. Linked groups keep their
original brief.

Use `--idea ID` or `--task ID` instead of `--version` to find the original
decision. To check a lost reply, use `agentpane workflow --operation-id
"$creation" chat-plan-status "${ref[@]}" < command.json`. Supply the
exact original command, including `kind` (such as `create_chat_drafts`),
`operation_id`, `thread` (`project_id`, `chat_id`, `epoch`) and either
`head` (`version`, `digest`) or, for `save_chat_plan`, `plan` containing
the submitted plan. A null receipt leaves the outcome unconfirmed.

## Create and run tasks

1. Choose **+** (⌘N) to add a task. Write the request. You can also paste a
   list and review the individual items. **Save for later** adds them to
   **Tasks → Ideas** without starting anything.
2. Open an idea and choose a project. Use **Run with…** to choose an agent
   or team. For a single agent, check the suggested finish line if you
   haven't specified one. It uses the request itself.
3. Review the location, agent access and checks. Choose **Separate
   workspace** or, for a [compatible agent or team](PROVIDER_COMPATIBILITY.md#where-agents-can-work),
   **Original folder**. Complete any outstanding setup first.
4. **Queue task** follows **Manual** or **Automatic** in **Tasks → Up next**.
   **Start** asks to run just the selected eligible task in a separate
   workspace. Check its waiting reason while the request is pending.
   You can withdraw it before it starts. **Prepare only** pauses before
   execution. A start request leaves the project setting unchanged.

**Automatic** lets eligible tasks in the project start and use credits.
Review the queued count and the number ready for final checks. The choice
includes future queued tasks. Switching back to Manual leaves running
work, approved checks, individual starts and [full access](#choose-when-to-give-permission)
in place.

Original folder tasks need automatic starts. Review the Single agent local
folder check or the TRIP role checks and Manager handoff.
After a restart, open the same task to review
the remaining checks. Older direct-access runs may require
[manual review of native evidence](OPERATIONS.md#main-checkout-verification-recovery).

The service checks the repository and approved guidance at queue time and
pickup. A folder or commit change can stop both. Review the registered folder
in **Project settings** before trying again. Separate workspaces start with committed files. You can
[select unfinished edits](PROJECT_SETUP.md#workspace-setup) during setup.
Original-folder edits are already on disk.

**Saved on this Mac** means private recovery is available. Find unfinished
ideas in **Tasks → Ideas** and earlier forms on the board. If the app
cannot verify the local copy, copy your text before leaving. Check the
request status after a timeout before trying again.

Tasks using the original folder wait in queue order, even while the first
task is awaiting your decision. In **Automatic** mode, the next
eligible task can start when the folder is free. Choose **Open earlier task**
to see what is holding the queue. An additional task needs a separate
workspace, permission to run alongside the first and available capacity.
For a new separate task, review **Run alone**. Turn it on to wait until
the project is idle and prevent other tasks in that project from starting
while it runs. Earlier choices stay as saved.
An original-folder start waits until the project is idle, even when only
a separate workspace remains busy. Further parallel work can extend the wait.

For CLI task creation with an explicit family, use `--workspace-mode main_checkout`
or `--workspace-mode isolated_worktree` (the creation default). Add
`--allow-parallel` only for a separate workspace. When replacing a workflow,
specify the location again and repeat the parallel choice if wanted.
Selecting a location alone does not approve access or start the task.

### Service rules for parallel work and review

After **Queue task**, a start or rework request can wait for cleanup in
the same Git repository, including a linked checkout. Leave it queued.
AgentPane rechecks the other prerequisites once removal stops. Other
repositories can proceed. An unchanged setup or knowledge hold leaves
History pages stable. Refresh History when the reason or task changes.

In **Settings → Task limits**, set how many tasks may run across the app
and in each project. Both limits start at two and can range from one to
four. Lowering a limit affects the next start. Current work continues.
Manual starts and repairs also need a free place at both levels. Project
**Run limits** can restrict automatic starts further.

A separate task waiting for review, a PR decision or merge frees its place
once AgentPane has confirmed that its processes have stopped. Its branch
and worktrees stay reserved. Requesting changes queues a repair on the
same task branch. The repair needs a free place before it can resume.
A chat uses no task place. An open chat can still prevent work on a
shared folder. See [Chat](OPERATIONS.md#chats-and-recordings).

Within one task, the approved structured plan must declare the exact ownership of parallel implementer lanes. The service waits for the manager to admit those reviewed lanes with current source and shared-file hashes; it does not fall back to a default writer while admission is pending. The service captures missing-file, file, and directory identities at admission and rechecks them before initial dispatch; managers do not need hash utilities or broader shell permissions. Admitted lanes run through the same profile, permission, process-capacity, dependency, and ownership gates as other work. All writers must yield before integration, review, or checks, and there is one build owner. A lane's role generation remains independent of another lane's generation. Coupled work uses one writer.

The app allows up to four sessions in total. Each provider starts with a
limit of two sessions, including up to one Manager. In **Task limits**,
choose **Change Codex limits…**, **Change Claude Code limits…** or
**Change AGY limits…**. Choose one to four sessions and a Manager limit
below that number. **Workers only** blocks new Managers. To raise a
Manager limit, allow at least one more session than the number of
Managers. The app also keeps the final session available for a worker
when a Manager needs it.
Reserved starts and idle, stopping or unconfirmed sessions count. A failed
preflight releases an unused reservation. After a restart, AgentPane
reconciles outstanding reservations. Eligible projects take turns when
there is room.

A typical TRIP task follows this sequence.

```text
Draft → Task access review → Queue → Planning / conditional Explorer
→ Plan review → Your plan approval and implementation authorization
→ Implementation → Integration → Code review → TRIP verification → Fresh final review
→ Manager handoff → Your acceptance or rework → Done
```

### Review choices

A new TRIP task includes up to **five plan reviews and five ordinary code
reviews**. Each stops on approval. The first final review uses a fresh
verifier. One repair cycle is included if needed. It has its own recheck
with the original approving code reviewer and a fresh follow-up verifier.
The normal recheck resumes the original stopped reviewer conversation.
Each cycle keeps its own request, verdict, reviewer and charge. A technical
failure can require a [replacement decision](#replace-a-reviewer).

Open **Decisions → TRIP decisions → View saved changes** to compare the
saved files with their starting version, including after a rejected review.
Match the revision to the findings and checks before choosing how to proceed. A review limit pauses automatic
work. It does not prevent you from finishing the task.

- **Extend** the selected allowance by a positive number of rounds or
  continue until approval with a task review limit. You can revoke unused
  extensions. Adding capacity alone does not request a repair.
- **Repair** requests a correction and further review. Check which agents
  could run and whether the next review needs additional capacity.
- **Waive** a specific recommendation. Skipping plan review still requires
  authorization for edits. Skipping a check leaves the actual result visible.
- **Accept** the displayed saved candidate to finish with all remaining
  exceptions recorded. A missing or negative final review remains visible
  as **Accepted without independent verification**. A final approval with
  other exceptions shows **Accepted with exceptions**. Normal handoff
  and acceptance remain available for work that clears its reviews.
- **Replan** from a saved candidate when available. Fresh planning without
  carryover leaves earlier files behind. You can also inspect, pause or cancel.

A task review limit counts all delivered or possibly delivered reviews,
including final reviews, dedicated rechecks and paid native review
resumes, across attempts. It does
not limit writer calls or cost in dollars. Reservations take capacity
before delivery. Proven nondelivery frees the reservation. Restarting,
switching profiles and replanning preserve spend and unused allowances.

For a separate workspace, if later edits exist, confirm explicitly to take
only the saved bytes. Later edits stay in the workspace. In the original
folder, refresh the candidate and examine the new changes before accepting.
Missing or corrupted saved files require recovery. Acceptance satisfies
the task prerequisite. Dependent work still needs the normal integration
and identity checks. Acceptance never applies changes automatically.

For retained team checks, the coordinator waits for a native stop on the
exact generation, credential, transcript, session and invocation. Pending
input, permissions, unresolved delivery or recovery can hold this step.
Once the process inventory is idle, the coordinator requests one stop and
waits for confirmed exit. A live or uncertain process enters recovery.
Approved preparation can resume that same session once to collect its
report. The stop itself spends no follow-up and cannot authorize a third turn.

Ordinary reviewers receive evidence tied to their current review request: the frozen manifest, structured plan and approval receipts, lane yields, integration records, and applicable verification evidence. Missing or stale evidence remains explicitly unavailable. Reviewers inspect workspace content read-only against the manifest; a recorded hash alone is not proof of the file contents. Selected checks that await code approval remain pending. The standalone formatting restrictions for submitting a role report do not prohibit separately authorized ordinary review inspection, and do not expand setup or runtime-probe authority.

The exact approved structured plan determines ownership mode. A default single writer has no explicit lane-yield or integration receipt; those records are not applicable. Configured lanes require matching records, and missing or mismatched records remain unavailable. Candidate-writer evidence ties the review request and snapshot to a completed service freeze, its consumed candidate report, and the source generation and session. The completed freeze is a historical record. The reported exit quiescence and writer conflicts are a current evaluation of service records, not a new historical validation receipt or a live process probe. Missing correlation or false or absent recorded quiescence remains unavailable. Manager conformance prose is a submitted assertion accepted under service checks, not native-quiescence evidence.

### Replace a reviewer

If a code reviewer, final verifier or repair reviewer exits without a
verdict, open **Queue → Needs you → Review in Decisions**. Under **TRIP
decisions**, choose **Replace reviewer** when offered. Inspect the failed
request, saved result, previous charges and remaining allowance. Give a
reason and authorize one independent review only if you want to spend
another delivery on that same work.

A dedicated repair recheck has a separate allowance. The overall task cap
still applies. Extending a budget does not send a request. A changed result,
a live reviewer, an uncertain delivery or a recorded verdict can prevent
replacement. If a reply is lost, check the saved request before resending.
The original request ID and contents let the service recognize the retry.

## Single agent workflow

One verified writer handles the whole task in a **Separate workspace**.
Choose **Task settings** on a new task to review the writer and any optional tests.
Use [Single agent setup](PROJECT_SETUP.md#single-agent-setup) to check a new
writer or settings. A draft or queued task can change workflows until its
first start. After a change, choose **Queue task…** on the draft to
check it again. Once work starts, create a new task to switch workflows.
Templates and schedules keep their own revisions.

The run moves through **Agent work**, **Result** (the agent submitted a
structured result and AgentPane waits for its processes to stop before capturing
the worktree), **Checks** (only when checks were selected) and **Your review**.
Each selected check is required. Review the exact command before choosing
**Allow one check** or **Allow for this task run…**. **Deny** blocks that check.
If the configured program is missing or cannot run, restore it at the
shown path and check its execute permission. A wait before reservation
leaves the approval unused. AgentPane rechecks the result, inputs and
permission before automatic work continues. For a shell command, the
configured program is `/bin/sh`. A missing tool inside the script can
still produce a failed run. Read the exit status and output.

If a check shows **Unavailable**, review its saved evidence. A successful
exit without a record of the inputs cannot count as a pass. AgentPane
waits before starting another selected check or offering the result for
acceptance.

If **Checks** says **The command never started**, any one-time approval for
that attempt is spent. Review the saved files, command and folder. Restore
the reviewed files if they changed, then choose **Allow one check**. An
earlier task or run permission cannot start this check again. If the command
ran and failed, read its output before choosing **Allow one more check**.
If AgentPane cannot tell whether the command started, review recovery in
**Diagnostics** and wait for confirmation before trying again.

The result panel shows the agent's summary and per-criterion evidence, labelled
as the agent's own report. **Accept result** completes the task only when the
service offers it for that exact result and captured candidate; if the result
changes approved instruction files, accepting also accepts those changes. An
agent exit, its report text or passing checks never complete the task.
In the Mac app, choose **View changes** to compare the saved result. A line
comment stays in a draft until you send feedback. Saving a ticket note records
it in the ticket history without asking the writer to do more work.

### Deliver an accepted result in either workflow

For a separate workspace, acceptance keeps the result in AgentPane and leaves
your original folder untouched. Open the completed task’s **Changes** tab.
Choose **View accepted changes** to compare files. A separate task branch
keeps the work local until you approve publication. Review all outgoing
commits. Choose **Push and create PR** on an unchanged target. After
[reviewing a target change](TASKDECK_LEDGER_DELIVERY.md#when-the-target-branch-moves),
confirm the push and PR creation separately. A new revision must pass its
own verification.
Choose **Push update to this PR** to publish that revision. Review the current PR
before you choose **Approve and merge**. See
[delivery limits and recovery](TASKDECK_LEDGER_DELIVERY.md#delivering-a-result).

Choose a new folder outside Git projects and AgentPane’s data folder.

- If you [included unfinished edits](PROJECT_SETUP.md#include-unfinished-edits),
  **Save changed files…** saves the agent’s changes against the input
  commit. Keep the originals. You need them to rebuild the whole project.
- Otherwise, **Save project copy…** saves the accepted project.

The folder contains `Files` and a `Changes.json` record of the starting
commit and removals. When the original Git history is unavailable,
the record lists unverified absences separately and leaves the comparison
and removal list unset. The copy includes binary files, executable
permissions and safe relative links. It excludes Git history. If a link or
permission cannot be preserved safely, the app stops before publishing the copy.

**Save patch…** writes supported text changes to a new file outside
your projects and AgentPane data. Private setup files stay out of the
patch and project copy.
Use your Git app to apply the patch to a clean copy of that commit. If the
change includes binary files, links, unsupported permission changes or exceeds
the size limits, AgentPane explains the problem and saves nothing. For an
original-folder run, the edits are already in that folder. For a separate
workspace, a dependent task waits for a confirmed merge and a local
starting commit that includes the changes. Update the starting branch
yourself if it is behind the merge.

### Single agent follow-up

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
restart and acceptance in AgentPane. This installation checks your exact profile
before activation. For an eligible separate workspace you can start with
local checks and use the first task to observe delivery.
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

## Manager controls

Choose the Manager as part of a TRIP team before work starts. Select a
saved preset, **Current team** when available, or **Customize team…**. Changes to a preset leave existing tasks and active sessions alone.

Open the task and choose **Decisions** for pause and cancellation.
**Pause now** and **Cancel task** affect the whole task. Wait for
confirmed process exit before assuming the folder is free. If a previous
Manager-only stop left a hold, **Continue manager** releases that hold when
eligible. It leaves other holds in place. Releasing a hold can lead to paid
work and does not by itself confirm the session resumed.

Existing stop and replacement records survive restart. They retain their
original settings and authority. A replacement requires current evidence
and confirmed exit of the earlier process. A quiet terminal is insufficient.
See [interrupted checks](PROJECT_SETUP.md#interruptions-during-preparation)
for project preparation issues.

## Manage unattended work

On the project board, open **Queue** to see the whole queue,
including agent checks. A ready task still needs a final check of access,
files and capacity. Missing provider usage means the limit is unknown.
**Prepare only** stops before launch. Choose **Continue** in
Decisions when you want the agent to start.

Choose **Run limits → Use run limits for this project**, then **Review
changes → Apply run limits**. These controls stay in effect across restarts.

- Limit automatic starts, including tasks with Full access and automatic
  agent checks. A start counts when the service reserves its workspace.
  Manual preparation leaves the count unchanged. This is a task count.
  A single task may use many model requests.
- Set a consecutive failure limit. Each counted attempt contributes once.
  A failed launch, failed check, provider failure or recovery stop can count.
  Reaching result review or passing an agent check breaks the streak.
  Once the limit stops the queue, review the cause and reset the counts,
  raise the limit or disable the controls to resume.
- Allow one or two automatic tasks at a time. This can further restrict
  [Task limits](#service-rules-for-parallel-work-and-review). Lowering
  either setting leaves running work alone.
- **Pause automatic starts** stops new automatic reservations.
  **Pause new builds and tests run by AgentPane** also holds approved checks.
  Running commands continue. Agents can still use their permitted tools.

Open **While away** to compare current task states with the last departure
from the app on this Mac. **Track from now** sets a starting point.
**Mark as read** advances it. Opening a task leaves unread changes intact.
The summary compares two points in time. **Still open · Unchanged status**
keeps unfinished tasks visible even when their status did not change.
See **Activity** for events between those points. A provider may be waiting
inside its terminal without a notification. Open **Watch** to check.
Before leaving, confirm the Mac can stay awake and check the actual work
folder for startup requests. A task waiting for input can retain its place
and use a slot. Other eligible tasks can proceed within the remaining limits.

## Review requirement evidence

On a task with a saved result, open **Overview → Checks by requirement…**.
A matching pass needs the same result files and selected checks, plus
coverage that matches a single requirement exactly. If two requirements
have identical wording, verify each separately. A claim in a report,
a manually linked run or a screenshot leaves the requirement unverified.

Expand the saved result to check its identity. The view explains when a
pass still applies, when a run was repeated and when a previous result
no longer matches. History comparisons are limited to recent runs.
**Link evidence** keeps a reference on this Mac. Keep the original file
in place. **Remove link** leaves it untouched.

**Draft regression check** copies the requirement into an editable task.
When the Single agent project offers that same test, the draft selects
only that test. Review the selection after changing agents. TRIP proposes
its checks during planning. Saving a draft starts no work.

## Task page and Watch

Select a card while work is running or after it finishes. The same page
shows the request and its current status.

- **Overview** shows the next step and checks. Open a current TRIP plan
  or review under **Reports** to read it or choose **Save HTML…**.
- **Changes** shows the saved files. **View changes** opens the full diff
  in a separate window when a comparison is available.
- **Reports** groups the workflow’s reports and [documents submitted by agents](#task-reports-and-documents).
- **Activity** shows recent sessions and reports. Use **History**
  for older records.
- **Context** shows task instructions and [project memory](#project-memory).
- **Decisions** opens approvals, controls and recovery. **Task settings**
  contains the workflow, dependencies and sources.

**Watch** appears when the task has live sessions. Select the Manager pane
for questions or steering. A supported **Terminal** lets you **Take keyboard**.
Choose **Finish typing** before switching tasks or leaving. Select the task
title to return to the task page. **Back** (⌘[) returns to the previous view. **Activity** is read-only. Use plan or result
feedback if the Manager cannot take input.

A rechecked structured Codex Manager on CLI 0.178.0 accepts text in its native
terminal. Older structured sessions show activity only. See
[Manager support](TASKDECK_MANAGER.md). Typing does not approve a plan,
authorize a tool request or accept changes.

### Session control and delivery records

The existing attachment connection holds a short, renewed input lease for you only after its exact revision-bound acquire succeeds, and serializes bytes through the exact session and process generation. Another viewer or automatic guidance delivery cannot write through the same lease concurrently. A blocked acquire, ownership loss, or stale acknowledgement remains view-only and never silently reacquires or takes over control. Choose **Finish typing** after answering a prompt so automatic guidance can proceed.

A current manager code-review transition proposal suppresses further frozen-candidate reminders while its native turn finishes. This checks the exact manager generation, source phase, task version, plan, and candidate; it does not authorize transition before verified idle or process quiescence. Stale proposals do not suppress the reminder.

Where **Queue guidance** is offered, AgentPane submits the message once. The message stays queued while a viewer owns input or while native work is active, and is delivered automatically after matching native submit/stop evidence and known helper descendants have exited. Claude must explicitly report empty background-task and scheduled-wakeup registries; missing or nonempty registries keep guidance queued, including after denied commands. Outstanding permission requests also prevent automatic delivery. For an exact pending service-owned Manager obligation, an otherwise current native turn whose latest real Stop has incomplete tool-hook bookkeeping may receive one service-initiated SIGINT stop request, distinct from verified native idle; the service still requires current generation, credential, invocation, candidate, permission, input, guidance, control, recovery, and whole-process-quiescence fences before it can retain-resume or transition. The atomic claim and the signal path are one-shot: another interrupt entry point does not send another signal, and drain reports the request separately as already pending. Completed checks/final-Explorer evidence and a completed final handoff are also held until the exact current Manager is either at a verified idle boundary or has exited with positively recorded whole-process quiescence; evidence recorded during a live busy turn is not consumed early. The stop has no timeout-based escalation and grants no blanket permission. If the process does not exit within the durable graceful-stop deadline, it enters explicit recovery with revoked role credentials and exact process controls; the service never fabricates idle, delivery, acknowledgement, or completion. Retained resume preserves the saved native invocation and its identity. The host-restart path adds a fixed interruption notice to its separately recorded delivered text so the agent verifies in-flight effects before repeating a command; ordinary resume does not add that notice. The Manager loads current obligations and queued notices from role context. Guidance uses a framed terminal paste and a separate Enter under the same input lease. Only matching native submission evidence advances it to submitted; only the role acknowledgement advances it to acknowledged. AgentPane shows queued, written, submitted, and acknowledged states separately.

At final handoff, Claude must exit before Review. The service checks the
current report, the approved candidate and the idle session. A trailing
subagent completion or idle notification is allowed. New work or an active
keyboard lease delays shutdown. The service revokes the session credential
when it requests the stop, then waits for the process group to exit.
Earlier checks can still use the same live Manager.

Open **Messages to the Manager** and load any remaining pending messages.
For a queued message, choose **Edit message → Save changes** or **Cancel
queued message**. Both actions check the current task version and message
revision. If cancellation wins, the next eligible message can proceed at a
safe pause. If delivery was already reserved, refresh to see its progress.
Generated reminders, messages for earlier Managers and reserved or submitted
messages are read-only. A paste alone cannot confirm submission. For an
uncertain outcome, open the delivery session or History before acting.
Choose **Show more pending messages** to extend the list while editing.
If the message changed, copy your draft before reopening the message.
Choose **Show completed messages** to page through cancellations and
acknowledgements separately.

In **Decisions → Task notes**, **Save note on task** saves a note, including on completed tasks. Comments do not send agent instructions, approve work, or advance a workflow. A draft with comments is retained as task history and cannot be deleted; use Archive when available. The task timeline reads durable records across attempts, independently of the recent global activity window; **Load older** retrieves earlier pages. Events retain their actor, time, and attempt, with links when a corresponding report, check, or review is available. Events without a recorded task association are omitted rather than assigned by inference, and the view discloses that historical limitation.

Guidance edits, cancellations, and comments keep an exact saved request identity while the result is uncertain, including across a reload. Refresh and inspect the task before retrying. A retry resubmits the same saved request. A definite refusal of a first submission permits a correction. Refusing a replay does not resolve the original request’s unknown outcome, so its saved identity remains until a confirmed result settles it. Two separately submitted identical comments remain separate notes.

Ordinary authenticated role context exposes the newest activated Explorer decision
for the exact attempt and current candidate as `current_explorer_evidence`, with
its reporting generation and a `pending` or `quiescent` state. The full recorded
summary and up to 256 KiB of evidence text accompany that decision. An explicit
`evidence_truncated` flag and `evidence_total_count` identify omitted items, which
remain available to you in AgentPane. Roles must disclose the omission,
avoid claiming complete consumption, and request the missing evidence through
guidance from the user. Only the user can inspect the app. Roles must
not access the user control channel. The bounded historical decision list retains
metadata without outcome text; older or different-candidate findings do not
satisfy the current obligation.

During planning, after the reporting Explorer generation has exited and every
one of its sessions has positively recorded process-group quiescence, AgentPane
queues one findings notice per decision and current effective running Manager
generation through the existing guidance path. A submitted current plan takes
precedence, and an absent or exited Manager keeps its existing dispatch or resume
path. The notice does not bypass input ownership, native readiness, permissions,
holds or recovery. Availability, notice delivery and acknowledgement do not prove
consumption or approval: the Manager must read the available findings, disclose
any omitted evidence and ask you for guidance, and cite the relevant findings
and their consequences in a new structured `plan_ready` report without claiming
complete consumption of evidence it has not received. Plan review,
your approval and implementation authorization remain separate gates.

Projects can opt in to **Remind agents to submit reports** in project settings. The default is off. An eligible planning manager, activated Explorer, plan/code reviewer or default-lane implementer may receive a reminder after a trusted, safely ended native turn if its required structured report is still missing. Final verification, setup/probe sessions, other manager phases and non-default implementation lanes are excluded. A blocked or other admitted current report satisfies the obligation; a guidance acknowledgement does not replace a report.

Each role generation has two reminder reservations for its entire lifetime, including resumed sessions. Reservations are durable and remain spent after cancellation or uncertain delivery; duplicate observations of the same accepted turn do not reserve again. Reminders use the existing guidance path and respect pauses, holds, permissions, input ownership and current report/turn identity before both paste and Enter. A definite refusal before writing cancels the reminder and restores only its unchanged idle reservation so later ordinary guidance can proceed. After a possible write, delivery remains uncertain and is never retried automatically. This feature neither fabricates native readiness nor makes failure recovery automatic.

For an unstarted task, **Task settings → Workflow** shows the saved
selection. Use **Current team** in the workflow editor to choose the
project’s team. **Save workflow choice** returns changed queued work to
Drafts. Review the new settings before choosing **Queue task…**.
If the save result is unclear, refresh and inspect the task before retrying.

Open **Decisions** to continue, pause or cancel where available. **Run next**
requests one coordinator action and then pauses again.

To stop without accepting a result, see
[End a task before acceptance](OPERATIONS.md#end-a-task-before-acceptance).
An ended task keeps its history. Its dependents stay blocked until you
decide how to proceed.

For the admitted Claude Code 2.1.289 contract and the isolated Claude Code
2.1.347 and 2.1.351 Managers, automatic guidance uses a
JSON-encoded text envelope so slash commands, mentions, shell prefixes and image
paths remain guidance text instead of native terminal actions. The original
body remains unchanged in AgentPane and audit. Before writing, the service
records the exact submitted form and its digest with the session, transcript
epoch and resume invocation; the encoded form must fit the existing input limit.
A matching native submission advances only that delivery, and acknowledgment
requires the same current invocation. A recorded submitted form is immutable.
Older deliveries without an encoded snapshot still match their original raw
body; uncertain deliveries are never transformed and resent. Unsupported Claude
bindings fail before writing; only the terminal-based Codex adapter uses paste for queued messages.

When an agent asks a question or reports that it is blocked, the task waits for you. Where supported, **Send reply** targets the exact Manager session that asked the question. In an interactive structured Codex session, type your reply in Watch. Other waits have no reply form. If the same agent then sends a newer, usable report, for example a finished plan, AgentPane releases the wait by itself exactly once and continues from that report; you do not also need to choose **Continue**. The wait stays in place while a permission request, keyboard control, an unconfirmed guidance delivery, a recovery, a pending control, or another unread blocked report still needs you. Only an agent's newest report can hold its task: older questions it has already moved past are retired once and recorded, so **Retry** or **Continue** never brings an answered question back, and a report made while the task waited stays available afterwards instead of being treated as stale.

A supported, attributable provider failure places a durable hold on automatic work for the affected
role and lane. Claude may report subscription allowance rejection as `rate_limit`;
that hook does not identify the quota or reset time. Rate-limit and overload
failures use a 60-second app cooldown, not a provider reset or availability promise;
other failure kinds require you to fix the cause and choose **Lift AgentPane hold…** on the agent's session. The hold remains visible after the session exits.
It does not turn into a generic coordinator-failure recovery item, and unrelated
eligible work can continue.

**Continue** and **Run next** retain their pause behavior but do not clear this
hold. **Retry** and rework cannot create another attempt to escape it. Releasing
a hold does not start an agent, send input or establish that a session is idle;
automatic work that was already authorized may become eligible at a later step.
If the release response is uncertain, refresh and check the current state before
retrying. An accepted newer turn supersedes that session's older holds, and an
explicitly approved role replacement retires the replaced role's holds. Stop and tool
activity alone do not clear them. Failure attribution and identifiers appear in
**Technical details**. The cooldown is AgentPane's own restriction, not a claimed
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
appear in past sessions under **Watch → Sessions**.

A Codex manager turn sometimes ends without a completion hook for every tool it started. AgentPane then treats the turn as finished only after the service has checked, for the manager's exact current session, credential, invocation and hooks, that nothing else is pending (permission, keyboard control, uncertain guidance, control, switch, restart, recovery, capture or check) and the process inventory shows the manager idle. A completion hook that arrives late for a tool from that turn counts as bookkeeping; any new work keeps the turn busy. Elapsed time or a quiet terminal is never used. Queued guidance, such as your answer, is delivered only after that boundary, and it counts as submitted only when the manager's own prompt-submit event carries exactly its text.

### When progress stops

Open **Overview** for the waiting reason, who can act and the last
recorded step. Reports, decisions, deliveries, reviews, recovery and phase
changes count as steps. Terminal output alone does not advance a task.

If automatic progress repeatedly fails, review the task or open **Settings → Diagnostics** for service issues. The service records each distinct failure
once while it retries. The issue clears after the step succeeds.

A task’s saved settings and the effective settings of a running session can
differ. AgentPane records the task, attempt, role, generation, configuration
revision and immutable launch settings. Verification belongs to that exact
scope. A new provider or model never silently changes a live generation.
Previously recorded replacements require the correct evidence, checkpoint,
handoff and proof that the old generation stopped. For read-only roles the
service also checks that no review, permission, delivery, recovery or other
conflicting work still depends on earlier settings. A spent review stays
spent and cannot approve a different revision.

### Review a plan

In **Decisions**, choose **Open full plan** to read the plan. If it changes,
**Show the current plan** replaces the earlier text. If the decision ends,
the unchanged plan can remain visible for reference. Reading grants no
approval. **Request plan changes** sends feedback to the Manager.
AgentPane shows any additional paid review before confirmation. The revised
plan needs an enabled project check and independent review.

With the usual prompts, **Approve plan** and **Allow file changes** are separate
decisions. Full access lets AgentPane record both steps for the independently
reviewed plan. AgentPane rechecks that the permission matches that plan.
Requesting rework records feedback in a linked attempt. Approval can carry
over only when task scope and the complete team configuration are unchanged.

If an earlier plan reached Checks with an approved code review and no
required check, add a command under **Project settings → Tests** if
needed. Explain the missing check and choose **Request a new plan…** in
Decisions. The linked attempt starts from the reviewed files and requires
a new plan, check selection, reviews and your approval.

### Extra reviews after a target change

Open **Review target changes** and check **Review capacity for a replacement**.
Plan, code and final reviews each have an allowance. The total limit applies across all
three. A paid resume counts. A delivery with an unknown outcome still uses
capacity until the service can confirm what happened.

For example, suppose your remaining plan and final reviews cover the next
task, but you have no code reviews left. **Add missing rounds** adds one
code review. If the combined calls exceed the total limit, review the
minimum and choose **Set task review limit** separately. Raising that limit
does not add individual rounds. You can also choose **Keep on hold**.

A linked TRIP task inherits the remaining reviews and the earlier charges.
It needs one plan review, one code review and one final review to start.
Only the replacement can use those reviews. A dedicated recheck stays
with its original repair.

Creating the replacement ends Full access on the original task. Cancelling
the replacement keeps the original on hold and leaves that grant closed.
Review setup and permissions for the new task before you start it.

## Task reports and documents

Open a task and select **Reports** to see the Single agent result or
the current TRIP plan and reviews, along with submitted documents.
Check the role, date and revision when two files have the same name. Use **History →
Reports** for earlier runs. Select a report there to see just the documents
submitted with it. A **Superseded** copy shows what the agent submitted at
that point.

Select a document or a link next to an agent’s message. AgentPane prefers
the copy saved with that exact report. **Current workspace file** means
you are viewing a file that can still change. A mention alone does not
save a copy. If a link no longer works, look in **History → Reports**.
If there is no saved copy, ask the agent to attach the document.

Use **Preview** to read the document. Switch to **Source** to select and
copy text or open a web link.
Press **⌘F**, then use **Next** or **Previous**. Choose **Open in new window**
to compare a report with **Changes → View changes**.

Choose **Save As…** and a new filename to export the source. AgentPane
accepts `.md` or `.markdown` for Markdown and `.html` or `.htm` for HTML.
It never replaces an existing file. Built-in reports also offer
**Save HTML…**. After saving, use **Copy Path**,
**Show in Finder** or **Open copy in another app** on that copy. Only open HTML
from a source you trust in another app.

### Attaching a report

Ask the agent to attach a Markdown or HTML document to its task result.
For example, the reporting tool accepts this optional field in `metadata`.

```json
{"documents":[{"path":"findings.md","content":"# Findings\nAll checks passed."}]}
```

Inline documents stay in the task database and require no Git commit.
Use a relative name such as `auth-audit.md`. A name that AgentPane
blocks for workspace reads can still label non-sensitive inline text.
To submit an existing permitted workspace file, omit `content` and provide
its path. That file still goes through normal change review. Keep secrets
out of reports. Each submission accepts up to eight UTF-8 documents.
Inline content is limited to 32 KiB each and 64 KiB total, with the escaped
report argument under 128 KiB. Files can be up to 256 KiB each. All
attachments together must fit in 512 KiB. Provider message limits also apply.

## TRIP verification

Before AgentPane reserves a run, a missing executable leaves the task
waiting. Restore the file and its execute permission at the shown path.
An approved automatic check can then run once the selection and files
are verified. If Full access still covers the check, AgentPane verifies
the workspace and grant again without asking for another approval.
If a manual request failed before reservation, refresh
**Checks** and review the current run before requesting it again.

If **Checks** confirms a check never started, use **Retry** when offered.
AgentPane verifies the current selection, candidate and permissions again.
Retry grants no permission. A one-time approval may already be spent.
Review any new request separately. If the command ran and failed,
review the result before requesting changes. If launch or output capture
is uncertain, review recovery in Diagnostics. A plan approval, permission
to change files, authorization to run checks and acceptance of the saved
result are separate decisions.

TRIP preparation asks you to review at least one project check before
saving a new team. If an existing project has no commands, add one under
**Project settings → Tests** before queueing the task. The reviewed plan
selects the relevant checks, acceptance criteria, inputs, working directories,
timeouts and invalidation rules. If the plan omits an applicable check,
ask the Manager to revise it before approving.

Open **Decisions → Checks** to inspect commands, selections, permissions and current or stale evidence. Editing project commands creates a configuration revision. Historical configured suites and receipts remain available as migration inputs; their presence never grants permission to run them under a new plan.

While another check is outstanding, open **Decisions → Checks → Selected checks**
and expand **Run this check again** on a passing check. Review the command,
folder, candidate and prior run. With a matching reusable permission or
project rule, choose **Run the approved check again**. For one-time access,
choose **Allow one more check** first. That grants permission only. Refresh,
review the pass again and choose **Run the approved check again**. If the
reply is lost, inspect the saved operation and run before trying again.
If another check is waiting for permission, that decision stays open.
You can rerun the passing check while you consider it. If the rerun fails,
the task shows that result first. Any permission you gave the other check
stays saved. Wait for any active check to finish and resolve other holds
before requesting a rerun.

For the same candidate and selection, the latest saved result for each
required check counts even if the clock changed. Earlier results remain in
History. A checks waiver can let a settled failure stand. It cannot stop a
running check, settle uncertain output or replace other review decisions.
Wait for a running check to finish. If AgentPane cannot confirm it stopped
safely, open **Diagnostics** and review recovery.

After recovery confirms that an interrupted check stopped and its output
closed, the run stays interrupted. It cannot count as a pass or restart
automatically. Continuing with this result requires a separate checks
waiver for the current revision. A successful exit with missing input
evidence also leaves checks incomplete. Review the saved run in **Checks**.
An earlier pass cannot replace the missing evidence.

A check executes only after its actual command and scope are approved. Choose **Allow one check** or **Deny**. For eligible commands, review **Allow future checks in this project** before choosing **Create project rule**. A reusable rule is available only when the structured executable and arguments can be represented safely; its preview explains the executable family, argument coverage, and scope. Shell syntax and unsupported wrapper forms require exact approval. Rules can be revoked, and a matching rule never selects a new check or bypasses the reviewed command, current candidate, working directory, or input-freshness requirements.

Service-run check grants are separate from native agent grants. An approval made for a sandboxed Codex or Claude action does not authorize AgentPane to execute that command itself. The service holds the one build slot, checks writer quiescence and the frozen candidate, and records command, inputs, configuration, elapsed time, and result. Unaffected evidence can be reused; changed inputs invalidate the relevant checks. A passing build or review alone cannot satisfy the manager's request-verification gate.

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

<a id="human-gates-and-continuation-authority"></a>

## Your decisions and continuation authority

Open **Task settings → Dependencies** to add or remove dependencies while it is still a
draft or Ready and has never started. Removing a dependency means the task can
proceed without waiting for that task's accepted changes. Dependencies are fixed
after an attempt starts; archived drafts must be restored before editing them.

Unused drafts offer **Delete draft** in task details. Review the confirmation
before deleting; deletion removes the draft and its settings permanently while
retaining the command audit. If other tasks depend on it, remove those links in
their Dependencies tabs first. Drafts with saved verification or scheduling history
retain that history and explain why deletion is unavailable; use **Archive**
when available to hide them without deleting history.

With the usual prompts, choose **Allow file changes** after approving a plan.
**Continue** cannot grant that authorization. The request binds the current
task version and approved plan identity.

An active attempt requiring workflow migration exposes **Move to current workflow** after its current configuration and quiescence
checks. A second rescue-Explorer call exposes its own bounded authorization
with a required justification. Neither action can be replaced by generic Retry.

Resume preserves the exact native conversation. **Start a fresh session** creates new work only under the current role-specific authority:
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
retain their original metadata but enter backlog with input required. **Prepare imported task** normalizes eligible older imports before normal Ready
admission. It does not fabricate a completed plan, workspace, review or acceptance.

A changed provider compatibility contract invalidates the affected evidence.
Matching replacement proof can authorize the existing fresh-session recovery route;
it does not make the old frozen session eligible for exact resume. Follow the
current compatibility explanation and existing review/approval gates. A reviewed
contract candidate alone is not a qualified role profile.

## Recipes and reusable project profiles

Choose **Tasks → Templates → New template**. Enter the task text,
acceptance criteria and priority. A template saves literal text, with no
executable substitutions.

If the workflow is missing, choose **Project setup** and
[verify an agent or team](PROJECT_SETUP.md#choose-your-setup-path).
Return to Templates in the same project. You do not need to create a task
first.

- For **TRIP**, choose the current project team, a preset or a team saved
  for templates. If needed, confirm saving a copy in this project. Saving
  starts no agents. Select any tests the Manager must include in the plan.
- For **Single agent**, choose a verified agent, matching project settings
  and any required tests.

Review **Required checks** when editing. If a previous test is unavailable,
choose replacements before using **Remove unavailable checks**. Renaming a
template keeps its test selection.

**Create draft** opens an ordinary draft for review. It retains the exact
template, team or agent settings and checks. Later edits leave that draft and
existing schedules unchanged. Queueing still requires current access.
Templates never grant command permission or result acceptance.

**Schedules** shows the next two scheduled times in your local zone.
Daily schedules repeat every 24 hours and weekly schedules every seven days.
The local hour can change when daylight saving time begins or ends.
Schedules create drafts only. They never start agents or authorize checks.
Former automatic execution schedules remain paused with revoked authority and
historical mode/grant references. They are not converted into active draft
schedules. Create a new supported template or schedule when needed. See
[foreground schedules](OPERATIONS.md#foreground-recipe-schedules) for retirement
and recovery behavior. Comparison evidence retains historical recipe revisions,
occurrences and grants through recorded attempt lineage; held or missed
occurrences do not create fictional runs or usage.

If the project settings change, edit the recipe. Choose a current team
and review the checks before saving it again.
Copy any needed draft edits, archive the stale draft, and create a new draft. An
archived recipe can be replaced by a new recipe. Never-started backlog drafts may be
archived from task detail and listed in History. Restore
returns them to backlog; it does not repair stale pins or make them Ready.

A plan/code reviewer stopped before a native session identity was recorded cannot be exact-resumed. A resume inspection can record current prepared runtime identity without reserving or launching a provider. Once the stopped session, unchanged profile, current frozen review, supported runtime proof, and remaining review allowance all match, AgentPane offers an explicit fresh accounted replacement. Missing proof or an existing native identity does not use this startup-replacement route. The original delivered call remains spent; final verification and other roles are excluded. A later inspection may append the missing runtime observation to rejection history without rewriting the original rejection.

## Accepted turns, superseded reports and permission waits

A trusted accepted resumed turn can supersede its own prior unconsumed blocked or needs-input report only under exact session, generation, configuration, epoch and invocation fences. Supersession preserves the report and correlated audit; it does not fabricate workflow consumption. Releasing a matching resume-failed hold, advancing the task version and retiring invalidated transition proposals occur in one transaction. Independent committed controls and still-current blockers remain binding. Merely starting a process or sending input cannot perform this reconciliation.

Permission decisions, response delivery, native resolution, role report submission, verification and your acceptance remain separate. A native notification or failed turn does not consume a review call or imply a role verdict. See [permission requests and outcomes](PERMISSION_SIGNAL_MATRIX.md#what-needs-a-decision) and [waiting sessions](OPERATIONS.md#permission-notices-and-appearance).

## Workflow and provider comparisons

In **History → Usage**, the dates include the entire
first and last day in the time zone shown. Totals cover all tasks in the
selected project. A task filter narrows visible matches on each page of
search or evidence. Check additional pages if needed.

Choose task or run outcomes,
apply filters, and inspect the evidence behind a group or metric. Task/run
creation dates define separate UTC cohorts; the retained session-usage view has
its own cohort. Exact workflow/provider/model filters match one contributing run
and execution together. A selected task still retains its full mixed or
incomplete attribution, including earlier attempts and archived tasks.

Your acceptance, provider verdicts, repair authorizations, proven repair starts
and infrastructure recovery are separate facts. Selected checks use each run's
recorded matrix, with accepted Single agent receipts pinned to acceptance.
Earlier reruns remain inspectable without increasing the selected denominator.
Missing evidence stays unavailable; these observations do not rank providers or
grant execution, approval or acceptance authority.

Choose **Inspect evidence** for historical attempts. **Open task** opens
the current task separately. Editing filters does not relabel applied
results. If saved state changes, choose **Apply again** before further evidence
reads or pagination. See [comparison scope and limits](OPERATIONS.md#workflow-and-provider-comparisons).

## Observed usage authority

Codex usage is presentation-only evidence from uniquely attributed admitted-version
response records. Counts belong to the accepted managed turn and original
invocation; replay does not reassign them. Session and task totals remain partial
observations, independently of AgentPane's bounded session list. Missing,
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


## Project memory

Select a project and open **Memory → Ledger**, or choose **Context** on a
task. Search earlier reports, checks, decisions and approved notes. Choose
**Open task** to inspect the source, **Add correction** to preserve an
amendment or **Reference in new task** to cite an entry. Confirm older findings
against the current files.

TRIP and Single agent share cited findings and can receive short observations
from accepted work in the same project when the task and file match. Use
**Add correction** on the source to stop sharing that observation. Ordinary
TRIP agents can request more entries. The fresh Final Verifier receives neither
ledger history nor approved notes. Put requirements
in the task or approved plan. AgentPane does not import private CLI histories
into this ledger. See [shared project history](TASKDECK_LEDGER_DELIVERY.md#shared-project-history).

For a Single agent result with selected checks, every accepted check must
match its recorded command, inputs and permission before AgentPane can
share a lesson. An older pass saved without a permission ID can still
support result review, acceptance and delivery when its exact permission
can be verified. The lesson and its source stay out of recall.

In **Context → Lesson delivery for this task**, check which role received a hint
and why it matched. Use **Memory → Lessons** to verify evidence,
compare results or withdraw a finding. See [Manage project memory](TASKDECK_LEDGER_DELIVERY.md#manage-project-memory).

## Project knowledge with explicit provenance

In **Memory → Notes**, select a note, open the version you want to change
and choose **Edit as new draft**. **Save note draft…** keeps the current
approved version in use. Review the new version and its sources. Choose
**Replace approved version** when you want it to take effect. Until then
the draft stays separate.

In **Memory → Lessons**, use **Repeated lessons** to find suggestions.
Choose **Draft project note** on an eligible lesson or select lessons
and choose **Compare → Draft guide**. Check each source and write your own
statement. A guide needs eligible support from at least two tasks. Document
when to use it, prerequisites, steps, checks and when to stop. Save the
draft and choose **Approve this version**. In **Task notes**, turn on
**Guides only**, search and review the version, then select it, preview
the attachment and save. Check any omitted items in the preview. Task
notes share an 8 KiB allowance including source details.

A guide remains advisory. It grants no permissions and installs no skills.
A preexisting note in the guide category without a linked lesson remains
an ordinary note. Removing all lesson links or changing the category
removes a new version from guide search once approved.

Choose **Memory → Notes** to create a project note.
Save a draft and choose **Approve this version** to make it
available for selection. A direct note records your assertion. A source
reference points to the original record or committed file. If that source
is unavailable, the service never substitutes a newer one.

Editing creates an immutable draft revision while the current approval remains effective. Replacement approval names the previous approved revision. Archive excludes the entry from future selection and retains its history. Revalidation records a new scoped source observation; it neither changes the statement nor approves it.

For a project draft, open **Tasks → Project notes**, choose **Task notes**, select the
approved revisions and preview the attachment. Choose **Save task notes…**.
Return to the task and choose **Queue task…**. **Decisions → Task notes**
stores comments separately from these attachments.

A failed attachment leaves the draft available for correction. Attempt admission freezes the selected block atomically with the attempt. Rework inherits exact selectors; changed or unavailable evidence can hold continuation. For rework, **Task notes** offers **Save notes for next run…** and **Save notes and start a new run…** with current parent/result/version checks. Automatic review settlement remains recorded while a knowledge hold prevents child creation or allowance consumption. Material knowledge changes invalidate TRIP plan-approval carry; freshness-only acknowledgement can preserve otherwise eligible carry.

Preview allows at most 16 selections and an 8 KiB wrapped knowledge block. Whole entries that do not fit are listed as omitted; a selection with no fitting entry is refused. Task context retains its 1 MiB limit and existing paging. **Frozen and available in context** describes retained task reference bytes, not provider receipt or understanding.

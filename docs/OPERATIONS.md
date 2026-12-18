# Sessions, recovery, and diagnostics

[Back to README](../README.md)

Examples below use `llmrelay` on PATH. If you have not added it to PATH, substitute the full path to your packaged `bin/llmrelay`. Building a development executable is covered in [Building LLMRelay](BUILDING.md).

## Review a saved result

In **Inbox**, select a result and choose **View changes**. The same button
appears under **Saved files** in **Decisions**. The separate window compares
saved files against the task's original baseline, even if the checkout has
changed since submission. Choose a file, switch between unified and split
views, search, or adjust the display settings.

For a result eligible for rework, select line numbers to draft comments.
Review them under **Comments** and submit them with the rework request in
the main window. Drafts stay in memory. Opening the window or adding a
comment does not send feedback or change the files.

The inline viewer supports UTF-8 text up to 512 KiB per side, 20,000 lines
and 16 KiB per line. Larger files and binary data retain their file summary.
If the result changes, reopen **View changes** from the current result.

## Check a CLI update

Choose **Providers → Overview → Compare CLI versions**. Select Codex,
Claude Code or AGY, enter the proposed version and click **Check update
compatibility**. The preview compares local service metadata for TRIP and
Single agent and lists projects to review. It never installs a CLI or
requests a model turn. After an update, check sign-in and verify the
affected profiles before starting work.

For an already installed version, use the same comparison to find affected
projects. **Check AGY status** checks sign-in and Gemini quota separately.
If account checks succeed but the installed version has no reviewed runtime,
you can save the profile and use a reviewed version for project verification.
Repeating login or folder trust cannot add support for a new CLI version.
If Codex reports an incomplete installation, install the complete matching
macOS package and check **Providers → Overview** again. A standalone executable
can pass sign-in checks while missing the helpers needed to start a task.
See [local inspection](PROJECT_SETUP.md#providers-local-inspection) for coverage.

## Start here when something needs attention

| What you see | What to do first |
| --- | --- |
| The dashboard will not sign in | Choose **Open dashboard** in the companion, or use the current one-use link from a foreground terminal. A clean URL alone does not sign in another browser. |
| A task is Ready but has not started | Check whether the project queue is paused, another task is using the repository, or the app shows a missing prerequisite. |
| An agent asks for folder trust or terminal input | Open its output and take keyboard control. Read and answer the prompt, then release control with **Ctrl-]**. |
| A task needs a decision | Open **Needs your attention** and follow the action for that task. |
| A request timed out or its result is unknown | Refresh and inspect the current result before submitting it again. |
| Work is waiting after restart | Open the task and use **Resume after restart** or the recovery action offered. |
| An agent appears finished but the task is still active | Read the task's reason. Terminal text alone does not confirm completion. Use an explicit stop or recovery control only when appropriate to the displayed state. |

Closing the browser or output view does not stop work. Use task controls for
pause/cancel, and `llmrelay stop --drain` for a planned service shutdown. Wait for
confirmation that processes have stopped before treating shutdown as complete.

A **session** is one agent conversation. **Recorded output** is its saved text.
When a technical detail says **quiescent**, it means the relevant processes have
been confirmed stopped. Missing history or an uncertain process state can prevent
resume; the app should explain the next available action.

The sections below retain detailed recovery rules for troubleshooting. For a
first task, use the [README walkthrough](../README.md#create-a-useful-first-task).

## Background service and menu bar

Open the packaged `LLMRelay.app` to manage one instance. New installations use
`~/Library/Application Support/LLMRelay/Instances/Default`. To select another
instance, launch the app executable with `--data-dir /absolute/path`. Verify
the path before installing or starting the service.

When the service connects, **Inbox** opens with tickets across projects.
Select a project in the sidebar to narrow the Inbox or **Project board**.
Choose **All projects** to clear the scope. **New ticket** uses the selected
project or asks you to choose one. **Browse → Tickets** includes archived work.
Use **Settings** at the bottom of the sidebar to choose System,
Light or Dark appearance.

Select a ticket to see the files and checks recorded for the result. A saved
inventory can include unchanged files. Choose **Decisions** for the full
evidence, plan approval and permission to change files. **Accept result**
asks for confirmation and never merges the changes. **Show on board**
selects the ticket in its project. Selecting a card opens the ticket. Use Back to return.

Select an agent on the timeline to open its session. Elapsed times cover the latest
observed run from start to the last update or current snapshot. They can
include idle time. The service keeps a bounded list of sessions. Use **History**
for earlier activity. In **Sessions**, choose **All sessions** to clear the
project, task and agent filters before checking the **Approval inbox**.
Choose **Read recorded output** to inspect the transcript and follow live
output when available. **Queue guidance** sends instructions to the running
Manager at a safe pause. It grants no permission.

In **Overview**, search tasks, check **Needs attention** or select **Running**
to see sessions, including conversations. Overview descriptions are limited to
8,192 characters and the overview response to 8 MiB. Use the sidebar to open
the full work area. Native service requests and responses are bounded at 1 MiB
and 16 MiB respectively, including framing. If a view fails, refresh and check
service status. Use **Open dashboard** for larger views or older services.
Drain work before replacing a running service.

If the app shows **Unconfirmed request**, refresh and inspect the affected
item before submitting more work. Where offered, check the conversation
receipt, reconcile provider checks or review and resend the exact saved
request. The app never retries a change automatically. After a service restart,
inspect the current state manually. **Remove saved request…** clears the local
record only. It cannot undo work or establish that the service refused it.

After a lost response, choose **Check request status**. For a general
request this refreshes the workspace. Check the affected project or ticket
before deciding whether to resend. A missing result can mean the change
already happened. Removing the notice cannot cancel the original request.

In **Conversations**, **Check request status** looks for a receipt.
If a setup receipt is missing, **Retry saved setup request** checks again
before resending the same request. **Reconcile process state** checks for
process exit while keeping the original request. If the service confirms
that the conversation is history only and its reservation has been released,
**Retain uncertainty and allow separate work** saves the request and receipt
privately. This leaves the original delivery unresolved and lets you start
a separate conversation.

Use **⌘F** in **Inbox**, **Project board** or **Overview** to search and **⌘R**
to refresh. Wait for the local save indicator before leaving a draft.
If a draft belongs to an older project or service, review and copy any text
you need before discarding it. Closing the
window with **⌘W** leaves the menu bar available. Choose **Show workspace**
(**⌘1**) or click the Dock icon to reopen it. The app checks status every
five seconds after a successful check and backs off after failures. Background
checks keep unchanged workspace controls in place.

Choose **Set up and start** on first use. Installation
copies the executable into an owned per-user installation and does not launch
agents. **Start service** checks the private connection folder, requests a
launch and waits up to 20 seconds for a reply from the installed process.
LLMRelay recreates a missing temporary connection folder at startup, including
when starting at login. It will refuse an unsafe folder or an unrelated file
at a socket path.

If you see **Service update needed**, finish active work first. Choose
**Stop service** if the service is running or an earlier start
request is still active. Choose **Update service**, then **Start service**.
Your instance and task history stay in place. If you previously used start at
login, enable it again after replacing the service.

If the service exits before it is ready, expand **Startup error** and use
**Show diagnostics folder**. Check the latest entries in `service-error.log`.
If a process is still starting, refresh status before retrying. A timeout
does not stop the process or reset the data folder.

**Enable start at login** affects future login only. It does not start
current work. **Stop service** records stopped intent before drain,
so a deliberate Stop stays stopped at the next login until you explicitly Start
again. Disabling login startup does not stop a currently running instance.
Before stopping or quitting, LLMRelay checks for sessions and checks in progress.
If work may be interrupted, review the warning before continuing. **Stop service**
leaves the window open so you can restart it.
**Quit LLMRelay** (⌘Q) drains active work on the selected instance and waits
for the host to stop. This also applies to a host started from a terminal.
If the stop cannot be confirmed, choose **Keep open** to check its status.
**Quit app only** leaves the service state uncertain.

If installation fails, check the error shown in the workspace. Installation
accepts current and supported older databases without upgrading them. When a
database is incompatible, use a compatible build to access its history or choose
**Recovery steps → Start fresh…** when available and confirm **Create empty workspace**. The app displays both paths
before creating a separate private folder. The old instance stays intact.
The app and CLI remember the new default. Choose **Set up and start** in the new instance. Use `--data-dir` to return to the
original folder. Finish pending installation or login changes before switching.

If a request is unconfirmed, switching stays locked. Keep the original workspace
and choose **Check connection**. This leaves the request intact. When connected,
choose **Check request status** before deciding what to do. **Copy recovery
details** copies reference numbers and service status without request contents,
paths or logs. If the service exited with a start request still open, check the
diagnostics first. **Stop service** clears that request before another start.

If a login change is interrupted, status shows the current effective startup
setting and the unfinished Enable or Disable operation separately. Use **Finish
enable start at login** or **Finish disable start at login** to complete the
original choice. The equivalent terminal command repeats that same direction;
an unfinished operation must be reconciled before changing it to the opposite
choice or uninstalling. A staged login publication is retained until its original
login command finishes; uninstall will not discard its ownership record.

Equivalent terminal controls use the same explicit instance directory:

```sh
llmrelay service --data-dir /absolute/path install
llmrelay service --data-dir /absolute/path start
llmrelay service --data-dir /absolute/path status
llmrelay service --data-dir /absolute/path workspace
llmrelay service --data-dir /absolute/path login enable
llmrelay service --data-dir /absolute/path dashboard
llmrelay service --data-dir /absolute/path stop
llmrelay service --data-dir /absolute/path login disable
llmrelay service --data-dir /absolute/path uninstall
```

These are individual operations, not an automatic setup script. Install/replace
and uninstall refuse active or uncertain process ownership. Uninstall requests
drain, then removes only the verified owned installation and matching login file;
it retains instance data, task history, logs, repositories and recovery records.
An interrupted install is reconciled by repeating Install with the same executable.
Changed, foreign or unrecognized files are retained for inspection. A concurrent
Start or replacement invalidates uninstall's exact installation, intent and host
binding; it must refuse before stopping the newer host or removing its installation.
Repeated Stop preserves an already-stopped interrupted installation's recovery
identity. Check status after any uncertain result before retrying.
If uninstall was interrupted after deleting its owned executable or login file,
repeat Uninstall to finish cleanup. It accepts those already-removed files while
rechecking stopped ownership and the current installation binding; it does not
recreate them or require a login-preference change first.

The service uses a fixed nonsecret environment, including the account's home
directory and PATH entries for Homebrew, `/usr/local/bin`, `~/.local/bin` and
system tools. It does not inherit shell startup files, caller tokens or proxy
variables. Providers must be installed and authenticated normally for that account.
The per-user installation lives under
`~/Library/Application Support/LLMRelay/Services/`; logs stay in the selected
instance's `logs` directory, available through **Show diagnostics folder**.

**Open dashboard** requests a fresh one-use sign-in and opens the browser. The
pending sign-in expires after 60 seconds; requesting another replaces only the
pending link, leaving existing signed-in browser sessions valid. Background logs
and command responses contain no sign-in token. A clean dashboard URL alone is
insufficient for authentication.

Choose **Enable notifications…** to request macOS notification permission.
Notifications contain generic attention text, without task titles or transcripts.
The current attention list establishes a quiet baseline. New supported attention
episodes can notify; unsupported or ambiguous episodes remain in the count.
Clicking a notification opens the native workspace and checks the instance,
episode and current target. If that item has changed, review the current list.
Opening a notification never approves, resumes or executes work.

The companion persists notification attempts and checks pending/delivered macOS
requests after restart. An uncertain delivery is suppressed; a confirmed failure
gets at most one retry. Bounded history, missing status and truncated snapshots
can establish another quiet baseline. This favors avoiding replay and historical
notification floods; it does not promise exactly-once delivery or delivery of
every episode. The dashboard remains the complete attention surface.

For automatic output routing from a background host, run the following from a
human terminal inside the supported cmux application:

```sh
llmrelay service --data-dir /absolute/path pair-cmux
```

Pairing belongs to that live cmux generation and service incarnation. It survives
the pairing command's exit, but cmux or service restart requires pairing again.
It does not change cmux settings or bypass its independent endpoint policy.
If endpoint access is unavailable, use [manual terminal attachment](#attach-from-a-terminal).
Foreground hosting inside cmux retains its existing ancestry checks.

## Requests with an uncertain result

Refresh and inspect the current state before retrying an action whose response
was lost or whose error says its outcome is unknown. A completed TRIP command
retains its original result: repeating its exact request and operation ID returns
that result without executing the action again. Changing the request while
reusing that ID is refused. A refusal of an unresolved retry does not establish
that the original action made no changes.

Database-only TRIP changes save their state, audit entry and result together. A
failure that rolls back that transaction is a definite failure. Setup, runtime
verification, installation and migration also have durable preparation steps;
their files or reservations can remain even when final publication fails. Follow
the recovery action offered for that state. An unknown result is not permission
to repeat a provider launch or discard a reservation.

The Approvals view keeps the original request for an unresolved action, including
across closing and reopening the view. A refused retry retains that request until
its original outcome is resolved. If saving or reading the browser's approval
record fails, the view sends no new action. If the service confirms success but
the browser cannot clear that record, the view reports the cleanup problem
without treating the confirmed action as failed.

Migration and setup-manager replacement can advance the version before final
publication. Their recovery requires a separately authorized request with the
refreshed version and a new operation ID; do not modify the saved original
request to bypass its version check. For manager replacement, recovery resumes
setup discovery with the newly selected manager. See
[interrupted setup and workspace recovery](PROJECT_SETUP.md#interrupted-setup-and-workspace-recovery)
for the corresponding project controls.

## Startup and browser authentication

The dashboard waits for committed state changes instead of refreshing every two
seconds. A separate 30-second reconciliation read refreshes process observations,
lease expiry and other time-dependent data, and recovers missed notifications.
Transient failures use bounded retry delays while retaining the last snapshot.
The existing refresh/reconcile control requests a fresh authoritative read.
Returning to the browser tab or restoring its network connection also requests
a fresh read, updating the open task without submitting workflow actions.
After a service restart, the dashboard resets its cursor to the new service
identity; if its browser session is no longer valid, use the current startup
authentication flow below.

**Needs your attention** and **Approvals** include items across projects; their
counts stay visible in the top bar. Selecting an item opens its exact task,
attempt, session, permission, recovery record or project setup when that
binding is still current, on the task tab that holds it (live output opens the
**Activity** tab). If it changed or its panel is absent, the dashboard explains
the failure and refreshes once; opening an item never executes its action. A
selected recovery record that resolves stays non-actionable instead of silently
selecting another record. Open the task normally from the board, history or the
restart row's **Open task** button to return to its current recovery view.
Recovery drafts stay with their record and are not transferred to another record.

Recovery offers resume only when it can still apply. A stopped session of a
current, unfinished task offers **Resume the stopped session** only while its
exact binding is eligible. Sessions that reported their result and were stopped
after their turn, sessions replaced by a newer generation, and sessions of
completed or cancelled tasks are history: they appear under **Earlier sessions**
and in the task's **Activity** tab, never as urgent recovery.
This includes skipped restart records for tasks awaiting human review, completed
or cancelled when their sessions have a confirmed quiescent exit and no unresolved
recovery. An uncertain exit or unresolved recovery still needs attention.

The task Overview shows only transition proposals matching the current task
version, phase, plan and candidate. Older proposals remain in recorded history.
Once selected checks pass, the board distinguishes the Manager's plan conformance
step from running checks. Retained Managers receive the current recorded plan
approval and implementation authorization alongside their saved original prompt,
so a satisfied approval checkpoint does not require another approval. Independent
holds, verification permissions and final human acceptance still apply.

The optional menu companion can send native notifications after you explicitly
enable them. The dashboard attention rail remains the authoritative list; see
[background service and menu bar](#background-service-and-menu-bar).

The default macOS data directory on a clean installation is `~/Library/Application Support/LLMRelay/Instances/Default`. An explicit data directory must be absolute and must be reused for every command targeting that instance.

```sh
llmrelay serve --data-dir "$PWD/.local/my-agenticjira" --port 0
```

Run `serve` from a terminal inside cmux to enable automatic attachment creation and focus. The host must verify its process ancestry for the current service boot; a reachable socket or a copied cmux environment variable is not sufficient. An outside-cmux or inconclusive host keeps workflow control available and shows the manual attachment command instead.

Automatic cmux commands use the exact absolute executable captured from that still-live ancestor. They never resolve `cmux` again through `PATH`.

Keep that terminal open. The selected startup behavior is for `serve` to open and authenticate the dashboard in your default browser automatically. After the one-use login exchange, the browser shows the clean loopback address; there is no task/session ID to add manually. The service still reports its actual address, instance and boot IDs, data and log paths, and role socket.

Use `serve --no-open` for a terminal-only or headless instance. In that mode, or if the operating-system browser opener fails, use the one-use dashboard login link printed in the service terminal. The fragment credential is exchanged for an in-memory, HttpOnly, same-site browser session and removed from the address bar and current history entry. A different browser without that session must still authenticate; the clean URL does not grant public control access.

In another terminal:

```sh
llmrelay status --data-dir "$PWD/.local/my-agenticjira"
llmrelay state --data-dir "$PWD/.local/my-agenticjira"
llmrelay diagnostics --data-dir "$PWD/.local/my-agenticjira"
```

`status` reports session counts by state and compact records for the 100 most recently created sessions. `session_summary.truncated` identifies a partial history; `coordinator.active`, active checks and process-inventory uncertainty are separate current-state observations. Launch configurations and full historical records are omitted from status so accumulated history cannot overflow its control-message limit. Use `capability inspect --session <id>` for one full record.

LLMRelay stores human control authority separately from role credentials. Role processes cannot use same-user Unix access as human authority. Service hooks, human authentication, session state, and other repositories remain outside an implementer's write root.

## Attach from a terminal

For automatic dashboard presentation, LLMRelay owns one cmux workspace per task in the current service boot and one active, mode-neutral terminal for each exact live role-session binding. **View output** creates or focuses that terminal in view-only mode. It does not acquire, release, renew, resize, or take over a keyboard lease. **Take keyboard control** requests a revision-bound acquire on the same authenticated attachment connection; **Release keyboard control** or **Ctrl-]** returns that connection to view-only without stopping the provider. Keep the terminal hosting `serve` open: cmux presentation is separate from the service and does not install a background service.

If a bounded create, focus, health, or global-tree observation does not yield the exact validated identity required by the protocol, LLMRelay records the reservation as unknown and does not retry or reuse it. **Discard unknown reservation** is an authenticated human action available only while the exact provider binding is still live and no child attachment is live. It retires the durable reservation without addressing, closing, or selecting any possible cmux surface; opening again remains a separate explicit action. If the exact attachment client is live while the surface identity is unknown, LLMRelay reports `unknown_live` and keeps that authenticated output connection alive in a distinct Hold state. Hold preserves the durable control record but does not treat it as local authority: the client sends no renew, input, resize, acquire, release, or takeover request until a later exact sync resolves the presentation. Detach or any rejected late input operation clears the connection's in-memory secret and reconciles the durable state. A timeout, denial, malformed response, invalid UTF-8, oversized output, or error text never proves terminal loss.

Only a successful, schema-valid global `system.tree` inventory can prove that an owned workspace or surface disappeared. A validated loss never creates a replacement in the same operation while its exact attachment is live or its matching bounded human lease remains active. The loss first returns `Retire`; the connection clears its in-memory secret/lease and then detaches to record the exact binding ended. A positively observed expiry of that exact bounded lease is the only alternate retirement proof. Only after that durable retirement may a later explicit View reserve one fresh view-only terminal with retained output replayed for the exact transcript epoch. It does not restore a prior lease, focus or inject into the old pane, restart the provider, resume workflow work, or resume the native conversation. A live attachment that ends or fails while its pane still exists follows the same historical-pane rule: a later View creates a fresh view-only surface in the still-owned task workspace.

To watch an existing live session manually, use the same instance data directory and the session ID shown by LLMRelay:

```sh
llmrelay attach --data-dir "$PWD/.local/my-agenticjira" --session <SESSION_ID> --view-only
```

A `--view-only` attachment reads captured output without requesting or renewing an input lease. Omit that flag to request exclusive keyboard control. Its opening message says whether it owns input or is view-only. If another viewer owns input, use `--takeover` explicitly to transfer control; the former owner's lease no longer authorizes input. Only the input owner changes the provider's terminal dimensions. Use **Ctrl-]** to detach and return to your shell without stopping the provider. **Ctrl-C** is sent to the provider while you own input. This manual diagnostic path does not adopt, focus, close, or mutate a dashboard-owned persistent surface.

Attaching does not launch another agent or resume an ended conversation. It stays bound to the exact session generation and transcript epoch; a service restart or replacement requires a new attachment after the appropriate recovery action. A control client renews its input lease while connected and releases it on normal detach. A connection that stops sending requests for 90 seconds is closed and its attachment ownership is released; normal output polling keeps a healthy attachment connected even when the agent is quiet. If ownership is lost, it becomes view-only and does not silently take control again. Output retained after a normal provider exit can drain to an already connected client, but a new live attachment requires a running session. A capture-gap message means older output was removed by bounded retention.

## Editing drafts in multiple windows

You can edit a task form in more than one dashboard window. Windows at the same browser origin coordinate saved-draft updates and the related workspace request records. When another window changes the saved copy, the form keeps your current text visible and offers recovery choices before saving again. There is still one durable saved draft for each task, and one shared new-task draft. Text kept only in an open form is not a separate durable draft: copy it before closing or refreshing that window.

If the browser cannot coordinate safe saving, the form explains the problem and keeps your text visible. Keep the form open, copy your text, and restore browser support before trying again. A request is not sent until its recovery record can be saved safely. If the server has already saved a change but local cleanup cannot finish, use **Finish saving locally** after recovery; this does not send the task request again. For an uncertain request, refresh and check the task board before explicitly retrying the retained request.

After upgrading LLMRelay, reload older dashboard tabs before editing across windows. Coordination requires all participating pages to use the updated dashboard at the same origin; older tabs do not participate.

## Restart and restore

LLMRelay restores the browser workspace independently from execution. The selected project, open task, page, board and Workspace Active/Completed section persist locally, and an open task keeps its tab while the dashboard stays open. Live output belongs to cmux; old embedded-terminal layout and scrollback settings are no longer used. Reopening an ended session shows recorded history and never launches a provider. LLMRelay does not register its short-lived attachment command as cmux resume metadata: the command contains an exact process binding and route token which must not be restored after that binding changes. After a service restart, recover or resume eligible work in LLMRelay and open its current attachment; LLMRelay creates terminal access from the new current binding.

Guidance that was being delivered when the service stopped is marked as uncertain at the next startup and is never sent again automatically. It becomes submitted only if the agent's own prompt-submit event for the same session and invocation later matches the recorded submitted form; otherwise it stays uncertain and is shown as such. Queued guidance that had not started delivery stays queued for the next safe boundary. A session whose launch never began is recorded as proven nondelivery and may be replaced; a session that had started but whose process ownership is unknown needs recovery before anything is delivered to it.

Automatic work resumption is off by default and remains off across service restarts until you enable **Resume eligible work automatically** under the Workspace page's **Restart and recovery tools**. During a deliberate restart, stop with drain so the service records the exact running native bindings before it interrupts them:

```sh
llmrelay stop --drain \
  --data-dir "$PWD/.local/my-agenticjira"
llmrelay serve \
  --data-dir "$PWD/.local/my-agenticjira" --port 0
```

Use the authenticated dashboard automatically opened by `serve`, or the current one-use login link when running with `--no-open`. The service holds all captured previously running work, including blocked or skipped native-resume candidates. Missing native history or matching current Supported capability evidence cannot silently trigger a fresh session. Legacy Codex Implementer Supported rows remain demoted because they predate the service-recorded native-policy identity checks. Migration 017 also demotes old Codex Manager/Reviewer Supported rows that lack the denied-read-floor marker to Unverified while preserving their proofs, evidence references, timestamps, and prior gaps. Those historical rows cannot authorize a launch or resume under the new key. An explicit Continue or recovery action can release the hold for normal workflow dispatch only after positive process-quiescence checks; it does not itself perform a native resume. In the Workspace page, choose **Open task** on the relevant row under **Waiting after restart**. Its task exposes **Resume after restart** only when the exact binding is eligible. Use **Continue with a new session** only when its separately checked recovery prerequisites are satisfied. The equivalent non-browser commands are:

```sh
llmrelay resume-work \
  --data-dir "$PWD/.local/my-agenticjira" --session <SESSION_ID>
llmrelay resume-work \
  --data-dir "$PWD/.local/my-agenticjira" --eligible
```

Every selected-session response lists that session’s durable `resumed`, `queued_capacity`, `blocked`, or `failed` result and reason; the restoration list separately retains skipped candidates and their reasons. Submitting a request is not reported as a successful resume. Resume always uses the recorded provider’s exact native session, worktree, generation, candidate/review authorization, configuration, credentials, budgets, and normal capacity locks. A Claude executable changed by an external upgrade or another user-managed session legitimately fails the frozen executable check; LLMRelay does not pin, downgrade, or copy the old binary, so recovery requires a fresh accounted handoff. Paused, Needs input, Awaiting review, completed, cancelled, archived, isolated-validation, stale/replaced, missing-history, incompatible-policy, or process-uncertain sessions remain stopped. There is no fresh-session fallback labeled as restoration. Auto mode retries only a capacity wait; a real preflight or proven non-delivery failure remains visible for human recovery instead of spending another provider turn automatically.

A host-restart resume includes a fixed notice identifying the host interruption
and telling the agent to verify any in-flight command before repeating it. The
service retains the original prompt and its hash unchanged and records the
actual delivered resume text separately. It rechecks the exact admission,
attempt, generation and task authority when reserving delivery. If that
admission becomes stale before any delivery, its own candidate becomes blocked
with a recovery explanation; a newer control or replacement admission is left
intact. Uncertain delivery is never relabeled as proven nondelivery.

## Optional legacy task import

The optional legacy task import reads supported task Markdown records. It does not register a Git repository or initialize TRIP. Preview the source first, then authorize importing its unchanged content into the selected project. Original fields and historical run/bug records are preserved.

The command-line equivalent binds import to the preview hash and current project version:

```sh
llmrelay import --data-dir <INSTANCE> preview --source <TASK.md>
llmrelay import --data-dir <INSTANCE> apply --project <PROJECT_ID> \
  --operation-id <UUID> --expected-project-version <CURRENT_PROJECT_VERSION> \
  --source <TASK.md> --expected-source-hash <PREVIEW_SOURCE_HASH>
```

## Stop and recover

### Approved documentation changed an instruction file

A task may own a documentation edit to a file such as `README.md` that is also
configured as agent guidance. The app holds further work when that edit differs
from the instruction content pinned for the attempt. Preserve the approved edit;
restoring it solely to force progress can make the delivered candidate incomplete.

In the task's **Overview**, choose **Review planned documentation update**.
The preview names the task workspace it read and, for each changed file, shows
what the change is compared with: the approved copy, or only the workspace's
base-commit version when the approved copy could not be compared, or no
comparison with the reason. The complete current content is always available.
Compare it with the approved plan, then choose **Approve planned documentation
update**. The preview is read-only; approval uses the exact displayed content
hashes and task bindings, never the comparison. If the task, attempt or plan
changes after preview, approval is refused until you review a fresh preview.
LLMRelay never restores or discards the edit for you. Other recovery holds must
be resolved through their own actions.

When an automatic instruction delivery failed because such a file still differs
from its approved content, **Retry failed step** stays unavailable: retrying
would fail the same way. The recovery panel says so and offers this review
path; Retry becomes available once the file is restored or the change is
approved.

The CLI route remains available. At a settled boundary, retrieve the current bindings with
`llmrelay state --data-dir <INSTANCE> --task <TASK_ID>`, inspect the approved plan
and changed file, then submit the existing authenticated `apply` command:

```json
{"kind":"reauthorize_attempt_guidance","operation_id":"<new id>",
 "task_id":"<task>","attempt_id":"<attempt>","expected_version":7,
 "plan_hash":"<approved plan hash>","config_revision_id":"<active revision>",
 "policy_hash":"<workspace policy hash>",
 "files":[{"path":"README.md","previous_sha256":"<pinned hash>",
           "sha256":"<reviewed new file hash>"}]}
```

The service accepts only exact documentation paths owned by the approved plan
and configured as guidance. It refuses protected workflow artifacts, stale
bindings, unreviewed file changes, active implementation work, unresolved recovery or delivery,
and open restart holds. Resolve each prerequisite through its own recovery route
before submitting; the command does not waive those holds. Successful approval
records both content hashes and the policy change in the audit, without approving
the implementation or its reviews. Ordinary recovery and review gates still apply.

### Preview and bounded restoration

Use **Preview restart** under **Restart and recovery tools** in Workspace, or run
`llmrelay restart-preview --data-dir <INSTANCE>` against the running service, to
inspect recorded sessions before stopping work. Preview runs only when requested.
It does not drain, signal, reconcile, reserve a launch, or change saved state.
It distinguishes resumable, fresh-only, blocked, uncertain, awaiting-approval and
completed work. Running-session eligibility is conditional on verified quiescence;
a preview never authorizes a resume. The CLI control channel has a 16 MiB
response limit and returns an explicit error when a complete preview exceeds it.
It does not silently truncate the result.

For a task recovery, use `llmrelay state --data-dir <INSTANCE> --task <TASK_ID>`
with the exact task ID. This authenticated, read-only command returns the current
task version, attempt, approved plan and candidate hashes, active configuration
revision, workspace policy hash and pinned files, and open recovery identifiers.
It excludes other tasks, transcripts, provider launch configuration and report
history. The read uses one database snapshot and is limited to 100 open recoveries
and 256 KiB; exceeding either limit fails explicitly. Reading these bindings
does not approve a recovery or change any workflow state. The unscoped `state`
command still returns the full workspace projection and has a 16 MiB response
limit. Control requests remain limited to 1 MiB.

One distinct selected session uses the direct resume path. **Resume eligible**
and selections with two or more distinct sessions create a durable batch of at
most four, ordered by manager role, candidate creation time and session ID.
Responses distinguish queued work from resumed sessions and list every omitted
session. Replaying an operation returns its original result without adding work.
Selected input is limited to 200 distinct IDs.

The coordinator admits at most one due restoration per tick. Human batches take
priority even when automatic restoration is off. Capacity delays persist at 2,
4, 8, 16, 30 and then 60 seconds; a delayed member does not block other due work.
Explicit single-session retry can bypass the delay but never ownership, approvals,
stale identity or uncertain delivery. Capacity does not spend a replacement
attempt. Three proven preflight or nondelivery failures exhaust the candidate's
allowance; failed or uncertain deliveries are not automatically retried. Counters
and consumed batch membership survive restart.

### Exact recovery records

On startup, each ordinary session or check recovery transition and its recovery
record commit together. If saving that record fails, the related status changes
roll back so a later startup can retry reconciliation. This does not establish
that the interrupted process has stopped or authorize another launch.

Recovery commands carry the displayed `recovery_id` with the current task,
attempt, optional session and task version. Refresh after a stale-record refusal.
The service resolves that exact supported record; it does not select a different
record because it is newer. Human evidence annotates the decision and does not
replace process-ownership verification.

Output ownership is recorded before a check starts, so a service interruption
or an early inspection failure cannot erase the need to verify stream closure.
A proven failure to start the process clears that provisional output hold.
If a check stops but its output remains open, the task stays in recovery. Keep
LLMRelay running: it retains the output readers and checks them without waiting
indefinitely. Once both streams close, it saves that evidence before releasing
the readers. Recovery still verifies the recorded process generations and group;
closed output alone does not prove those processes stopped. Restarting LLMRelay
before output closure loses those readers, so same-boot recovery cannot clear
this particular hold using only absent recorded processes. A verified operating
system restart can establish that the prior output writers are gone. Human
annotations cannot replace either proof.

If saving a check's completion fails, LLMRelay retains its pending recovery
transition along with the output readers. Once storage is writable again, it
records an actionable recovery hold and any observed output closure without
rerunning the command or treating its unsaved result as a pass.

### Drain

Request a safe drain with:

```sh
llmrelay stop --drain --data-dir "$PWD/.local/my-agenticjira"
```

The host lets accepted control requests finish their replies before exiting and
closes idle control connections during shutdown. A drain reply describes the
current process state; active or unknown processes still require reconciliation.
If the connection fails before a reply arrives, the outcome remains uncertain:
inspect the instance status before deciding whether another stop is needed.

Drain disables new dispatch, interrupts owned PTY and configured-check processes, and waits until recorded processes are absent. Closing the browser does not stop the host. Nondelivery requires evidence that the provider never started, such as an explicit pre-provider failure acknowledgement from the launch wrapper. Proven provider nondelivery keeps the request unspent, but uncertain wrapper cleanup still fences another launch until positive reconciliation. Once the provider starts, cleanup can prove that its processes stopped, but cannot prove that it never received the prompt; an uncertain delivery keeps its review round spent and its workflow authority fenced until recovery. Recovery records the process-group leader's generation separately from the provider child and observed descendants. After an unexpected restart, complete process inventory may prove those generations absent or positively identify an unrelated replacement group without signaling it. A changed stable operating-system boot UUID can prove prior-boot absence; restarting LLMRelay or migrating an older identity format cannot. Human recovery text is an annotation and cannot declare an unknown process quiescent.

Offline diagnostics and sanitized export use the same selected data directory:

```sh
llmrelay logs --data-dir "$PWD/.local/my-agenticjira"
llmrelay diagnostics export --data-dir "$PWD/.local/my-agenticjira" --output "$PWD/.local/agenticjira-export.zip"
```

Choose a ZIP destination separate from the instance database and its SQLite sidecars. An existing diagnostics ZIP can be replaced.

The export is a standards-compatible ZIP containing `manifest.json`, sanitized application state, and bounded sanitized diagnostics. It excludes the raw database, credentials, native provider history, transcript payloads, repository source, hook payload bodies, and runtime sockets.

Setup previews, runtime proof challenges, local workspace and service paths, and freeform failure details are omitted. Correlation IDs, states, timestamps, hashes, capability keys, and normalized failure categories remain available for debugging.

If the dashboard reports **browser session required**, use the authenticated browser opened by the current `serve` startup, or the current one-use login link when running with `--no-open`. A previously consumed link is not reusable after its session is lost. If a Unix socket path is rejected, choose a normal absolute data directory; LLMRelay uses a deterministic short private socket directory and fails closed on symlinks, wrong ownership, or permissive existing directories. If a task is blocked on setup or capability, open its project setup and review the exact missing profile or installation evidence. Existing files and native provider policy must be preserved; editing global hooks or adding bypass flags is not a recovery action.

## Existing installation compatibility

`llmrelay` is the primary executable and package name. Packages also include `bin/agenticjira` as a legacy executable alias. Both use the same instance selection. An explicit `--data-dir` takes precedence over a saved fresh instance. Without either, LLMRelay uses the existing `~/Library/Application Support/AgenticJira` folder if the new Default folder does not exist. This preserves path-bound installations, sockets, logs and recovery points. The repository itself also remains at `/Users/murali/Private/GitHub/AgenticJira`.

## Recovery actions and bounded waits

Needs your attention and the owning task/setup screen explain who can advance a
blocked operation, what it is waiting for, and the available action. A visible
action is guidance: the service rechecks its current task version, session,
generation, policy and process ownership when submitted. A stale screen cannot
authorize a replacement or bypass an approval.

| Situation | Next action and boundary |
| --- | --- |
| Agent asks a question or reports a blocker | Read the report shown in the task’s **Overview**. In TRIP, **Send reply** sends guidance to the manager, including when another role asked the question; it does not approve or continue work. Check the reply’s delivery state and choose **Retry** in Controls when offered and the issue is resolved. For a Single agent run, enter the answer beside **Resume agent** and use that action when offered. Existing candidate reports, review budgets and approval gates are preserved. |
| Exact native resume rejected after runtime identity changes | Review the reason. **Start a fresh session** is available only if the same role profile and current authority still qualify. It consumes a fresh call; it is not native resume. |
| Role, candidate, configuration, hook trust, native history or invocation provenance changed | Review the current role authority or prepare corrected verification. Old approval evidence cannot be reused as replacement authority. |
| Resume or review authority already spent | New explicit authorization is required; the dashboard cannot reset the allowance. Unknown permanent rejections remain terminal with their reason. |
| Reviewer exited without a verdict | A known conversation offers **Resume the stopped session**. If no resumable conversation was established, the service measures the current profile and records recovery without starting another agent. The delivered review remains spent. |
| Failed reviewer has used its authorized rounds, below the five-review limit | **Allow one more code review** or **Allow one more plan review** adds exactly one authorized round. It does not launch an agent; refresh and use **Start a fresh session** only when the exact recovery binding qualifies. |
| Saved candidate needs code review after all five ordinary reviews were spent | The task explains **Code review limit reached**. Continue, Run next and Retry cannot add a sixth review. Leave the candidate held for inspection or use **Cancel**, which preserves recorded work and history. The dedicated final-repair recheck retains its separate receipt rules. |
| Interrupted installation or uncertain workspace creation | Open project/task recovery and follow its journal or reservation action; see [project recovery](PROJECT_SETUP.md#interrupted-setup-and-workspace-recovery). |
| Workspace preparation refused to overwrite changed workflow or guidance files | The task explains which case applies. A guidance file that differs from the commit can be restored and the reservation retried. Workflow files changed again after setup cannot be fixed by retrying, because the workspace always starts from the recorded commit: choose **Verify and cancel reservation** (this cancels the task), commit the changes, choose **Validate and relink**, then create the task again. The failed reservation stays recorded. |
| Service cannot prove process exit | Resolve exact process ownership before resuming or replacing work. A quiet terminal is not proof of exit. |
| Graceful stop exceeds 30 seconds | The service records recovery for the exact managed process. Choose **Ask it to stop again** or explicitly **Force stop this process** when offered. |
| Browser request times out | Refresh and reconcile. The operation may have succeeded; retain its operation ID until a definitive result rather than submit a new operation blindly. |

The question panel uses the exact report linked to the current input hold. A later report from another role does not replace it. If its source is missing, superseded or belongs to a replaced session, the panel explains that and offers **Refresh** and **Open Activity**. Activity retains report history. A report without a recorded plan link can open the task’s current plan only as context; the agent’s own wording identifies any intended section.

A default Implementer that reported `needs_input` or `blocked` may leave its CLI
open after completing the turn. Once that hold is resolved, the service can stop
the exact idle turn and continue the retained session through normal admission.
This requires the current accepted report, correlated native completion, positive
process inventory and no conflicting work or control. Repeated ticks do not
create a replacement writer or repeat the stop request.

For a completed reviewer, a delayed positive exit can resolve its exact
`provider_delivery_unknown` recovery record when the current invocation's
consumed verdict proves the review already finished. This does not change the
verdict or review count. Other recovery records, user holds and uncertain process
ownership remain fenced; historical records without the necessary bindings need
their existing explicit recovery action.

Manager source-repair handoffs use `repair_handoff_template` from current role
context. The report boundary validates its `implementation_capsule.bindings`
before accepting it. Durable plan, configuration, review and recipient bindings
survive a retained resume; task versions and transcript epochs belong to the
current authenticated invocation. A valid internal handoff does not create a new
human-input hold. An unusable historical handoff requests one Manager correction
and cannot silently fall back to older instructions.

For an eligible failed task session, **Stop failed session and pause task** in
Session Access requests a graceful stop for that exact session and reserves a
durable task pause. Other active agents may finish their current work. The
button does not mark the provider ready, resend input or switch models. A setup
session uses its existing setup controls instead.

The task remains paused while the service checks that the captured process
group has exited and other active work has drained. If the stop needs recovery,
use the task's existing recovery controls. After the pause settles, choose
**Continue** or **Run next** in the task's workflow controls when ready. Only a
successfully applied current continuation releases this pause; service restart,
cooldown expiry, an exited process or an unrelated validation pause cannot
release it. Independent provider holds still apply.

If the request outcome is uncertain, choose **Refresh session state**, then
**Check previous stop request**. That action checks the original operation; it
does not issue a second stop. An unconfirmed signal remains a recovery concern
even though the task pause was reserved. A refusal requires refreshed controls,
not a new request against the old session details.

Only frozen-runtime identity drift becomes stale when the original frozen
runtime is current again; an unchanged capability key does not erase a permanent
hook-trust, history, provenance or authority rejection.

The stop deadline is measured from the first durable interrupt request and
survives service restart. Startup adjudicates interrupted stops before preparing
restart candidates, preserving the original clock and exact recovery authority. Retrying from recovery does not restart that clock.
Force stop rechecks the exact process identity immediately before escalation;
replacement work still waits for proven quiescence. The deadline never triggers
automatic force-kill, paid retry or shutdown completion. Drain remains visibly
held when ownership is unresolved. Failed controls and switches receive a
recorded disposition so they do not repeatedly take the coordinator's next slot.
Failures without an exact recoverable ownership tuple are rejected and refreshed
as corrected versioned controls, rather than presented as generic process recovery;
unrelated work can proceed only within its own capacity and ownership limits.

Proven process-group quiescence resolves the exact graceful-stop recovery record,
so its Retry and Force stop buttons disappear. Pending pause, cancel, manager
stop, switch, drain and other unresolved ownership still govern the next action.
Otherwise the task retains a fresh-dispatch hold: **Continue with fresh dispatch**
explicitly releases that hold through the normal control path. Settling the stop
never automatically resumes the old native session or launches a provider.

Interrupted restart admission is classified separately from the validity of the
original request. Proven nondelivery with stale task or configuration authority
shows `restart.admission_authority_stale`; exhausting the replacement limit keeps
its existing limit reason. Both retain a hold rather than inventing evidence that
a process is still running. Pending pause, cancel and manager controls still apply.

Uncertain delivery has an exact recovery record. Confirming quiescence verifies
the current invocation, not merely the absence of an earlier process from the same
session. A same-boot spawn with only a prior-generation anchor remains held; the
operator needs applicable current-generation evidence or verified reboot evidence.
After successful resolution, the attempt retains an explicit fresh-Continue hold,
including when another recovery record is resolved last. Confirmation does not
launch work or reset retry counts. An already active lane retains its ownership.
`restart.fresh_dispatch_hold_releasable` identifies a hold that can be explicitly
released after the existing checks pass; other unresolved records remain blockers.
`restart.ownership_reconciliation_required` remains a defensive explanation for
unbound evidence, not permission to bypass it.

Continue requests are idempotent by operation ID. While a Continue is pending, a
different operation ID is refused. A queued Continue that has become ineligible
is rejected with a recorded reason instead of advancing the task again.

Guidance whose delivery was never confirmed (`delivery_reserved`,
`written_awaiting_submit` or `delivery_unknown`) fences guidance
reauthorization. When its delivery session has exited and the guidance is
obsolete, abandon that exact message with an authenticated command:

```sh
llmrelay apply --data-dir "$PWD/.local/my-agenticjira" --file abandon.json
```

```json
{"kind":"abandon_unconfirmed_guidance","operation_id":"<new id>",
 "task_id":"<task>","expected_version":7,"attempt_id":"<attempt>",
 "guidance_id":"<guidance>","role_generation_id":"<generation>",
 "delivery_session_id":"<session>","delivery_transcript_epoch":"<epoch>",
 "delivery_resume_invocation_id":"<invocation or null>",
 "expected_state":"written_awaiting_submit","reason":"<why it is obsolete>"}
```

`delivery_transcript_epoch` and `delivery_resume_invocation_id` identify the
guidance row's historical delivery. That epoch may differ from the session's
latest transcript epoch; use the stored message binding, not the latest session
values. Every field must equal the recorded binding, the attempt must be the task's
current unfinished attempt, and the session must have exited with its recorded
processes proven absent. An unfinished launch or resume outcome needs a later
verified-quiescent recovery first. Open recoveries, keyboard control, starting or
recovering sessions and uncertain claims refuse. The message becomes `abandoned`
with reason `human_abandoned_unconfirmed_delivery`; its body and delivery
identity stay, and the audit event keeps the previous state, reason and your
reason. The delivery outcome remains unknown: nothing is marked submitted,
replayed or resumed, and task holds, attention and review counts are unchanged.
Repeating the same operation ID with identical input returns the stored result.

A `skipped` restart candidate can never be restored, but until it reaches a
terminal disposition it still counts as an open restart hold, for example in
guidance reauthorization. When its session has exited, cancel that exact
candidate with the same `llmrelay apply` route:

```json
{"kind":"cancel_stale_restart_candidate","operation_id":"<new id>",
 "task_id":"<task>","expected_version":7,"attempt_id":"<attempt>",
 "session_id":"<session>","role_generation_id":"<session generation>",
 "expected_state":"skipped","expected_source":"<source>",
 "expected_requested_by":"<requested_by or null>",
 "expected_updated_at":"<updated_at>",
 "expected_result_sha256":"<SHA-256 of the stored result_json text>",
 "reason":"<why it is stale>"}
```

Only `skipped` is accepted; parked, queued, admitting, failed, blocked and
pending-reconciliation candidates keep their own recovery routes. Every field
must equal the stored candidate, the attempt must be the task's current
unfinished attempt, and the result may carry no admission, active batch or
scheduled resume. The session must have exited with its recorded processes
proven absent and must not be marked for restoration at startup. The same
session and attempt fences as guidance abandonment apply, and a pending admission
or reconciliation anywhere in the attempt refuses. The candidate becomes
`cancelled` with an explicit human-cancellation reason; `result_json`, `source`
and `requested_by` stay, and the audit event keeps the previous row and your
reason. Nothing is resumed, released or dispatched, and task holds, attention
and review counts are unchanged. Identical replay returns the stored result.

Browser reads have an eight-second response deadline and mutations have a
15-second response deadline. These bound browser waiting, not the lifetime of an
accepted operation. Selected checks return after reservation and spawn are
recorded; a service-owned worker continues output capture and the check's own
timeout. Closing the browser or aborting its request does not cancel the check.
After service restart, check recovery uses the recorded check and process identity.

After a CLI upgrade, an old native session may fail exact resume because its
frozen executable or policy identity changed. The service records that mismatch
without spending a resume or silently starting a replacement. Complete current
role verification first; only a matching Supported proof and unchanged role
authority can enable **Start fresh accounted session**. Genuine hook-trust
failures and missing invocation provenance retain their separate recovery routes.

Upgrade-rejection evidence records the actual attempted executable and capability
identity separately from the old session. Fresh recovery requires the latest
applicable evidence itself to be Supported for that identity and role profile.
A newer unverified or unsupported result blocks a stale dashboard action, and the
service rechecks the evidence at final dispatch before reserving provider work.

### Replan after a terminal review

An attempt left incomplete by a terminal review can continue in a new planning
attempt. The review is either an ordinary code or final `needs_rework`, or the
nonapproving verdict that closed a final-repair recheck. Request it explicitly
with the same `llmrelay apply` route:

```json
{"kind":"replan_after_terminal_review","operation_id":"<new id>",
 "task_id":"<task>","attempt_id":"<attempt>","expected_version":7,
 "review_request_id":"<terminal review request>",
 "role_result_id":"<its consumed structured result>",
 "candidate_hash":"<rejected candidate hash>",
 "snapshot_id":"<complete candidate snapshot with that hash>",
 "reason":"<why a new plan is needed>"}
```

The attempt must be the task's current attempt in `needs_input` without a
frozen candidate, at the given version, and not already replanned. The review
must be its latest review request, finished with that verdict and exactly one
consumed result, and the snapshot must be that candidate's complete snapshot. A
recheck receipt must be closed on that review. Active, uncertain or unconsumed
reviews, a working implementer, open recovery, restart holds, pending controls,
manager stops or switches refuse the request.

The result state is `replan_created_pending_quiescence`. The new attempt waits
in `materialization_pending` while the old attempt's roles are stopped. Its
workspace is created only after every old role has exited with recorded
process-group quiescence. Checks, captures, permission requests, keyboard
control, submitted or unconfirmed guidance, recovery, restart, switch and
control state must also be settled, and the repository claim must be one
running claim. Until then nothing is copied and the claim stays with the old
attempt. The workspace must match the rejected snapshot exactly, including
untracked files, deletions and modes. If the old attempt's state changes during
copying, the new attempt needs recovery and keeps its reserved lineage. The
old attempt's workspace is left in place. Identical replay returns the same new
attempt; another operation for the same old attempt is refused.

Configured guidance normally comes from the project repository, and a
different file already in a new workspace is refused. A rework or replan
workspace may keep a guidance file whose content differs from the repository
only if the old attempt's activated policy pinned exactly that content through
its latest guidance approval. That policy must also still match the current
workflow, manifest and active configuration, and the bytes must be the source
snapshot's. Protected workflow files (`.agents/`, `.claude/`, `.codex/`,
`AGENTS.md`) and package or configuration files are never kept this way. Each
kept file is listed with its provenance in the new workspace policy under
`rework_guidance_sources` and in a `rework.guidance.preserved` audit event; no
plan approval, accepted snapshot or review outcome comes with it. If
materialization stopped with a recovery, fix the cause and retry the same
lineage with `resolve_recovery`, using the rework intent id as `recovery_id`,
no `session_id`, and `decision` `retry_materialization`. The retry re-verifies
the workspace against the exact source snapshot before continuing.

Service startup leaves an unfinished rework or replan workspace alone. Until its
lineage completes or is cancelled, only that lineage's own materialization and
the recovery retry above can promote the workspace or move the claim; ordinary
startup reconciliation neither promotes nor recovers it, and never retries it.

## Bundled workflow identity changes

A new application build can change the bundled workflow identity even when its
upstream revision stays the same. For example, replacing a machine-specific source
path with portable provenance changes the manifest hash. Existing project setup,
attempt workspaces and retained sessions remain bound to their recorded identity;
the new build does not silently rewrite those bindings.

When the dashboard reports stale project readiness, use the project setup flow to
review and activate the current bundled workflow and complete the required fresh
role qualification. An attempt pinned to the previous workflow or workspace policy
still needs fresh attempt lineage through the available task recovery controls.
Project reactivation alone does not make an old attempt or native session current.
An exact-resume refusal requires the appropriate fresh accounted session flow and
current capability evidence; repeatedly retrying the old binding cannot repair it.
If no applicable recovery action is available, preserve the old task as history and
create a new task under the current project setup. Do not edit stored hashes or
reuse old qualification evidence to bypass these checks.

## Database restore points

The database commands operate on the instance selected by `--data-dir` and never
migrate it. Inspect, check and manual backup require current schema 53. Verify
and restore accept schema 53 and the supported prior schemas 31–52, requiring the
manifest version to match the actual SQLite version. Unknown versions are refused.

Service start holds the exclusive instance lock, reconciles an interrupted
restore, and checks an older database read-only, including committed WAL state.
Before opening it for migration, startup requires successful integrity and
foreign-key checks, sufficient space, and a verified restore point published to
the default backup directory. It checks migration space again after publication.
A failed preflight or backup prevents migration. Missing and already-current
databases do not require this extra snapshot.

Supported schemas 31–52 then upgrade to 53 through the existing migration
transactions. Each failed migration rolls back its own transaction; earlier
successful steps may remain committed. The failure identifies the verified
restore point and offline recovery command. Startup never automatically restores
or retries it. Existing receipts retain their recorded values. Schema 32 records
final-repair receipt provenance; 33 records native-resolution provenance; 34 adds
the submitted guidance text and digest; 35 adds provider failure holds; 36 adds
durable attention observations; 37 adds TRIP migration receipts; 38 adds
Codex observed usage; 39 adds the Single agent workflow records, app-wide
provider check records and read-only history pane records. Schema 39 rebuilds
the sessions table so a session belongs to exactly one role generation or one
provider check, keeping every existing session row and reference unchanged. Schema 40 adds task checkout mode and scoped authorization; existing tasks retain isolated-worktree mode. Schema 41 records provider failure holds observed in Codex history while preserving existing holds; schema 42 adds guidance revisions and human task comments. Schema 43 adds Single agent preset/profile purpose, discriminated recipe pins and durable review/admission records. It preserves old IDs, definition versions and command receipts, rebuilds the constrained tables transactionally and checks foreign keys before committing.

```sh
llmrelay database --data-dir <ABSOLUTE_INSTANCE_PATH> inspect
llmrelay database --data-dir <ABSOLUTE_INSTANCE_PATH> check
llmrelay database --data-dir <ABSOLUTE_INSTANCE_PATH> backup
llmrelay database --data-dir <ABSOLUTE_INSTANCE_PATH> verify <BACKUP_DIRECTORY>
llmrelay database --data-dir <ABSOLUTE_INSTANCE_PATH> restore <BACKUP_DIRECTORY>
llmrelay database --data-dir <ABSOLUTE_INSTANCE_PATH> settle-provider-validation --record-id <RECORD_ID>
llmrelay database --data-dir <ABSOLUTE_INSTANCE_PATH> release-hold
```

Inspection, integrity checks and sanitized export do not create or migrate a
missing database. Backup, restore, restored provider-validation settlement and
hold release require exclusive instance ownership: stop the service first and
wait for drain to finish. A command refuses if the instance lock is held; it
does not stop the service for you.

Backup defaults to a private sibling directory named `<instance-directory>.backups`.
`backup --backup-dir <ABSOLUTE_DIRECTORY>` selects another private location outside
the instance and registered repositories. A restore point includes SQLite state
and a versioned manifest with length, schema and SHA-256. SQLite's backup API
includes committed WAL data. The staged database and manifest are reread and
verified before atomic publication. Only successfully published restore points
are usable.

For capacity checks, the database size is the larger of its main-file length and
the logical page count times page size, including committed WAL growth. Backup
requires twice that size; migration requires another twice that size, the live
WAL length and 64 MiB of reserve. When both locations share a filesystem, startup
checks the combined amount. Otherwise it checks each location separately.
Sizing failures and insufficient space refuse the operation. These allowances
cannot prevent another process from consuming disk space afterward.

Retention targets ten backups, thirty days and five GiB per source instance,
identified by its canonical data-directory path. Instances may share a backup
destination; each prunes only its own verified points. Restarting or restoring
at the same path keeps that identity. Moving or copying an instance to another
canonical path starts a separate retention group and preserves its earlier points.
Within each group, retention always preserves the newest verified restore point
and the newest verified point for each supported
prior schema 31–52. These bounded schema anchors survive the ordinary limits so
retries after a partial upgrade cannot erase the earlier recovery point. If
protected points alone exceed a limit, they remain; later capacity checks may
refuse another backup or upgrade. Unrecognized or unverified content, incomplete
staging and displaced-state quarantine are not automatically removed.

Older backups without a recorded source instance remain usable for verification
and restore, including restore into another instance. They are excluded from
automatic retention even in the default backup directory, because the location
alone cannot prove which instance created them. Review and manually delete these
older points when they are no longer needed; until then they remain beyond the
ordinary retention limits.

### Scheduled backups while the service runs

Scheduled backups are off by default. Enable them for a foreground service invocation:

```sh
llmrelay serve --data-dir <ABSOLUTE_INSTANCE_PATH> --backup-every-hours 24
```

`--backup-every-hours` accepts integer intervals from 1 through 720 hours.
Optional `--backup-dir <ABSOLUTE_DIRECTORY>` requires the interval flag and uses
the same destination ownership, privacy and overlap checks as manual backups.
The default is the private sibling directory described above. An unsafe enabled
destination refuses startup; correct it or omit the backup flags. Pre-migration
restore points retain their existing default destination and startup requirements.

The first backup is due one interval after startup. At most one backup runs;
the next attempt is due one interval after that attempt finishes, including a
failed attempt. Delayed service ticks do not produce a catch-up burst. Restart
begins a new schedule and requires the flags again. Draining and database restore
holds suppress new backups. This schedule is configured at launch, not saved in
dashboard settings, and does not run while the service is stopped.

The worker uses its own read-only connection and a consistent committed WAL
snapshot. It releases that source snapshot after copying and verifies the staged
copy before publication. Ordinary state writes can continue, although storage
contention and WAL pressure can affect latency. The existing retention rules and
schema anchors apply. Incomplete staging remains available for inspection and is
not automatically pruned.

Inspect existing diagnostics for `backup.configuration`, `backup.started` and
`backup.finished`. A terminal event distinguishes an unpublished failure from a
renamed snapshot whose publication durability is unconfirmed, a durable snapshot
with incomplete retention, or complete verified publication. Keep a snapshot
reported after rename and inspect the storage warning before relying on it; do
not treat that outcome as proof no backup was made. Backup failures leave the
service running and wait the interval before the next attempt. Diagnostic-write
failures are also reported through tracing; persistence is not guaranteed then.

Shutdown stops admission and requests cancellation between copy batches and at
safe verification and retention boundaries. After publication, cancellation keeps
the snapshot and reports incomplete retention; deletion already started still
receives its required directory-sync bookkeeping. Online backup checks a
30-minute deadline from admission across copying, verification and retention. Blocking
SQLite or filesystem calls can extend shutdown; the service retains instance
ownership until the worker stops. After rename it preserves and reports the
observed snapshot. Manual backup and restore still require stopping the service
and acquiring the exclusive instance lock; there is no in-service restore.

Restore replaces database state, not repository files, native provider history,
worktrees, transcripts or external effects. The displaced database and sidecars
are preserved under `state/database-quarantine/`. A durable journal tracks file
replacement and the restore hold. Preserve both when investigating interruptions;
do not manually delete the journal or move SQLite sidecars to bypass a refusal.

If interruption occurred before displacement, startup and backup refuse the
unfinished operation. Explicitly repeat `database restore` with the same backup;
the command continues only if the backup, staging file and original live file
bindings still match the journal. Changed evidence is a refusal, not permission
to overwrite it. Later replacement phases are reconciled from the journal.

A restored instance is held for reconciliation. Old credentials, reusable
permission rules and automatic resume authority are invalidated. The dashboard
may be available for inspection and safe recovery, but execution remains fenced.
Restoring an older snapshot first installs its original schema and commits this
hold. A later service start makes a new verified snapshot and attempts the
supported forward upgrade while retaining the hold. This build serves schema 53;
a persistent migration defect still requires a corrected build or operator
repair. Restoring the data does not promise that a failing migration will succeed
or launch a compatible older executable.

Resolve the reported process, claim, check and external-reference prerequisites,
stop the host, and run `release-hold` offline. Restored provider-validation
sessions (schema 39+) — both active sessions and exited sessions whose
invocations are still unsettled — receive `database_restore_provider_validation`
recovery records and are settled offline per record via
`llmrelay database --data-dir <ABSOLUTE_INSTANCE_PATH> settle-provider-validation --record-id <RECORD_ID>`;
settlement verifies local process quiescence (or a verified post-launch reboot),
marks only that session `exited` (`sessions.status='exited'`) and its
invocation `failed` (`provider_validation_invocations.state='failed'`) without
recording any `provider_observations` model proof, finishes only that
invocation's batch once all its checks are settled, and refuses pre-launch
reservations (`launch_state='reserved'`) or missing process/boot identity.
Success on `release-hold` leaves projects and work paused: resuming normal work
is a separate explicit action and requires current authority. Release does not
restore old approvals or launch agents.

The dashboard shows one instance restore-hold explanation with exact recorded
session, claim, check, freeze and recovery blockers, plus affected-task links.
Current boot, displaced-process, journal and external-path checks remain marked
unobserved until offline verification. Offline release uses the same recorded
prerequisite enumeration and still performs its current environment checks.
A dashboard explanation cannot release the hold.

If the displaced database was unreadable, LLMRelay cannot inventory all old
processes. It records a valid OS boot identity before replacement and requires a
verified machine reboot after that point before release, in addition to the
other prerequisites. A reboot performed before restore does not satisfy this
condition. The command never reboots the machine, and acknowledgment alone cannot
release the hold. Unavailable boot evidence refuses unsafe replacement/release.
Readable older state must pass inventory and repository-overlap checks; a failed
inventory query cannot use the unreadable-data fallback.

## Provider compatibility explanations

Role settings, project setup and diagnostics show the reviewed contract candidate,
missing evidence and next step for a provider profile. Expand details for the pack,
contract revision and observed version. A candidate match is not a Supported profile:
the existing exact-profile qualification requirements still apply.

Unknown provider versions cannot use a matching contract's launch or resume paths.
Follow the displayed next step rather than repeatedly retrying the old session.
The current bundle names exact Codex CLI 0.157.1 as a candidate. Older 0.155.1
proofs remain historical and cannot authorize the new executable. The Claude
bundle has no production version selector yet, so it directs operators to an
updated LLMRelay release. Native role qualification remains required for each
exact profile; engineering fixtures do not supply that evidence. Manifests are
shipped with the application, not downloaded or edited
through dashboard settings.

## Local client protocol compatibility

The dashboard, human CLI, and cmux attachment client use protocol generation 1.
Use the CLI packaged with the running service. The browser discovers the
authenticated `/api/protocol` descriptor before operational requests and refreshes
that discovery after observing a different service incarnation. Every operational
HTTP request must declare a compatible generation and required transport features.
The human control socket requires a compatible Hello before any business request;
attachment connections identify themselves separately from ordinary CLI clients.

A protocol refusal occurs before business dispatch. Reload the dashboard or use
a matching packaged CLI; do not automatically restart the service or replay a
mutation. An old or closed control connection may prevent discovery entirely.
That does not establish whether the server is old or merely unavailable. Ordinary
revision conflicts and uncertain mutation outcomes retain their existing refresh
and operation-ID reconciliation behavior.

These descriptors describe local transport support only. They do not qualify a
provider, replace native capability evidence, or grant workflow or input authority.

## Foreground recipe schedules

In a project’s Task templates page, create a daily or weekly schedule for an exact recipe
revision. New schedules start paused. **Enable** or **Resume** arms the next strictly
future occurrence; **Pause** stops intake. Times are canonical UTC, with a local-time
preview; daily means 24 hours and weekly means 7 days, not a DST-aware local calendar.
Edits reanchor to a future occurrence without changing already-created tasks.

Scheduling runs only while the foreground service runs and execution is enabled,
with drain and restore holds respected. In **Create draft** mode it creates backlog drafts, including
when a project queue is paused. It never requests run-next, starts an attempt, grants
approval or accepts work. Due events before this service start are recorded as missed,
not backfilled. After a delay, at most the newest eligible occurrence creates a draft;
earlier missed events are summarized. Schedule/fire identity prevents duplicate tasks.

The page shows next fire and last outcome, including missed or skipped-ineligible
events. Ineligible pinned configuration/checks are reported and that occurrence is
not retried; re-save the recipe and explicitly edit the schedule to its new revision.
Archiving a recipe pauses its schedules; archiving schedules preserves fire history.
A profile set cannot be archived while active recipe/schedule references depend on it.
Created tasks retain their provenance and ordinary authority checks.

Automatic recipe execution is retired. Existing automatic schedules keep their
original mode and grant reference as history, are paused with no next-fire time,
and have their grants revoked. The retained reference is not execution authority.
They cannot be enabled, resumed or implicitly converted into active draft schedules.
To schedule new drafts, create a schedule for a supported recipe.

Old task, occurrence and grant records remain readable. Completed outcomes are
not rewritten. Queued execution, retries, resumes, restart recovery and restored
grants cannot start retired work. Restore retains the historical representation
and invalidates authority while preserving its recovery hold and process-safety
checks. An original mode already lost through an older restore is not reconstructed.

Before deploying this change over active affected work, use the current build's
safe stop/recovery controls and verify that owned processes and checks have
settled. A paused schedule or revoked grant does not prove that a native process
has stopped. Historical nonlaunch cleanup must retain exact process-identity and
permission-invalidation checks; an uncertain process remains recovery-required.
If a request outcome is uncertain, check its recorded outcome before submitting
another request. No old grant can authorize a new launch or signal after restore.

### Sessions waiting at startup

A running provider process is not proof that work has begun. The session card shows **Waiting for startup** while its current readiness is unknown, including after a retained resume. Choose **View output** to inspect a possible native startup prompt, then **Take keyboard control** if it needs an answer. If Codex displays **Hooks need review**, inspect the listed hooks before deciding whether to trust them. Choose **Release keyboard control** afterward so automatic work can continue. The notice clears when current readiness is reported or the process exits; it does not infer a particular prompt from terminal text or authorize hook trust. Process, launch, readiness, and capture diagnostics remain under **Technical details**.

## Permission notices and appearance

If an automatic step fails for an identified attempt, **An automatic step failed**
opens that attempt's exact recovery record. Other eligible tasks can progress on
later coordinator ticks. Inspect Activity, enter a note, and choose **Retry failed
step** when available. It releases only that record for reevaluation; it does
not repeat an action with an unknown outcome or clear another hold. **Review the
failed step** in Controls opens the same exact record. A stale or disappeared
record requests fresh state instead of substituting another recovery item.
Ordinary Pause and Cancel remain available subject to their existing process
and task-state checks. Some completed or disposed subjects can settle their
exact hold automatically; unrelated activity, time and task-version changes
cannot do so. Failures that cannot be attributed to an attempt retain the global
coordinator deferral.

An unavailable process table is reported as unknown, not as an empty or stopped
set of processes. Recorded status and database-only permission expiry remain
available, while process-dependent actions wait. A drain cannot report verified
quiescence or finish shutdown solely because its lists are empty when the process
inventory is unknown.

The dashboard lists current waits in **Waiting for you now**. A managed approval opens the exact request in Approvals; a provider-native prompt or turn failure opens the exact agent output. An independent task hold remains visible alongside an approval. A failed or uncertain approval response requests fresh state and is never automatically resent.

For a generic native prompt, **Dismiss notice** in Session Access hides the
currently displayed notice throughout LLMRelay. This acknowledgement is shared
across dashboards and survives reconnect and service restart. It does not answer
the prompt, resolve a permission request, change readiness or grant permission.
The session retains **Notice dismissed; native status unknown**, and **View
output** and keyboard control remain available. Exact managed approvals remain
visible and actionable independently.

Dismissal covers only notifications already included in that displayed notice.
Any later notification appears again, including one in the same turn: the
provider does not identify whether it is a reminder or a different request.
An uncertain dismissal can be checked using its original request after refresh.
An existing operating-system notification may remain visible; clicking a stale
or dismissed alert refreshes current state without taking an action.

Guidance written to a current running session, or a current resumed invocation,
appears in attention when trusted input acceptance has not been observed for
30 seconds. The notice opens that agent's output. It is an observation, not a
claim that the agent is stuck or permission to resend. An older invocation's
hook, ordinary tool activity or a running process cannot establish acceptance.
The dashboard's existing 30-second state refresh updates time-dependent notices
even without a committed state change, so the notice can appear on the next
refresh after its threshold; background-browser throttling or disconnection may
delay presentation. Initial-launch acceptance is not covered by this notice.

If dashboard rendering fails, the page displays a recovery screen with an
explicit **Reload page** button and collapsed, sanitized technical details.
Reloading does not replay a mutation. The boundary covers rendering failures;
ordinary request failures continue to use the existing error messages.

Choose **Enable browser notifications** to enable alerts for this dashboard visit and request browser permission if needed. Previously granted site permission does not enable app alerts by itself. New waits may notify while the dashboard is unfocused; denied or unavailable browser support leaves the in-app notice available. Initial and reset snapshots list current waits without replaying historical alerts. An alert is navigation, never permission or proof of provider execution. External Codex completion watchers are separate local engineering tooling.

Session Access keeps **Session open**, native accepted-turn evidence and report submission separate. An implementation report awaits processing or verification; neither label means the task is accepted. A later accepted turn can make that report historical. For native dialogs without a supported signal, use **View output** and explicit keyboard control; the app does not guess from terminal text. See the [signal matrix](PERMISSION_SIGNAL_MATRIX.md).

The sidebar **Appearance** selector offers System, Light and Dark. An explicit choice overrides the operating-system preference and is stored for this browser origin. System follows the operating-system preference; unavailable or invalid preference storage falls back to System.

### Provider capacity and usage recovery

Task Activity explains the affected role, provider and model, retained checkout
changes, reports and checkpoints, and the corrective action for each provider
hold. Account, sign-in and billing errors require correcting that cause; usage
failures can mean exhausted allowance or missing plan access. Neither implies a
known reset time. IDs and source bindings remain in Technical details.

For a live failed invocation, choose **Stop failed session and pause task** when
the service offers its exact binding. Wait for confirmed exit and process-group
quiescence. The dashboard then permits a separate **Release provider hold**
request. Release sends no input. Use **Continue**, **Run next**, or an eligible
existing resume action separately; queued or blocked receipts are not running
claims. Pending or uncertain stop/release requests retain their original identity
and payload across reconnects; refresh does not retry them automatically.
Normal Pause and Cancel controls remain subject to their existing prerequisites.

**Choose model or provider** opens the affected role settings. Manager replacement
uses the existing manager-change controls; implementer/reviewer replacement still
requires the appropriate verified checkpoint. Explorer and setup actors do not
gain a new checkpoint switch. Follow their displayed existing controls instead.

Claude can report subscription allowance rejection through the same `rate_limit`
failure hook used for other limits. The recovery guidance therefore says a rate
or usage limit was reached: the hook does not identify the specific quota or its
reset time. Check the provider account before continuing. To wait safely, use
**Stop failed session and pause task** when offered; after confirmed settlement,
use the separate release and eligible continuation controls described above.
The app cooldown is not proof that Claude is available again. Changing model or
provider still requires the existing replacement checks.

This covers authenticated, attributable hooks, including generic recovery for
unknown error kinds. A missing hook cannot establish a quota failure. Inspect
agent output and use the task's existing pause, cancel or stopped-session
recovery controls; no terminal-text quota inference is performed. The exact
Claude 2.1.289 evidence is static emission-path analysis, not a live allowance
exhaustion or guaranteed hook-delivery qualification.

For admitted live Codex 0.162.1 sessions, the bounded history reader recognizes
exact structured `task_complete` values `server_overloaded`,
`rate_limit_exceeded` and `usage_limit_exceeded`. It records an immutable audit
observation and a linked durable hold atomically, without fabricating a failure
hook or promoting readiness. The first two use the existing 60-second app
cooldown; usage requires explicit resolution. An old observation cannot recreate
a released hold. Hook and history sources remain distinct.

The reader retains exact accepted-turn, invocation, native identity and current
activity checks. It rejects symlinks/nonregular files and reads only bounded
metadata and complete tail records. Unknown, malformed, stale or incomplete
history stays unclassified. A process that exits before capture is not classified
by this live reader; inspect its output and use existing stopped-session recovery.
No terminal-text inference, automatic upstream retry or silent model fallback is
added. The [signal matrix](PERMISSION_SIGNAL_MATRIX.md) records the older source
and native-observation versions separately from the current runtime pin; usage
recognition is source-confirmed, not a live quota-exhaustion qualification.

### Recovery when a failure cannot be classified

For a live session without a recognized failure, expand **Having trouble?** to
reach output and the existing task controls. This help does not label the agent
failed. Use **Pause now** to interrupt current work where the task offers it;
**Pause after this step** waits for the step to finish. Cancel remains subject to
the task's existing rules. Setup and Single agent sessions retain their own
available controls. A view without task navigation still offers output access.

Current exited sessions without a result show factual recovery guidance when the
recorded exit or unfinished accepted turn supports it. Completed, replaced and
historical sessions are not inferred to have failed. Inspect output and current
recovery options; an unclassified exit does not establish a provider quota error.

If a release response is lost and the hold subsequently disappears, **Previous
provider hold release request** keeps **Check previous release request** available
for that exact saved request. Refresh and reload send nothing. A confirmed receipt
settles the request; a correlated service refusal ends that request and asks you
to refresh. Authentication, connection and uncorrelated failures stay uncertain.
This saved-request display is history, not an active hold or permission to resume.
It never changes the stored task version or invents another operation identity.

### Durable attention observations

The existing coordinator cycle classifies observations after its workflow step.
An observation failure rolls back its own writes and is logged separately; it
does not replace the workflow step's result or create another workflow action.
Recurrence counting uses a savepoint within the effective-hold transaction. A
recoverable observation error rolls back that savepoint while preserving the
ordinary hold, consumed report and exact source audit. The existing observation
pass later counts any missing effective episodes from those audits, without
replaying workflow actions. A lost transaction or failed rollback, savepoint
release or commit remains a workflow failure.

Candidate observations are private. Opening, resolving or changing a visible
observation advances the dashboard revision; unchanged sweep timestamps do not.
Read-only process snapshots retain unknown ownership as unknown.

The [workflow guide](WORKFLOWS.md) lists thresholds and recurrence rules. The
missing-session predicate covers only the reviewed manager waits for a plan,
plan proposal, implementation transition or handoff. Checks-phase and lane-yield
waits are excluded. Busy-after-exit classification requires current-build,
identity-bound exit evidence with the app's recorded stop-intent flag; historical,
restart-reconciled and cancellation exits without that flag are excluded.
Intentional stops do not create this notice. No observation repairs those states
or authorizes a retry. Notices resolve only from positive evidence for their exact
subject, not absence from a page or activity from another role.

## Completed setup and runtime probe sessions

After a retained Codex or Claude discovery/profile-probe session, or a fresh
Claude final-verifier probe, submits its accepted capability report, the coordinator closes that same invocation once its current
native Stop and process inventory prove it is idle. Human keyboard control,
pending permissions, uncertain guidance and recovery holds prevent the stop.
The stop reservation is one-shot and does not launch a replacement or spend
another resume. Setup still waits for a confirmed process exit before admitting
the next stage. A saved discovery proposal does not need editing while that exit
is pending; inspect **View output** and any recovery action if it remains open.

Ordinary runtime probes use the same guarded turn closure. The first retained
invocation exits without a report and keeps its one recall allowance. After
positive exit evidence, **Resume same native session** starts that recall;
LLMRelay never spends it automatically. The accepted reporting turn, including
a fresh-only final verifier, also closes once idle. Closing a failed report
preserves its failure; closing a passed report leaves **Publish exact ordinary
proof** as a separate action. The exact authorized fixture, profile, permit,
current invocation and report stay bound throughout.

When runtime command evidence fails the exact native command/count check,
LLMRelay records the rejection against that invocation and marks verification
failed. It does not save an accepted role result or publish proof. The same
guarded idle closure releases the session; the rejection remains visible after
exit. Choose **Prepare a new verification** to review a corrected scope and its
additional call allowance. Replaying the rejected submission returns the same
rejection, and neither closure nor replay authorizes another agent call.

## Missing-report reminders

In project settings, enable **Remind agents to submit reports**, then choose **Save report reminders**. The setting is off by default and applies to eligible current and future sessions. Additional prompts may use provider quota. Each role generation can spend at most two reservations across its lifetime; cancellation, restart, resume and toggling the setting do not refund them. A replacement generation has its own allowance.

The existing guidance display records the reservation count and delivery state. Queued or typed text is not proof of submission; matching native prompt evidence establishes submission, and explicit acknowledgement is separate. Worker reminders do not require a manager acknowledgement. If delivery is uncertain, inspect the agent output before deciding what to do next; LLMRelay does not resend the reminder or Enter automatically.

Disabling and saving prevents future writes, including Enter if it has not been written yet. Text already pasted cannot be retracted. Pauses, permission requests, recovery holds and manual input ownership continue to take precedence. Missing trustworthy safe-stop evidence leaves the session ineligible: reminders do not resolve the provider-dependent automatic-readiness limitation.

## History search

**History → Tasks** retains completed and archived tasks with the existing
Archive and Restore controls. **Search** reads saved task text, human comments,
report summaries and plans, review feedback, Explorer decisions, result feedback
and rework feedback across all attempts. Archived tasks are included unless you
select **Exclude archived tasks**. Internal setup fixtures are excluded, even
when an internal project identifier is supplied directly.

Choose a project or source filter, enter text, then select **Search**. Matching
is literal: `%`, `_` and quotes have no special meaning. ASCII letters ignore
case; other letters match case exactly. Queries are limited to 256 UTF-8 bytes.
Results show bounded excerpts, with up to 40 results per page. **Load more**
continues the same query; if saved state changes or the service restarts, use
**Refresh search**. Changing filters discards the earlier pages.

Select a result to read that exact saved source, including a previous attempt.
The reader checks its task and attempt ownership again and reports a missing
source instead of substituting a current report. **Open task** separately opens
the current task. Source text is displayed literally; long sources are marked
as truncated. Search pages and source responses are bounded to 128 KiB. Search
does not read raw transcripts, files or arbitrary report metadata, and opening
historical evidence never grants approval or changes workflow state.

## Codex observed usage

Session cards show **Observed usage (partial)** or **Usage unavailable**. Expand
**Technical details** for current-turn and session counts, observed response count,
source and last observation time. The task **Summary** shows its durable observed
total across attempts and sessions, including sessions outside the dashboard's
recent-history window. Cached input is included in input; reasoning is included
in output. Neither is added again to the provider-reported total. An explicitly
observed zero is zero; an absent cache-write count is unavailable.

**History → Observed usage and comparisons → Session usage** compares projects, workflow families or roles.
Choose filters and select **Apply**. **Sessions started (UTC)** selects sessions
by their saved start date, including both selected endpoint dates; the values
include those sessions' lifetime observations, even responses observed later.
These are session cohorts, not spending totals for a calendar interval. Archived
tasks and earlier attempts in ordinary projects are included; internal setup
fixtures are excluded. Unrecognized workflow identities appear as **Unknown
workflow**.

Each group shows its session population and observation coverage separately.
Sessions without observations and unsupported Claude sessions remain visible;
they do not become zero-token sessions. Valid measured subtotals remain partial.
Conflicting observations invalidate every affected group, including an alternate
owner in a different project or role. Groups must not be added together when
they share conflicting observations. Unresolvable saved ownership makes the
comparison unavailable rather than publishing guessed totals. Pages contain up
to 100 groups within 128 KiB. Refresh comparisons after saved state changes or a
service restart before loading another page.

The reader accepts exact Codex response records under a supported version-specific
contract tied to the current managed accepted turn. It uses the existing no-follow history path safeguards,
256 KiB record limit and 1 MiB tail. A missing turn boundary, incomplete file,
unsafe identity, missed observation or unsupported payload supplies no new count.
It does not backfill old history or count cumulative snapshots, inherited records
or sub-agent turns. Repeated reads and resumes deduplicate response identities;
conflicting ownership or counts make affected totals unavailable. Unchanged
managed bindings and file identities skip another parse.

Only counts, attribution, source identity and observation time are persisted;
raw transcript text is not retained by usage accounting. The exact-version
parsing contract is supported by source and static binary evidence. Deterministic
checks do not establish live native delivery, provider accuracy, billing or
complete account usage. Claude usage, quota/reset windows and costs are outside
this increment. Usage display never starts work, changes models, approves tools,
promotes readiness or releases a provider hold.

## Claude report permissions and policy migration

Managed Claude read-only roles use the supported `default` permission mode. If a
direct `role report` command reaches the Approval inbox, inspect the exact command
and choose **Approve once** or **Deny**. Always approve is unavailable. The same
one-time fallback applies to direct ordinary `role context --index` and
`role context --page <cursor>` commands; bare context, shell filters and wrappers
gain no approval exception. A report command must still
run natively and pass service report validation; permission delivery
alone neither submits nor accepts a plan. Long literal JSON is supported by the
app parser, without a claim about Claude's native allow-rule matcher.

Ordinary roles read every index page and every listed section page through the
authenticated role channel before reporting. Successful index and content output
is compact JSON of at most 4096 bytes including its newline. Index `complete`
becomes true only on the last manifest page; follow `next` until it is null.
Concatenating a section's `utf8_json_chunk` strings recovers its exact JSON,
including existing evidence truncation markers. A provider preview is not the
complete context. Do not open provider-spooled output or use native file search
or shell filters to recover it. Stale cursors require restarting from `--index`
and reading the new revision. A resume rotates the cursor's invocation scope.
Qualification keeps its prescribed bare context and retained-recall rules;
index and page operations are refused there, and Single agent has no paged role
context operation.

The new native context grants change Claude role capability identity separately
from the earlier permission-mode migration. Requalify affected profiles and Main
actors under this policy before new admission; frozen sessions keep their old
identity. This change does not retroactively combine those qualification rounds.

The mode, reviewer hooks and workspace/protected-root write denials change the
Claude read-only capability identity. Historical evidence and sessions retain
their frozen identity. Requalify affected selected profiles, reverify Main actors
where applicable, and use the versioned **Change Manager** action with current
proof, including when the selected settings revision is unchanged. Preserve the
existing plan, review budgets and history; replacement does not approve a plan.

A failed Main checkout verification does not block **Stop Manager**, either
**Change Manager** form, or **Continue Manager** when ownership is positively
settled: its exact session and actor generation show a quiescent exit or proven
launch nondelivery, or the service recorded `not_started` with no reserved launch
or live owner.
The failed record stays unchanged. Active verification, missing or mismatched
ownership, unresolved resumes, recovery, restart, or keyboard control still
block these actions. Older sessionless failures without that disposition
remain holds; absence of a session alone does not prove that nothing started.

Check old-generation guidance and permission waits before replacement. Safe-idle
replacement requires attention `none` and no unresolved native permission; the
interrupt form requests a stop when that boundary is unavailable, without
clearing unrelated attention or recovery holds. **Edit** and **Cancel** apply only
to unreserved ordinary queued guidance for the current Manager generation, as
described in [Workflows](WORKFLOWS.md#dashboard-workspace). A version conflict
on a first submission requires refreshing before submitting a correction. An uncertain
response retains the original request: inspect its outcome before retrying that saved
request. A refusal of the replay does not settle the earlier unknown outcome.
Generated reminders, old-generation messages, and reserved or unconfirmed
deliveries still require their specifically bound recovery actions.
If it cannot be delivered legitimately to the original generation, stop migration
for a bounded recovery decision rather than editing records or claiming delivery.
This change performs no live migration and does not attest network, process or
outside-protected-root write confinement; see [Security](SECURITY.md#claude-terminal-permissions).

## Main checkout verification recovery

Task Overview shows the authorized checkout and **Verify Main checkout access**.
A pending verification or possibly active current-attempt session blocks another
request. For TRIP, a recorded pre-launch failure is terminal and can permit an
explicit new verification after its control settles and the prerequisite is
corrected, subject to the current admission and ownership checks. An exited
session still requires proven process-group quiescence. Historical sessions
from older attempts do not themselves block the current action. Refreshing never
sends a new verification automatically.

Single-agent retains one writer generation per attempt, including a generation
whose native launch failed. If its existing verification is awaiting valid
evidence, finish that recorded evidence flow. A failed reservation cannot be
replaced by requesting verification again in the same attempt: cancel the run,
wait for ownership to settle, and verify fresh authorized lineage. Correcting a
launch prerequisite does not clear the retained-writer binding.

Functional Main verification offers publication only after its final turn exits
with verified quiescence and one accepted passed report revalidates against that
exact session and invocation. The first retained turn needs no report. A missing
or rejected final report fails verification and records its cause; rejected
submissions retain an operation receipt and session audit. Correct the cause and
explicitly request fresh verification. Cleanup preserves changed or unsafe
artifacts, and the service starts no automatic retry.

When a TRIP Manager's exact retained session cannot resume, Main verification can
qualify the same selected profile while the task keeps its resume-failure hold.
The request must match one unresolved rejection in the latest attempt, with the
original session proven quiescent and no independent hold. A failed verification
does not require that original session to remain the effective generation before
you explicitly request another verification. Changed settings or scope need their
own current authority; verification never clears the hold itself.

After the final retained turn settles and matching proof is published, Resume
session continues that qualified conversation with ordinary task input. The task
still keeps its resume-failure hold until you choose Continue. Continue may also
precede Resume session once proof publication finishes. Running, unfinished,
failed or cancelled verification cannot authorize Continue, and an independent
hold must be resolved separately. Final verifier sessions remain fresh.

For this qualified Main recovery, Continue completes the hold release in the
versioned human request without advancing the phase or queuing another control
step. Its durable receipt links the exact resolved rejection and completed
verification. Later recovery in the same attempt keeps that resolved history;
other unresolved rejections still block admission and release.

Admission is checked before creating functional challenge files. A failure before
reservation is recorded once without creating a session, proof or retry and
preserves the hold. Cleanup removes only verified owned bytes; changed or uncertain artifacts
stay available for inspection. If reservation or spawn evidence makes delivery
uncertain, the service retains the exact verification and session for explicit
recovery and preserves the existing resume-failure hold instead of treating the
launch as not started.

When verification awaits native evidence, inspect its exact session output and
review the recorded observations before publishing matching evidence through the
contract-specific proof operation. Functional-v2 uses the typed functional proof
path; inspect current `capability record-proof --help` for its file input. Legacy
denial payloads cannot substitute for functional observations. The dashboard does not infer proof from consent or completion.
Timeout/cancellation requests a stop and retains uncertainty until exit is
established; neither authorizes a replacement. Do not overwrite files or reset
the checkout to recover verification. Corrected scope or profile settings need
current admission and matching proof. Unchanged ordinary resume and authorized
rework reuse valid bindings without copying an ancestor's active session authority.

## Qualification contract changes

A new functional-v2 profile needs new matching evidence and task-profile
activation; an older ready group does not qualify it. Saved groups retain their
frozen contract and are labeled independently of status. For a failed check,
inspect the affected role output, correct its prerequisites, then explicitly
prepare and authorize a new verification. Staying with the same provider is
supported; changing provider is a user choice. Refreshing does not retry paid work.

For an uncertain proof-publication response, refresh and inspect the recorded
operation before retrying. The functional publication identity is the nested
`proof.operation_id`; reuse that identity and payload for reconciliation. Do not
create a replacement request merely because the response was lost. Permission,
provider-capacity, quota and restart holds still require their existing recovery
checks; functional qualification does not release them.

## Experimental conversation recovery

Structured conversations are available through the project-scoped Conversations dashboard. Execution remains closed while the compiled manifest is unqualified. The experimental `qualified_split_evidence_v1` label distinguishes real-model lifecycle evidence from standalone enforcement diagnostics; it does not claim an observed denied model-tool call. Release qualification does not replace per-project probing and activation. Active conversations share repository and global work capacity with tasks, and their processes count toward session limits. Reserved, stopping and uncertain ownership continue to hold capacity.

The dashboard’s Interrupt turn targets the exact session generation and active turn. It waits for both the native acknowledgement and correlated terminal outcome, keeping the process and capacity reservation for a follow-up. The legacy process-stop operation remains separate. Disconnect idle session records one stop request for the exact owned idle process; only verified descendant quiescence releases capacity. Intentional transport closure alone is not proof of exit. Restored pending controls require reconciliation and never automatically resend a signal. Genuine uncertain model input remains held.

Ordinary same-instance recovery may resume an exact native thread only after validating its binding, admission, native history and prior process quiescence. Uncertain delivery remains blocked rather than replayed. The bounded qualification fixture covers forced loss of an idle owned process followed by same-instance application reconstruction and resume; that evidence must not be described as an OS reboot or active-turn process-loss qualification.

Database restore invalidates every conversation native binding, including idle bindings, and invalidates admissions. Restored conversations are readable history only; start a new conversation after valid admission. Restored records cannot authorize signalling the old instance's processes. Uncertain prior ownership retains recovery holds until positively resolved. Backup manifests retain the source instance and conversation restore epoch.

Startup failures after process creation retain cleanup ownership and attempt exact-process cleanup. If identity, inventory or durable exit recording is unavailable, the session remains held for inspection; a failed start is not proof that no provider process exists. Qualification records cleanup even when a spawn operation returns an error, without retrying that operation.

A recorded terminal turn remains authoritative if a steering acknowledgement arrives late. The acknowledgement settles against the exact generation, thread and turn without reactivating the completed turn; duplicate terminal notifications do not create another completion.

The browser saves each conversation mutation’s exact request and operation identity before delivery, scoped to the data root and project. Reload reads the saved receipt without resending. Missing receipts and uncertain delivery keep sending blocked; a definitive persisted refusal or confirmed result can release the exact saved request. Unreadable and legacy session-scoped journals stay visible for inspection. Do not clear browser storage to resolve an uncertain request.

Promoted tasks retain immutable conversation source bundles in the state database and backups. Task edits and later conversation activity cannot rewrite them. A source-linked draft cannot be deleted; archive it when available. Restoring a backup preserves these reference bundles but never restores authority to resume a native conversation.

After reconciliation proves the exact uncertain conversation is history-only and its process has exited, **Retain uncertainty and allow separate work** preserves the full original request for inspection and releases only its browser active-request slot. This explicit action does not resolve delivery, resend input, or enable the old conversation. A separate new conversation requires a new deliberate Start. The dashboard checks fresh service evidence and retains the archived request before removing the active slot; storage failure keeps sending blocked. Serialized request limits are checked before publication, and receipt envelopes allow bounded recovery of earlier size-validation refusals. Proven wrapper-spawn nondelivery has an explicit refusal receipt; other failures remain uncertain.


## Workflow and provider comparisons

Open **History → Observed usage and comparisons**, select task or run comparisons,
choose filters and grouping, and select **Apply**. Task cohorts use task creation;
run cohorts use attempt creation, not execution start. Date endpoints are
inclusive UTC days. Archived ordinary tasks and earlier runs are included;
internal fixture projects are excluded. Never-run tasks remain visible.

Filters include project, workflow, preset, provider, exact model and effort,
profile revision, adapter ID/hash and dates. Workflow and execution filters must
match the same run. Whole-unit outcomes keep mixed/incomplete attribution;
matching-execution token observations have a separately labeled scope. Missing
historical identity is not filled from today's configuration. No cost estimate
or causal provider ranking is produced.

Use **Inspect all evidence** or a metric's inspection action to read exact
historical task/run/session, decision, check, recovery and timing facts. Source
links read supported historical sources separately; unavailable sources do not
replace saved facts. **Open task (current context)** opens current task state.
Applied results retain their filters while controls are edited. Changed saved
state or service incarnation requires **Apply again**, including before the
first evidence read. Groups and evidence pages contain at most 50 rows within
256 KiB; cursors are bounded to 8 KiB and long evidence reasons disclose truncation.

Human acceptance requires recorded human evidence. Human changes, provider
verdicts, authorized repairs, proven repair starts and recovery counts are
separate, potentially overlapping metrics. Unknown historical repair linkage
has explicit coverage. Checks reduce each run's selected matrix to its pinned
accepted receipt or latest eligible matching receipt; earlier reruns remain
inspectable. Empty selection, unknown selection, not run, running, stale,
unavailable and executed failure are distinct.

Timing reports observations, not exact native runtime. Start observations follow
launch identity checks; end observations follow confirmed completion and
quiescence. Their latency is unmeasured. Complete task elapsed-to-acceptance
requires first-execution coverage across all contributing attempts and epochs;
an older possible execution with missing start evidence makes that sample
unavailable. Complete interval sums require covered endpoints for every relevant
epoch. Known partial sums and missing/ongoing sample counts are shown separately.
Overlapping invocation intervals are not CPU time or task elapsed time. Recovery
waits cover only persisted recovery intervals, not all human or queue waiting.

Schema 46 adds transactional execution boundaries and separate conflict facts.
Absence-only reconciliation cannot invent an end timestamp; conflicting or
invalid evidence is unavailable. Eligible legacy observations have a labeled
basis; other history stays unknown. Whole-database backup/restore preserves the
facts without manufacturing missing endpoints. Comparison evidence never grants
process ownership, resume authority or approval.

## Knowledge history and recovery

An uncertain knowledge mutation retains its operation ID and original body in browser storage. Refresh and inspect its outcome before choosing an explicit exact retry; do not clear the saved request merely because a response was lost. Project and task changes cannot redirect a pending completion into the new view.

Private database backups retain knowledge revisions, approval events, receipts and frozen manifests. Restore preserves those historical bytes, but environmental source observations require a new explicit revalidation before future attachments. An old revalidation receipt cannot clear the restore hold. Direct assertions remain assertions. Revalidating knowledge does not release execution recovery holds or restore conversation admission.

Archive and supersession affect future selection, not an already-frozen attempt or conversation operation. If a task is held on knowledge, inspect its exact revision and source, revalidate or select a valid revision, and use the next-run preparation controls. Historical task attachments report availability separately from delivery. Sanitized diagnostic exports omit knowledge freeform statements, source excerpts and assembled input; private backups retain them.

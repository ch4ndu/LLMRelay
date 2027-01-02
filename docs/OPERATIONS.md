# Sessions, recovery, and diagnostics

[Back to README](../README.md)

## Find the right recovery action

| What you need | Start here |
| --- | --- |
| A task stopped or disappeared | [Troubleshooting](#start-here-when-something-needs-attention) · [Saved drafts](#saved-drafts) · [Restart](#restart-and-restore) |
| A reply is missing | [Check a saved request](#requests-with-an-uncertain-result) · [Phone outcomes](../mobile/README.md#when-a-task-needs-you) |
| A provider needs input | [Permission signals](PERMISSION_SIGNAL_MATRIX.md) · [Watch](TASKDECK_MANAGER.md) · [Provider limits](#provider-capacity-and-usage-recovery) |
| A tool changed | [Check a CLI update](#check-a-cli-update) · [Setup recovery](PROJECT_SETUP.md#interrupted-setup-and-workspace-recovery) |
| A result is ready | [Review and rework](#review-a-saved-result) · [Publish or merge](TASKDECK_LEDGER_DELIVERY.md#delivering-a-result) · [Worktree cleanup](#review-workspace-cleanup) |
| A service or data folder needs attention | [Service and menu bar](#background-service-and-menu-bar) · [Start fresh](#start-fresh-and-retained-data) · [Backups](#database-restore-points) · [Uninstall](#removing-agentpane) |
| You need earlier activity | [Chat recordings](#chats-and-recordings) · [History](#history-search) · [Lessons](#diagnosing-missing-lessons) |
| You use the command line | [Command reference](#command-reference) · [Stop and recover](#stop-and-recover) · [Terminal attachment](#attach-from-a-terminal) |

Examples use `agentpane` on PATH. You can also run `bin/agentpane` from
the ZIP or `AgentPane.app/Contents/Helpers/agentpane` from the Mac app.
See [Building AgentPane](BUILDING.md) for development builds.

## TRIP decisions from the CLI

Run `agentpane progression inspect --task T` and review the selected
attempt, outstanding evidence, remaining allowances and available actions.
Copy the current values into your decision. For example, to grant two
additional code reviews when that action is available, use a new operation
ID and the exact version and revision shown by inspection.

```sh
agentpane progression decide --task T --attempt A --expected-version 12 \
  --revision REVISION --operation-id UNIQUE_ID --action grant \
  --gate code_review --additional 2 --note "Allow two more code reviews"
```

Use `until_approved` with `--delivery-cap` to bound all task review
deliveries, including those already spent. A grant supplies capacity.
Review the proposed paid work before choosing `review` or `repair`.
To finish with exceptions, inspect the latest saved changes before choosing
`accept` at `acceptance`. Only use `--accept-saved-bytes` if you intend
to leave later edits out of an isolated workspace result. In the original
folder use `refresh` and inspect again after changes.

Use `agentpane progression --help` for control options and other actions.
If a response is lost, retry only the identical command and operation ID.
If the evidence changed, inspect again and make a new decision.

## Review a saved result

Open the task from the board, select **Changes** and choose **View changes**
or **View accepted changes**. The separate window compares
saved files against the task's original baseline, even if the checkout has
changed since submission. Choose a file, switch between unified and split
views, search, or adjust the display settings.

For a result eligible for rework, select line numbers to draft comments.
Choose **Review feedback → Open task feedback** to review comments and
the request together. Choose **Send feedback** to request changes.
Saved feedback stays on this Mac through a restart. If the result changed,
open **Decisions → Saved feedback** and review the old text before using it.
When the Single agent writer is unavailable, use **Prepare follow-up**
to put feedback in a separate draft. Check the new agent and files before
queueing it.

After rework, **Since last review** compares the new files with the result
you returned. It appears when both versions can be identified. A file
restored to its original contents can still appear here. Return to
**All changes** to comment on lines. Acceptance and delivery always cover
the full result.

Choose **Accept result** when the work meets your request.
Acceptance records your decision. To publish a managed task, open **View accepted
changes** and choose **Review pull request…**. Review reads the destination
on GitHub. You can leave the work on this Mac, approve creating a PR or
inspect an existing PR. See [publication and recovery](TASKDECK_LEDGER_DELIVERY.md#delivering-a-result)
for the separate approvals, file limits and interrupted operations.

The inline viewer supports UTF-8 text up to 512 KiB per side, 20,000 lines
and 16 KiB per line. Larger files and binary data retain their file summary.
If the result changes, reopen **View changes** from the current result.

### Recover a target comparison

Open **Review target changes** and choose **Refresh comparison status**.
After choosing **Stop this target check**, wait for the Mac to confirm
that the process exited. After an interruption, inspect the original request
before trying again. Check an uncertain push or merge separately.

When the unused draft is back in the backlog and the action is available,
choose **Cancel unused replacement** to retire the draft and its unused
grants. The old result stays available. An unfinished original task needs
a free task slot to return to the active list. If all slots are busy, wait
for one and retry. The original task stays on hold and keeps all previous
charges.

If the unfinished original previously had Full access, cancellation leaves
that grant closed. To start again, choose **End task…**, then **Start over**.
Review the new draft and its permissions before queueing it. The previous
workspace stays available for inspection.

## Check a CLI update

Choose **AI tools → Overview → Check all tools**. Under **Compare CLI
versions**, select Codex, Claude Code or AGY, enter the proposed version
and click **Compare**. The preview lists affected projects. It never
installs a CLI or requests a model turn.

After updating, choose **Check locally** or **Check again** beside that provider. AgentPane
checks eligible new versions on this Mac by default. If the feature you
need is unavailable, expand **Compatibility updates**, choose **Check for updates** and check
the provider again. AGY reports sign-in and Gemini quota separately when
supported.

Open **Project settings → History** to see earlier checks. Use **Setup** to
recheck the affected agent or team. On an existing draft, choose **Task
settings → Queue task…** to review remaining access. A new interactive Codex Manager needs the
0.178.0 profile and a [rechecked team](TASKDECK_MANAGER.md).

Repeating login or folder trust cannot add support for a new CLI version.
If Codex reports an incomplete installation, install the complete matching
macOS package and check **AI tools → Overview** again. A standalone executable
can pass sign-in checks while missing the helpers needed to start a task.
See [local inspection](PROJECT_SETUP.md#providers-local-inspection) for coverage.

## Start here when something needs attention

| What you see | What to do first |
| --- | --- |
| AgentPane cannot reach the service | Check the selected data folder, start the matching AgentPane service and refresh. |
| The **+** button is disabled | Finish typing, save open edits, check any pending request and reconnect if needed. Quick add works without project setup. |
| A saved idea cannot start | Choose the project and **Finish setup** for an eligible workflow. Review the agent, folder and any required checks. |
| A task in **Up next** or the board’s **To do** column has not started | Open its card. Check whether it is a draft, starts are Manual, an earlier task holds the folder or a check is missing. |
| An agent requests permission for an action | Check the command, role and folder in setup, or choose **Review permission**. Find pending requests under **Tasks → Sessions and permissions → Needs you**. |
| An agent asks for folder trust or terminal input | Open its session in **Watch**, choose **Take keyboard** and review the request. Choose **Finish typing** when finished. |
| A task needs a decision | Open **All projects → Needs you** and follow the action for that task. |
| A request timed out or its result is unknown | Use [Check request status](#requests-with-an-uncertain-result). Avoid repeating an operation that might have run. |
| Work is waiting after restart | Open the task and use **Resume after restart** or the recovery action offered. |
| An agent appears finished but the task is still active | Read the task's reason. Terminal text alone does not confirm completion. Use an explicit stop or recovery control only when appropriate to the displayed state. |

Keep AgentPane open. Approved project and task checks can continue while
you use other screens. To respond to a tool prompt, choose **Check session**
or **Open terminal** in the banner. Both open Watch for that session.
**Watch activity** opens read-only output. If the session has changed,
use **Choose a session** or **Return to setup** to find the current role.
If a command needs approval, review it in setup or **Needs you** first.
While a decision is being delivered, wait for its status before typing.
Choose **Take keyboard** only for the matching live session. If AGY
needs its role tools, enter `/mcp`, wait for them to appear and press Escape
to close the panel. Choose **Finish typing** to release the keyboard. Use
**Check Antigravity status** if the session still looks stuck.

Choose **Return to setup** or **Return to task** in the banner for decisions.
No cmux pairing is needed. **Stop setup** or **Stop preparing** prevents
the next step. Current sessions can continue.

After restarting the app, open **Project settings → Setup** or the saved
task. Check any unresolved request before asking to continue. AgentPane
rechecks eligibility and the saved results.
The previous preparation’s consent does not carry over. Review any remaining
paid checks and access requests. A changed folder, agent or CLI, conflicting
results or missing evidence can require [a recovery step](PROJECT_SETUP.md#interruptions-during-preparation).

Closing an output view does not stop an agent. Use task controls to pause or
cancel. For a planned shutdown, use `agentpane stop --drain` and wait for the
service to confirm that processes have stopped.

A **session** is one agent conversation. **Recorded output** is its saved text.
When a technical detail says **quiescent**, it means the relevant processes have
been confirmed stopped. Missing history or an uncertain process state can prevent
resume; the app should explain the next available action.

The sections below retain detailed recovery rules for troubleshooting. For a
first task, use the [README walkthrough](../README.md#create-a-useful-first-task).

## Chats and recordings

Check **Settings → Chat and recordings** for availability. **Chat**
appears for a supported CLI or when you have saved chats. Each chat
uses its own process and leaves all task places free.

### Personal Claude sessions and workspace terminals

1. Choose **Chat → New chat**, enter a title and select **Claude session**
   or **Workspace terminal**. The Claude option requires the supported
   Apple silicon build of Claude Code 2.1.358 and offers Opus 5.6 Medium.
   The terminal uses your Mac login shell, either zsh or bash.
2. For a project, open **Inspect workspace** and choose the original
   checkout or an eligible linked checkout. Return to **New chat** and
   check **Selected checkout**. You can also **Choose folder…** or use a
   **Scratch folder**. The app will not create a branch for a personal
   terminal or substitute another folder.
3. Check the program, starting folder, access and environment. Your
   personal terminal can edit files outside this folder. Git hooks and
   startup files can run. Claude can use your account and charge for usage.
   Select **Open with my normal Mac account access**, choose the matching
   Open button and confirm. If the result is uncertain, inspect the list
   before opening another terminal.
4. Choose **Take keyboard** (⌘Return) to type or paste. Check which
   program has focus first. Escape goes to the terminal. Use
   **Release keyboard** (⌘.) to return control to the app. If a program
   change or disconnection releases the keyboard, review the screen
   before taking it again. Input is never replayed.
5. Exit the program or release the keyboard and choose **Close terminal…**.
   Known background work may hold the folder. Check its status and use
   **Retry close…** when appropriate. Detached jobs may keep running.
   For an eligible closed Claude session, **Continue conversation…** asks
   Claude to resume that exact session in the same folder. The CLI may
   decline. **Remove from Chat…** removes the app entry. It leaves
   provider and shell history alone.

The host supplies the environment shown before opening. A login shell reads
its startup files. Claude starts directly. Programs requiring another user
identity or their own Mac sandbox may not work. The app does not save a
terminal recording in either mode.

One chat per repository can be open at a time. **Selected checkout** lets
managed tasks continue in separate worktrees, including local review commits.
That exception applies only to the selected project. Other projects that
overlap the folder or share the repository wait until you close the terminal.
**Choose folder** pauses managed work in all projects that contain the
folder, sit inside it, or share its Git repository through a linked checkout.
A scratch folder has no project hold.

The checkouts share Git references. Review the branch again after changing
it. With either project option, close the terminal before setup that copies
live files or runs commands, a target checkpoint, publication, merge,
relinking or workspace cleanup.

Argus Prime locks managed worktrees in Git so routine pruning keeps their
registrations. Opening a native terminal also checks older task copies.
Finish any interrupted cleanup and retry if a copy cannot be verified.
A personal lock stays in place and prevents app cleanup. Use the app’s
cleanup flow for managed copies. Manual removal requires unlocking the
copy in Git first. Wait until all work using it has stopped.

### Text-only chat

1. Choose **Chat → New chat → Text-only chat** and select **Model and effort**. Opus 5.6
   offers Medium or High. Opus 5.5 offers High. The default and earlier
   recordings use Opus 5.6 High. Open a new conversation to switch settings.
   Give it a title and select a project, a folder or **General folder**. Review both consent
   options, choose **Open chat…** and confirm. Claude uses its
   normal Mac sign-in.
   You can change accounts in the CLI. AgentPane keeps the conversation
   selected. Opening a chat sends no question.
2. When **Ready to send** appears, review the output and choose
   **Connect terminal**. Type or paste plain text. Choose **Send**
   or press **⌘Return**. Each message can cost credits.
   Wait for the reply before sending again. No tools, commands or raw
   keystrokes are available. If confirmation is lost, check the output
   before deciding what to do. AgentPane never sends the message again
   on its own. Press **Escape** or **⌘.** to disconnect and clear unsent text.
   Disconnect before managing recordings or closing the chat.
3. **Pause recording…** leaves the CLI running. **Resume recording…**
   saves new output only. **Saved recording** shows what was kept.
   A saved copy can include private text repeated in a reply.
4. **Close chat…** stops the CLI and keeps the recording. If closure
   could not be verified, the folder stays reserved. Check the reason
   and choose **Retry close…** when safe.

### Connection and recovery

If process monitoring fails, AgentPane keeps an open chat running while
it retries for up to five seconds. Input pauses. After monitoring resumes,
review the latest output and choose **Take keyboard** or **Connect terminal** again. If checks
keep failing, the service ends the connection and keeps the folder reserved.

If you lose the reply to **Close chat…** or **Close terminal…**, choose
**Check request status**.
AgentPane looks up the saved Close request without sending it again.
A recorded Close can still be waiting for processes to exit. If the
request remains unconfirmed, inspect the chat before deciding what to do.

Closing the window leaves the service running. On Quit, review the
shutdown prompt. Quitting while disconnected can leave chats running.
After sleep, a crash or logout, reconnect and check the chat's status.
If the service lost track of a live process, its folder stays reserved
until a later Mac restart confirms closure. A chat never restarts
automatically. Unsent input can be lost. Check for active chats before switching data folders or restoring
a backup. A backup can contain saved terminal output.

### Plan tasks in a project chat

1. Select an open or closed project chat. Disconnect the terminal, then
   choose **Plan tasks → Enter requests**. Keep a copy of the project,
   chat and epoch reference if you need CLI access later.
2. Use **Add request** and **Add group**. Assign each request once.
   For example, assign two related requests to the same group. Enter
   the grouping reason, scope, exclusions and finish line. Choose a
   prerequisite if needed and select **Include draft** for each group
   to keep. A new dependent needs its prerequisite selected or linked.
3. To save reviewed inputs, choose **Review project source → Use this
   source**. In each new selected group, add its constraints, decisions
   and open questions. To add an unfinished change, enter its path,
   choose **Staged** or **Working file**, then choose **Review change**.
   Read the full diff before you choose **Include this change**. For a
   saved report, choose its task, then **Review report version → Include
   this report**. Nothing is selected for you. Without reviewed inputs,
   the version saves text only.
4. Choose **Save version**. If the branch, commit or an included change
   differs from your review, Save stops. Review that input again. Check
   the saved suggestions, selected groups, prerequisites and digest.
   **Compare with current source** checks later changes when you ask. It
   never changes the saved version.
5. **Approve plan… → Confirm approval** records only your decision.
   **Create selected drafts… → Confirm creation** adds new Ideas to the
   project. For a version with reviewed inputs, first turn on **Use saved
   version**, or choose **Revise plan instead**. A changed, replaced or
   unavailable saved report blocks both decisions until you revise.
   Skipped groups create nothing.
6. Open a draft or resume local edits from the plan. In **Tasks → Ideas**,
   **Reject draft…** removes the Idea permanently. A later version cannot
   recreate it. Rejecting a prerequisite leaves its dependents on hold.
   You can reject those separately.
   **Revise plan** keeps published groups and request assignments. A new
   approval covers the new suggestions. Existing Ideas keep their own edits.
   A revision keeps the brief text for new groups. Review the source,
   changes and reports again.

Unsubmitted plan edits kept for this session are lost when you quit.
Deleting a recording leaves saved versions, decisions and links in the
workspace. Open **Original Chat plan** from a linked Idea or task. If no
link remains, deleting the recording removes the last route in the app.
Before deleting, choose **Technical details → Copy technical details**
and keep the [read-only CLI command](WORKFLOWS.md#local-cli) for that
workspace. Add `--version N` for an earlier version. For a custom workspace,
insert `--data-dir /absolute/path` after `workflow`.

If a reply is lost, close the plan and choose **Check request status**.
Check the original operation and the current drafts separately. A missing
receipt means delivery is still unconfirmed. After a service restart you
can check the original request in the same workspace. Resend is available
only in the original service session and requires your confirmation. Keep
the original ID and content. Never repeat a Chat message to recover drafts.
Resolve unconfirmed work before switching app versions.
Older versions cannot convert a linked Idea. Reopen it in a version with
Chat plans to check its source and prerequisite.

### Manage saved output

**Settings → Chat and recordings** starts with three open chats, 64 MiB
per recording and 512 MiB shared. Each meter warns at 80%.

- At the per-chat limit, new output replaces the oldest saved output.
  Choose **Increase limit** or **Save a copy…** before it fills.
- At the shared limit, chats continue and recording stops. Use
  **Manage recordings** to free space or raise the limit.
- Choose **Review limits…** to see which output a reduction would remove.
  Cancel to keep the current settings. To delete a recording, close
  the chat first. These changes leave the CLI's own history intact.

## Background service and menu bar

Open the packaged `AgentPane.app` to manage one instance. New installations use
`~/Library/Application Support/AgentPane/Instances/Default`. To select another
instance, launch the app executable with `--data-dir /absolute/path`. Verify
the path before installing or starting the service.

Choose **All projects** in the project menu to see work across folders. Choose **Tasks**, then select a project to open its board. **Finish setup** opens workflow choices for that project. Use **Back** (⌘[) to return to the previous view. If you need the previous sidebar during the transition, finish editing and choose **Workspace actions** (…) → **Show previous navigation temporarily**.

In Argus Prime open **Settings** (⌘,) → **Appearance**. On a new Mac,
**Jade** sets the accent and running Dock icon. **Vermilion** and
**Periwinkle** change both together. Finder and the Dock when the app is
closed use Jade.

If you saved an earlier theme or icon, the app opens in **Classic**.
Return to Classic at any time to choose among the six earlier themes and
six independent icons, including **Flare**. Switching themes keeps these
choices, the mode (System, Light or Dark) and the density on this Mac.
If artwork is unavailable, replace the app with a verified copy. Keep
your existing data folder.

In **Settings → Appearance → Reading**, choose **Folio, 13 pt** or
**Folio, 15 pt** for a black background and Apricot accents. Choose
**Ordinary** to use your saved mode, theme colors and density-based text
size again. Density controls spacing in all three choices. Your theme
still sets the Dock icon while Folio is on.

With Folio, opening **Queue** shows the full list, with **Running** above
**Needs you**. Select an item to see its details beside the list. Drag the
divider to resize the list for this density. Choose **Full queue** to return
to the list. A link to a particular request still takes you to that request.
On wide windows, choose **Sessions and Watch** in the sidebar. Use
**Show navigation as tabs** to move those destinations to the top.
Narrow windows show the tabs automatically.

Project setup checks appear in **Queue** and **Decisions**. If **Open task**
shows the setup explanation, choose **View agent check** to see the request
in **Decisions**. Opening it leaves the decision to you.

Use **Queue** to find decisions and watch work in progress. Open a running task to see its live sessions. Click in a pane to scroll. Select **Take keyboard** to type in one eligible terminal. **Finish typing** (⌘.) releases the keyboard and keeps the session running. See [Manager and Watch](TASKDECK_MANAGER.md) and [Project memory and delivery](TASKDECK_LEDGER_DELIVERY.md).

The section menu in **Tasks** includes **Sessions and permissions** and **History**. Select a session to see its details or choose **Read recorded output**. Elapsed times can include idle time. The service keeps a bounded list of sessions. For older activity use **History**. Clear session filters with **All sessions** before checking **Needs you**. On supported sessions, **Queue guidance** delivers instructions at a safe pause. Instructions never grant permission.

Open **Settings → Service and recovery** to check the service and review recovery options. Overview descriptions are limited to
8,192 characters and the overview response to 8 MiB. Open the task to see more. Native service requests and responses are bounded at 1 MiB
and 16 MiB respectively, including framing. If a view fails, refresh and check
service status. Drain work before replacing a running AgentPane service.

If the app shows **Unconfirmed request**, refresh and inspect the affected
item before submitting more work. Where offered, reconcile provider checks or review and resend the exact saved request. The app never retries a change automatically. After a service restart,
inspect the current state manually. **Remove saved request…** clears the local
record only. It cannot undo work or establish that the service refused it.

After a lost response, choose **Check request status**. For a general
request this refreshes the workspace. Check the affected project or ticket
before deciding whether to resend. A missing result can mean the change
already happened. Removing the notice cannot cancel the original request.

Use **⌘F** on the board to search and **⌘R**
to refresh. Wait for the local save indicator before leaving a draft.
If a draft belongs to an older project or service, review and copy any text
you need before discarding it. Closing the
window with **⌘W** leaves the menu bar available. Choose **Show workspace**
(**⌘1**) or click the Dock icon to reopen it.

Five seconds after a healthy check finishes, the app checks the service
again. It backs off after connection failures.
While running, the service supplies fresh attention data even if the task list
has the same revision. The app reads the workspace when the window or a
Slack alert needs it. A deliberate stop still allows discovery at the normal
interval.

Choose **Refresh status** to verify the installation and login setting now.
The Mac checks for file changes on each cycle. It repeats full verification
at launch, on wake, before an installation decision and on the first
healthy poll after 60 seconds. A missed change can take up to a minute plus
one polling interval and verification time to appear. A failed installation
check can hold Start while the live service still reports requests.

AgentPane checks an unfinished installation, a pending login change or
a start request with no responding service on every poll. While the
folder and installation evidence remain current, ordinary checks leave
unchanged recovery controls in place. You can keep **Startup error**
expanded while checking the same failure. If the service has an open start
request but remains unreachable and macOS cannot confirm its registration,
the next poll shows **Checking installation…** again.

If setup discovers existing data, review the provider-credit warning
before choosing **Start service**. Use **Stop service** to check for
active work and confirm a stop. A lost connection alone cannot confirm
that work ended. If another copy changes the usual data folder, check
which folder is selected before trying again. **Quit app only** leaves
running services alone.

Choose **Set up and start** on first use. Installation
copies the executable into an owned per-user installation and does not launch
agents. **Start service** checks the private connection folder, requests a
launch and waits up to 20 seconds for a reply from the installed process.
AgentPane recreates a missing temporary connection folder at startup, including
when starting at login. It will refuse an unsafe folder or an unrelated file
at a socket path.

If you see **Service update needed** for an AgentPane service from a
different build, finish active work first. Choose
**Stop service** if the service is running or an earlier start
request is still active. Choose **Update service**, then **Start service**.
If you previously used start at login, enable it again after replacing the service.

If the service exits before it is ready, expand **Startup error** and use
**Show diagnostics folder**. Check the latest entries in `service-error.log`.
If a process is still starting, refresh status before retrying. A timeout
does not stop the process or reset the data folder.

**Start the service at login** affects future logins only. It does not start
current work. **Stop service** records stopped intent before drain,
so a deliberate Stop stays stopped at the next login until you explicitly Start
again. Disabling login startup does not stop a currently running instance.
Before stopping or quitting, AgentPane checks for sessions and checks in progress.
If work may be interrupted, review the warning before continuing. **Stop service**
leaves the window open so you can restart it.
**Quit AgentPane** (⌘Q) drains active work on the selected instance and waits
for the host to stop. This also applies to a host started from a terminal.
If the stop cannot be confirmed, choose **Keep open** to check its status.
**Quit app only** closes this copy of the app and leaves any running service
and chat CLIs alone. For an incompatible workspace that reports offline with
no pending start, AgentPane may offer this option immediately. It does not
count as a verified shutdown.

If installation fails, check the error shown in the workspace. For an
incompatible database, review [Start fresh and retained data](#start-fresh-and-retained-data).

To check an unconfirmed request, return to its original workspace and
choose **Check connection**. When connected,
choose **Check request status** before deciding what to do. **Copy recovery
details** copies reference numbers and service status without request contents,
paths or logs. If the service exited with a start request still open, check the
diagnostics first. **Stop service** clears that request before another start.

If a login change is interrupted, status shows the current startup setting
and the unfinished operation separately. Choose **Finish enabling service at login**
or **Finish disabling service at login** to complete the original choice.
The equivalent terminal command repeats the same direction. Finish the pending
operation before reversing it or uninstalling. Uninstall preserves the staged
login record until the original login command finishes.

Equivalent terminal controls use the same explicit instance directory:

```sh
agentpane service --data-dir /absolute/path install
agentpane service --data-dir /absolute/path start
agentpane service --data-dir /absolute/path status
agentpane service --data-dir /absolute/path workspace
agentpane service --data-dir /absolute/path login enable
agentpane service --data-dir /absolute/path stop
agentpane service --data-dir /absolute/path login disable
agentpane service --data-dir /absolute/path uninstall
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
`~/Library/Application Support/AgentPane/Services/`; logs stay in the selected
instance's `logs` directory, available through **Show diagnostics folder**.

Choose **Enable notifications…** to request macOS notification permission.
Notifications contain generic attention text, without task titles or transcripts.
The current attention list establishes a quiet baseline. New supported attention
episodes can notify; unsupported or ambiguous episodes remain in the count.
When you click an alert, the Mac checks the workspace and the saved
request. If the alert belongs elsewhere or its record is gone, open the
app and review **Needs you**. Otherwise, the workspace opens and
checks whether the request still applies. Opening an alert never approves,
resumes or executes work.

The Mac saves notification attempts and checks pending and delivered requests
after restart. It suppresses uncertain attempts and retries a confirmed failure
at most once on the same service run. Missing status, incomplete snapshots
and a service restart can establish a new quiet baseline.

The Mac keeps up to 512 notification records. It makes room for new alerts
by removing records for requests it can no longer identify in the current
list. If a request returns after its record was removed, you may get another
alert. Check the current list in AgentPane for any requests you missed.

### Slack alerts

Slack alerts are optional and independent of macOS notification permission.
The Mac sends messages to one private channel. Answer requests in AgentPane.

1. Join or create a private channel. Check its membership and retention rules.
   Get workspace approval to install an app if required.
2. In [Slack app settings](https://api.slack.com/apps), create or select a dedicated
   app. Enable [Incoming Webhooks](https://docs.slack.dev/messaging/sending-messages-using-incoming-webhooks/).
   Choose **Add New Webhook to Workspace**, select the private channel and authorize it.
   This setup needs no bot token, public endpoint, inbound port, MCP server or AI call.
3. On the Mac, open **AgentPane → Settings → Notifications → Slack**.
   Paste the URL into **Incoming webhook URL** and choose **Save webhook**.
   Saving or replacing the URL turns off alerts and sends nothing. The URL stays
   in macOS Keychain. Treat it like a password. Keep it out of chats and screenshots.
4. Choose **Send generic test**. Confirm receipt in the intended channel and
   on your phone. Check Slack mobile notifications for that channel if needed.
   Once Slack accepts a request, phone delivery still depends on your settings
   and connection.
5. Under **Projects and privacy**, choose the projects to watch. Messages
   are generic unless you allow a project name, task title or fixed event
   summary for that project. Choose only labels that everyone in the channel
   can read. AgentPane omits some labels for safety.
6. Review **Events**, set local quiet hours if needed and enable **Send Slack
   alerts**. Equal start and end times silence automatic alerts all day.
   Leave the Mac awake and online with the menu app and service running.
   **Close Window** is fine. **Quit AgentPane** stops alerts.

If delivery is unknown, check the channel before sending another test.
On Keychain failure use **Reconnect Slack**, test the destination and
turn alerts back on. A service or app restart skips existing waits.

**Send generic test** only checks the connection. Ordinary permission
alerts cover task work. Approve setup and validation prompts, including
one-time reports, on your Mac. Existing project blockers can still alert.
If the service cannot verify the full set of current requests, recoveries
and sessions, Slack settings shows why alerts are waiting and which
selected projects are affected. Review pending requests on this Mac and
refresh. Before sending, the Mac checks that the same request is still
waiting and your settings still allow the alert. A request that closes
while the Mac reads Keychain no longer qualifies.

### Optional cmux pairing

Use **Watch** for the built-in terminal. For automatic output routing from
a background host to cmux, run this command from your shell in cmux.

```sh
agentpane service --data-dir /absolute/path pair-cmux
```

Pairing belongs to that live cmux generation and service incarnation. It survives
the pairing command's exit, but cmux or service restart requires pairing again.
It does not change cmux settings or bypass its independent endpoint policy.
If pairing fails, keep using **Watch** or [attach manually](#attach-from-a-terminal).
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

### Review a request beside a live terminal

In **Queue** or **Sessions**, open the live terminal for the agent that
needs a decision. Check the project, task, session and requested action
below its output. If you are typing, choose **Finish typing** first.
Review one request and confirm the answer. When offered, preview the
scope before choosing a reusable rule. Setup requests are one-time only.

If a request changes, expires or gets an answer from your phone, check its
current status. A saved decision can still be awaiting delivery. Delivery
alone cannot tell you whether a command succeeded. Use **Needs you** to
resolve an uncertain request before considering another action.

A prompt inside the CLI, such as a folder trust question, belongs to that
program. Use **Take keyboard** for it. Plan and publication approvals stay
with their own review controls.

The **Needs you** tab in Sessions keeps the original request for an unresolved action, including
across closing and reopening the view. A refused retry retains that request until
its original outcome is resolved. If saving or reading AgentPane’s approval
record fails, the view sends no new action. If the service confirms success but
AgentPane cannot clear that record, the view reports the cleanup problem
without treating the confirmed action as failed.

Migration and setup-manager replacement can advance the version before final
publication. Their recovery requires a separately authorized request with the
refreshed version and a new operation ID; do not modify the saved original
request to bypass its version check. For manager replacement, recovery resumes
setup discovery with the newly selected manager. See
[interrupted setup and workspace recovery](PROJECT_SETUP.md#interrupted-setup-and-workspace-recovery)
for the corresponding project controls.

## Startup and native access

The Mac reuses one private connection for service status, attention and
workspace snapshots. It may retry a lost read once after checking the
service identity again. A restart invalidates the old connection. While
the service drains, the app checks status only. It uses the bundled CLI
to verify the installation and handle service actions. Refresh and
reconcile any uncertain action before deciding whether to submit it again.

Open a card on the board to review its task, attempt and recovery options.
Check the live terminal or **Sessions → Needs you** for permission requests. When the
destination changes or disappears, AgentPane explains the failure and
refreshes once. Opening an item never executes its action. A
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

You can enable native alerts in the menu. Opening an alert rechecks the exact task and its current state.

The default macOS data directory on a clean installation is `~/Library/Application Support/AgentPane/Instances/Default`. An explicit data directory must be absolute and must be reused for every command targeting that instance.

```sh
agentpane serve --data-dir "$PWD/.local/my-agentpane"
```

For optional cmux routing, run `serve` from a terminal inside cmux to enable automatic attachment creation and focus. The host must verify its process ancestry for the current service boot; a reachable socket or a copied cmux environment variable is not sufficient. An outside-cmux or inconclusive host keeps workflow control available and shows the manual attachment command instead.

Automatic cmux commands use the exact absolute executable captured from that still-live ancestor. They never resolve `cmux` again through `PATH`.

Keep that terminal open while you use this foreground instance.

In another terminal:

```sh
agentpane status --data-dir "$PWD/.local/my-agentpane"
agentpane state --data-dir "$PWD/.local/my-agentpane"
agentpane diagnostics --data-dir "$PWD/.local/my-agentpane"
```

`status` reports session counts by state and compact records for the 100 most recently created sessions. `session_summary.truncated` identifies a partial history; `coordinator.active`, active checks and process-inventory uncertainty are separate current-state observations. Launch configurations and full historical records are omitted from status so accumulated history cannot overflow its control-message limit. Use `capability inspect --session <id>` for one full record.

AgentPane stores human control authority separately from role credentials. Role processes cannot use same-user Unix access as human authority. Service hooks, human authentication, session state, and other repositories remain outside an implementer's write root.

## Attach from a terminal

In **Watch**, choose **Finish typing** to release the keyboard. The
**Ctrl-]** shortcut below applies to a manual `agentpane attach` session.

For optional cmux presentation, AgentPane owns one cmux workspace per task in the current service boot and one active, mode-neutral terminal for each exact live role-session binding. **Open in cmux** creates a view-only terminal. **Show in cmux** focuses an existing one. It does not acquire, release, renew, resize, or take over a keyboard lease. **Take keyboard control** requests a revision-bound acquire on the same authenticated attachment connection; **Release keyboard control** or **Ctrl-]** returns that connection to view-only without stopping the provider. Keep the terminal hosting `serve` open: cmux presentation is separate from the service and does not install a background service.

If a bounded create, focus, health, or global-tree observation does not yield the exact validated identity required by the protocol, AgentPane records the reservation as unknown and does not retry or reuse it. **Clear unconfirmed connection record…** is an authenticated human action available only while the exact provider binding is still live and no child attachment is live. It retires the durable reservation without addressing, closing, or selecting any possible cmux surface; opening again remains a separate explicit action. If the exact attachment client is live while the surface identity is unknown, AgentPane reports `unknown_live` and keeps that authenticated output connection alive in a distinct Hold state. Hold preserves the durable control record but does not treat it as local authority: the client sends no renew, input, resize, acquire, release, or takeover request until a later exact sync resolves the presentation. Detach or any rejected late input operation clears the connection's in-memory secret and reconciles the durable state. A timeout, denial, malformed response, invalid UTF-8, oversized output, or error text never proves terminal loss.

Only a successful, schema-valid global `system.tree` inventory can prove that an owned workspace or surface disappeared. A validated loss never creates a replacement in the same operation while its exact attachment is live or its matching bounded human lease remains active. The loss first returns `Retire`; the connection clears its in-memory secret/lease and then detaches to record the exact binding ended. A positively observed expiry of that exact bounded lease is the only alternate retirement proof. Only after that durable retirement may a later explicit View reserve one fresh view-only terminal with retained output replayed for the exact transcript epoch. It does not restore a prior lease, focus or inject into the old pane, restart the provider, resume workflow work, or resume the native conversation. A live attachment that ends or fails while its pane still exists follows the same historical-pane rule: a later View creates a fresh view-only surface in the still-owned task workspace.

To watch an existing live session manually, use the same instance data directory and the session ID shown by AgentPane:

```sh
agentpane attach --data-dir "$PWD/.local/my-agentpane" --session <SESSION_ID> --view-only
```

A `--view-only` attachment reads captured output without requesting or renewing an input lease. Omit that flag to request exclusive keyboard control. Its opening message says whether it owns input or is view-only. If another viewer owns input, use `--takeover` explicitly to transfer control; the former owner's lease no longer authorizes input. Only the input owner changes the provider's terminal dimensions. Use **Ctrl-]** to detach and return to your shell without stopping the provider. **Ctrl-C** is sent to the provider while you own input. This manual diagnostic path does not adopt, focus, close, or mutate a persistent AgentPane pane.

Attaching does not launch another agent or resume an ended conversation. It stays bound to the exact session generation and transcript epoch; a service restart or replacement requires a new attachment after the appropriate recovery action. A control client renews its input lease while connected and releases it on normal detach. A connection that stops sending requests for 90 seconds is closed and its attachment ownership is released; normal output polling keeps a healthy attachment connected even when the agent is quiet. If ownership is lost, it becomes view-only and does not silently take control again. Output retained after a normal provider exit can drain to an already connected client, but a new live attachment requires a running session. A capture-gap message means older output was removed by bounded retention.

## Share project reads with a local tool

A command or MCP client on this Mac can ask to read one project. You review
and approve each request in the Mac app. See
[Shared read authority](SECURITY.md#shared-read-authority) for what is shared
and what the approval covers.

Install AgentPane in `/Applications` or `~/Applications` and start its
[background service](#background-service-and-menu-bar). The app, its bundled
command and the service must come from the same version and use the same data
folder. Add `--data-dir /absolute/path` after `read` or `mcp` for a folder
other than the usual one. A copied command, a different build or a foreground
`agentpane serve` cannot use shared reads.

1. Start a request and leave it running. Leave out any option you don't need.
   The project name is always included.

   ```sh
   /Applications/AgentPane.app/Contents/Helpers/agentpane read --tasks --search --export
   ```

2. In the Mac app, open **Projects**, select the project and choose
   **Project settings**, then **Read access**. Choose **Refresh** if the
   request is missing, then **Review**.
3. Compare the request code with the one your command or tool shows. If they
   differ or you didn't start the request, choose **Deny request**.
4. Confirm that the codes match, turn on the parts to share and choose
   **Review information**. Check the listed information, then choose
   **Allow reading**.
5. Enter one JSON request per line in the command.

   ```jsonl
   {"kind":"status"}
   {"kind":"read","query":{"operation":"list","category":"tasks"}}
   {"kind":"read","query":{"operation":"search","category":"tasks","text":"release"}}
   {"kind":"read","query":{"operation":"export","category":"project"}}
   ```

For more detail, add `--details attempts,checks` alongside `--tasks` when
starting the request. The five optional categories are `attempts`,
`decisions` (recorded tool choices), `activity` (agent sessions),
`workspaces` and `checks` (past results). In **Read access**, select
**Tasks** and the categories to share. Review each category before allowing
access. Clearing **Tasks** clears the details. See
[shared fields](SECURITY.md#shared-read-authority).

For example, after approval for check results, enter

```json
{"kind":"read","query":{"operation":"list","category":"checks"}}
```

Use `detail` with a returned `reference` for one item. Pages hold up to 25
rows. To continue, repeat the same query with `next_cursor` as its `cursor`.

For a single result, pass the query with `--once`. Approve the request, then
press Return in the terminal. The command prints one result and exits.

```sh
/Applications/AgentPane.app/Contents/Helpers/agentpane read --tasks \
  --once '{"operation":"list","category":"tasks"}'
```

For an MCP client that starts local servers over standard input and output,
set the command to the same bundled `agentpane` path with the argument `mcp`.
The client calls `request_access` and shows you the code. After you approve,
it can use `read_shared`. `access_status` shows the decision and time left.
To ask for details, include `"tasks":true` and a `details` array in
`request_access`. Use the same category names as the command. Search and
export require separate choices. Each server process can make one request.
Restart the server to ask again.

A request waits up to 5 minutes. Approved access lasts up to 10 minutes and
cannot be extended. Up to four requests can be open at once. Choose
**Stop sharing** to end access sooner. Closing the **Read access** window
leaves it on.

| If this happens | Do this |
| --- | --- |
| Shared reads are unavailable | Check the install location, versions and service. Reopen the app and restart the command after an update. |
| The request expired, was denied or was stopped | Start a new request. |
| The shared information changed | Start a new request and review the current information. If you haven't approved yet, refresh and review again. |
| The command, MCP server or service stopped | Start it again and make a new request. Earlier approval does not carry over. |
| The Mac app could not confirm your decision | Check the status it shows, or choose **Refresh**. Sharing may be on. Choose **Stop sharing** if you don't want it. AgentPane does not resend the decision. |
| The Mac app disconnects while **Read access** is open | You can still choose **Close**, but sharing may stay on. After the app reconnects, choose **Refresh** and check the request code. If the window closed, open **Read access** again from **Project settings**. |
| The information could not be read | Share fewer categories. The limits are 512 tasks, 256 entries per detail category and 1 MiB across the selection. For larger projects, share just the name. |

## Saved drafts

**Tasks → Ideas** separates unfinished edits on this Mac from ideas saved
in the current workspace. Use **Resume** for an unfinished list. After
pasting, uncheck any lines you want to leave on this Mac and check the
number on the Save button. To use a saved idea again, choose **Duplicate**.
Discarding an unsent edit leaves the saved version in place. Saved ideas
share 4 MiB, including their settings. If a save exceeds that limit,
the whole list stays unsaved. Keep your edits on this Mac and shorten,
convert or delete saved ideas before trying again.

Choose **Create draft** to make a task without requesting a start. If an
interruption leaves the outcome unclear, check the saved request and the
project drafts first. A converted idea can only create one task. A queued
task can be waiting for approval, a dependency or a free place. Open
**Tasks → Up next** to see why. Choose **Withdraw Start** before the
task starts to send it back to Drafts. This works in Manual and Automatic
mode and leaves the project's queue setting unchanged.

The project board shows **Local drafts** when that project has saved forms.
Choose **Resume** to continue a current draft. After a restart, a plain new-task
draft can be read-only. Choose **Copy text to new draft** to reuse its title,
request and checklist in the same project. Agent settings, checks and access
do not transfer. The original stays available. For an unresolved save, check
the saved request before starting another task.

Use **Finish later** to keep edits on this Mac. If AgentPane cannot confirm a save, keep the form open and copy the text before leaving.

## End a task before acceptance

Open the task and choose **End task…**. Check the folder and the list of
tasks that depend on this one. **Keep workspace** keeps history and any
existing workspace. **Start over** also creates one new draft with the
same dependencies. Check the new draft's settings and access before
starting it. Neither option applies changes or removes edits in the
original folder.

Until the service can verify that work has stopped, the task stays on
hold. If an agent is still running, open **Finish stopping this task**.
Choose **Ask it to stop again**. **Force stop this process** can interrupt
writes. Review the process before confirming. Choose **Retry End** to
check the task and its workspace again. AgentPane keeps a reservation
when it cannot tell whether workspace creation started.

When the task ends, open an unstarted dependent and choose **Review dependencies**.
Use **Release dependency…** or **Redirect to…** to change a direct link. Indirect links remain. For a task that has already
started, use **End task… → Start over** and edit the new draft.

### Review workspace cleanup

1. Open **Settings → Storage**. Choose **Check size** to see the current total
   and a breakdown by workspace. If a size is unavailable, check the hold
   and refresh. This check gives no permission to delete anything. Choose
   **Open task history**. In **Activity**, choose **Review workspace
   cleanup…**.
2. Check the path for each attempt. An earlier attempt may have its own
   workspace. Any copies you saved elsewhere still take up disk space.
   Save what you need before continuing.
3. After ending a task, choose **Delete task workspaces…** to remove its
   copies. For an accepted, unmerged result, **Discard accepted result…**
   permanently ends the option to publish it. Dependent tasks stay blocked.
   A pending PR or uncertain outcome can prevent these actions.
4. Check what stays and what will be lost. If AgentPane lists unexpected
   files, review them separately. Confirm with the named button. Return
   does not authorize deletion.

A verified merge can trigger cleanup once the worktree matches the saved
result and the processes have stopped. The original project, commits,
branch, reports, decisions, PR links and any published work stay in place.
Close editors and shells using a listed folder before cleanup. If the
review changes or a file is in use, check what remains. After a lost reply,
use **Check request status**. Choose **Retry cleanup…** only after reviewing
the remaining items. A database restore cannot bring deleted files back.

Preview inspects the copies without reserving them for removal. While
AgentPane inspects a cleanup request, other tasks can save decisions.
Archiving the task during inspection invalidates the review. If another
task starts in the repository, automatic cleanup can leave the copies
for manual review. Later queue checks skip that retained result.

Once removal starts, **Archive** and **Restore** wait until AgentPane
confirms the remaining inventory and saves the final result. Starts and
rework in the same repository wait while cleanup owns it. They resume
automatically when it releases the repository, subject to independent
holds. During shutdown, AgentPane stops between file operations and keeps
the record of completed steps. An interrupted inspection requires a fresh
review. An interrupted removal keeps its original plan and progress.
Review remaining files before retrying. If the last file was already
removed, AgentPane checks the saved record, folder ownership and completed
steps before it records the result. This step removes no additional files.
A replacement folder or a changed record keeps cleanup on hold.

If a Chat folder disappears, open **Inbox → Review chat** and check the
title and path. Reconnect the original volume and choose **Recheck folder**,
or use **Close chat…** and, if offered, **Retry close…**. A replacement folder at
the same path has a different identity. Starts wait until ownership can be
verified or closure is confirmed. AgentPane rechecks remaining chats
after a close. You can still list local branches in an independently
verified checkout.

**Quit AgentPane** requests a draining stop once. It allows up to 30 seconds
for service communication and exit confirmation. If the service is still
stopping or the reply was lost, refresh service status. A worker finishing
cleanup, Chat or backup can still own the instance. If someone chooses
**Start** while quit is pending, refresh to check the new service intent.
The previous quit request cannot clear a newer Start.

## Continue with another agent

In **Watch → Progress** or **Watch → Sessions**, select the relevant
agent and choose **Save progress**. Add a note about unfinished work.
Leaving the note blank keeps your previous note. While the app receives
live updates it also saves changing task summaries on this Mac. A provider
can stop without a quota warning. A summary alone does not save files.

Use Watch to steer a live Manager or **Queue guidance** to leave instructions
for a safe pause.

To replace a stopped TRIP Implementer in a single lane, use a separate
workspace and revoke any Full access grant first.

1. In session details, choose **Save file checkpoint** once the agent and
   its processes have stopped. Choose **Check saved files**.
2. Review the saved files, omissions and message for the next agent.
   Edit the message, choose a different provider, model and effort, then
   **Save provider choice**.
3. Choose **Check replacement access**. If needed, approve a check for
   this task and **Activate for this task**. Check access again.
4. Review and confirm **Change provider**. The service checks the files
   again before dispatch. If the files changed, inspect the workspace and
   save a new checkpoint where available.

Single agent keeps its provider. If the previous agent was replaced or a
safe checkpoint is unavailable, use **Continue in a new draft** where
offered. Review the new request and make sure the new workspace has the
files it needs. The draft carries no worktree, private chat or permissions.

## Removing AgentPane

1. Record each instance’s data folder, custom backup locations and any copies
   of projects or exports you want to keep. Finish or stop active work and
   check for unconfirmed requests. Back up anything you still need.
2. Before removing the app, disable login startup, stop the service and
   confirm shutdown. Use the matching CLI’s `service --data-dir /absolute/path`
   commands above for each installation. Run `uninstall` and check its result.
   Resolve ownership warnings before deleting anything. Quit AgentPane.
3. Move AgentPane.app, any standalone CLI copies and downloaded archives to
   Trash. Service uninstall retains the instance and its logs. To remove them,
   move only the verified instance directories to Trash. The default is
   `~/Library/Application Support/AgentPane/Instances/Default`.
4. Check the sibling `<instance-directory>.backups` and any custom backup
   directories. Delete only this instance’s restore points if you no longer
   need them. Other instances may share the directory. Check for exported
   files, saved project copies and delivery backups separately. Preserve
   repositories, provider tools and provider accounts. Review Trash before
   emptying it. Deleted history and backups may be unrecoverable.

## Diagnosing missing lessons

Lessons are optional and time bounded. With info-level tracing enabled,
look for `lesson selection` in the service output. The stage and reason
separate an empty selection from a busy database, expired deadline,
changed evidence, projection limit or an unconfirmed delivery. These
events omit lesson text and paths. A missing lesson is not proof that
the project has no matching history.

## Restart and restore

Opening a project or task does not resume execution. Check the task page for the last recorded outcome.

For **Full access for this task**, AgentPane rechecks the task, agents and
workspace before restarting. A valid grant can run with project automatic
start off. Your service’s automatic resume setting still applies. **Pause**
keeps the grant. Open **Decisions** and choose **Continue** or **Resume agent**
when offered. A revoked grant cannot start a background resume. If the agent
stopped before identifying its conversation, there may be no session to resume.

Guidance that was being delivered when the service stopped is marked as uncertain at the next startup and is never sent again automatically. It becomes submitted only if the agent's own prompt-submit event for the same session and invocation later matches the recorded submitted form; otherwise it stays uncertain and is shown as such. Queued guidance that had not started delivery stays queued for the next safe boundary. A session whose launch never began is recorded as proven nondelivery and may be replaced; a session that had started but whose process ownership is unknown needs recovery before anything is delivered to it.

Open **Settings → Diagnostics → Restart** to review an interruption.

1. Use **Current** to find sessions by project, folder, task, role or session.
   Each page shows up to 40 matches. **Show all sessions** clears the scope
   and search. **Earlier sessions** and **Refusals & reservations** are
   read-only. Use **Open task** on a record to inspect the task as it is now.
   If the list changes, start again from the first page.
2. Select individual sessions or use **Select eligible sessions** to add
   every eligible match across pages. Changing pages or filters keeps the
   selection. Check the hidden count. If a session changed or disappeared,
   use **Remove selection**, then review the current session before selecting
   it again. **Clear selection** removes all choices.
3. Choose **Resume selected** and check the projects and sessions, including
   any hidden ones. Confirmation sends one request for the whole selection.
   One session is checked immediately. A larger selection queues up to four
   sessions in total. Check **Last resume request** for each outcome and
   **Sessions** for progress. Resuming can use provider credits.

If the response is incomplete, work may have started. In **Request
unconfirmed**, choose **Check request status** to read the original outcomes
without resending. Expand **Session results** for details. If the read is
interrupted, check again. After a service restart, treat historical results
as evidence about the earlier request. Check the current sessions before
starting new work. **Remove saved request** only clears the local record.
It cannot cancel work or establish that nothing ran.

Automatic resume is off by default. **Diagnostics → Restart → Resume interrupted sessions automatically…** enables it across projects and service restarts. Eligible sessions can use provider quota. During a deliberate restart, stop with drain so the service records the exact running native bindings before it interrupts them:

```sh
agentpane stop --drain \
  --data-dir "$PWD/.local/my-agentpane"
agentpane serve \
  --data-dir "$PWD/.local/my-agentpane"
```

Use the task page to review recovery options or select the exact session from the terminal.

```sh
agentpane resume-work \
  --data-dir "$PWD/.local/my-agentpane" --session <SESSION_ID>
agentpane resume-work \
  --data-dir "$PWD/.local/my-agentpane" --eligible
```

Each selected session reports `resumed`, `queued_capacity`, `blocked` or
`failed` with a reason. The restoration list also explains skipped sessions.
Resume requires the recorded provider session, worktree, generation,
candidate and review authorization, configuration, credentials, budgets
and normal capacity locks.

After a CLI update, new inspections use the current installation on the
service’s search path. Where a session has a saved package identity, AgentPane
checks that exact installation before resuming. Changing a shortcut to a
newer version can leave the previous package usable. Removing or replacing
its files, including a required helper, can block resume. Check the provider
and review the available recovery actions on the task. AgentPane never
copies, downgrades or silently substitutes a CLI.

Paused, Needs input, Awaiting review, completed, cancelled, archived,
isolated-validation, stale or replaced sessions stay stopped. Missing
history, incompatible policy or uncertain process ownership also block
restoration. Automatic resume retries only a capacity wait. A failed
preflight or confirmed nondelivery requires a separate recovery decision.

A host-restart resume includes a fixed notice identifying the host interruption
and telling the agent to verify any in-flight command before repeating it. The
service retains the original prompt and its hash unchanged and records the
actual delivered resume text separately. It rechecks the exact admission,
attempt, generation and task authority when reserving delivery. If that
admission becomes stale before any delivery, its own candidate becomes blocked
with a recovery explanation; a newer control or replacement admission is left
intact. Uncertain delivery is never relabeled as proven nondelivery.

## Optional legacy task import

The optional legacy import reads supported task Markdown records. Add the repository and [verify TRIP](PROJECT_SETUP.md#trip-setup) before importing a new task. Preview the source, then authorize importing its unchanged content into that project. Original fields and historical run/bug records are preserved.

The command-line equivalent binds import to the preview hash and current project version:

```sh
agentpane import --data-dir <INSTANCE> preview --source <TASK.md>
agentpane import --data-dir <INSTANCE> apply --project <PROJECT_ID> \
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
AgentPane never restores or discards the edit for you. Other recovery holds must
be resolved through their own actions.

When an automatic instruction delivery failed because such a file still differs
from its approved content, **Retry failed step** stays unavailable: retrying
would fail the same way. The recovery panel says so and offers this review
path; Retry becomes available once the file is restored or the change is
approved.

The CLI route remains available. At a settled boundary, retrieve the current bindings with
`agentpane state --data-dir <INSTANCE> --task <TASK_ID>`, inspect the approved plan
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

Choose **Settings → Diagnostics → Restart → Preview restart**, or run
`agentpane restart-preview --data-dir <INSTANCE>` against the running service, to
inspect recorded sessions before stopping work. Preview runs only when requested.
It does not drain, signal, reconcile, reserve a launch, or change saved state.
It distinguishes resumable, fresh-only, blocked, uncertain, awaiting-approval and
completed work. Running-session eligibility is conditional on verified quiescence;
a preview never authorizes a resume. The CLI control channel has a 16 MiB
response limit and returns an explicit error when a complete preview exceeds it.
It does not silently truncate the result.

For a task recovery, use `agentpane state --data-dir <INSTANCE> --task <TASK_ID>`
with the exact task ID. This authenticated, read-only command returns the current
task version, attempt, approved plan and candidate hashes, active configuration
revision, workspace policy hash and pinned files, and open recovery identifiers.
It excludes other tasks, transcripts, provider launch configuration and report
history. The read uses one database snapshot and is limited to 100 open recoveries
and 256 KiB; exceeding either limit fails explicitly. Reading these bindings
does not approve a recovery or change any workflow state. The unscoped `state`
command still returns the full workspace projection and has a 16 MiB response
limit. Control requests remain limited to 1 MiB.

A selection can include up to 200 distinct session IDs. The Mac checks the
reviewed sessions again when you confirm. If the evidence changed or restart
accounting is inconsistent, refresh and review the affected sessions before
trying again. A rejected batch queues nothing. Individual outcomes explain
which sessions were skipped in an accepted batch.

The CLI's `--eligible` option and selections of two or more sessions create
a durable batch of at most four, ordered by manager role, candidate creation
time and session ID. Replaying an operation returns its original result
without adding work.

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
AgentPane running: it retains the output readers and checks them without waiting
indefinitely. Once both streams close, it saves that evidence before releasing
the readers. Recovery still verifies the recorded process generations and group;
closed output alone does not prove those processes stopped. Restarting AgentPane
before output closure loses those readers, so same-boot recovery cannot clear
this particular hold using only absent recorded processes. A verified operating
system restart can establish that the prior output writers are gone. Human
annotations cannot replace either proof.

If saving a check's completion fails, AgentPane retains its pending recovery
transition along with the output readers. Once storage is writable again, it
records an actionable recovery hold and any observed output closure without
rerunning the command or treating its unsaved result as a pass.

### Drain

Request a safe drain with:

```sh
agentpane stop --drain --data-dir "$PWD/.local/my-agentpane"
```

The host lets accepted control requests finish their replies before exiting and
closes idle control connections during shutdown. A drain reply describes the
current process state; active or unknown processes still require reconciliation.
If the connection fails before a reply arrives, the outcome remains uncertain:
inspect the instance status before deciding whether another stop is needed.

Drain disables new dispatch and interrupts owned terminal and configured-check
processes. Closing the window leaves the host running. Acknowledging a stop
request keeps the task's place occupied until the service can account for the
processes and terminal.

If `agy_inspection_pending` is true, the service is still checking the AGY
account or confirming that its helper and process group have exited. Drain can
interrupt other sessions while it waits. Check the instance status again
before assuming shutdown is complete.

When a task process exits and no group members remain, the service gives its
terminal two seconds to finish sending output. This interval starts when the
service first observes both conditions, even if you requested Stop earlier.
If the terminal stays open or reading it fails, the task stays in recovery.
Keep AgentPane running so it can record closure if the reader is still active.
A failed transcript write can leave an incomplete transcript even when the
terminal closes normally. Check runs have separate output rules above.

After an unexpected service restart, the host can use a complete process
inventory to verify that the current launch's group leader and recorded
processes are gone. It can also recognize an unrelated replacement group
without signaling it. A missing reader alone permits this check. If the host
already recorded an unresolved terminal, it needs evidence of closure from
that reader or a verified operating system restart. Restarting AgentPane,
changing the identity format or adding a recovery note cannot supply that
evidence.

An explicit failure before the provider starts can leave the request unspent.
If a launch helper might still be running, another launch must wait for
verified cleanup. An interruption before the host records a process identity
can require a verified operating system restart. Once the provider starts,
cleanup cannot prove whether it received the prompt. An uncertain delivery
keeps the review round spent and blocks workflow authority until recovery.

Offline diagnostics and sanitized export use the same selected data directory:

```sh
agentpane logs --data-dir "$PWD/.local/my-agentpane"
agentpane diagnostics export --data-dir "$PWD/.local/my-agentpane" --output "$PWD/.local/agentpane-export.zip"
```

Choose a ZIP destination separate from the instance database and its SQLite sidecars. An existing diagnostics ZIP can be replaced.

The export is a standards-compatible ZIP containing `manifest.json`, sanitized application state, and bounded sanitized diagnostics. It excludes the raw database, credentials, native provider history, transcript payloads, repository source, hook payload bodies, and runtime sockets.

The export omits setup previews, runtime proof challenges, local paths, freeform failure details and arbitrary map keys. It preserves selected states, timestamps, validated hashes, capability keys and known failure categories. It replaces freeform correlation IDs with deterministic pseudonyms. Matching pseudonyms can link records across exports, and someone who can guess an ID can check that guess. Review the ZIP before sharing it.

## Start fresh and retained data

Open **Settings → Service and recovery → Start fresh…** or use **Recovery steps → Start fresh…** when the service is unavailable. Check the full paths before continuing. An app opened with `--data-dir` leaves the usual selection alone. Return to the same explicit path to check the recorded outcome.

**Keep old data** is selected initially. Review running work, results awaiting a confirmed merge, saved ideas, task drafts, unsent drafts on this Mac, open and closed chats, unconfirmed requests and known backups. An unknown count means AgentPane could not inspect it. If the preview changes, review the new one. A pending request stays with the old folder. Do not send it again just because a reply was lost.

Confirming asks the service to stop. AgentPane waits for its exit and checks for remaining work. If it cannot verify shutdown, keep the old folder selected. Use a matching version to stop the service and check again. If some work already stopped, check its status before resuming. An incompatible version cannot open the old database. If your last shutdown record predates the process checks, start and quit a compatible build with those checks before trying again. Finish an interrupted switch with the version that began it.

If an older offline workspace has no usable shutdown record, **Start fresh…**
can offer **Open separate window**. Check the new folder path, then choose
**Set up and start** in that window. This opens an independent instance
without stopping the old service, moving data or changing the usual folder
for the app or CLI. Normal launches still use the usual folder. To return
to the independent instance, choose **Start fresh… → Reopen a separate folder…**
and select its previously opened private folder inside `Instances`.
**Check again** only repeats the inspection. It cannot create a shutdown record.

A check can leave a process outside the group that AgentPane watches. After a check runs, a reset may require restarting the Mac with automatic launch disabled, then opening and quitting a compatible version. A restart cannot resolve missing launch records or unconfirmed external sessions. Review those separately.

Once the selection changes, AgentPane starts the selected service and restores the previous Start at login preference. **Check recovery…** shows the recorded selection after an interruption. Finish any pending steps there. If the installed helper has changed, verify the replacement before retrying. If a backup disk is unavailable, reconnect it before continuing cleanup. Reopening a compatible retained folder can resume approved work and use provider credits.

**Delete old data** requires a separate review and confirmation. Review each listed folder, backup and file. Check **Kept items** for the paths and reasons. If work added, removed or replaced files in a task copy, AgentPane generally keeps both the copy and its Git registration. A copy with only in-place edits can still be listed for deletion. A changed backup stays intact. You can still delete other verified items, including the database. Reconnect missing storage before continuing.

The size estimate counts each hard link and the size of a symbolic link itself. AgentPane keeps task copies with links and copies that outgrow the 2,048-entry ownership check. If the original project has moved, restore it to its recorded location before review. An incomplete inventory, including a folder with more than 100,000 entries or a list too long to display in full, prevents deletion.

If a listed target changes after review, cleanup stops. If the switch already happened, the new folder stays selected. Review the remaining items before continuing. The old folder and backups, including any outside the known locations, may contain chat text. An unfinished Apply or Undo prevents deletion. If the old version left no proof that delivery was settled, keep the data and use a compatible version to inspect it.

Appearance, icon and saved teams stay on this Mac. Valid Mac-wide safety
passes can carry over. New projects need their own checks. **Clear all
passes…** leaves signed withdrawals in force. Manage retained folders in
**Settings → Data folders…**.

## Choosing an AgentPane instance

For an incompatible database, review [Start fresh and retained data](#start-fresh-and-retained-data)
or choose a separate empty folder with `--data-dir`.

The app and CLI select the same instance. An explicit `--data-dir` takes
precedence over the saved selection.
Without either, both use `~/Library/Application Support/AgentPane/Instances/Default`.
The database is `state/agentpane.sqlite3` inside the selected folder.

## Recovery actions and bounded waits

The board, the task and Project settings explain who can advance a
blocked operation, what it is waiting for, and the available action. A visible
action is guidance: the service rechecks its current task version, session,
generation, policy and process ownership when submitted. A stale screen cannot
authorize a replacement or bypass an approval.

| Situation | Next action and boundary |
| --- | --- |
| Agent asks a question or reports a blocker | Read the report shown in the task’s **Overview**. For TRIP, use **Send reply** when available or type in the interactive Manager terminal in Watch. A reply cannot approve work. Check the reply’s delivery state and choose **Retry** in Controls when offered and the issue is resolved. For a Single agent run, enter the answer beside **Resume agent** and use that action when offered. Existing candidate reports, review budgets and approval gates are preserved. |
| Exact native resume rejected after runtime identity changes | Review the reason. **Start a fresh session** is available only if the same role profile and current authority still qualify. It consumes a fresh call; it is not native resume. |
| Role, candidate, configuration, hook trust, native history or invocation provenance changed | Review the current role authority or prepare corrected verification. Old approval evidence cannot be reused as replacement authority. |
| Resume or review authority already spent | New explicit authorization is required; AgentPane cannot reset the allowance. Unknown permanent rejections remain terminal with their reason. |
| Reviewer exited without a verdict | A known conversation offers **Resume the stopped session**. If no resumable conversation was established, the service measures the current profile and records recovery without starting another agent. The delivered review remains spent. |
| Reviewer has used the authorized rounds | Open **Decisions** and inspect [review choices](WORKFLOWS.md#review-choices). Extend the allowance or change the task review limit before requesting further review. A retry cannot add capacity. |
| Saved work is ready but a reviewer rejected it or never answered | Resolve pending delivery or session recovery first. Inspect the saved revision, retire a settled unanswered request if offered, then choose repair, replan or acceptance with the recorded exceptions. A delivered call stays charged. |
| Interrupted installation or uncertain workspace creation | Open project/task recovery and follow its journal or reservation action; see [project recovery](PROJECT_SETUP.md#interrupted-setup-and-workspace-recovery). |
| Workspace preparation refused to overwrite changed workflow or guidance files | The task explains which case applies. A guidance file that differs from the commit can be restored and the reservation retried. Workflow files changed again after setup cannot be fixed by retrying, because the workspace always starts from the recorded commit: choose **Check workspace and cancel reservation** (this cancels the task), commit the changes, choose **Review folder change…**, then create the task again. The failed reservation stays recorded. |
| Service cannot prove process exit | Resolve exact process ownership before resuming or replacing work. A quiet terminal is not proof of exit. |
| Graceful stop exceeds 30 seconds | The service records recovery for the exact managed process. Choose **Ask it to stop again** or explicitly **Force stop this process** when offered. |
| A request times out | Refresh and reconcile. The operation may have succeeded; retain its operation ID until a definitive result rather than submit a new operation blindly. |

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

For an eligible failed task session, **Stop failed session and pause task**
in **Watch → Sessions** requests a graceful stop for that session and reserves a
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

If the stop outcome is uncertain, check **Request unconfirmed → Details**.
Reconnect to the same workspace and choose **Check request status**.
Refresh recovery and confirm the session exited before doing more work.
An unconfirmed signal remains a recovery concern
even though the task pause was reserved. A refusal requires refreshed controls,
not a new request against the old session details.

Only frozen-runtime identity drift becomes stale when the original frozen
runtime is current again; an unchanged capability key does not erase a permanent
hook-trust, history, provenance or authority rejection.

The 30-second stop deadline starts with the first recorded interrupt request
and survives a service restart. Startup adjudicates interrupted stops before preparing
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
Otherwise the task retains a fresh-dispatch hold: **Continue with a new session**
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
agentpane apply --data-dir "$PWD/.local/my-agentpane" --file abandon.json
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
candidate with the same `agentpane apply` route:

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

A client timeout does not stop an accepted operation. Selected checks return after reservation and spawn are
recorded; a service-owned worker continues output capture and the check's own
timeout. Closing the window or aborting its request does not cancel the check.
After service restart, check recovery uses the recorded check and process identity.

After a CLI upgrade, an old native session may fail exact resume because its
frozen executable or policy identity changed. The service records that mismatch
without spending a resume or silently starting a replacement. Complete current
role verification first; only a matching Supported proof and unchanged role
authority can enable **Start a fresh session**. Genuine hook-trust
failures and missing invocation provenance retain their separate recovery routes.

Upgrade-rejection evidence records the actual attempted executable and capability
identity separately from the old session. Fresh recovery requires the latest
applicable evidence itself to be Supported for that identity and role profile.
A newer unverified or unsupported result blocks a stale action, and the
service rechecks the evidence at final dispatch before reserving provider work.

### Replan after a terminal review

An attempt left incomplete by a terminal review can continue in a new planning
attempt. The review is either an ordinary code or final `needs_rework`, or the
nonapproving verdict that closed a final-repair recheck. Request it explicitly
with the same `agentpane apply` route:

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

For the TRIP 0.19.0 trial, [start fresh](#start-fresh-and-retained-data)
with an empty data folder. Keep the original folder if you need its tasks.
Add the projects again and review each team before queueing new work.
The new folder does not import old attempts or resend pending decisions.

A new application build can change the bundled workflow identity even when its
upstream revision stays the same. For example, replacing a machine-specific source
path with portable provenance changes the manifest hash. Existing project setup,
attempt workspaces and retained sessions remain bound to their recorded identity;
the new build does not silently rewrite those bindings.

When AgentPane reports stale project readiness, open the draft’s **Task
settings** and choose **Queue task…**. Review the current team and
the proposed checks. An attempt pinned to the previous workflow or
workspace policy still needs a fresh attempt through task recovery.
Project reactivation alone does not make an old attempt or native session current.
An exact-resume refusal requires the appropriate fresh accounted session flow and
current capability evidence; repeatedly retrying the old binding cannot repair it.
If no applicable recovery action is available, preserve the old task as history and
create a new task under the current project setup. Do not edit stored hashes or
reuse old qualification evidence to bypass these checks.

## Database restore points

This pre-beta build creates schema 6 in an empty workspace. The service checks
the instance lock and any interrupted restore before opening the database.
Use a matching app to inspect earlier data. For an incompatible database,
review [Start fresh and retained data](#start-fresh-and-retained-data).

Database commands operate on the instance specified by `--data-dir`.
Only current restore points are supported. The database in the backup must
have AgentPane’s [application ID and schema](SECURITY.md#database-restore-confidentiality-and-authority).
Its schema must match the version in the manifest.

Restoring a backup also restores its memory settings, lessons and
withdrawals. Later changes are absent. Check **Project settings → Repository** and **Memory → Lessons** before authorizing more work.
Revalidate knowledge sources before attaching restored notes to new tasks.

```sh
agentpane database --data-dir <ABSOLUTE_INSTANCE_PATH> inspect
agentpane database --data-dir <ABSOLUTE_INSTANCE_PATH> check
agentpane database --data-dir <ABSOLUTE_INSTANCE_PATH> backup
agentpane database --data-dir <ABSOLUTE_INSTANCE_PATH> verify <BACKUP_DIRECTORY>
agentpane database --data-dir <ABSOLUTE_INSTANCE_PATH> restore <BACKUP_DIRECTORY>
agentpane database --data-dir <ABSOLUTE_INSTANCE_PATH> settle-provider-validation --record-id <RECORD_ID>
agentpane database --data-dir <ABSOLUTE_INSTANCE_PATH> release-hold
```

`inspect` reports `sqlite_version` and `sqlite_source_id` for the SQLite
library linked into the command you ran. `schema_version` identifies the
AgentPane database format.

Inspection, integrity checks and sanitized export never create a database.
Stop the service and wait for drain to finish before manual backup,
restore, restored provider-validation settlement or hold release. These
operations require exclusive ownership of the instance.

Backup defaults to a private sibling directory named `<instance-directory>.backups`.
`backup --backup-dir <ABSOLUTE_DIRECTORY>` selects another private location outside
the instance and registered repositories. A restore point includes SQLite state
and a versioned manifest with length, schema and SHA-256. SQLite's backup API
includes committed WAL data. The staged database and manifest are reread and
verified before atomic publication. Only successfully published restore points
are usable.

Before backup, AgentPane checks the destination for twice the database
size. It uses the larger of the main-file length and the logical page count
times the page size, including committed WAL growth. Other processes can
still consume space after the check.

Retention targets ten backups, thirty days and five GiB per source instance,
identified by its canonical data-directory path. Instances may share a backup
destination; each prunes only its own verified points. Restarting or restoring
at the same path keeps that identity. Moving or copying an instance to another
canonical path starts a separate retention group and preserves its earlier points.
The newest verified restore point in each group is always kept, even
when it exceeds the limits. Automatic cleanup skips unverified content,
incomplete staging, displaced-state quarantine and points without a
recorded source instance.

### Scheduled backups while the service runs

Scheduled backups are off by default. Enable them for a foreground service invocation:

```sh
agentpane serve --data-dir <ABSOLUTE_INSTANCE_PATH> --backup-every-hours 24
```

`--backup-every-hours` accepts integer intervals from 1 through 720 hours.
Optional `--backup-dir <ABSOLUTE_DIRECTORY>` requires the interval flag and uses
the same destination ownership, privacy and overlap checks as manual backups.
The default is the private sibling directory described above. An unsafe enabled
destination prevents startup. Correct it or omit the backup flags.

The first backup is due one interval after startup. At most one backup runs.
An open chat or a busy Chat operation defers the backup. Close all chats
and wait for closure to finish. The service rechecks after 30 seconds and
keeps one backup due, even across several missed intervals. After a copy
finishes or a destination fails, the next attempt waits a full interval.
Diagnostics shows delays and the last confirmed backup for this schedule.
An incomplete retention pass can still leave a durable backup. Unconfirmed
publication leaves the previous success in place. A Chat delay can appear
alongside either warning. After restart, the same instance, interval and
destination keep the last confirmed success and outstanding warnings.
Changing the schedule starts a separate record.

Supply the flags again at launch. The next backup is due one interval
after restart. Draining and database restore holds suppress new backups.
The schedule runs only while the service is running.

The worker uses its own read-only connection and a consistent committed WAL
snapshot. It releases that source snapshot after copying and verifies the staged
copy before publication. Ordinary state writes can continue, although storage
contention and WAL pressure can affect latency. The same retention rules
apply. Incomplete staging remains available for inspection.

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

AgentPane installs the current schema extensions and records the restore hold
in one transaction. After a clean rollback, recovery can retry if the installed
database still matches the verified file and has no sidecars. An abrupt stop
can leave sidecars even during the initial read. If AgentPane cannot confirm
the original file state or a committed hold for this restore, it stops.
Keep the files and the backup for recovery.

A restored instance is held for reconciliation. Old credentials, reusable
permission rules and automatic resume authority are invalidated. AgentPane
may be available for inspection and safe recovery, but execution remains fenced.

Resolve the reported process, claim, check and external-reference prerequisites,
stop the host, and run `release-hold` offline. Restored provider-validation
sessions with active or unsettled invocations receive `database_restore_provider_validation`
recovery records and are settled offline per record via
`agentpane database --data-dir <ABSOLUTE_INSTANCE_PATH> settle-provider-validation --record-id <RECORD_ID>`;
settlement verifies local process quiescence (or a verified post-launch reboot),
marks only that session `exited` (`sessions.status='exited'`) and its
invocation `failed` (`provider_validation_invocations.state='failed'`) without
recording any `provider_observations` model proof, finishes only that
invocation's batch once all its checks are settled, and refuses pre-launch
reservations (`launch_state='reserved'`) or missing process/boot identity.
Success on `release-hold` leaves projects and work paused: resuming normal work
is a separate explicit action and requires current authority. Release does not
restore old approvals or launch agents.

AgentPane shows one instance restore-hold explanation with exact recorded
session, claim, check, freeze and recovery blockers, plus affected-task links.
Current boot, displaced-process, journal and external-path checks remain marked
unobserved until offline verification. Offline release uses the same recorded
prerequisite enumeration and still performs its current environment checks.
A status message cannot release the hold.

If the displaced database was unreadable, AgentPane cannot inventory all old
processes. It records a valid OS boot identity before replacement and requires a
verified machine reboot after that point before release, in addition to the
other prerequisites. A reboot performed before restore does not satisfy this
condition. The command never reboots the machine, and acknowledgment alone cannot
release the hold. Unavailable boot evidence refuses unsafe replacement/release.
Readable older state must pass inventory and repository-overlap checks; a failed
inventory query cannot use the unreadable-data fallback.

## Provider compatibility explanations

**AI tools → Overview** shows the service’s current support for each
installed version. **Project settings → History** shows checks for that
project and its tasks. A supported version still needs current evidence for the exact
agent and access requested. Existing sessions retain their recorded binding.

With **Test new tool versions on this Mac** enabled, the service repeats
free checks for recent installations at startup. **Check again** inspects
the current installation. If the feature still fails after a
[signed compatibility update](PROVIDER_COMPATIBILITY.md), use a listed
version or update the app and service. Neither a local check nor a signed
update can introduce new launch behavior or replace a project check.

## Local client protocol compatibility

The bundled client negotiates the current generation and required features over private local sockets.
The human control socket requires a compatible Hello before any business request;
attachment connections identify themselves separately from ordinary CLI clients.

A protocol refusal occurs before business dispatch. Update AgentPane or use
a matching packaged CLI; do not automatically restart the service or replay a
mutation. An old or closed control connection may prevent discovery entirely.
That does not establish whether the server is old or merely unavailable. Ordinary
revision conflicts and uncertain mutation outcomes retain their existing refresh
and operation-ID reconciliation behavior.

These descriptors describe local transport support only. They do not qualify a
provider, replace native capability evidence, or grant workflow or input authority.

## Foreground recipe schedules

Choose **Tasks → Templates → New template**. Save a version and choose
**Schedule drafts**. In **Tasks → Schedules**, review the exact template,
team or agent and checks. A schedule creates drafts only. Each draft still
needs a separate decision to start.

- New schedules start paused. **Enable schedule** or **Resume schedule**
  schedules the next future occurrence. **Pause future drafts** stops intake.
- Daily and weekly intervals use UTC. Check the local preview around clock
  changes. Editing a template leaves saved schedules and existing drafts intact.
- The service must be running with execution enabled and free of drain and
  restore holds. A paused project queue can still receive a draft. Starts missed
  while the service was off stay missed. After a delay, only the latest eligible
  occurrence can create a draft.
- Check the last outcome for a missed or ineligible occurrence. Refresh the
  template and select its new revision on the schedule. A skipped occurrence
  stays skipped. Archiving a template pauses its schedules and preserves history.

Former automatic schedules stay paused and their old grants cannot start work,
even after a restore. Use a new schedule for future drafts. If earlier work may
still be running, [verify that it stopped](#stop-and-recover) before cleanup.
For a lost reply, [inspect the saved request](#requests-with-an-uncertain-result).

### Sessions waiting at startup

**Waiting for startup** means the service has not confirmed readiness.
Open the session in **Watch** to check for a native prompt. If the session
accepts input, choose **Take keyboard**, inspect the folder and hooks, then
choose **Finish typing** after answering. A process can be running without
having started the task. The notice clears on confirmed readiness or exit.
Use **Technical details** for process, launch and capture diagnostics.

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

**All projects → Needs you** lists current waits. On the task, **Review permission** opens the exact request in **Sessions → Needs you**. **Open waiting session** takes you to the agent that needs input. An independent task hold remains visible alongside an approval. A failed or uncertain approval response requests fresh state and is never automatically resent.

For a generic native prompt, **Dismiss notice…** in the session hides the
currently displayed notice throughout AgentPane. This acknowledgement is shared
across windows and survives reconnect and service restart. It does not answer
the prompt, resolve a permission request, change readiness or grant permission.
The session warns that the provider may still be waiting. You can still
read the output and take keyboard control when available. Exact managed approvals remain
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
Refresh the task to recheck time-sensitive notices after reconnecting. Use the menu bar to manage notifications and Settings to choose the appearance.

The session view keeps **Session open**, native accepted-turn evidence and report submission separate. An implementation report awaits processing or verification; neither label means the task is accepted. A later accepted turn can make that report historical. For native dialogs without a supported signal, use **View output** and explicit keyboard control; the app does not guess from terminal text. See the [signal matrix](PERMISSION_SIGNAL_MATRIX.md).

### Provider capacity and usage recovery

In **Settings → Task limits**, review current use across projects.
A task may need several sessions. If the provider is set to **Workers
only**, a Manager cannot start on it. Change both numbers together,
then confirm the limits shown. An agent can still be waiting on a
different provider or on the last place reserved for a worker.
See [task and session limits](WORKFLOWS.md#service-rules-for-parallel-work-and-review).

After a lost reply, use **Check request status**. Check the recorded
operation and the refreshed limits before making another change.
A matching number on its own cannot confirm who changed it.

Task Activity explains the affected role, provider and model, retained checkout
changes, reports and checkpoints, and the corrective action for each provider
hold. Account, sign-in and billing errors require correcting that cause; usage
failures can mean exhausted allowance or missing plan access. Neither implies a
known reset time. IDs and source bindings remain in Technical details.

For a live failed invocation, choose **Stop failed session and pause task** when
the service offers its exact binding. Wait for confirmed exit and process-group
quiescence. AgentPane then permits a separate **Lift AgentPane hold…**
request. Release sends no input. Use **Continue**, **Run next**, or an eligible
existing resume action separately; queued or blocked receipts are not running
claims. Pending or uncertain stop/release requests retain their original identity
and payload across reconnects; refresh does not retry them automatically.
Normal Pause and Cancel controls remain subject to their existing prerequisites.

For a task that has never started, review **Task settings → Workflow**.
Choose the team or agent before queueing again. A running task keeps its
recorded agents. Resolve the hold on its existing session, or preserve the
work and create a new task if that session cannot continue. Changing a preset
does not update an active session.

A Claude rate-limit notice can also mean that the subscription allowance
is exhausted. For Codex, supported structured events can distinguish an
overloaded server, a rate limit and a usage limit. Check the account and
the affected task before lifting a hold. An elapsed cooldown cannot prove
that capacity is available. A usage hold may need an explicit decision.

Missing, stale or unrecognized events leave the cause unknown. Inspect the
session. AgentPane does not infer a quota error from arbitrary terminal
text or switch providers automatically. See [prompts and waits](PERMISSION_SIGNAL_MATRIX.md#prompts-and-waits-outside-the-permission-list).

### Recovery when a failure cannot be classified

For a live session without a recognized failure, open **Watch** to inspect
output, then return to the task to see available controls. Use **Pause now** to interrupt current work where the task offers it;
**Pause after this step** waits for the step to finish. Cancel remains subject to
the task's existing rules. Setup and Single agent sessions retain their own
available controls. A view without task navigation still offers output access.

Current exited sessions without a result show factual recovery guidance when the
recorded exit or unfinished accepted turn supports it. Completed, replaced and
historical sessions are not inferred to have failed. Inspect output and current
recovery options; an unclassified exit does not establish a provider quota error.

If the response to lifting a hold is lost, inspect **Request unconfirmed**
and choose **Check request status** in the original workspace. Check the
current hold and task state before taking another action. A saved request
does not establish a current hold or authorize a resume.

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
observation advances AgentPane revision; unchanged sweep timestamps do not.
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

During preparation AgentPane waits for the exact session to finish its
approved work. It checks the native stop and process inventory before
closing the invocation. An input lease, pending permission, uncertain
delivery or recovery can hold this step. Inspect the session, answer any
prompt and return the keyboard. See [interrupted checks](PROJECT_SETUP.md#interruptions-during-preparation)
if the session has stopped but its status remains unresolved.

The first retained runtime turn exits without a report. After confirmed
exit, the app can use its approved follow-up to collect the report from
the same conversation. The Final Verifier starts fresh. AgentPane records
a passing result only when the fixture, settings, attempts, commands,
invocation and accepted report match. Closing a session cannot turn failure
into success. A rejected report stays in the history of that invocation.

For a failed check, correct the cause and choose **Queue task…** on the draft. A fresh check needs new approval. Refreshing or resubmitting
a rejected report cannot authorize another paid call.

## Missing-report reminders

In project settings, enable **Remind agents to submit reports**, then choose **Save report reminders**. The setting is off by default and applies to eligible current and future sessions. Additional prompts may use provider quota. Each role generation can spend at most two reservations across its lifetime; cancellation, restart, resume and toggling the setting do not refund them. A replacement generation has its own allowance.

The existing guidance display records the reservation count and delivery state. Queued or typed text is not proof of submission; matching native prompt evidence establishes submission, and explicit acknowledgement is separate. Worker reminders do not require a manager acknowledgement. If delivery is uncertain, inspect the agent output before deciding what to do next; AgentPane does not resend the reminder or Enter automatically.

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
Results show bounded excerpts, with up to 40 results per page. **Next page**
continues the same query. If saved state changes or the service restarts, use
**Refresh search**. Changing filters discards the earlier pages.

Select a result to read that exact saved source, including a previous attempt.
The reader checks its task and attempt ownership again and reports a missing
source instead of substituting a current report. **Open task** separately opens
the current task. Source text is displayed literally; long sources are marked
as truncated. Search pages and source responses are bounded to 128 KiB. Search
does not read raw transcripts, files or arbitrary report metadata, and opening
historical evidence never grants approval or changes workflow state.

## Codex observed usage

In **Watch → Sessions**, expand **Session details → Identifiers and usage**
for current-turn and session counts, observed response count, source and last
observation time. For totals across attempts, open **AI tools → Usage**,
choose a project and expand **Tokens by task** under **Recorded task usage**.
Only tasks with reported counts appear in the list. Cached input is included in input; reasoning is included
in output. Neither is added again to the provider-reported total. An explicitly
observed zero is zero; an absent cache-write count is unavailable.

**History → Usage → Session usage** compares projects, workflow families or roles.
Choose filters and select **Apply**. **From** and **Through** select
sessions by creation date, including both local days. The values include
those sessions' lifetime observations, even responses observed later.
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
direct `role report` command reaches **Needs you**, inspect the exact command
and choose **Allow once** or **Deny**. Always approve is unavailable. The same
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

An older Claude permission policy stays bound to the existing attempt.
Recheck the team and, when applicable, the original folder before new work.
Previously recorded Manager holds and changes retain their review budgets
and history. **Continue manager**, when offered, releases only its own hold.
An earlier failed check stays failed. The service needs confirmed process
exit, a proven launch failure or a recorded `not_started` state with no
reservation or owner. Missing session information cannot prove a safe stop.

Resolve pending permissions or uncertain deliveries on the original session.
**Edit guidance** and **Cancel guidance** apply only to unreserved messages
for the current Manager generation, as described in
[Workflows](WORKFLOWS.md#task-page-and-watch). Refresh after a version
conflict. If the response is uncertain, inspect the outcome before retrying
the saved request. A refused replay cannot settle the original uncertainty.
Generated reminders, old-generation messages, and reserved or unconfirmed
deliveries still require their specifically bound recovery actions.
If delivery to the original generation cannot be verified, keep the recorded
hold for recovery.
This change performs no live migration and does not attest network, process or
outside-protected-root write confinement; see [Security](SECURITY.md#claude-terminal-permissions).

## Main checkout verification recovery

These instructions cover earlier records only. New managed work starts in
a separate worktree. Opening personal Chat gives no task permission.

Open the task to review the **Original folder** path and permissions. For
TRIP, **Check team access…** can continue an interrupted sequence. Review the
roles, installed versions, remaining paid turns, temporary files and Manager
handoff. In Manual mode, a queued original folder check waits until you select
**Automatic** under **Start queued tasks** for the project.
The app continues only from a matching sequence of completed checks. If an
earlier request has an unknown outcome, check its status first.

For a supported Single agent, review the folder and writer, then choose
**Allow check and start**. This local test does not contact a model.
An interrupted or failed check cannot be reused as a pass. Inspect the
task and its files before cancelling or starting a replacement.
The service request `verify_main_checkout` for this route uses
`publish_functional: true`, the reviewed `writer_admission_id` and no TRIP role.

For teams, `verify_main_checkout` accepts an optional
`publish_functional: true` for one explicitly selected TRIP role. This asks
the service to record the result locally after validating the exact functional
report. It does not authorize a different role or another attempt. Omit the
flag for manual review in the service protocol. An older direct-access run
requires separately reviewed native evidence. A passing test in a
separate workspace cannot supply that evidence.

For a team check the service checks the approved folder and settings, exact native session
and invocation, recorded observation and test files. It requires one accepted
passing report for the final turn and a confirmed process exit. It removes
only its own unchanged test files. Missing, ambiguous or changed evidence,
a failed stop or a cleanup error halts automatic progress. Inspect the session
and files before continuing. A saved proof can exist even if cleanup failed.

To return to a paused sequence, reopen **Task settings → Workflow** on
the affected task and review the remaining team access request.

A pending verification or possibly active current-attempt session blocks another
request. For TRIP, a recorded pre-launch failure is terminal and can permit an
explicit new verification after its control settles and the prerequisite is
corrected, subject to the current admission and ownership checks. An exited
session still requires proven process-group quiescence. Historical sessions
from older attempts do not themselves block the current action. Refreshing
alone cannot authorize a new check.

Older Single agent attempts retain one writer generation even after a
failed native launch. A failed reservation cannot be replaced within
that attempt. Preserve any changes, resolve process ownership and use a
new task in a separate workspace. Fixing a launch prerequisite alone cannot
change the recorded writer binding.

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

For manual publication, inspect the exact session output and
review the recorded observations before publishing matching evidence through the
contract-specific proof operation. Functional-v2 uses the typed functional proof
path; inspect current `capability record-proof --help` for its file input. Legacy
denial payloads cannot substitute for functional observations. AgentPane does not infer proof from consent or completion.
Timeout/cancellation requests a stop and retains uncertainty until exit is
established; neither authorizes a replacement. Do not overwrite files or reset
the checkout to recover verification. Corrected scope or profile settings need
current admission and matching proof. Unchanged ordinary resume and authorized
rework reuse valid bindings without copying an ancestor's active session authority.

## When the first task needs attention

For a separate workspace, [local checks](PROJECT_SETUP.md#choose-your-setup-path)
can be enough to try the chosen agent or team. The first task uses your
provider account. Check the role, installed version, settings and last
session if that role stops. A missing result leaves the outcome uncertain.
Check the saved request before resending anything. Correct the affected
choice and repeat its local check when available. An explicit failed safety
check or a withdrawn version requires a compatible choice or a new review.

If a reviewer stopped without a verdict, open [the review decision](WORKFLOWS.md#replace-a-reviewer).
A new delivery can cost credits even when the first attempt produced no result.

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

## Workflow and provider comparisons

Open **History → Usage**, select task or run comparisons,
choose filters and grouping, and select **Apply**. Task cohorts use task creation;
run cohorts use attempt creation, not execution start. Date endpoints are
inclusive local days. Archived ordinary tasks and earlier runs are included;
internal fixture projects are excluded. Never-run tasks remain visible.

Filters include project, workflow, preset, provider, exact model and effort,
profile revision, adapter ID/hash and dates. Workflow and execution filters must
match the same run. Whole-unit outcomes keep mixed/incomplete attribution;
matching-execution token observations have a separately labeled scope. Missing
historical identity is not filled from today's configuration. No cost estimate
or causal provider ranking is produced.

Select a metric and choose **Inspect evidence** to read exact
historical task/run/session, decision, check, recovery and timing facts. Source
links read supported historical sources separately; unavailable sources do not
replace saved facts. **Open task** opens current task state.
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

The service records execution boundaries and conflicting observations
separately. A missing process alone cannot establish an end time.
Restoring a backup preserves known measurements and leaves unavailable
values unknown. Comparison evidence never grants process ownership,
resume authority or approval.

## Knowledge history and recovery

An uncertain knowledge mutation retains its operation ID and original body in local draft storage. Refresh and inspect its outcome before choosing an explicit exact retry; do not clear the saved request merely because a response was lost. Project and task changes cannot redirect a pending completion into the new view.

Private database backups retain knowledge revisions, approval events, receipts and frozen manifests. Restore preserves those historical bytes, but environmental source observations require a new explicit revalidation before future attachments. An old revalidation receipt cannot clear the restore hold. Direct assertions remain assertions. Revalidating knowledge does not release execution recovery holds.

Archiving or replacing a note affects future selections. A frozen attempt keeps its original inputs. If a task is held on knowledge, inspect its exact revision and source, revalidate or select a valid revision, and use the next-run preparation controls. Historical task attachments report availability separately from delivery. Sanitized diagnostic exports omit knowledge freeform statements, source excerpts and assembled input; private backups retain them.

## Command reference

Start with `agentpane --help`. Use `agentpane <group> <action> --help` to
inspect arguments before running a command. For example, `agentpane database
backup --help` shows backup options without creating a backup. Use the same
absolute data directory as the app. A group’s options can precede the action.

| Command after `agentpane` | Purpose and available actions |
| --- | --- |
| `serve`, `status`, `stop` | Run the foreground host, inspect the instance or request shutdown. |
| `service` | Inspect with `resolve`, `status`, `attention` or `workspace`. Manage the installation with `install`, `start`, `stop`, `login` and `uninstall`. Use `pair-cmux` for terminal pairing. The native client uses `desktop` for one local request. |
| `compatibility` | Use `review` for unsigned catalog structure and `validate` for signed updates. |
| `import` | Inspect project import with `preview` before `apply`. |
| `state`, `history`, `logs` | Read current state, open a history pager or read offline logs. |
| `diagnostics` | Inspect recent events or use `export` to write a sanitized archive. |
| `database` | Use `inspect`, `check`, `backup`, `verify` and `restore` for maintenance. Review restore holds before `settle-provider-validation` or `release-hold`. |
| `restart-preview`, `resume-work` | Check interrupted sessions before requesting a resume. |
| `attach` | Watch a session and request keyboard control. |
| `read`, `mcp` | [Request temporary project reads](#share-project-reads-with-a-local-tool) that you approve in the Mac app. |
| `capability` | Inspect with `list`, `inspect` and `transcript`. Manage sessions via `launch`, `workflow-launch`, `resume`, `interrupt`, `resize` and `record-proof`. Keyboard operations are `acquire-input`, `renew-input`, `takeover-input`, `send-input`, `release-input` and `return-keyboard`. |
| `workflow` | Configure Single agent with `save-configuration`, `save-profile`, `prepare-admission`, `probe-admission`, `activate-admission` and `set-default`. Manage work with `create-task`, `set-task-workflow`, `authorize-check`, `resume`, `accept` and `request-rework`. |
| `apply` | Send one human command as JSON. Inspect its contents and target first. |
| `scheduler`, `check` | Run a scheduling pass or start a selected check or suite. |
| `snapshot` | Use `freeze` or `verify` for an attempt’s files. |
| `dispatch`, `dispatch-setup`, `deliver-guidance` | Start a role or a setup session, or deliver saved guidance. |
| `switch-role` | Use `request`, `finish` and `resume` for role changes. |
| `role` | Authenticated roles use `context`, `setup-read`, `report`, `acknowledge-guidance` and `propose-transition`. Workflow controls include `record-explorer-decision`, `configure-lanes`, `yield-lane`, `request-integration`, `select-checks` and `submit-conformance`. |

Commands that start or resume work can spend provider credits. Check the
project, task, workspace and command permissions first. Use the app’s setup
flow for a new project. Role operations require the active role’s credentials.

For a paid Single agent test, review the completed result in `agentpane
state`. Find the matching admission in `workflow_execution[].admissions`.
Use its `pending_writer_check` for a repeat check on the same installation,
or the matching supported writer’s `capabilities[].proof` for a first
activation. Check that the task’s `workflow.run` names that admission
and attempt and shows `probe_evidence_recorded`.

`workflow activate-admission` requires `--project`, `--admission`,
`--probe-task` and `--attempt`. Use the two IDs from the reviewed result.
If a newer test has finished, review it separately. Never fill in a
different test ID on a saved approval.

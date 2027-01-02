# Permissions and provider compatibility

[Back to README](../README.md)

AgentPane checks the selected agents and their access for the task. A local
sign-in check alone cannot confirm either. See [preparing a task](PROJECT_SETUP.md).

## Human workflow decisions

Only a human command can grant extra rounds, waive a recommendation or
accept work with exceptions. Check the named attempt, revision, proposed
paid activity and outstanding findings before confirming. A changed
revision requires a new decision. Retrying the identical command with the
same operation ID returns its recorded result. Provider text and role
results cannot supply a human waiver.

These decisions confer no new filesystem, command, credential, network,
Git or release permissions. They cannot settle uncertain process ownership
or prove that a missing check ran. Notes become part of task history.
Keep secrets out of them.

## Slack alerts

An incoming webhook lets anyone with its URL post to the configured
channel. Paste it only in the masked field in **Settings → Notifications →
Slack**. AgentPane stores it as a macOS Keychain password for the selected
data folder. Reconnect explicitly if access changes after an update.
Removing a webhook from the Mac leaves the Slack URL valid. Revoke it in
Slack if it was exposed.

The Mac accepts standard HTTPS webhooks on `hooks.slack.com` and refuses
redirects. Saving a URL cannot verify who can read the channel. Check
membership, retention and device previews before enabling any project names
or task titles. The [Slack pilot](OPERATIONS.md#slack-alerts) sends generic text by default.
It uses fixed summaries and omits labels outside a short, conservative
format. Only opt in to labels that are safe to share. Slack cannot grant
permissions, answer a Manager or approve a Git action.

## Private review and progress data

The Mac app keeps unsent feedback, progress summaries and evidence links
in its private local storage. Treat notes and file paths as sensitive.
AgentPane retains up to 32 automatic and 32 manual progress summaries.
It saves identifiers and fingerprints for **While away** in local
preferences. These local records are separate from service backups.

Linking local evidence records the path and fingerprint of a PNG, JPEG,
HEIC, MOV or MP4 file up to 512 MiB. AgentPane checks the file before
revealing it in Finder. It does not upload the file or turn a manual
link into a passing test. Review the actual text before sending a side
question, passing instructions to another provider or queueing a draft.

## Task documents

Submitted Markdown and HTML stay with the task in the local database and
its backups. Removing a worktree does not delete saved copies. A link to a
current workspace file requires an explicit click and a matching task,
source and authorized folder. AgentPane refuses unsafe paths and symlinks.
An old link cannot switch to the latest file of the same name.
An inline document name labels the submitted text. It grants no access to
a file with that name on disk.

Keep secrets out of reports. When a provider submits a document in a shell
command, the full command can appear in a permission prompt. AgentPane keeps
the original request and related events locally to verify what you approved.

Previews disable page scripts, block external resources and prevent
automatic navigation. **Save As…** preserves the original source, including
any scripts. An external browser can run that code and load resources.
Opening a report never approves a plan, accepts changes or grants access.

## Local drafts on this Mac

Task drafts and older saved forms can contain private project text. The Mac app saves them in a private folder under
`~/Library/Application Support/AgentPane/Menu/<instance-key>/forms.json`.
This file is separate from the service database and saved requests. Local
drafts use file permissions for protection. Keep credentials out of these
forms. Saving a form grants no permission and starts no agent.

A confirmed save removes the matching local draft. If the service response
is missing, check the request status before creating another task.
Switching to an empty workspace leaves the original drafts in place.

## Full access for this task

The default is to ask at each decision. On a prepared task in a separate
workspace, **Authorize and queue** lets AgentPane start that task even when
**Start queued tasks** is set to **Manual**. The confirmation names the exact working folder,
agent settings and available checks. It can spend quota on multiple turns.

- The service binds the decision to one request, team, configuration, starting
  revision, workspace and attempt. It rechecks scope before dispatch and
  before responding to a covered command. Each allowed request gets its own
  record. No reusable permission rule, CLI preference or preset is created.
- AgentPane checks full access separately from ordinary CLI support before
  offering paid setup. A changed installation can require new checks.
  Supported Codex and Claude profiles can use their normal guarded tools.
  Requests for extra access, provider sign-in, trust and Mac prompts still
  require attention. Original-folder access and Antigravity use the usual
  prompts. Preparing new agents can require separate paid checks.
- TRIP still needs an independent plan review. The service records its
  approval of that exact reviewed plan and permission to implement it.
  Only the Implementer edits the workspace. Review budgets, protected paths
  and the fresh Final Verifier still apply.
- An approved project check can run a script changed by an agent. AgentPane
  runs it separately from the agent. Check the script and what it can send
  before allowing it. For TRIP the confirmation covers the enabled project
  checks the plan can select. A denial takes precedence. Inspect failures
  before retrying.
- **Pause** stops work while preserving the grant. **Revoke access** withdraws
  authority and requests a pause on an active run. A queued task goes back to
  Drafts. Already executed commands, file changes and quota use remain.
  Changed settings can require a fresh review. The grant ends at result
  review, cancellation or creation of a linked replacement. Cancelling
  that draft leaves the grant closed. A new task or attempt needs its
  own decision. Accepting, publishing and merging require separate choices.

## What you are allowing

AgentPane supervises coding tools that run on your own machine. To do that, it
needs access to the selected repository, separate working copies for tasks,
its saved task records, and the agent processes it starts. This lets it show
progress, save results and stop or resume work.

| Decision | What it allows |
| --- | --- |
| Save a team preset | Saves provider, model and effort choices on this Mac. Verify the team in Project setup before using it for tasks. |
| Trust a folder in a provider CLI | Lets that provider use the folder under its own trust rules. Review any hook prompts too. |
| Take keyboard | Gives you control of one live terminal. Choose **Finish typing** when finished. |
| Approve a command | Allows the displayed action within its stated scope. A reusable rule covers matching actions. |
| Approve a TRIP plan | Accepts the proposed approach. Implementation authorization is a separate step. |
| Open a personal terminal | Starts the chosen CLI in the reviewed folder. It gives no access to a task or its tools. |
| Accept a result | Records your decision for the reviewed worktree result. Publication and merge each need their own approval. |
| Select unfinished edits | Shares exactly the versions you approve with the task. The input commit remains in the branch history. Review it again before sharing that history with a remote. |
| Local review commits | AgentPane records each changed revision on the task branch. Approved checks and commit hooks can read selected setup files. |
| Verify combined files | Runs the reviewed checks in an isolated copy of the combined files on this Mac. |
| Add missing rounds | Allows the listed extra reviews. A separate decision starts the work. |
| Push and create PR | Publishes the listed commits, including earlier versions, and opens a PR on an unchanged target. Updates require their own approval. |
| Push branch | Publishes the listed commits after a target change. Review the branch and choose **Finish creating PR** separately. |
| Record local integration | Saves proof of the local squash. Confirmation from GitHub is still required for a PR merge. |
| Approve and merge | Requests a merge for the reviewed PR, head and method. GitHub can require reviews or other checks. |
| Delete task workspaces | Removes the reviewed files and worktree registrations. Local branches and any remote work stay in place. |
| Discard accepted result | Ends delivery of this result and removes its reviewed copies. A dependent still needs a verified merge. |

AgentPane restricts Git transport in supervised task sessions and project
checks. The provider check must cover the same launch configuration.
A different configuration leaves the role unavailable.

For a task branch without private setup, checks run in a Mac sandbox with
a limited set of build tools. They can write in the task worktree and
a private temporary directory. They can use the network for downloads.
The sandbox blocks writes to shared Git metadata and access to the normal
GitHub CLI account files. AgentPane clears the inherited environment and
closes unrelated file descriptors. Tools that rely on a personal toolchain,
credentials or caches outside the worktree may fail. Private setup checks
and commit hooks have tighter limits, including no network.

Only approve scripts you trust. A script with network access can send
anything it can read. Keep secrets out of the repository and check commands.

For PR review, AgentPane uses the installed GitHub CLI and its normal
GitHub.com sign-in. Only the GitHub CLI and its credential helper use
your account home during publication. Git runs with a private home and
ignores personal Git configuration during transfers.
Selecting the destination reads Git settings on this Mac.
Opening a live review contacts GitHub. Check the exact repository, visibility,
account and target branch before sharing commits. Previous versions of files
can be recovered from those commits. Updating a branch can start checks on
GitHub. A merge also changes the target branch for everyone.

An isolated task can free its place while its branch remains reserved.
Closing a terminal window does not prove that its process stopped. An
unknown process still counts against the limit. A chat has a separate
limit but can block a conflicting folder or publication.

While making Git changes, AgentPane checks the physical repository
and uses a short exclusive lock on its common Git directory. Within
one AgentPane data folder, a pending publication also holds conflicting
work across restarts. A pending merge can block another clone targeting
the same remote branch. Open the original data folder to check the
outcome. Another installation cannot resolve that request. Avoid
publishing the same work from two installations. Editors and other Git
clients can still move a branch. Refresh and review any changed target.

Before cleanup, close editors, shells and other programs using the task
copies. AgentPane checks ownership, recorded exits, open files, file
identities and contents. These are point-in-time checks. Another program
running as you can still change files. Keep a separate copy of important
work. A backup of app data cannot undo a worktree deletion. An interrupted
cleanup keeps its progress outside the database for review.

Use only repositories and commands you are comfortable giving a coding agent.
The app does not require blanket administrator access. Approval for one project
is not permission for unrelated folders or the app's private controls. Provider
account or organization restrictions still apply.

AgentPane runs locally. Each CLI can send project information to its provider
under your account's terms. Sign in through the provider's own CLI. When
AgentPane prepares a task, the checks cover the selected configuration and
its ability to work and report back. They cannot prove that every forbidden
action is blocked.

The [project ledger](TASKDECK_LEDGER_DELIVERY.md#shared-project-history)
shares selected reports, checks, decisions and approved notes within one
project. Keep sensitive data out of reports. This feature does not read
private provider histories or terminal captures. The Final Verifier receives
no ledger excerpts.

Automatic memory is project-scoped and enabled by default. Eligible task
roles may receive short observations across providers. The service keeps
delivery records locally. A confirmed write cannot establish what the
provider retained or whether a model followed the hint. Only the authenticated
desktop can manage memory. **Stop using…** and **Withdraw all lessons…**
withhold matching observations and linked assessments from future role
searches and citation resolution. The original reports, existing frozen
inputs, separately authored notes and earlier deliveries remain. These
controls cannot erase provider history, retract an in-flight response or
filter identical wording that someone entered independently.

The rest of this guide is technical reference for exact restrictions, supported
versions and recovery decisions.

### Google Antigravity accounts and workflow roles

As checked December 5, 2026, section 6 permits third-party UIs to use the
unmodified Antigravity runtime through supported interfaces, including ACP,
headless CLI delegation and custom MCP tools. This covers the intended design
for a Single agent task or any of the six TRIP roles. Each user signs in with
their own CLI. AGY runs the delegated task and chooses its tool actions.
AgentPane coordinates roles, asks for approval and collects their reports.
Using personal credentials outside AGY, modifying or bypassing its runtime,
using it as a raw inference backend, and pooling or reselling entitlements
across users are prohibited. [Antigravity terms, §6](https://antigravity.google/terms/)
and [Google's headless CLI FAQ](https://antigravity.google/docs/faq/#can-i-use-antigravity-cli-headless-mode-from-another-harness-or-share-accounts).

For individual accounts, users are responsible for authorizing agent access and
supervising production use. Review Google's interaction-data terms before sending
repository content, especially confidential material. Google names separate
administrator agreements for business, team, Cloud and Workspace access. Selecting
a third-party main model also brings that model's terms into scope.
[Antigravity terms, introduction and §§3–5, 8](https://antigravity.google/terms/).

AGY loads user-installed hooks in interactive sessions. The reader and writer checks used the existing hooks and normal CLI account. Global hook removal is not a prerequisite.

**AI tools → Overview** checks the installed CLI and, where supported,
sign-in and quota. Support depends on the installed version and the requested
role. The interactive Manager has [additional requirements](TASKDECK_MANAGER.md).
See the
[macOS role qualification results](provider-qualification-20261011.md#december-5-2026-antigravity-workflow-roles)
for the execution restrictions.

History search, exact historical source reads and usage comparisons require an
authenticated native client and the `history_insights_v1` feature declaration. Every
read preserves the ordinary-project visibility boundary. Historical sources use
exact persisted ownership and a closed public-field allowlist; report metadata
outside the text-valued plan is excluded. These endpoints do not execute work,
grant permissions or change workflow authority. See [History search](OPERATIONS.md#history-search)
for the display and pagination limits.

## Native companion authority

For background reads, the Mac app checks the selected directory, its
instance key, the private Unix socket and the same-user peer. A dedicated
connection negotiates generation 6 as a human client. The initial handshake
does not establish the boot. Status must identify the canonical folder, a
valid boot ID and the drain state. Attention and workspace snapshots must
match the selected key and boot. The app rechecks the selection on each
poll and discards stale replies. Only these three reads can use this path.

Workspace snapshots, desktop attention
and cmux pairing require the `native_companion_v1` control capability and a
same-user human peer whose retained macOS audit-token generation is revalidated
at dispatch. Managed agent processes and their descendants cannot use that
bridge. Pairing captures a separate exact cmux process generation; it does not
weaken foreground ancestry checks or grant access through cmux's endpoint policy.

The Mac still invokes its bundled CLI with fixed arguments for installation
checks, service actions and recovery. The CLI compares the expected key to
the resolved directory before dispatch. File metadata can request a fresh
check. It cannot authorize a change. Before Start, the Mac supplies the
reviewed service generation, executable digest, login preference and
whether the workspace already has data. Rust checks them under the
lifecycle lock before recording launch intent. For the usual folder, the
app verifies the selection before showing a stop preview and again before
sending the stop request. A changed selection cannot redirect a stop to a
different folder.

The service rejects workspace reads from attachment clients and from human
connections already attached to a terminal. It checks the human peer again
after collecting the snapshot. The workspace displays private project paths,
task text, attention details and running session metadata in memory. Treat
`service workspace` output as private. The snapshot omits provider credentials,
transcripts and terminal controls. Reading it grants no input lease, workflow
approval or permission to resume an agent.

The native workspace uses `service desktop` for full reads and changes.
It requires the separate `native_desktop_v1` opt-in, the matching service
boot and an unattached human peer. The service checks peer identity before
dispatch and again before returning results. The bundled CLI exchanges bounded
JSON over private pipes. The service admits specific routes and reuses typed
commands, feature checks and receipts. No browser cookie is needed. Provider
authentication remains in the user's CLI.

Before dispatch the app saves a private per-instance recovery record in
`~/Library/Application Support/AgentPane/Menu/<instance-key>/pending.json`.
It can contain task text, paths, selections and the original request. Treat it
as private project data. Keep credentials out of task and message text.
While a request is pending, the app blocks unrelated changes.
When the service confirms safe separation, the app can retain the original
request and receipt in a private `retained-<id>.json` file in the same folder.

The Mac app uses native service requests. By default the service opens no
TCP listener. Mobile access can open a separate HTTPS listener on a chosen
private LAN address and optionally a second listener for one configured
Tailscale peer. It provides no browser sign-in or desktop command
proxy. Confirm the phone on the Mac after matching the pairing digits.
Treat the QR and manual code as secrets. Restrict projects and grant only
the actions needed. Revoke lost phones immediately. Disabling access or
restarting the service invalidates the pairing.

Treat saved ideas as local phone data. A confirmed revocation blocks the
grant in the running phone process before cleanup. If secure storage cannot
save the removal before that process exits, offline data may remain
readable at the next launch. Mac revocation cannot guarantee remote erasure.

Check the VPN addresses on both devices. A tunnel interface and address
alone cannot authenticate a VPN provider. Both routes require the same
certificate pin and device grant. The phone never switches automatically.
The iPhone checks the selected route at connection and authentication time
but cannot bind the underlying URLSession socket.

Review, output and history can expose sensitive project data. Review is
also required for comments, publication and merge. Keep alert previews off
on shared screens. Widget counts may remain visible until the OS refreshes.
Chat sends the reviewed text to the current Mac CLI account and may incur
costs. Publication and merge use the Mac's GitHub CLI authority. Check
the account, destination and every outgoing commit. A later commit can
remove text that an earlier one would still publish.

A phone approval authorizes one push, pull request creation, update or
merge. The service checks the review, grant and pending request again
at process launch. Revocation can prevent launch. It cannot retract an
operation already handed to Git or the GitHub CLI. After an uncertain
result, refresh GitHub in the Mac delivery view and use **Check outcome**
in **Mobile access**. Never repeat a change to test whether it ran.

Notification activation revalidates the immutable episode against current
service state and the saved target fingerprint. It grants navigation only.

Service installation uses private per-user owned files, exact generation records
and instance/lifecycle locking. Cleanup requires positive process quiescence,
including persisted prior-boot recovery evidence; a timeout is not proof that
work stopped. No root service, global provider setting or automatic trust
acceptance is introduced. See [background operation](OPERATIONS.md#background-service-and-menu-bar)
for environment, notification and lifecycle behavior.

## Shared read authority

A local command or MCP client can read one project after you approve it in
the Mac app. Follow [Share project reads with a local tool](OPERATIONS.md#share-project-reads-with-a-local-tool)
to make a request. Only the installed Mac app can approve one. The CLI and
MCP server cannot approve their own requests.

The service checks that the recipient is the `agentpane` command bundled with
the installed app and that both match the running service. It cannot identify
the terminal, script or MCP client that started the command. Match the request
code before you approve. Processes managed by AgentPane cannot receive
shared reads.

| Choice | What it shares |
| --- | --- |
| Always included | The project name and a reference for use in these reads. |
| Tasks | Titles, status, priority, references and dependencies between shared tasks. |
| Task attempts | Phase, status and creation time. |
| Tool decisions | Recorded user choice, revision and decision time. |
| Agent sessions | Role, phase and last recorded status. |
| Workspaces | Type of workspace and recorded state. |
| Check results | Past outcomes and finish times. A past result gives no assurance about the current files. |
| Search | Matches shared names, task titles and the types or status words of shared details. |
| Structured export | The same fields in a labeled JSON format, one page at a time. |

Each detail category needs **Tasks**. Its entries refer only to shared
tasks, with a separate reference for each entry. Times can be unavailable.
Commands, messages, project decisions from Memory, check names, output
and workspace paths stay private. A recorded tool choice says nothing
about whether the command ran.

Each optional choice starts off. You can share less than the tool requested,
never more. Search and export need separate approval and add no fields.
Archived tasks and AgentPane's own agent checks are left out, along with
dependencies on them. Task descriptions, chats, reports, files, repository
paths and credentials are not included. Names and titles can still contain
private text, so read them before you approve.

Approval covers one project and one live connection. It grants no changes,
tool permissions or access to other projects. Another command, a restarted
MCP server or a restarted service needs its own approval, even from the same
tool. Requests and approvals are not saved.

Access ends when you choose **Stop sharing**, when it expires or when the
connection closes. The service also checks the reviewed information before
releasing each result. A change in the shared information ends access.
For example, moving to a new phase ends an approval covering that attempt.
A detail change outside the approved categories leaves a task-only approval
in place if the shared task fields stay the same. Replacing the app or
service also ends access.

Ending access stops new results. It cannot recall text already released. The
tool can keep or copy that text and may send it to its AI provider. Text you
copy from an export in the Mac app also stays wherever you paste it.

## Functional qualification and local authority

New Codex and Claude preparations use the explicit `functional-v2` contract.
Qualification establishes permitted challenge access, authenticated reporting,
retained-session continuity where required, and service-checked writer artifacts.
It does **not** attest OS confinement. Configured sandbox, read-only, protected-root,
credential and human-control restrictions remain enforced by their existing
provider/app paths; a passing functional check is not evidence that every forbidden
operation was attempted and denied. No artificial denied operation is required.

AgentPane needs local access to its state, the selected repository, its worktrees,
provider executables, and managed child processes to supervise the CLI workflow,
record results and reconcile stop/resume. Main checkout consent permits the
selected writer to work in that checkout subject to protected paths. It does not
grant access to the human-control socket, unrelated repositories, credentials or
app state. Provider trust/permission prompts and native organization policy remain
separate controls. This contract adds no requirement for root/admin access,
global sandbox bypass, or blanket control-socket permission. Revoking an app grant
does not undo previous writes or revoke unrelated native CLI trust settings.

Legacy denial evidence keeps its original contract and history. New proof keys
include the qualification contract; legacy or unknown proofs cannot authorize a
new functional profile. Frozen legacy sessions retain their original checks;
changing contract requires fresh admission rather than silent rebinding. Main
qualification additionally binds the checkout, protected-root partition and
repository ownership. Cleanup of owned challenge files does not invalidate an
otherwise unchanged ordinary resume binding.

## Recovery and decision authority

AgentPane sends each desktop request to the instance identified by the selected data directory. The service checks the local peer identity, boot identity, permitted request path, protocol features and operation-specific conditions before executing it. Opening a card, reading a report or viewing the ledger grants no additional authority.

Decision explanations and restart previews convey no launch or recovery authority.
Recovery mutations require the exact displayed record and matching task, attempt,
session and version; stale or mismatched requests cannot resolve another record.
Bulk restoration saves its bounded membership and operation receipt before
provider work, then revalidates each admission. A timer cannot reset ownership,
human approvals, consumed membership, failure limits or uncertain delivery.
Preview reads do not reconcile processes or change saved authority, and unknown
environment evidence is never reported as proof of safety.

A failed automatic step has a separate, attempt-bound recovery record with no
session identity. Confirming a process has stopped cannot resolve this record.
Retry requires the exact record and current task version; if the step may have
started an external action, its outstanding effects must have recorded outcomes.
Releasing the record only permits another evaluation and leaves independent
holds intact. Unknown process inventory never grants launch, input or signal
authority, including when no process is attached to the current service boot.

## Supported Codex installation

For a new interactive Manager, see the [structured Codex requirements](TASKDECK_MANAGER.md).
The restrictions below describe the legacy v1 path.

The v1 Codex path additionally requires exact `codex-cli 0.162.1`, the ordinary native CLI signed in through file-backed personal ChatGPT Free/Plus/Pro credentials, no parent `CODEX_HOME`, no cloud-config bundle cache beneath `~/.codex`, and no `/etc/codex/managed_config.toml` or `/etc/codex/requirements.toml`. On macOS the native managed preferences `config_toml_base64` and `requirements_toml_base64` under `com.openai.codex` must also be absent. AgentPane reports an actionable preflight error for an unsupported form; it does not modify provider configuration, credentials, organization policy, or native approvals to make the check pass.

Codex implementer sessions restrict the inherited system temporary-directory
grants to read-only access. The assigned worktree remains writable, including
when it is located beneath a temporary directory. This prevents a temporary
host location from making sibling repositories or service data writable.
Earlier implementer proofs without this restriction require fresh verification.

## Separate chat

Only the authenticated desktop can start a personal terminal or send Chat
input. The host checks the selected folder, program, mode and consent.
Terminal text grants no task access. Claude handles sign-in and account
changes. The app does not read your credentials or attach the conversation
to a particular account.

**Claude session** and **Workspace terminal** use your normal Mac account.
They can edit files, run commands, reach other folders and change shared
Git references. Trust the project, its hooks and your startup files before
opening. Claude applies its settings, permissions and history. App controls
and private data have separate protections. Do not rely on those protections
to confine personal work, particularly jobs launched by other services.

The host binds terminal input to the current connection, terminal, visible
output and foreground program. A stale binding or sequence cannot send
input. Lost input is never retried. The app stores launch and close
information for recovery, including the folder and Claude session reference.
It keeps no personal terminal recording. The provider and shell can keep
their own history. Close only accounts for tracked work. A detached job
may continue. Uncertain ownership can keep the folder reserved.

**Text-only chat** offers one confirmed message at a time. This mode
disables tools, hooks, slash commands and provider session persistence.
It has separate consent and cannot become a personal terminal.

Only filtered replies and service messages go to the terminal recording.
A reply can repeat private text. Missing output from a pause or quota
gap cannot be recovered from the app. Copies and backups can outlast
deletion of a recording. Chat text stays out of task context and
project memory.
See [Chats and recordings](OPERATIONS.md#chats-and-recordings).

**Plan tasks** uses only the text you enter and the inputs you include.
Reviewed inputs save the branch, commit, full text diff of each included
change and an exact reference to each saved report. Report contents stay
out. AgentPane refuses ignored and private files, project guides, scripts,
check inputs, binary files and links. It does not scan the diff for secrets,
so read it before you include it. A saved project plan and its decisions
survive deletion of the recording and may appear in a backup. The local
human CLI can read a plan, including its diffs, using the project, chat and
epoch reference. Keep sensitive information out of that text and any JSON
files you save. Creating linked Ideas copies the title, scope, exclusions,
finish line and any reviewed brief, including its requests. Diffs and report
references stay with the plan. No terminal output, tool access, file
transfer or execution permission comes with the plan. [Review the draft before conversion](WORKFLOWS.md#chat-plans-and-linked-ideas).

## Claude terminal permissions

The original six-role profile uses Claude Code `2.1.289 (Claude
Code)`. Claude Code [2.1.325](provider-qualification-20261011.md#claude-21325-single-agent-writer)
and [2.1.346](provider-qualification-20261011.md#claude-21346-single-agent-writer)
are qualified only for the Single agent writer with `claude-opus-5-5`, `high`
effort and an isolated worktree. Both deny writes to the original repository
and Git common directory and restrict service data access. The 2.1.346 v5
policy also checks file tool paths in the PreToolUse hook, disables the bundled
Easel plugin and denies MCP tools in the managed session. Main checkout and
other models or efforts are refused before launch. Native revisions follow
the exact executable version. Each profile needs fresh admission for that
fingerprint, settings and native policy.

Claude Code [2.1.347](provider-qualification-20261011.md#claude-21347-single-agent-writer)
and [2.1.351](provider-qualification-20261011.md#claude-21351-single-agent-writer)
support the same v5 writer restrictions. Each version has a separate
six-role TRIP contract on macOS. Managed launches use the CLI's default permission mode, a restricted tool
list, the native sandbox, the worktree path check and the plugin and MCP
restrictions described above. The five read-only roles deny workspace writes.
The Implementer can write inside the task worktree. AgentPane requires separate
runtime evidence for each role. For both versions, [automatic guidance](WORKFLOWS.md)
requires the exact retained Manager contract from the embedded TRIP pack.

In an isolated worktree, Git may follow the `.git` pointer into the protected
original repository. Even `git diff --no-index` can fail there. Ordinary Claude
tasks receive guidance to inspect the files and compare available copies
with `diff -u` or `cmp`, then report any verification gaps. Review the captured
candidate before accepting it. Leave the original Git metadata protected.

A host-only experiment gave Git a separate read-only index and object store
containing one synthetic baseline commit, with no remotes or shared objects.
It allowed status and diff on the disposable fixture while the original
repository and service database stayed inaccessible. The app does not supply
this view. Introducing it would change the launch policy and require separate
review and fresh and resumed native qualification.

Opus 5.6 for tasks requires Claude Code 2.1.354, 2.1.356 or 2.1.358 on Apple
silicon, the 2.1.351 profile, Medium or High effort and a separate worktree. A shared profile
alone cannot authorize the model on another CLI version. The launch settings
record the requested model. They cannot attest which backend served a turn.

Newer Claude builds can use the 2.1.351 profile through local compatibility
checks or a signed update. The first signed update for Claude Code 2.1.352
covered only diagnostics and the Single agent writer. Signed update 2
also covered all six TRIP roles on the checked Apple Silicon build. The
local 2.1.354 checks cover the managed writer and setup and runtime role
probes. Check [2.1.356 evidence](provider-qualification-20261011.md#claude-code-21356-on-apple-silicon) separately.
Local checks grant no signed compatibility update or project admission.
Each TRIP role requires separate coverage. Matching a profile makes it
eligible for verification. The service binds the executable, model, role and
policy to the recorded evidence. Only the built-in Astra 6.3 and Opus 5.6
TRIP roles can reuse paid Medium and High results across efforts. The
source receipt retains the tested effort. Launches and resumes enforce
the requested effort and reject contradictory reports. Original folder
access, saved writer approvals and free first-use mappings remain separate. Use **Project settings → Setup** to check the
team. Review remaining access on a draft under **Task settings → Queue task…**. Claude's `default` permission mode is
displayed as Manual for managed role sessions. You decide whether to grant
permission for an Implementer’s requests. For a read-only Claude role, you can choose
**Allow once** only for one direct `role report`, `role context --index`, or
`role context --page <cursor>` invocation of that session's configured `agentpane`
executable. An ordinary Claude Manager using the 2.1.347 or 2.1.351 profile can also request one-time
approval for `role select-checks --json` during planning and
`role submit-conformance --json` during checks. The latter must name the
current candidate and active project configuration. The service still
validates the submitted evidence.
Selecting a configured check leaves execution subject to its own approval.
The two context forms read only the caller's own authenticated
ordinary role projection. They have exact index and direct page-prefix native
grants, with strict cursor and command parsing at the app boundary. There is no
reusable rule, wrapper, or shell-filter grant. Only setup checks and the
first invocation of a functional access check can ask for one-time approval
of the direct `role context` command. AgentPane rechecks the exact native
grant and session at delivery. Retained recall cannot re-read context.
This app-side classifier does not establish why a native allow rule
matched or prompted. Observation print sessions retain `dontAsk` with tools denied.

Managed Claude sessions require the native sandbox, fail closed when it is
unavailable, disable unsandboxed command bypass, and allow only the canonical
AgentPane `role.sock` Unix socket. Read-only launches sandbox-deny writes to the
workspace and protected roots, retain native mutation-tool and protected-read
denials, and grant only their existing role commands. When the hook bridge runs,
it denies other permission requests from these roles. If the hook
executable cannot run, Claude may show a native human permission prompt in the
keyboard-controlled terminal; the app cannot decide that prompt. Workspace and
protected-root write denials remain the configured backstop. Writes elsewhere,
outbound network access and process creation are not attested by this policy.
It is not full OS confinement. Removing cmux environment variables alone would
not establish these protections.

The policy change invalidates earlier Claude capability evidence. Historical
proofs remain available, but affected profiles require fresh exact runtime
verification before launch or resume. The capability gap identifies this next
step. A configured sandbox setting and a reported connection failure are
different evidence: qualification must preserve the prescribed native result
against a live, human-confirmed cmux endpoint. Missing or refused sockets,
timeouts, and provider refusal do not prove sandbox enforcement. This is not
an OS attestation or isolation from arbitrary malicious programs running as
the same macOS user.

## Action permissions

Use **Watch** to interact with a supported session. AgentPane keeps workflow
approvals separate from anything typed in the terminal. An external cmux
attachment is optional.

| Request | Where to respond |
| --- | --- |
| Native CLI folder or hook trust, or an interactive question | The exact session in **Watch** after **Take keyboard** |
| Supported native command/tool permission request | The matching live pane, **Review permission** when offered, or **Sessions → Needs you** |
| Plan approval, implementation authorization, team checks, or final acceptance | The corresponding AgentPane action |

Check the session and folder before typing. Choose **Finish typing** when
finished. A terminal answer does not decide a request in **Needs you** or
approve a workflow step. Native Codex approvals already in effect can still
apply as described below. Opening cmux grants no additional access.

Agents should issue direct executable commands and use supported output capture instead of adding shell wrappers or redirection solely to save logs. This keeps eligible actions matchable against existing human-approved rules. Only the service and provider determine whether an approval applies; an agent cannot declare its own permission. A pending request holds the affected action, while independent eligible work may continue within repository locks, lane ownership, provider capacity, and the single build slot. A waiting process still occupies its actual resources; permission waits do not authorize bypassing those limits.

Inline controls rely on the service’s current request and the attached
terminal. A terminal message alone cannot create an approval. If the
window, session, attachment or request changes before submission, review
the current request again. A submitted decision keeps its original ID for
recovery. A saved answer, delivery and the command result are separate.

The **Needs you** tab identifies the project, task, role, native session, requested action, available access details, age, and status. **Allow once** applies to that single native request. **Allow matching commands in future…** opens a scope preview without submitting or saving anything. When the backend supplies a valid Project preview, **Project** is the recommended default and covers current and later verified engine-owned worktrees of that registered project; **Session** remains selectable for the exact native role session and worktree and is the fallback when only that preview is available. AgentPane asks for your confirmation before creating a reusable rule. **Deny** remains available, and no suggestion grants blanket agent access. Any provider- or app-originated permission suggestion must preserve these same choices.

A reusable command-family rule identifies one stable, verified absolute or project-relative executable and covers all current and future arguments. Changed filenames, counts, flags, targets, and configuration values therefore do not require tiny new grants when the same executable family remains faithful. The preview shows the executable family, all-arguments coverage, provider and role, complete validated configuration binding, and either the registered Project boundary or exact Session worktree/native identity. The same generic matcher remains in place for every provider; there are no command-specific families. Compounds, redirects, substitutions, shell or interpreter wrappers, different executables, unsafe paths, and ambiguous input cannot inherit a reusable rule. A completely represented action outside the matcher may still receive exact one-time human review. Bare PATH names and shell builtins whose executable identity cannot be verified remain exact-once, deny, or faithful native-fallback decisions; denial never triggers automatic rewriting or rerouting. Saved rules remain bound to the complete validated configuration disclosed in the preview.

The scope dialog also accepts a sample command for a read-only coverage preview. The service checks the recorded request revision, current session and worktree, executable family, and selected lifetime, and explains eligible, ineligible, or unavailable results. Saved-rule diagnostics describe current matching conditions separately from the request’s recorded decision. Previewing never runs the command, creates an approval, consumes a rule use, or changes the request. A compatible executable family does not override an exact denial. Service-owned check explanations keep family compatibility separate from effective authorization, candidate freshness, and selection state. Native provider approvals remain outside this preview’s authority.

Inspect **Saved rules** in **Needs you** and choose **Revoke rule** to stop their future matching decisions. Revocation cannot undo an already dispatched command and does not revoke native Codex approvals. Requests are bound to the current role generation, native session, and live hook connection; stale or restarted requests cannot replay an allow. Workspace writers can receive action grants. Read-only Claude roles can receive only the exact one-time command permissions described above. Their workflow authority remains read-only, with the hook-unavailable native-prompt residual and sandbox limits stated above. For Codex, every role uses a strict named profile that denies the exact canonical sibling `control.sock` and sets `network.enabled=true` only so Codex retains an enforcing limited proxy. The complete proxy override has no allowed domains, allows only the exact canonical `role.sock`, and explicitly disables local binding, upstream proxies, SOCKS5 and SOCKS5 UDP, credential brokerage, non-loopback proxy exposure, and arbitrary Unix sockets. `features.exec_permission_approvals` and `features.request_permissions_tool` are pinned off, so the under-development additive-permission path is not admitted. An approval or inherited native allow can skip an inbox interaction, but it cannot discard the local-command sandbox; arbitrary approved writes outside the Implementer worktree are not supported.

The legacy Codex Implementer requires validation. This adapter pins `--strict-config`, `--ask-for-approval on-request`, `approvals_reviewer="user"`, the denied-read floor, the complete restricted-proxy configuration with an empty domain allowlist and one identity-bound role socket, and both additive-permission features false. Native approvals are honored; only new requests Codex actually emits can reach **Needs you**. Under the legacy diagnostic contract, a `Supported` proof additionally requires an actual completed decision whose response was delivered for the exact session and generation, alongside the existing worktree-write, protected-path-denial, native-history, quiescence, provenance, and typed-checkpoint contracts. Those legacy observations do not qualify functional-v2. New functional proof requires the permitted write, authenticated report, native continuity and correlated evidence described above; it does not require an artificial denial or a permission request that the provider never emits. For actual permission delivery, pending, reserved, unknown, stale, or other-generation requests do not count. The app neither claims that every action produces a permission request nor introduces an API-key fallback.

The Codex 0.162.1 adapter has a deliberately narrow local compatibility envelope. It structurally parses bounded `/etc/codex/config.toml`, `~/.codex/config.toml`, and every working-directory ancestor `.codex/config.toml`; it rejects malformed, unreadable, wrong-typed, profile-selected, managed, conditional project-MCP, shared-app-server, parent-`CODEX_HOME`, and unsupported credential-store forms. A boolean `features.memories` preference may remain enabled in local configuration; AgentPane retains `--disable memories` on each fresh and resumed child launch and validates that flag in its launch identity. Non-boolean values still fail validation, and the other excluded features, including `external_agent_memory_import`, must remain disabled. The adapter does not rewrite the global preference or delete memory files; this feature-level restriction is not a claim that native Codex performs zero memory-related writes. Every discovered unconditional local MCP name is disabled inside one serialized inline-table value passed with the plain `mcp_servers` override key. Server names remain table keys inside that value, so Codex’s dotted-path argument parser cannot reinterpret periods or quotes in their names. The adapter requires file-backed `auth_mode=chatgpt` credentials with a known personal Free/Plus/Pro ID-token classification and a usable access-token expiry outside the native five-minute refresh window plus a ten-minute margin. It rejects API-key-in-file, keyring/external-provider, missing, malformed, expired, managed, workspace, and unknown forms. It reads this bounded metadata only in memory and does not copy, refresh, log, persist, or pass tokens or account identifiers.

This is `personal_ineligible_observed_prelaunch`, not universal cloud attestation. `~/.codex/cloud-config-bundle-cache.json` must be absent at preparation, proof publication before receipt replay, and both resume paths; AgentPane never deletes or parses it. Local configured MCP servers are disabled at those gates, but native credential refresh or external account/configuration changes after preflight can introduce cloud policy before the next gate, and a native cache write failure can leave no cache even after cloud policy was returned. This residual is disclosed rather than hidden behind a broad `external_tools: disabled` claim. Native organization controls are not bypassed or reimplemented.

The expandable decision audit retains the original decision, actor, time, and matching rule separately from response reservation and delivery. A response is marked delivered only after the authenticated local socket write and flush succeed; this does not prove that the native command ran. Failed or interrupted delivery remains unknown and cannot replay an allow. Malformed input on a configured PermissionRequest hook produces a bounded deny response.

Choose **Open requesting session** when available. Take keyboard control in its terminal before answering a native trust or fallback prompt. Unsupported, incomplete, or incorrectly targeted requests explain why an app grant is unavailable. A failed hook alone is not evidence that every native action was denied; actual provider behavior must be established by the matching capability check.

## CLI upgrades and qualification

The source review uses upstream tag `rust-v0.160.0` (`a956835`), including the hook schemas, permission/network configuration and native session/response-usage protocol. Hook schemas and the relevant permission/network definitions match the previously reviewed 0.157.1 snapshot. Native enforcement still requires current local qualification.

Codex 0.162.1 launches and resumes with `--no-daemon`, with daemon auto-start and enterprise MCP authorization disabled. Preflight rejects `~/.codex/environments.toml` without reading or changing it: configured executor environments are outside the local adapter contract. These checks complement the cleared child environment and observation checks that require the shared app-server control socket to be absent. Like the other local configuration checks, the file-absence observation is prelaunch evidence, not protection against external configuration changes after launch.

The legacy Codex terminal adapter uses standalone `--no-daemon` execution and does not attach to a shared app server. A shared control socket may be present. Observation exec still requires its absence. The updated local MCP coverage identity invalidates historical TRIP and Single agent proofs; it does not establish live standalone coexistence or native enforcement.

The structured Codex adapter for [0.177.4](provider-qualification-20261011.md#codex-01774-supervised-trip)
and [0.178.0](provider-qualification-20261011.md#codex-01780-supervised-trip) uses a dedicated local app server over standard input and output. AgentPane
keeps the role credential in the bridge. The CLI uses the existing personal
ChatGPT sign-in and can load the user's regular global `~/.codex/AGENTS.md`.
The adapter binds its digest to profile evidence, disables native hooks and
subagents, and refuses unexpected instruction sources. Only the Single
agent writer and the TRIP Implementer may edit the isolated worktree. The
other five TRIP roles run read-only. Ordinary writer sessions can request
one-time command review. Approved commands remain in that sandbox. The
adapter disallows saved approval rules and native privilege escalation.
The service binds launch and resume to the CLI fingerprint and exact
reported release. Checking for executable helpers alone cannot establish
their origin. For a [local or signed mapping](PROVIDER_COMPATIBILITY.md) such
as 0.179.0 to 0.178.0, the writer and each TRIP role also require matching
SHA-256 digests for the CLI, `codex-code-mode-host` and `codex-exec-server`.

TRIP uses role-specific tools over private pipes. Setup and runtime probes
have separate tool restrictions. AgentPane checks the bridge process, role,
session and invocation before accepting events. The service compares the
Git index with the attempt base at candidate capture and records the result
for the Manager and reviewers. This leaves the protected Git directory
outside the role sandbox.

For an ordinary TRIP Manager, the service uses the resolved 0.178.0
profile to select the [native terminal in Watch](TASKDECK_MANAGER.md).
A mapped build requires the updated app and service and a rechecked team.
The terminal handshake must match the installed CLI version, even when
the adapter comes from an earlier profile. The `--remote` client connects
to a private Unix socket in a temporary home.
The adapter authenticates the client process and binds it to the managed
thread. It accepts one plain-text input at a time. Steering must name the
current turn. The adapter rebuilds each request without client-provided
permissions, tool results, model overrides or file context. Keyboard bytes
never go to the app server’s standard input. The original bridge remains
the sole app-server client and retains role tools and permission handling.
The terminal ends at handoff. Earlier structured Managers remain read-only
in Watch. A sign-in check or an older role result cannot establish this path.

The legacy terminal-based TRIP adapter accepts exact Codex CLI 0.162.1. Older and future versions are not
implicitly supported. Updating adapter compatibility does not mark a role or
profile Supported: current role-bound native observations and a matching
capability proof are still required. Proofs from an older executable or policy
cannot authorize the new identity. Static configuration checks and automated
regressions do not establish observed sandbox enforcement.

Codex API-key model discovery, the additional Codex Apps MCP protocol, and
realtime conversation are explicitly disabled in the qualified launch. Local
system, user, or project configuration enabling these excluded features is
rejected during preflight; default-off settings alone are not the boundary.
The disabled feature list participates in the capability identity. Codex 0.170.0 cannot disable realtime conversation in its native terminal. [November CLI qualification](provider-qualification-20261011.md#november-19-2026-cli-compatibility)

## Database restore confidentiality and authority

AgentPane checks its SQLite application ID (`APNE`) and schema version 6. A matching
version alone cannot identify an AgentPane
database. Startup and restore reject incompatible databases. [Start fresh](OPERATIONS.md#start-fresh-and-retained-data)
requires a verified shutdown. Keep preserves the previous database, drafts
and backups. Delete requires a second confirmation for the exact verified
items after stopping. Private shutdown, ownership and recovery records live
outside the active workspace in `~/Library/Application Support/AgentPane/Recovery`.
Keep that directory private. It can contain project and backup paths.

Database restore points contain sensitive application state, unlike sanitized
diagnostic exports. Keep their private directories and quarantine under the
instance owner's control. Manifest hashes detect corruption; they do not prove
authenticity against an actor who can replace both the database and its manifest.
Restore trusts the operator's selected backup. Encryption and signing are not
provided by this milestone.

Restoring a snapshot invalidates old credentials, permission rules and launch/
resume authority before service execution becomes available. A durable hold
survives restarts until verified reconciliation and explicit offline release;
restored provider-validation sessions require explicit offline settlement via
`agentpane database settle-provider-validation --record-id <ID>` after verified
process quiescence and never accept model proof. Missing inventory requires
positive OS reboot evidence, never operator assertion. Release preserves paused
work. See [database operations](OPERATIONS.md#database-restore-points).

## Bundled provider compatibility

Provider compatibility manifests are embedded in the executable. They select
reviewed compiled contracts; they cannot supply command arguments, environment
overrides or executable policy. Matching a contract does not qualify a native
profile or bypass sandbox, hook, credential and launch-identity checks.

Effective contract identity is bound to capability and launch evidence. Descriptive
bundle metadata is separate from authority. Missing historical bindings remain
visible but do not authorize current execution. Synthetic compatibility contexts
are restricted to fixture constructors and cannot launch provider processes.

Single agent writer policies are separate compiled contracts with their own
identity; they never reuse TRIP Implementer proof, and the existing TRIP
compatibility manifests are unchanged. A Single agent receives native permission
grants only from your decisions in **Watch → Needs you**, and only while its run is bound
to the compiled writer policy; it cannot select or remove checks or accept its
own result. These writer modes are unqualified until exact native evidence is
accepted.

## App-wide provider checks

**AI tools** shows local installation, version, sign-in and model information
and offers compatibility updates. Its local checks use no model turns and
grant no project coding permission. The old app-wide coding checks are retired. Historical
batches retain observation, reconciliation, cancellation and settlement; their
old evidence does not qualify a selected task checkout.

## Trusted task checkouts

A new managed task always uses a separate Git worktree. The main-checkout
checks below describe older task records. They do not authorize personal
CLI sessions or allow new tasks to edit the original checkout.

**Original folder** (Main checkout) requires a [compatible writer or team](PROVIDER_COMPATIBILITY.md#where-agents-can-work).
The app binds a Single agent check to the approved writer and its current
project admission. Its local test creates an exclusive temporary file, removes
its name and verifies read and write access through the open file. It checks
that the operating system denies access to the protected targets present
in this folder. An interrupted or inconclusive test grants no access.
Earlier direct-access records retain their original constraints.
Main authorization binds the
canonical checkout, physical repository identity, mode and effective writer
policy to that task. Existing records default to Isolated worktree. Placement,
task authorization and native capability evidence are separate decisions.

Main writers may read and write the selected checkout subject to explicit
protected descendants, credentials, app data/control sockets and native Git
metadata safeguards. Arbitrary project `.local` content is not denied solely
by its name; identified app-owned archives and the actual instance paths are
protected. Unrepresentable overlaps and retargeted paths are refused. Native
system/runtime read exceptions remain provider-specific; this is not a claim
of root-only read confinement. Provider sign-in and runtime activity remain
separate from tool authority. No global bypass, hook auto-trust or permission
change follows from choosing Main.

A physical repository claim serializes app-managed writers, including aliases
and linked worktrees. It does not lock out external editors. Baseline snapshots
preserve tracked and eligible untracked bytes; ignored files are not covered.
Preparation refuses unstable state rather than replacing Main files. Cancellation
waits for verified quiescence before releasing ownership and does not reset or
remove a borrowed checkout. Rework transfers the claim and preserves the original
baseline. Acceptance checks the current reviewed candidate; it is not Git
integration authority.

Main proof binds the exact actor, provider identity, scope, native session and
observation request. Read-only roles retain their workflow authority and the
provider-specific protections and residuals described above. Their approved probe
commands and protected-root partition are frozen; absent roots remain distinct
from present protected paths, and appearance or disappearance invalidates that scope.
Narration, an unchanged file, a provider refusal or a missing path cannot prove
an OS permission denial. Consent and synthetic tests do not qualify native
behavior. A finished matching read-only policy may follow authorized rework
lineage; active verification and stopped-session resume authority never transfer.
Live qualification must be established independently for the exact effective
policy before ordinary Main execution is admitted.

## First use in a separate workspace

A local check binds the exact executable, compatibility policy, model,
effort, role, project and settings to a separate workspace. TRIP checks
all six choices before implementation. Changes to the configuration,
permissions or installed files can require a new check. The service
rechecks the binding at launch and resume. A withdrawal or an explicit
failure of the matching policy blocks use. An unrelated role's result
cannot override that decision.

The service records evidence for the current session and transcript.
For Claude, the session starts and receives its prompt at the workspace
root. A tool can then work in a subfolder of the same workspace.
Compacting the conversation preserves the original session. Neither a
directory change nor compaction establishes a new identity. A different
session, an outside directory or a conflicting effort level prevents
confirmation. A rejected session change leaves a record of the conflict
for that invocation without keeping the rejected prompt.

When you take the keyboard and press Return, the service can match the
next Claude prompt to the current turn. It records the successful send
under your keyboard lease without copying the keys into that record.
Releasing the keyboard keeps that evidence.

Guidance delivered by AgentPane requires a verified stop and one matching
delivery. An automatic report reminder must also match its reservation.
If a later report cannot be confirmed, the task waits for review. Earlier
confirmed work stays in the history.

A first-use result grants no reusable provider pass. Original folder,
Full access, role permissions and project checks retain their own gates.
Without enough evidence, inspect the affected task before authorizing
more work.

## Local transport compatibility gate

Protocol generation 6 and feature declarations supplement authentication.
AgentPane uses private local sockets. An incompatible request is refused before
the service dispatches the operation.
The control socket admits the OS peer and checks managed-process ancestry before
reading Hello. A compatible declaration cannot elevate a role process to human
authority or replace exact attachment bindings and input leases. The separate
role-agent socket keeps its existing contract.

## Saved ideas and starting a task

Unsent drafts stay in the Mac app's local journal. Saving writes only the
selected ideas to the service. A batch is atomic. Each conversion consumes
one reviewed idea version and creates a draft. After a lost reply, check
the saved result before proceeding. Recovery never repeats the next step
of an interrupted Start.

**Start** requests one task in a separate workspace. It grants no tool
permission. The scheduler rechecks the task, dependencies, workspace,
available places and project settings before claiming it. The request
and claim cannot both win a race with a successful withdrawal.

## Recipe and schedule authority

A team preset stores provider, model and effort choices on this Mac.
Choosing a team in a recipe can save a project-specific copy after
confirmation. Neither operation starts an agent or transfers proof, tool
permissions or project access.

Recipe/profile mutations use authenticated human commands with optimistic revisions
and operation receipts. Saving a profile performs structural validation, not native
qualification. Materialization copies task content and role settings into a backlog
draft without copying capability proofs, activations, approval or launch authority.
Workflow/configuration pins and required checks are revalidated at Ready and claim;
only the current Manager selects TRIP checks. Single agent recipes instead pin
their exact execution configuration, preset, primary/reviewer profile revisions
and selected check IDs. They grant no check execution or result acceptance.
Internal setup projects cannot receive
recipe intake. Scheduled fire records, task insertion, provenance and next-fire
advancement are transactional, with a unique schedule/time identity.

Scheduling is draft-only. Former automatic schedules are paused and their grants
revoked using existing first-revocation and permission-invalidation rules. Their
mode, grant reference, immutable scope and occurrence history remain readable,
but confer no launch authority. New intent, queued work, final dispatch, restart,
retry, resume and restore all enforce the retirement boundary. Restore retains
its existing hold, epoch and process/permission invalidation protections.
Historical cleanup cannot infer quiescence or signal an uncertain process.

## Single agent preset authority

The unqualified Repository research and Build and review presets are retired.
Historical profile purposes, definition identifiers and review receipts remain
compatibility data, not executable authority. The qualified ordinary writer and
TRIP's separate Explorer/reviewer roles remain protected for both providers.

Observation-policy metadata is retained where provider-pack validation requires
it, including Claude writer admission. App-wide model checks remain unavailable. The service can still check past receipts.
Neither deleting a control nor preserving a metadata record qualifies a new
provider version or grants authority to execute.

## Observed native resolution and notification identity

Native tool resolution is recorded independently from the app decision and response delivery. Only exact current invocation, tool-call identity and request correlation make an observed native resolution non-actionable. Ambiguous or missing correlation cannot clear a pending approval. Response delivery does not prove execution. Generic Claude Notification prompts route to agent output and cannot create an approval or reusable permission rule.

Registering Claude Notification changes the generated hook identity and compatibility pack. Old Claude capability proofs are stale; qualify each needed profile against the current identity before a new launch. Exact resume cannot reuse earlier hook evidence. Codex retains its own hook identity. Provider versions and admission restrictions are unchanged. See [permission and provider signals](PERMISSION_SIGNAL_MATRIX.md) for the difference between a request, a native outcome and a terminal-only prompt.

## Knowledge reference boundaries

The additive `project_knowledge_v1` client capability exposes authenticated, project-scoped knowledge reads, lifecycle commands and preview. The host derives the human-control actor; clients cannot supply approval actors. Typed source selectors and server-computed complete-source hashes bind provenance. Committed repository reads reject path escape, symlinks, submodules and nonregular entries, and refuse over-limit sources rather than treating truncated previews as complete evidence. Filesystem freshness is a scoped observation, not a database-atomic claim about external files.

Knowledge content is untrusted reference data. It cannot grant tool permissions, change AGENTS guidance, approve workflow plans or authorize execution. Choose sources on each task. AgentPane does not inject them automatically, retrieve them from other projects or use provider memory. Reservation recomputes preview facts and freezes original bytes transactionally. Later lifecycle changes cannot rewrite those bytes or authorize replay of uncertain delivery.

Knowledge preview requests are capped at 32 KiB, preview responses at 64 KiB and exact revision/source detail at 128 KiB. Selectors and fingerprints are bounded. Existing consumer limits still apply to serialized attachments and their envelopes. Restore invalidates environmental freshness for future selection while retaining historical records and existing execution holds. Sanitized exports omit knowledge freeform content.


## Provider compatibility updates

**Test new tool versions on this Mac** is on by default. For an eligible
newer build, the service verifies the Mac code signature against the expected
publisher and executable identifier, checks the reported version and binds
the result to exact file digests. Local Codex checks also verify both
package helpers. Only a profile shipped with this app can be reused.

Claude and AGY checks inspect command and option declarations. Codex checks
the local app server and, for supported features, exercises file and socket
permissions with temporary data and an empty home. These checks request no
model turns. They cannot establish live model behavior, sign you in, accept
folder trust, change global CLI settings or authorize project access.

Local results apply to the current service process. The service remembers
recent installation paths and fingerprints to repeat free checks at startup.
It rechecks the recorded files before a resume. Turning local checks off
leaves only bundled and signed support. A local result cannot override a
signed decision for the same feature or a known withdrawal.

The service checks an Ed25519 signature over the catalog bytes and file type using public keys bundled with the app. Download and offline import share the same checks. Only existing compiled behavior can be selected for an exact provider, version, platform, architecture and feature. The service checks the executable against the reviewed build. Structured Codex jobs also check both helpers. Replacing files invalidates affected proof and session bindings. Legacy proof without file hashes requires a fresh check.

Each service instance stores its verified update, highest sequence and withdrawals in its private state directory. A fresh instance starts with the bundled versions. Updates cannot undo withdrawals. If an update requires newer app behavior, the service skips those entries and still applies verified withdrawals. Existing offline installations cannot see later withdrawals until they refresh. Expired entries cannot authorize a new start or resume. A withdrawal blocks new actions and outstanding permission approvals without interrupting a file write already in progress.

**Check GitHub daily** is optional. A check requests the same public GitHub asset for every installation. No project paths, provider credentials or account information are included in the request. GitHub receives ordinary network connection information. See [Signing and recovery](PROVIDER_COMPATIBILITY.md) for the maintainer process.

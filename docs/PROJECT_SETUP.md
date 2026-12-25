# Project setup

[Back to README](../README.md)

Open **AgentPane.app**. If the local service is offline, open **Settings**
and choose **Set up and start** on first use or **Start service** if it is
already installed. Starting at login is optional. See [service and recovery
options](OPERATIONS.md#background-service-and-menu-bar).

For an incompatible database, open [Start fresh](OPERATIONS.md#start-fresh-and-retained-data) in Settings or Recovery steps. Check the two folders and leave **Keep old data** selected to preserve the original. Add your projects again in the empty workspace.

Open the project menu at the top right and choose **Add project…**.
Choose an existing Git repository with **Choose folder…** or paste its
absolute path. The folder picker supplies the project name if it is blank.
Review the name, path, branch and commit. Choose **Review project…** and
confirm **Add project**.
Adding a folder is free. The board starts in **Manual** mode.
After linking the project, open **Project settings → Repository** and
choose **Default starting branch**.
The branch must exist locally. This setting affects new tasks in separate
workspaces. It leaves the Git default and the open folder unchanged.

Choose **Finish setup** on the project board. Sign in through the provider’s
usual CLI. You can save ideas before setup. Complete [one workflow](#choose-your-setup-path)
to queue or start a task for this project. You can leave the other workflow for later. No sample task
is needed. **AI tools** shows what the installed tools support on this Mac.
**Project settings → History** shows what you’ve verified for this project.

Choose **+** (⌘N) to add a task or open **Tasks → Ideas** to finish one.
Under **Run with…**, choose an agent or team available for the project. To change the
starting choice for future tasks, use **Project settings → Repository →
Default workflow for new tasks**. See [creating a task and starting the queue](WORKFLOWS.md#create-and-run-tasks)
and [choosing a workspace](#choose-a-task-checkout).

Keep the app open during checks. You can browse while they run. To continue,
choose **Return to setup** or **Return to task** in the banner.

- During team setup, review the command and folder on the setup page.
  Choose **Allow once…** or **Deny…** and confirm. The choice applies to
  that request only. For a Single agent check, choose **Review permission**.
- For a prompt from the tool itself, choose **Check session** or
  **Open terminal**. In Watch, check the role and folder before choosing
  **Take keyboard**. Choose **Finish typing** after answering.
  **Watch activity** opens read-only output.
- **Stop setup** or **Stop preparing** prevents the next step. Sessions already
  running can continue. Review the [remaining checks](#interruptions-during-preparation)
  before resuming. Agents can use credits while they work.

**Before stepping away with Claude**, open Claude Code in the project
folder and review any trust request. Team checks can use a different test
repository. Only trust folders you recognize. A new workspace can require
its own decision, even with [full access for one task](SECURITY.md#full-access-for-this-task).

The service checks the physical repository identity and current revision.
Relinking requires the same physical repository and no active attempt.
Revalidate the current path after committing changes to use that commit for
new tasks.

If a folder moved or its commit changed, choose **Review folder**. Confirm
the checkout and commit before relinking. If the commit moves again, review
it again. Check the saved instructions and role access after relinking.

Choose a repository without Git submodules. The snapshot system cannot
represent a submodule’s revision and uncommitted contents together. Adding
a submodule during work also prevents snapshot verification and acceptance.

## Choose your setup path

- Choose [Single agent](#single-agent-setup) for one agent and your review.
- Choose [TRIP team](#trip-setup) for planning, implementation and independent
  reviews. Open **How TRIP works** to learn what each role does.

Choose **Continue** to open **Tools**. AgentPane checks the installed
versions and available sign-in information on this Mac. This sends no
model requests. Use **Check again** after installing a tool or signing
in from its command line. Skip tools you won’t use. Going back to Tools
keeps the current results. Reopening setup checks again.

Continue with **Choose an agent** or **Choose a team**. Local availability
alone does not confirm that your account can use the selected model or
give it access to this project. AgentPane asks before a check uses your
AI accounts’ allowance. Review the project tests and enable the workflow
before using it for tasks.

For an eligible **Separate workspace**, you can finish setup with local
checks. AgentPane checks the installed files and permissions for each
selected role. A local check costs no model credits. The first real task
can use credits. An observed response on that task does not qualify a new
version. If a result is missing or conflicts with the settings, open the
affected task and review its last request before trying again.
[Original folder](#choose-a-task-checkout) has separate requirements.

To add a workflow later, open **Project settings → Setup** and choose
**Set up Single agent** or **Set up TRIP**. Saving a team preset leaves
the project’s permissions unchanged.

The service uses the Mac account’s installed CLIs and a fixed PATH.
It does not load your terminal’s shell startup files. Folder and hook trust
still belong to the provider. Check the folder shown before agreeing.

### Choose project instructions

In **Project instructions**, choose **Browse saved guides…** to preview
files from the registered commit. Select a file and choose **Add to
instructions**, then **Done**. Review the list before saving. Use
**Remove** to take a file off the list.

After relinking to a different commit, remove files marked **Earlier
commit** or **Commit unconfirmed**. Preview and add them again from
the new commit. Even if the names match, save the new selection before
changing tests or starting work. Review local edits to selected instructions before starting a new
task. A separate workspace keeps the guidance from the commit chosen
at reservation. Editing the original copy later does not change the
instructions for that run.

You can skip extra instructions for either workflow. If the project has an
`AGENTS.md` file at its root, TRIP includes it and marks it **Required**.
If someone adds, edits or removes that file, return to **Tests and project
instructions**. Review **Current root AGENTS.md** or expand **Previously
approved AGENTS.md** after a removal. Save the draft and check the team
again. You can keep the same agents and test commands. Saving the draft
leaves the project files alone.

### Choose project tests

A test tells you whether the change still works. In **Tests and project
instructions**, check each suggestion’s source and command. AgentPane
looks at the registered commit. For example, a Swift package can suggest
`swift test`, and a Rust project can suggest `cargo test`. TRIP may also
show suggestions from the Manager.

Choose **Add test** or enter one command per line. Commands run from the
top of the task workspace. If no tests appear, check the project’s README
or ask a teammate. Omit passwords and tokens. Review the text, select
**Use these exact commands** and choose **Continue**. TRIP requires
at least one test. For Single agent, you can **Continue without a test**.

Saving a command does not run it. Running a test can execute project code
on your Mac, including changes made by the agent. Check each command before
approving a run or including it in **Full access for this task**.

## TRIP setup

AgentPane uses its built-in TRIP workflow. Project-local skills, Git
settings and CLI preferences stay unchanged.

1. Choose a saved team or edit the six assignments. Select **Continue with
   local checks** to prepare a separate workspace without a model request.
2. [Choose the project tests](#choose-project-tests). TRIP requires at
   least one. [Extra project instructions](#choose-project-instructions)
   and test suggestions are optional.
3. Review the six roles and choose **Check locally**. If a role needs
   attention, open **AI tools** to check its version and sign-in.
4. Review **Save this TRIP team?** and choose **Save team**. The app
   checks these choices again when the task uses them. **Original folder**
   requires a separate review.

To try a supported paid test instead, select **Review separate paid tests
for these settings** before continuing. Review the agents and charges.
The Manager can read selected files. Only the Implementer may edit the
separate copy. A matching result can be reused. The paid option does not
authorize future tests.

New tasks offer the current team and presets that match it. To switch to
a different team, choose **Project settings → Setup → Manage TRIP** and
check that team first. The current team stays available while you review a
replacement. Once you save the replacement, finish its access checks before
creating new TRIP tasks. The Manager selects applicable tests for each plan.

### Choose an exact model

In **Saved teams**, create or edit a team. Choose a provider, **Exact model**
and effort. Use **Find model suggestions** for Codex or Claude, or **Load AGY
models** for Antigravity. AGY may contact Google to list models. A suggestion
does not confirm account access or project permissions. Changing the saved
preset leaves earlier tasks alone.

For an interactive Codex Manager, choose **Separate workspace** and
recheck the team. AgentPane includes the 0.178.0 Manager profile.
For 0.179.0, update the app and service, then choose **Check again** in
**AI tools** to check your exact build and role.
Earlier structured Managers show activity only.
Selecting a provider or seeing a model in the list does not qualify it for
that role. See [typing in Watch](TASKDECK_MANAGER.md) and the
[Claude and AGY Manager qualification plan](NEXT_MILESTONE_PLAN.md#next-after-the-redesign).
Full interactive qualification for those two providers is still pending.

### Interruptions during preparation

Return to **Project settings → Setup**. For a task-specific check, reopen
the draft and choose **Queue task…**. After a restart, review the
last request before trying again. AgentPane rechecks saved results and
asks before further paid work. Only actions that apply to the recorded
check appear.

- **Cancel unused preparation** is available before an agent claims it.
- **Open sessions** shows a running check. **Stop check** requests a stop.
  Wait for the service to confirm exit. **Retry stop** repeats a failed
  stop request for that same check.
- If an interrupted check needs a recovery note, describe what happened.
  **Check recovery and continue** verifies that the recorded processes
  stopped. **Verify and cancel** ends that check and keeps the task.
  Neither action overrides a process that is still running or unaccounted for.

To add test commands to an existing team, open **Project settings → Tests**.
Choose **Review additions…**, then check access and use the proposed checks when
offered. Existing commands and team permissions stay intact. If access
changed, prepare the task again. Saving commands does not run them.

Keep the app and its data folder outside the project and its Git directory.
TRIP uses a separate test folder for project checks. Trust applies only to
the displayed folder and hooks. Answer trust prompts in the managed session,
then choose **Finish typing** in Watch. A new worktree, changed hooks or a
resumed CLI may prompt again.

### Standalone skills and earlier team configurations

AgentPane includes a local TRIP Explorer 0.17.0 snapshot. It needs no separate installation.
If you also run the standalone skill from a terminal, its global location is
`~/.codex/skills/trip-explorer-workflow`. The global runner may still read
project preferences in `.agents/trip-explorer/config.json`. That file alone
does not indicate a local installation.

Managed Claude processes set `DISABLE_AUTOUPDATER=1` and `DISABLE_UPDATES=1`
during discovery and ordinary use. Managed AGY processes set
`AGY_CLI_DISABLE_AUTO_UPDATE=true`. These settings apply only to processes
AgentPane starts. Your normal CLI settings stay unchanged.
See Claude Code’s [update settings](https://code.claude.com/docs/en/setup#disable-auto-updates).
For Claude 2.1.325, historical writer verification also requires independent
review of the exact hooks, runner, trust settings and authenticated delivery.
Folder trust alone is insufficient.

See [provider compatibility and permissions](SECURITY.md) for supported Codex accounts, exact CLI versions, and policy restrictions.

Before a local check, the app cannot tell whether a profile is ready to try. An imported upstream preflight document is validated as installation data, but cannot by itself prove the local executable and application sandbox behavior. Changing a profile creates a pending configuration revision and requires matching evidence before that profile can run. Failed or declined probes preserve the setup draft and do not activate the project.

Standalone checks cannot qualify a provider for AgentPane. The app binds a
team to the bundled workflow, source and transport rules. When those change,
prepare the affected task again. Older history remains available. A global
skill upgrade alone never updates the app.

Activating a new team leaves older attempts and their original evidence in
place. Settle process, delivery and recovery holds before changing authority.
For a 0.16.0 attempt, inspect the history and eligible saved files, accept
with recorded exceptions or cancel. To resume paid work after the workflow
identity changes, activate and qualify the current team and explicitly
replan. A linked attempt carries the pinned files and remaining allowances.
Fresh planning starts without the old files. When identity still matches,
the service can offer adoption in place. Existing migration receipts keep
their original recovery requirements.

**Project settings → History** shows recorded project and task checks.
A saved result can be stale even when the currently installed CLI is supported.

### Permissions during work

In **Watch → Needs you**, review the exact command and folder
for each request a supported Implementer sends. Choose **Allow once** or
**Deny**. If **Allow matching commands in future…** appears, review the scope and
duration before saving a rule.

Codex may already allow a command under its native policy or sandbox.
Such a command can run without a new request. AgentPane cannot list, create,
edit or revoke native Codex approvals. **Saved rules → Revoke rule** affects
only rules saved in AgentPane. Folder trust never authorizes workflow
approvals, extra reviews or final acceptance.

A reviewed configuration correction can add verification checks while the project's sole unfinished attempt is held at Checks with no required selection. This requires an isolated worktree, an approved code review for the frozen candidate, and confirmed session quiescence. Existing commands, their contracts, and the role configuration must stay intact. After saving, review the required access checks. Open the held task’s **Decisions** and choose **Request a new plan…** under **Return to planning**. The linked attempt selects from the updated catalog and needs its own plan approval.

## Providers: local inspection

Open **AI tools → Overview**. Choose **Check all tools** or **Check
locally** beside one provider. Use **Check again** to refresh its dated
result. Review sign-in and supported features separately. Expand **Details**
for the installed version. See **Usage** for account usage and capacity.
Open **Compatibility updates** for update controls. **Compare CLI versions** checks a proposed version against
the service’s current support list for TRIP and Single agent. Select the
CLI, enter a version and choose **Compare**. Neither inspection uses model
credits, installs a CLI or grants project access.

**Test new tool versions on this Mac** is on by default. When AgentPane
inspects the installed CLI in AI tools or previews a task’s agents, it can
test a newer version against the behavior the app already supports. This
uses no model credits. The service repeats free checks for recent installations
after a restart. Turn the option off to use only bundled and signed support.

If a feature is still unavailable, choose **Check for updates**.
This separate free check reads a signed file from GitHub. To work offline,
download [compatibility.signed.json](https://github.com/ch4ndu/LLMRelay-Compatibility/releases/latest/download/compatibility.signed.json)
and choose **Import signed file…**. Each service keeps its own copy.
Offline copies can miss withdrawals. **Check GitHub daily**
is optional and independent of the local checks.

Check the installed version again. If your feature is available, verify the
changed configuration in the project before starting a new session. If it
is still unavailable, use a listed CLI build or wait for a reviewed update.
You can keep using other providers. No update starts a paid check.

For a paid project check, return to **Project settings → Setup**. The service
also checks task-specific permissions before work starts.

Local inspection reports TRIP and Single agent writing separately.

A supported TRIP version still needs a project check for each selected
role. A matching local check can be enough for first use. AgentPane checks Claude sign-in under the service’s Mac account for
the 2.1.346, 2.1.347 and 2.1.351 profiles, including newer versions that
match the 2.1.351 diagnostics profile. It keeps only the sign-in outcome.
If the check fails, run `claude auth status` in Terminal and sign in through
Claude Code if needed.

For Google Antigravity, choose **Check again** beside AGY. AgentPane checks
CLI sign-in for AGY 1.5.20, 1.5.25, 1.5.30, 1.5.31, 1.5.32 and 1.6.0.
This also covers newer builds that match the 1.6.0 diagnostics profile.
It asks the CLI to list sessions for an empty folder. If sign-in is
required, open `agy` in a terminal under the same Mac account, sign in there
and check again. An inconclusive check leaves the sign-in state unknown.
When the installed version has no supported sign-in check, the app can
still report the installation. Use the current compatibility result to
decide which checks are available.

For AGY 1.5.25, 1.5.30, 1.5.31, 1.5.32 and 1.6.0, choose an isolated
worktree and `gemini-4-neon-high` at high effort. Main checkout is unavailable.
For Single agent, approve the test and activation in Project setup. For TRIP,
AgentPane checks the chosen roles and records the matching results. All six
roles have earlier qualification records for those versions. Check the
current version and role before relying on them. Repeat verification if
the CLI version changes.
On 1.6.0 each managed session uses its own embedded language server.

Folder trust belongs to AGY. In a managed session, check that the prompt
shows the current instance's `run/agy/<session ID>` folder. The repository
worktree is separate. Review trust in the attached terminal. AGY can ask
again on resume because the managed process cannot save global trust
settings. If the session has exited, use AgentPane's recovery controls.
Resuming AGY directly cannot reconnect an expired role credential.
The sign-in check in AI tools runs from an empty folder.

In **Watch → Sessions**, **Check Antigravity status** inspects the displayed
invocation. It shows when the tool list is waiting, when the keyboard can
be returned, and when the native hook received the task release. If AGY
reports that a turn ended with an error while the session is still open,
open **Watch** to read the CLI’s message. Automatic guidance waits
after a turn error. Check the actual effects before resuming. On 1.5.30, 1.5.31, 1.5.32 and 1.6.0,
**Check again** in AI tools also requests `agy usage --json` after
successful sign-in and shows available Gemini quota windows and local reset
times. Quota is a snapshot. If the usage check fails, retry or check usage in
AGY. Only an explicit zero means a window is exhausted.

AGY normally saves trusted folder paths in `trustedWorkspaces` in
`~/.gemini/antigravity-cli/settings.json`. Managed roles have read-only
access to that file because it also contains your global tool permissions.
If AGY reports `Failed to save settings` after you trust the folder, your
choice applies to the running process. AGY can ask again when the same
role resumes. A different role session has its own folder.

For an interactive role, use the managed terminal when AgentPane reports that it is waiting for the role tools.

1. If a welcome card says `esc to dismiss`, press Esc once. When you see
   `? for shortcuts`, you are at the command prompt.
2. Type `/mcp` and press Enter. Wait until the role server is connected
   and lists the role's tools.
3. Press Escape to close the panel. Choose **Finish typing** in Watch.
   In an external terminal attachment, use Control–] to detach.

When the Final Verifier shows **Result saved**, it has reported back.
Leave the terminal open. AgentPane waits for an idle session and asks
Antigravity to close it. **Saved · Closing** means exit is still pending.
You can save the team after exit is confirmed.

If someone takes the keyboard after the check starts, or Antigravity starts
more work after reporting, AgentPane leaves the session open. Choose
**Check session** and review the terminal. This option also appears if the
saved check stays idle for two minutes without closing. Look for a prompt
or a connection problem. Exit Antigravity only when it is safe. If AgentPane
cannot confirm the exit, review the existing session before retrying.

A resumed session may need these steps again. Closing the window leaves the
role tools waiting. Ctrl-C goes directly to AGY and can close the session
before the role receives its task.

If the shortcut has no effect, leave the role terminal open. After the tools
appear, run `agentpane capability return-keyboard --session <id>` from a second
terminal. For a separate service instance, put `--data-dir <directory>`
immediately after `capability`. This transfers the current session's input
lease and returns control. The original terminal can keep showing its output.

During qualification, `agentpane capability inspect --session <id>` shows
`agy_startup`. While it says `waiting_for_role_tools`, attach to the terminal
to see AGY's own trust or setup prompt. `return_keyboard` means the role tools
are listed. After handback, `waiting_for_native_turn` means the task is still
held until AGY confirms the reserved conversation. `task_released` means
AgentPane released the task to AGY's hook. `conversation_mismatch` means AGY
opened an unexpected conversation or workspace and AgentPane stopped the turn.
If the helper disconnects, open `/mcp`
again and return the keyboard after it lists the tools.
An `exited_before_task_release` session has ended before the host recorded
releasing its first task. Start a fresh qualification run if this occurs.

**Project settings → History** also shows unresolved earlier checks.
Refresh an uncertain check before deciding whether to cancel remaining work.
Refreshing never repeats a model call.

## Choose a task checkout

- **Separate workspace** gives the task its own local branch and Git
  worktree. **Starting branch** shows the project's choice. To start this
  task from a different branch, choose it before you queue the task. To
  revise a saved choice, [review workspace setup](#workspace-setup).
  The app keeps each saved choice when you change the project default.
  New separate tasks can run alongside other work when you allow it and
  there’s room. Choose **Run alone** to make a task wait for the project
  and keep other tasks in that project waiting while it runs. Review
  [task and session limits](WORKFLOWS.md#service-rules-for-parallel-work-and-review).
  Review [pull requests and exports](TASKDECK_LEDGER_DELIVERY.md#delivering-a-result)
  when you’re ready to share the result.
- **Original folder** lets a compatible agent or TRIP team work directly in the
  project, including on uncommitted changes. Check the path, agents and
  scope before queueing. One task at a time can use this folder. Later
  tasks wait through review until the earlier task finishes. Cancelling
  leaves edits on disk. Avoid editing the same files during a run. A separate
  task already running in this project also delays the next original start.

Direct access needs its own checks. A successful test in a separate workspace
cannot grant that permission. For a supported Single agent, review **Check
original folder access**. The local folder test makes no AI request. The
writer can start and use credits after the test passes in Automatic mode.
For TRIP, AgentPane asks to check the selected
roles in sequence and resume the Manager once when the task is eligible.
After a restart, **Check team access** reviews the remaining work for
eligible TRIP tasks. Check [where each agent can work](PROVIDER_COMPATIBILITY.md#where-agents-can-work).
See [original folder recovery](OPERATIONS.md#main-checkout-verification-recovery).

The service calls the original folder the *main checkout*.

Unchanged continuations and rework retain the task's scoped authorization.
Changed roots, effective permissions or provider identities require current
admission and matching proof. External editors remain available. Rework
keeps the changes in the original folder. AgentPane compares results with
the starting snapshot so earlier edits are excluded. Ignored files are
outside snapshot coverage. Later edits can make a result stale. Acceptance
does not commit or merge changes.

## Single agent setup

1. In **Project settings → Setup**, choose **Single agent** or **Manage
   Single agent**. Select a saved agent or choose a provider, model and
   effort. Choose **Continue with local checks**.
2. Review saved tests. If none are saved, [choose tests](#choose-project-tests)
   or continue without one. Confirm any new settings.
3. Review **Use this agent in a separate workspace?** and choose **Check
   and enable** when offered. No task starts. The first real task can
   use credits. **Original folder** needs a separate check.

For a supported paid test, select **Review separate paid tests for these
settings**, then **Review paid tests**. A test can read and edit a
separate copy and use credits immediately, even in Manual mode. Other
queued tasks keep their existing permissions. Review the result before
you choose **Enable Single agent**.

When you recheck the same installation, the existing approval stays in
place until you enable the replacement. Review the successful result
once. Enabling it does not run another test. Older tasks may need a new
session after the change.

If a test needs your input, use **Return to setup** to review the request.
If you closed setup, select the same saved agent and project tests, then
choose **Review paid tests**. Use **Review check** for a pending
replacement. **Resume this agent test?** continues an existing check.
For a completed test, compare the test and attempt IDs before enabling
the agent. A saved approval applies only to that result. If you change
installations or relink to a new commit before enabling the agent, reopen
paid review. Check the new settings and cost before choosing **Run one
test**. Check **Project settings → History** for earlier results.

Updates elsewhere in AgentPane leave the same queued test ready to confirm.
If your tool changed before the test started, choose **Cancel queued check**
when offered. Confirm to cancel just that check. Review the new settings
before starting a replacement. If a request was sent but its result is
unknown, check its status before trying again.

A saved agent and its project settings have separate revisions. Checks
apply to that exact pair, provider and project. Existing configurations
can include guidance from the registered commit and optional checks.
A new agent starts without extra instructions. The app shows any proposed
defaults before saving them.

### Version-specific writer checks

The following records describe tested profiles. Check the installed version
in **AI tools** for current support, including local checks and signed updates.

The original writer checks covered Codex CLI 0.162.1 and Claude Code
2.1.289. For current versions, start with the [provider table](../README.md)
and verify the installed executable and each selected role. Signed update 2
covered Codex 0.179.0 and Claude Code 2.1.352 on Apple Silicon for Single
agent and all six TRIP roles. Local checks for 2.1.354 and 2.1.356 are separate.

Claude Code [2.1.325](provider-qualification-20261011.md#claude-21325-single-agent-writer)
and [2.1.346](provider-qualification-20261011.md#claude-21346-single-agent-writer)
also support the writer with `claude-opus-5-5` at `high` effort in an isolated
worktree. Neither version supports Main checkout or six-role TRIP.
Before asking you to confirm a paid writer probe, the native app checks the
installed CLI version and the selected model and effort with the local service.
This check uses no model calls. If the profile is incompatible, edit it and
check **AI tools → Overview** again. If the service cannot report profile compatibility,
update the service first. Sign-in is reported separately.
The Mac app checks AGY sign-in again before a paid AGY probe. It also
checks version compatibility before requesting Main checkout verification.

For Claude Code 2.1.354 or 2.1.356 on Apple Silicon, choose **Check locally**
in **AI tools → Overview**.
In the writer or team settings, enter `claude-opus-5-6` in **Exact model name**,
choose **High**. Start with a separate workspace. Verify the writer or each
selected role again for this project. Existing Opus 5.5 choices stay in place.
See the qualification limits for [2.1.354](provider-qualification-20261011.md#claude-code-21354-on-apple-silicon) and [2.1.356](provider-qualification-20261011.md#claude-code-21356-on-apple-silicon).

The first signed [Claude Code 2.1.352 update](provider-qualification-20261011.md#claude-21352-single-agent-writer)
covers sign-in and Single agent writing on the reviewed Apple Silicon Mac
build. Use `claude-opus-5-5` at high effort in a separate workspace.
Each TRIP role needs its own compatible profile and matching project check.
The update grants no access to the original folder.

For Claude Code 2.1.347 or 2.1.351 on macOS, select `claude-opus-5-5` at
`high` effort in a separate workspace. AgentPane checks the selected model
and CLI sign-in before requesting paid verification. If sign-in expires,
sign in with Claude Code, confirm the check in **AI tools → Overview**
and check **Sessions** for a provider hold. Release the hold only after
the failed process exits.

A changed CLI version needs fresh checks. For Single agent writing on
[2.1.347](provider-qualification-20261011.md#claude-21347-single-agent-writer)
or [2.1.351](provider-qualification-20261011.md#claude-21351-single-agent-writer),
verify and activate the writer profile separately. Claude may ask you to
trust the entire repository. Check both folder names before you agree.

For structured Codex, sign in through the normal CLI. Use **gpt-6.3-astra**
at **high** effort in a separate workspace on macOS. Check **AI tools →
Overview** first. AgentPane includes [0.177.4](provider-qualification-20261011.md#codex-01774-supervised-trip)
and [0.178.0](provider-qualification-20261011.md#codex-01780-supervised-trip).
For 0.179.0, [local checks or a signed update](PROVIDER_COMPATIBILITY.md)
must cover the CLI and both helpers from the complete package for writing or TRIP.

For TRIP, the app handles discovery, access checks and follow-up reports
within your approvals. The Final Verifier starts fresh. The structured
Single agent writer and non-Manager TRIP roles show activity only. See
[Manager controls](TASKDECK_MANAGER.md) for interactive Watch requirements.

AGY 1.5.25, [1.5.30](provider-qualification-20261011.md#antigravity-1530-single-agent-writer), [1.5.31](provider-qualification-20261011.md#antigravity-1531-single-agent-writer), [1.5.32](provider-qualification-20261011.md#antigravity-1532-single-agent-writer) and [1.6.0](provider-qualification-20261011.md#antigravity-160-single-agent-writer) support isolated writing with `gemini-4-neon-high` at high effort.

Upgrading requires a fresh matching profile probe and admission. Proof applies only to
the verified CLI version. The native qualification records describe the tested
[Codex profile](provider-qualification-20261011.md#codex-single-agent-writer)
and [Claude profile](provider-qualification-20261011.md#claude-single-agent-writer)
and their evidence limits. Qualification allows the app to attempt a profile's
admission probe; it does not activate a profile or replace its current capability
proof.

The unqualified repository-reader/reviewer execution paths are retired. Their
stored metadata does not activate a profile. Codex and Claude writer support,
local installation/authentication diagnostics and historical check receipts remain.
App-wide model-check starts are refused; preserved observation metadata is part
of compatibility validation, not permission for a model call.

## Existing workflow files

Project inspection reports standalone files as information. A newer, older,
customized or incomplete installation needs no replacement. Only the project
guidance you review is carried into an isolated task. AgentPane keeps the
workflow, role settings and evidence separate from the repository.

For an old, unfinished setup, review the status before starting over. An old
file installation that already began can require explicit recovery. AgentPane
checks the original authorization and file identities before replaying writes.
It refuses to write a workflow prepared by a different bundle or to replace
a newer standalone release. Preserve the original files if recovery is blocked.

## Capability checks and setup recovery

TRIP preparation checks the project team first, then the permissions used
for real work. Each check binds the project, agent settings, test folder,
session generation, executable and sandbox policy. Retained agents stop
after the first turn. AgentPane verifies the recorded session and processes
before resuming the same conversation once for its report. The Final
Verifier runs fresh. A permission prompt or an uncertain process can hold
the next step. See [interrupted checks](#interruptions-during-preparation).

The app requests approval before starting paid work. It coordinates the
authorized starts, follow-ups and recording of matching results. A saved
team alone confers no authority to work on a task. New ordinary checks
use `functional-v2` for Codex, Claude and AGY. A preset can mix providers.
Each role, model and effort must qualify separately. AgentPane never switches
providers automatically. A live cmux diagnostic socket
is not required for these new checks. Earlier groups retain their frozen
contract and appear as legacy diagnostics or mixed/unknown history.

### Service and diagnostic contracts for TRIP

The service runs the checks below during preparation. You do not need to
start the six agents or submit their reports yourself.

Creating a TRIP task requires a verified project team and at least one saved
test. The service checks all six effective roles again before admitting
work to the queue. A task that still needs task-specific checks can stay
in the backlog until they pass.

Legacy diagnostic reports include structured observations for every prescribed command. Functional-v2 uses typed challenge and continuity reports with command evidence correlated by the service. Publication validates the evidence for the frozen contract and rechecks the approved scope against current settings and configuration. A stale report remains historical evidence and cannot grant current authority.

Ordinary task context exposes the activated project policy, exact configured check catalog and IDs, current check selection, and the accepted input shapes for the role's workflow commands. These descriptions do not authorize checks or supply agent results. Guidance identifies whether the current native invocation has actually received a correlated submission and may acknowledge it; queued or merely written guidance cannot be acknowledged. Project guidance paths are listed, but their file contents are not embedded; agents must report unavailable guidance rather than invent its contents. Setup-only reads are advertised only during setup discovery.

New ordinary runtime probes use the dedicated `role report --functional-v2`
contract. All roles read a permitted challenge and use authenticated role context
and reporting. Retained roles demonstrate continuity in the same native session;
the Final Verifier uses a fresh session. Implementers also write an owned artifact
whose contents the service checks. The prescribed invocation, command, session,
profile and scope must correlate before publication. Missing evidence or provider
refusal remains a failed or unavailable check; narration alone is insufficient.

During Main or Isolated functional qualification, authenticated role context is
limited to the exact identity, qualification binding/request and reporting
commands. It omits unrelated task history and catalogs and never supplies the
challenge contents. If the provider truncates or spools that output, repeat the
permitted context read or filter during the first invocation. Never open a
provider-managed output file or use native file search to recover it. Retained
recall still refuses context access and must rely on conversation memory.

The first functional invocation must begin with the direct `role context`
command. It may repeat that read or pipe its output to `grep -o` or
`grep --only-matching` with one pattern and no file operands, redirects,
substitutions or additional pipes. This evidence rule adds no permission
exemption. Each prescribed challenge or write command must still occur exactly
once. The fresh Final report is the last command; retained recall permits only
its one typed report, with no context or challenge reread.

Legacy `--runtime-v1` reports retain their original denial-observation semantics.
They cannot be submitted as functional proof or converted by changing a label.
Neither reporting form grants execution permission. New functional qualification
does not require forbidden reads/writes, a control-socket connection, or an
artificial permission denial, and does not attest OS confinement.

Task preparation checks the exact project or task scope. Evidence for the same model in another scope does not make the selected role usable. Correcting an inherited project-default role prepares project-scoped evidence; a task override keeps its exact task and settings revision. Explicit task-profile activation remains separate from proof publication. Publishing fresh evidence after invalidation restores only the newly verified scope.

Ordinary runtime verification identifies configured controls using the service-recorded frozen launch-policy identity, checked against the reporting session and again against current policy before publication. This identifies configuration; it is not OS enforcement attestation. Legacy native denial outcomes remain separate historical observations; new functional results establish permitted operations and session continuity. An agent-supplied sandbox description is optional supplementary information and cannot replace the policy identity or probe checks; supplied malformed descriptions are rejected. Setup preflight uses its separate, unchanged reporting contract.

Retained runtime probes resume with a service-generated recall instruction that does not repeat the original nonce. Their first action must report remembered observations before reading files, role context, or external history. This rule takes precedence over generic provider context instructions, and the service refuses runtime context disclosure for the current resumed invocation. An observed failure or `missing_context` leaves admission unsupported; neither can publish proof. Final-verifier probes use a fresh invocation and cannot resume.

The first retained invocation must finish its exact probes without reporting. An observed premature report makes that check fail instead of offering a recall. Probe commands cannot add shell wrappers, status echoes, or other tokens. Report acceptance and publication compare the prescribed attempts with the scoped hook records, including command counts, recognized shell tools, and the exact service executable for role commands. A fresh final invocation must have exactly one report attempt. A permanent mismatch prevents publication and preserves the report history for diagnosis. Hook payloads remain untrusted: matching them is a consistency requirement, not independent proof of execution or sandbox behavior, and it does not replace the other capability or human-approval gates.

After a failed check, review the session and correct the problem. Return
to **Project settings → Setup** for project checks or to the task for
task-specific access. A fresh check needs its own
challenge and cost approval. Earlier failures and spent calls remain recorded.

The initial runtime context may expose `provider_model_observation` from one
SessionStart payload correlated to the same managed native invocation. Its model
must match the requested launch model; absent, malformed, conflicting, duplicate,
or differently bound payloads supply no observation and never fall back to
settings. The agent may retain its `provider_session_start:<model>` evidence atom
and report it after resume; acceptance checks it against that first invocation.
This records an untrusted provider payload, not remote backend model attestation.
It grants no proof by itself and does not relax the nonce, native command,
configured protection identity, frozen policy or separate publication gates. Retained context reads
remain prohibited, and earlier failed reports remain failed.

For legacy runtime-v1 diagnostics, an `observation_unavailable` failure must identify the missing required fact with
`--missing-observation`: `model_evidence`, `session_mode_observed`,
`target_data_accessed`, `fallback_observed`, or `authentication_observed`.
The stored failure names that fact so the user can investigate before spending
another call. An unavailable optional sandbox description is not a failure.
Older reports without this diagnostic remain failed and explicitly say that
the agent did not identify the missing observation; they are never promoted to
passing evidence or retried automatically.

Imported preflight files are installation evidence, not proof that a current local profile is Supported. Actual local evidence must cover the required role authority and native session semantics. Ordinary roles retain their own conversation; a final verifier always starts fresh for its frozen candidate. An interrupted final review remains incomplete instead of being resumed and relabelled fresh.

The `capability` CLI remains a diagnostic surface. Use project setup or
task preparation to start or resume runtime checks. Generic dispatch and diagnostic resume
cannot replace that process. Historical receipts remain tied to the original
workflow and instance.

Inspect an existing session and its captured public output without launching a provider. These examples use `agentpane` on PATH; otherwise substitute the full path to your packaged executable:

```sh
agentpane capability --data-dir "$PWD/.local/my-agentpane" inspect --session <SESSION_ID>
agentpane capability --data-dir "$PWD/.local/my-agentpane" transcript --session <SESSION_ID> --raw
```

AgentPane retains local failure details for diagnosis. The sanitized export retains safe setup-operation correlations, profile and source hashes, stages, normalized failure categories, and recovery state; it omits unrestricted failure text and local paths. Neither stores credentials or hidden reasoning. A copied installation or another project's success cannot silently satisfy a failed local preflight.

## Interrupted setup and workspace recovery

If an earlier file installation was interrupted, open **Project settings →
Repository**. Review the files before choosing **Resume previously
approved file changes**. The service checks the original authorization and
each file before continuing. Unexpected changes block recovery.

In **Project settings → Workspaces**, an uncertain reservation holds the workspace, repository claim, attempt
and task together for recovery. A failed first repository inspection or identity
check after reservation records that complete tuple immediately; a service
restart is not required to expose recovery. **Check workspace and retry**
checks the recorded repository, path and base revision. It can recognize the
expected existing worktree or recreate an absent reservation under the same
current authority. A mismatched path stays in recovery.

Recovery evidence identifies the failed stage: `repository_inspection` retains
the inspection error; `repository_identity` retains the expected and observed
repository identities and observed base revision. `policy_materialization` is
recorded when preparing the workspace would overwrite a workflow or guidance
file that differs from the reviewed bytes. Successful retry or cancellation
resolves the reservation record and removes its old recovery actions from the
refreshed task; a failed reservation stays in the task's history.

### Workspace setup

For a separate workspace, save a draft and open the task from **Queue**.
Under **Workspace setup**, choose **Edit starting branch and setup…**
or **Review changes…**. Leave unfinished edits, setup files and commands
empty to work from the commit alone. AgentPane reads committed instructions, setup scripts
and ignore rules from that branch. It does not switch your editor's branch
or fetch changes from a remote.

You can keep working on `main` while a task starts from `release/2`.
The task uses the latest eligible local commit on `release/2` when
AgentPane reserves the task. A new commit can qualify if it continues the
reviewed history and the reviewed inputs still match. If the branch is
missing, the history changed or an input needs approval, review the
starting point again. Once reserved, the task keeps that commit through
restarts and rework.

#### Include unfinished edits

The task starts from the commit unless you add edits. To share work
from the current checkout, select that branch and review the differences.
In **Workspace setup**, review the starting branch and choose
**Preview setup**. Under **Staged and working versions**, find the file
and choose **Preview this version**. If you changed a file after
staging it, choose one version.

- **Staged** uses the version you added to Git’s index.
- **Working file** uses the version currently on disk. This can include
  changes made after staging. A selected deletion starts the task
  without that file.

Read the diff using **Next** and **Previous**, or check the binary
details. **Cancel preview** leaves the version out. To share it with
the task, choose **Include this version**. You can include up to 64 files.
Choose **Remove selection** before switching versions. Use **Review
and save…** to check the selections, then **Save workspace setup**.
Unselected versions stay out of the task. Ignored files, links, protected
project instructions and files outside the review limits are unavailable here.
If the project has local commit hooks, start from committed files.

If the branch, a selected version or its eligibility changes, review
the starting point again. You can always use the commit alone.

AgentPane records your selections in a local input commit on the task
branch. Reviews compare the agent's work to that starting point. Your
original files and staging stay in place. Keep secrets out of the input
commit. It stays in the branch history even if the agent removes a file.
Before a PR, [review what you will share](TASKDECK_LEDGER_DELIVERY.md#publish-a-pull-request).

#### Choose private setup files and scripts

1. In **Private setup copies**, choose **Add file** or use the suggestions. Select each ignored file
   individually. **Skip copies** clears the list and keeps the script choice.
   Each task agent, including reviewers and parallel implementers, can
   read these files. Your approval also covers private copies for
   checks and approved Git hooks. Share files only with agents, scripts and hooks
   you trust.
2. Choose **Preview setup**. Check the branch, commit, changed inputs, copy
   sizes, free space and command effects. Previewing runs no command.
3. Choose **Review and save…**, then **Save workspace setup**. Saving
   returns the task to Drafts and withdraws any queued Start request and
   Full access. Review those choices separately before you start.
   If you lose the reply, refresh and inspect the saved choices.

Choose nonempty, ignored text files at the top of the project.
You can select up to eight files, each at most 64 KiB and 128 lines. Supported
names include `.env`, `.env.local`, `local.properties` and files ending in
`.local` or `.txt`. AgentPane checks the project's committed ignore rules.
It excludes private setup files from the result and withholds terminal and
check output when private files are present. Treat the workspace as private.

For private build settings, commit an executable `setup.sh` at the top
of the project. For example, place a build variant on one line in
`setup.local`. List both `setup.local` and `local.properties` in the
committed `.gitignore`. The script can read the selected input and print
the settings.

```sh
#!/bin/sh
IFS= read -r VALUE < setup.local
printf '%s\n' "app.variant=$VALUE"
```

Review the script first. Select `setup.local` and **Run ./setup.sh**.
The script runs offline and writes its standard output to the workspace’s
private `local.properties`. Leave that output file out of the copy list.
Only the supported `read` and `printf` forms, `set -eu` and `umask 077`
are available. Package managers, arguments and external tools are unavailable.

### Uncommitted setup changes

AgentPane checks the project and reviewed inputs when a task enters
the queue and again at reservation. Changed instructions, agent access,
setup scripts or package files can require a new review. Review the paths
and commit or restore the intended changes. Review a changed
starting branch on the task. Check a replacement folder
in **Project settings → Repository**.

A reservation that already failed this way is kept as recorded history. When
only a guidance file differs, restoring it to the committed version lets
**Check workspace and retry** succeed. Changed workflow files
cannot be fixed by retrying, because the recorded commit cannot change: choose
**Check workspace and cancel reservation**, commit the changes, relink, and create the
task again.

**Check workspace and cancel reservation** checks ownership, abandons the reservation,
releases its exact claim and cancels the attempt/task without deleting worktree
contents. Any surviving path is reported for separate cleanup. Startup cannot
reactivate a cancelled attempt's workspace claim. Generic Cancel is not a
substitute for this reservation-specific recovery action.

When a changed executable or frozen launch setting prevents an exact
resume, reopen the task to check which fresh starts are eligible. The
Final Verifier always needs a new invocation.

### After a provider CLI upgrade on macOS

1. In **AI tools → Overview**, choose **Check again** beside the provider
   and verify CLI sign-in. If a feature stays unavailable, check for signed
   updates and inspect the provider again, or use a listed version.
2. In **Project settings → Setup**, recheck the affected agent or team.
   On a draft, choose **Queue task…** to review any remaining costs. A previous
   project result cannot grant new task-specific or original-folder access.
3. For Single agent, preparing a replacement uses no credits. Approve a
   new test separately. Only the latest matching result can activate the
   replacement. A successful recheck leaves the previous activation in
   place until you enable the replacement. A confirmed mismatch or a
   withdrawal can still stop work.

Keep the previous installation and its helpers in place for active work.
When a task records an exact installation, AgentPane can
reuse it on resume even if the default CLI now points elsewhere. Missing,
changed or withdrawn files can prevent an exact resume. AgentPane never
downloads or copies an older CLI. Review **Watch → Sessions**
or open a task’s **Decisions** for an exact resume, a fresh session or an eligible replacement
at a safe boundary. The service can reject a changed identity. A failed
runtime probe needs a new verification. Finish existing Single agent runs
before replacing their activation when possible. A run bound to a superseded
activation needs a new task.

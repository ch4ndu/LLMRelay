# Project setup

[Back to README](../README.md)

In the Mac app, choose **Add project…** in the sidebar.
Choose an existing Git repository with **Choose folder…** or paste its
absolute path. The folder picker supplies the project name if it is blank.
Review the name, path, branch and commit, then confirm **Add project**.
Automatic start is off. Separate copies begin at the registered commit.
Local edits stay in the original folder. If the branch moves to a new
commit during confirmation, review the folder again.

The service checks the physical repository identity and current revision.
Relinking requires the same physical repository and no active attempt.
Revalidate the current path after committing changes to use that commit for
new tasks.

Choose **Use for future tickets** to make the selected workflow the default.
Leaving it off preserves the sidebar’s **New ticket** default. You can start a
ticket with a specific verified writer from **Providers → Writer profiles**. For TRIP, open the gear beside the project. Follow the steps to
choose the Manager, review the team and verify the roles. **Finish later**
keeps local edits. Reopen setup for the same project to resume.
Sign in through each provider’s normal CLI.

Preparing a workspace leaves the Manager paused. Cancelling the launch
confirmation leaves that preparation in place. **Cancel preparation…** ends
an unused preparation after the service confirms that no launch has claimed
it. A previous team becomes ready again only if the service can verify the
saved configuration and current project. If the app asks for review, reopen
project setup and check the roles. For a session already started, use the
session controls to inspect or stop it.
The dashboard offers the same service setup through **Add project** and
**Validate and relink**.

Repositories containing Git submodules are not supported. LLMRelay refuses them
because its reviewed snapshots cannot yet represent a submodule's revision and
uncommitted contents. Use a repository without submodules; do not remove submodule
files merely to bypass this check. Adding a submodule during a task also prevents
snapshot verification and acceptance.

## Choose your setup path

LLMRelay supports two workflows. **Single agent** uses one coding agent and your
review. **TRIP** adds planning and separate review roles. You can use Codex or
Claude; you do not need subscriptions to both.

- For **Single agent**, go to [Single agent setup](#single-agent-setup). You do
  not need TRIP installation, discovery or six role profiles.
- For **TRIP**, follow the stages below. A project can support both workflows.

A profile is a saved provider, model and set of instructions. A setup check runs
a small trial to confirm that the selected profile works in the required way.
Checks can use your provider allowance. Saving settings alone does not run them.

The optional [background service and menu companion](OPERATIONS.md#background-service-and-menu-bar)
do not replace project setup or native provider trust. Background hosts use the
account's installed provider CLIs and a fixed PATH rather than a terminal's shell
startup environment. Complete the same exact profile checks and answer native
folder/hook prompts through the provider's normal controls.

## TRIP setup

Choose **Projects**, open the project and choose TRIP. LLMRelay uses the
workflow included with this release. No local skill installation is required.

| Stage | What to do |
| --- | --- |
| Discover | Check the folder and current commit. Choose a manager. Preparing discovery leaves it paused until you start it. |
| Project settings | Read the existing guidance, then review suggested files, documentation policy and check commands. |
| Agents | Choose profiles for the five other roles. Check the installed CLIs before starting paid work. |
| Review | Save the team and review which live checks are needed. Confirm only when ready to use provider allowance. |
| Activate | Wait for all six roles to pass and the sessions to stop. Activate the saved team in LLMRelay, then verify ordinary task permissions. |

Unsaved edits are retained in this browser for the same project and setup revision, including when you open session output and return or reload the same dashboard address. Saving the proposal or cancelling a correction clears its saved draft; a different setup revision does not inherit stale edits. This browser copy is not a server-side approval.

Stage navigation does not approve anything or mark a check complete. The current server state determines the initial stage and available actions. Corrected configurations and interrupted setup retain their specific recovery and approval steps. Setup and runtime-admission cards rehydrate their cmux notices and controls from the current durable `cmux_surface` projection whenever the dashboard refreshes or reloads. A newer requested control revision is shown as pending before any historical actual-control value, so it never grants newly rendered local input authority. **View output** creates or focuses the selected live session's exact mode-neutral cmux surface in view-only mode; ended sessions show recorded output. **Take keyboard control** sends an explicit revision-bound acquire request to that same authenticated surface. Neither action starts another provider, resumes the setup workflow, or resumes a native conversation.

After activation, **Setup verification history** retains setup evidence. It is separate from ordinary runtime permission. **Selected runtime verification** names the roles covered by the selected verification group; its proof count is not an overall project readiness count. A one-role correction does not erase proofs for other roles. Task **Agent settings** shows the current requested role configuration and its exact runtime evidence.

Probe launch and resume controls explain when an active reader or Implementer in the same attempt must stop first. Sessions in another attempt do not create this UI hold. The service still checks authority and process state at dispatch. **View recorded output** on a stopped session reads retained output and never restarts it; a historical cmux failure cannot replace that output after refresh.

If saving is unavailable, read the displayed prerequisite. In particular, selecting a manager is not enough: its discovery invocation must finish and record its result before the proposal can be saved.

### Choose an exact model

Model fields retain manual entry and offer **Refresh local suggestions**. For Codex, this reads the installed CLI's local model metadata; it does not contact a provider or start an agent. Select the exact model ID from a suggestion explicitly. A display name or short alias is not necessarily an accepted CLI model ID. The picker reports unavailable or stale metadata and leaves your entered value intact.

Claude uses existing exact profiles and manual entry when no trusted local catalog is available. Suggestions do not prove account access or replace the required capability checks. Changing the provider, model, or reasoning effort remains an explicit configuration change; refreshing suggestions does not alter a running or frozen profile.

### Stop or correct the discovery manager

Before saving a setup proposal, the Discover stage shows the discovery manager's current, requested, and effective profile, together with its next available action.

1. If the manager is still live, choose **Stop discovery manager**. The service blocks further launches and retires the old manager's authority before requesting an interrupt. It stops only that manager; an interrupt request is not proof that the process has exited.
2. Wait for positive quiescence. Until the process is confirmed stopped, Change and resume remain unavailable with a reason. If the manager already exited after an invalid-model error, this step may already be satisfied.
3. Enter the corrected provider, exact model, and reasoning effort, then choose **Change discovery manager**. This creates a fresh discovery revision while retaining the old setup and session history. It does not resume the old conversation with a different model.
4. Choose **Launch manager discovery** explicitly. Changing the profile alone does not spend another agent session or start discovery.

If interrupt delivery fails, the dashboard shows the recorded error and **Retry Stop discovery manager**. Retrying is an explicit new request and is allowed only while the exact recorded manager process identity still matches. A changed identity requires reconciliation; the service does not retry or replace the manager automatically.

A stale-version rejection preserves the edited fields so you can review the latest setup state and try again. Once a proposal has been saved, use the existing configuration-correction and review steps; discovery-manager replacement does not bypass those later approvals. Ordinary task-manager controls are described in [Workflows](WORKFLOWS.md).

After **Stop discovery manager** has positively confirmed exit, **Restart discovery manager** can prepare a fresh discovery revision with the same agent settings. The stopped session stays in history and its authority remains revoked. Preparing the restart does not launch an agent; choose **Launch manager discovery** separately. This also recovers an initial session that finished before newly trusted hooks could record its native identity.

Keep the LLMRelay executable and its data directory outside the repository being initialized. Setup isolates its empty fixture from the target repository and its Git common directory; a development executable built inside that same target cannot also remain accessible to the isolated agent. If this layout is detected, setup explains which location needs to move before launching a probe. Other repositories can still be initialized from a development build when their paths do not overlap.

1. Review the detected standalone version and the bundled version. Existing
   standalone files remain in place. Review any suggested role choices before
   using them. The app checks models and permissions independently.

2. Review the discovery manager’s suggested guidance and check commands. **Apply suggestions to draft** copies those policy fields into the editable form; it does not save or approve them. Choose the project test policy and each delegated profile explicitly. Existing draft edits change only when you apply a suggestion or edit the fields yourself. Unsupported adapters remain visible with their reason; the app does not silently substitute another model or provider.
3. Review and authorize the required live profile probes. Setup shows the exact profiles and expected fresh-session cost before spending CLI allowance. Discovery and probes run in a private empty fixture with narrowly scoped authority; they do not grant ordinary task execution in the target repository.
4. Check the saved roles and guidance. A changed project or proposal needs
   another review. LLMRelay never edits or creates `AGENTS.md` in this flow.
5. Choose **Activate team in LLMRelay**. Activation records settings and
   check results in LLMRelay’s database. It leaves the checkout and Git
   exclusions unchanged.

6. Prepare the missing ordinary runtime capability checks from Project Setup or Role Settings. Review their exact profiles, scope, and fresh-call count, explicitly authorize them, and launch the selected checks. They run in app-owned empty worktrees. Observe their output and any trust or permission requests in Workspace, then explicitly publish valid evidence. Setup probe receipts cannot substitute for these checks because the effective security policies differ. Tasks remain pending until their required current profiles have valid runtime evidence.

Retained runtime checks first exit after observing their bounded commands, then resume once to report from the same native conversation. The fresh final-verifier check does not resume. If a reporting invocation exits without an accepted report, the check becomes failed once the service confirms that its processes have exited. Use **Prepare corrected runtime verification** after addressing the failure; this creates an explicitly authorized fresh scope. It does not replay the old observations or turn the failed check into a pass. Accepted evidence still requires a separate publication action.

On a Mac using the global standalone skill, keep the global installation in
`~/.codex/skills/trip-explorer-workflow`. The global runner may still read
project preferences in `.agents/trip-explorer/config.json`. That file alone
does not indicate a local installation. LLMRelay can also work on a machine
with no standalone TRIP installation.

Install and sign in to each provider through its normal CLI before use. New projects start with their queue paused. LLMRelay sets `DISABLE_AUTOUPDATER=1` and `DISABLE_UPDATES=1` in each managed Claude child and its app-owned settings, including Claude version discovery: the first suppresses background updates and the second also blocks manual update/install paths in that process. This is process-scoped; user/global Claude sessions and manual CLI maintenance remain unchanged. See Claude Code’s [disable-auto-updates setup](https://code.claude.com/docs/en/setup#disable-auto-updates) and [environment-variable reference](https://code.claude.com/docs/en/env-vars). Adding a repository does not grant native provider trust: when a launched CLI asks about the folder or new or changed hooks, one operator chooses **Take keyboard control** in that exact project session, verifies the displayed folder/worktree, manually trusts only the intended scope, and reviews the generated hooks when the native prompt provides them. Answer in the same persistent cmux surface, then press **Ctrl-]** to detach and release control. Trust decisions belong to that CLI; a different worktree or changed hooks may require another prompt. LLMRelay does not automatically accept trust or retry setup for newly added projects. Completing manual setup does not establish runtime qualification. For Claude 2.1.325 qualification, the manager records a project-local ignored operator checklist correlating independent review of the exact inline hook definitions and runner, native folder/settings-source/trust evidence, and authenticated writer hook delivery for the same exact version, settings and launch; folder trust alone does not qualify that version.

See [provider compatibility and permissions](SECURITY.md) for supported Codex accounts, exact CLI versions, and policy restrictions.

Provider profiles remain `Unverified` until matching local preflight succeeds. An imported upstream preflight document is validated as installation data, but cannot by itself prove the local executable and application sandbox behavior. Changing a profile creates a pending configuration revision and requires matching evidence before that profile can run. Failed or declined probes preserve the setup draft and do not activate the project.

Standalone checks cannot qualify a provider for LLMRelay. The app binds a team
to the bundled workflow, source and transport rules. When those change, open
**Projects**, review the team and run the required checks again. A project
using an older app release can keep its history. A local skill upgrade alone
never updates the app. Choose individual regular files as guidance, outside
standalone skill directories.

Project activation can proceed with older attempts only after their processes
are positively quiescent and pending review, recovery, permission, control and
provider-failure holds are settled. Those attempts then require explicit migration.
Migration is limited to quiescent attempts with a recorded reviewed plan and no
prior final-repair authority. Attempts without a reviewed plan or with prior
final-repair authority remain history; start a fresh task under the current
workflow for that work. Project activation does not itself migrate an attempt.

An eligible migration returns the attempt to planning, clears prior approval and
candidate authority, and preserves history, spent review budgets, source edits
and verified guidance authorizations. Workflow files may be replaced only when
their prior bytes and the target bytes match the authorized migration. Unexpected
changes block replacement. If migration is interrupted, startup holds it for
explicit recovery. The migration action retains the original reviewed-plan and
configuration binding; recovery does not restore old plan approval or start an
agent automatically.

An activated setup keeps showing its recorded results. When a selected profile's settings changed after verification, its last verification failed, or newer agent evidence replaced it, the setup page says **Setup activated** and names each profile that must be verified again, instead of reporting an unknown agent version. A version is reported as unsupported only when an agent actually reported that version, or when this LLMRelay release has no support for that provider at all.

During supported Implementer sessions, the Workspace **Approvals** list handles native action requests the CLI actually emits with **Approve once**, **Always approve matching actions**, and **Deny**. Codex honors approvals already granted through its native policy, so a natively allowed or sandbox-allowed action may run without a new inbox item. LLMRelay does not enumerate, create, edit, or revoke native Codex approvals; dashboard **Revoke** affects only LLMRelay-owned reusable rules. Workflow approvals, review-budget changes, role switching, and final acceptance remain separate decisions you make in the dashboard. Trusting a folder does not grant those actions to an agent.

A reviewed configuration correction can add verification checks while the project's sole unfinished attempt is held at Checks with no required selection. This requires an isolated worktree, an approved code review for the frozen candidate, and confirmed session quiescence. Existing commands, their contracts, and the role configuration must stay intact. After installation, verify the current runtime profiles and choose **Return to planning** on the held task. The linked attempt selects from the updated catalog and needs its own plan approval.

## Providers: local inspection

On macOS, choose **Providers → Overview → Compare CLI versions**.
This shows the CLI each service lookup found and the exact versions supported
by the running release for TRIP and Single agent. No model ID or paid call
is needed. A version can support only one workflow or require an isolated
worktree. A missing CLI or an unsupported version is separate from sign-in.
Use the provider's own CLI to sign in. Check quota separately and respond
to folder trust requests in the provider session.

If your CLI just updated, open **Providers** and choose **Check for compatibility
updates**. This free check reads a signed file from GitHub. To work offline,
download [compatibility.signed.json](https://github.com/ch4ndu/LLMRelay-Compatibility/releases/latest/download/compatibility.signed.json)
and choose **Import signed update…**. Each service keeps its own copy.
Offline copies can miss withdrawals. Automatic checks are optional.

Check the installed version again. If your feature is available, verify the
changed configuration in the project before starting a new session. If it
is still unavailable, use a listed CLI build or wait for a reviewed update.
You can keep using other providers. No update starts a paid check.

Open **Providers**, select local catalog entries, and choose **Inspect providers**.
This reads installation, version, authentication and local catalog facts. It
starts no provider conversation and does not establish model availability,
project permissions or coding capability. New app-wide coding-check starts are
unavailable; authorize and verify coding access in the selected project task.

Local inspection shows TRIP version compatibility separately from Single
agent writing. A supported TRIP version still needs project verification
for each selected role. For Claude Code 2.1.346, 2.1.347 and 2.1.351, LLMRelay checks the CLI's
sign-in status as the user running the service. It keeps only the sign-in
outcome from this check. If the check fails, run `claude auth status` in
Terminal and sign in through Claude Code if needed.

For Google Antigravity, choose **Check AGY status**. On macOS, LLMRelay
can check the CLI sign-in for AGY 1.5.20, 1.5.25, 1.5.30, 1.5.31, 1.5.32 and
1.6.0. It asks the CLI to list sessions for an empty folder. If sign-in is
required, open `agy` in a terminal under the same Mac account, sign in there
and check again. An inconclusive check leaves the sign-in state unknown.
Other versions and platforms show only the installation result.

For AGY 1.5.25, 1.5.30, 1.5.31, 1.5.32 and 1.6.0, choose an isolated
worktree and `gemini-4-neon-high` at high effort. Main checkout is unavailable.
For Single agent, verify and activate the writer profile. For TRIP, verify
each selected role in the project and publish its runtime check. All six
roles are supported. Repeat verification if the CLI version changes.
On 1.6.0 each managed session uses its own embedded language server.

Folder trust belongs to AGY. In a managed session, check that the prompt
shows the current instance's `run/agy/<session ID>` folder. The repository
worktree is separate. Review trust in the attached terminal. AGY can ask
again on resume because the managed process cannot save global trust
settings. If the session has exited, use LLMRelay's recovery controls.
Resuming AGY directly cannot reconnect an expired role credential.
**Check AGY status** only inspects the account from an empty folder.

On the Sessions screen, **Check AGY session status** inspects the displayed
invocation. It shows when the tool list is waiting, when the keyboard can
be returned, and when the native hook received the task release. If AGY
reports that a turn ended with an error while the session is still open,
choose **View output** to read the CLI's message. Automatic guidance waits
after a turn error. Check the actual effects before resuming. On 1.5.30, 1.5.31, 1.5.32 and 1.6.0,
**Providers → Check AGY status** also requests `agy usage --json` after
successful sign-in and shows available Gemini quota windows and local reset
times. Quota is a snapshot. If the usage check fails, retry or check usage in
AGY. Only an explicit zero means a window is exhausted.

AGY normally saves trusted folder paths in `trustedWorkspaces` in
`~/.gemini/antigravity-cli/settings.json`. Managed roles have read-only
access to that file because it also contains your global tool permissions.
If AGY reports `Failed to save settings` after you trust the folder, your
choice applies to the running process. AGY can ask again when the same
role resumes. A different role session has its own folder.

For an interactive role, use the managed terminal when LLMRelay reports that it is waiting for the role tools.

1. If a welcome card says `esc to dismiss`, press Esc once. When you see
   `? for shortcuts`, you are at the command prompt.
2. Type `/mcp` and press Enter. Wait until the LLMRelay server is connected
   and lists the role's tools.
3. Press Esc to close the panel. Choose **Release keyboard control** or hold
   Control and press the right bracket key (`]`) in the controlling attachment.

A resumed session may need these steps again. Closing the window leaves the
role tools waiting. Ctrl-C goes directly to AGY and can close the session
before the role receives its task.

If the shortcut has no effect, leave the role terminal open. After the tools
appear, run `llmrelay capability return-keyboard --session <id>` from a second
terminal. For a separate service instance, put `--data-dir <directory>`
immediately after `capability`. This transfers the current session's input
lease and returns control. The original terminal can keep showing its output.

During qualification, `llmrelay capability inspect --session <id>` shows
`agy_startup`. While it says `waiting_for_role_tools`, attach to the terminal
to see AGY's own trust or setup prompt. `return_keyboard` means the role tools
are listed. After handback, `waiting_for_native_turn` means the task is still
held until AGY confirms the reserved conversation. `task_released` means
LLMRelay released the task to AGY's hook. `conversation_mismatch` means AGY
opened an unexpected conversation or workspace and LLMRelay stopped the turn.
If the helper disconnects, open `/mcp`
again and return the keyboard after it lists the tools.
An `exited_before_task_release` session has ended before the host recorded
releasing its first task. Start a fresh qualification run if this occurs.

Historical batches remain visible with refresh and cancellation controls.
**Check or close the earlier request** reconciles a saved uncertain request by
its original identity without contacting a model. An uncertain response retains
that identity. Refreshing a page never retries a model call or changes a profile.

## Choose a task checkout

In a new task's Workflow section, choose **Main checkout** or **Isolated worktree**.
Main tasks are saved as drafts. Existing tasks without a saved mode remain
Isolated worktree; editing role profiles does not change their mode. For an
eligible queued task, use **Save workspace mode only** to change placement
without discarding edits to its other fields.

In Task Overview, review the canonical checkout path and the displayed access
scope, select the authorization checkbox, then choose **Queue task**. Main
permission covers writing the selected checkout for this task, subject to the
protected app-data, credential and Git metadata boundaries. The checkbox is
bound to the displayed scope and task version; refresh or changed scope may
require reviewing it again. A ready task without an attempt can return to draft
to renew admission after a scope change.

**Prepare task** captures a baseline without replacing existing Main files.
Choose **Verify Main checkout access** for the selected Single-agent profile or
the explicitly selected TRIP role. A task pinned to an older profile revision
keeps that exact revision even after the project profile changes. Pending native
evidence is not a pass: reviewed observations must be published through the
existing capability proof route before ordinary execution is admitted. Consent,
a completed conversation and worktree evidence cannot replace Main evidence.

Unchanged continuations and rework retain the task's scoped authorization.
Changed roots, effective permissions or provider identities require current
admission and matching proof. Only one app-managed writer may own a physical
repository at a time; external editors are not locked. Cancel and rework leave
Main files intact. Results compare against the starting snapshot so existing
edits are not attributed to the task; ignored files are outside snapshot
coverage. Accepting a result does not commit or merge it, and changed live files
can make an earlier result stale.

## Single agent setup

A project does not need a TRIP installation to run [Single agent](WORKFLOWS.md#single-agent-workflow)
tasks. In **Projects**, each project offers **Default workflow for new tasks**
(TRIP or a Single agent preset). Saving it affects only tasks created later; existing
tasks, recipes and schedules keep their workflow. Projects without a saved
choice default to TRIP.

In the Mac app, open **Providers → Writer profiles**. Choose **Create
configuration**, then **Browse committed guides…** to preview instructions
from the project root and subfolders. Add the guides you want the writer to
read. Edit the documentation policy and add any optional checks. Saving a
check runs nothing.

Choose **Add writer profile**, then **Check writer locally**. The free check
reports installation and compatibility separately from sign-in. **Prepare
verification** pairs a writer with a configuration. **Review and queue test…**
explains the cost. If Automatic start is off, choose **Open test in Decisions**
and **Prepare this test only**. Other tickets stay queued. **Continue** is
a separate decision that can use quota. After a successful test, choose
**Activate writer…**, then **New Single agent ticket**.

In the dashboard, under **Single agent profiles and configuration**

- **Execution configuration** lists guidance files, testing coverage, a
  documentation policy and optional checks. Guidance files are read from the
  project's registered commit when you save; uncommitted edits are not
  included. Each save creates a new immutable revision.
- **Agent profiles** name a provider, exact model, effort and instructions for
  the workspace writer. Historical repository-reader/reviewer profiles remain
  identifiable, but cannot acquire a new admission or start retired presets.
  Saved instructions are not shown again; changing the provider, model, effort,
  instructions or purpose creates a new revision that needs its own admission, while a
  rename does not.
- **Prepare admission** records exactly which profile revision would be admitted
  with the newest configuration; it starts nothing. **Probe this profile…**
  queues one disposable probe task that makes a paid model call, after a second
  confirmation. It is offered only when LLMRelay reports that a probe can start;
  otherwise the service's reason is shown. **Activate admission** appears only
  after that probe recorded its evidence.

The Single agent writer contracts are qualified for Codex CLI 0.162.1 and
Claude Code 2.1.289. Claude Code [2.1.325](provider-qualification-20261011.md#claude-21325-single-agent-writer)
and [2.1.346](provider-qualification-20261011.md#claude-21346-single-agent-writer)
also support the writer with `claude-opus-5-5` at `high` effort in an isolated
worktree. Neither version supports Main checkout or six-role TRIP.
Before asking you to confirm a paid writer probe, the native app checks the
installed CLI version and the selected model and effort with the local service.
This check uses no model calls. If the profile is incompatible, edit it and
check **Providers → Overview** again. If the service cannot report profile compatibility,
update the service first. Sign-in is reported separately.
The Mac app checks AGY sign-in again before a paid AGY probe. It also
checks version compatibility before requesting Main checkout verification.

For Claude Code 2.1.347 or 2.1.351 on macOS, select `claude-opus-5-5` at `high`
effort in an isolated worktree. The Mac app checks the selected Claude profile
and CLI sign-in before asking you to launch or resume a paid TRIP check in
Projects, Sessions or Tickets. If sign-in expires during a run, sign in with
Claude Code, confirm the check in **Providers → Overview** succeeds and check **Sessions**
for a provider hold. Release the hold only after the failed process exits.
A changed CLI version needs fresh checks. For Single agent writing on
[2.1.347](provider-qualification-20261011.md#claude-21347-single-agent-writer)
or [2.1.351](provider-qualification-20261011.md#claude-21351-single-agent-writer),
verify and activate the writer profile separately. Claude may ask you to
trust the entire repository. Check both folder names before you agree.

For Codex CLI [0.177.4](provider-qualification-20261011.md#codex-01774-supervised-trip)
or [0.178.0](provider-qualification-20261011.md#codex-01780-supervised-trip),
sign in through the normal Codex CLI. Use **gpt-6.3-astra** at **high**
effort in an isolated worktree on macOS. Check **Providers → Overview** first.

- For **Single agent**, probe and activate the writer profile.
- For **TRIP**, complete Manager discovery and verify each project role.
  After installation, run and publish the runtime checks. Resume the first
  five roles for recall. Final Verifier runs on a fresh thread.

Both workflows use a view-only terminal. Review one-time command requests
in **Sessions**. Main checkout and interactive Codex TRIP sessions remain
unavailable for both versions. After a CLI change, verify the new version
before running the affected roles.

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
of compatibility validation, not permission for a model call. Conversation
admission and its own cleanup remain separate.

## Existing workflow files

Project inspection reports standalone files as information. A newer, older,
customized or incomplete installation needs no replacement. Only the project
guidance you review is carried into an isolated task. LLMRelay keeps the
workflow, role settings and evidence separate from the repository.

For an old, unfinished setup, review the status before starting over. An old
file installation that already began can require explicit recovery. LLMRelay
checks the original authorization and file identities before replaying writes.
It refuses to write a workflow prepared by a different bundle or to replace
a newer standalone release. Preserve the original files if recovery is blocked.

## Capability checks and setup recovery

Normal onboarding uses project setup's explicitly approved profile probes. Each probe is bound to its setup operation, selected profile, fixture, generation, executable, and sandbox policy. It runs in the app-owned empty fixture and cannot activate ordinary task authority in an uninitialized project. Setup discovery and the subsequently selected-profile probe attempt have separate immutable configurations. Live calls use the installed CLI accounts and their normal allowance; a failed probe remains unverified and is not silently retried.

Retained setup discovery and profile probes use exactly two turns. After the first turn reaches a strict native `Stop` boundary, the service verifies the exact managed session and process inventory before marking it idle. It then stops that completed first invocation without creating a replacement-manager control or spending the retained resume. The session must exit with verified process-group quiescence before **Resume the stopped session** becomes available; you start that second and final turn explicitly. The service-owned stop receipt authorizes a new invocation credential only for that one exact resume. At the bounded stop deadline, an attached child is reconciled first and an unattached generation is checked against fresh operating-system PID, start, process-group, and boot evidence. A verified exit wins the race; a proven-live or unverifiable generation enters explicit recovery without another signal. **Stop discovery manager** remains the separate replacement action and does not stand in for this service-owned first-turn completion.

On a first Codex launch, open the session output to review the native folder and hook trust prompts. Trust applies to the displayed fixture and configured hooks; it does not approve arbitrary agent commands. If the initial session-start hook ran before hook trust was established, LLMRelay cannot safely identify that conversation for resume. Stop that session, wait for it to exit, then explicitly choose **Launch exact-profile retry** after reviewing the hooks. This starts another CLI session and uses its normal allowance; LLMRelay retains the first session's history and does not manufacture a session identity or retry automatically.

If a setup or runtime probe reports unresolved process ownership, its project setup view provides **Verify quiescence and reconcile**. Enter a short recovery note and let the service check the recorded operating-system process identities. The note cannot override a live or unknown process. Successful reconciliation refreshes the view and leaves the old credential revoked; a separate eligible resume receives a new credential bound to that exact invocation and its current setup or runtime authority. Use **Resume the stopped session** for setup or **Resume the verification** for runtime verification. A stale profile, consumed permission, superseded admission, or fresh-only final verifier cannot be resumed through recovery.

After activation, ordinary runtime checks establish evidence for the policy used by task roles. Preparing the scope or editing a setting launches no agent. Human authorization, launching a check, and publishing its evidence are separate actions. Publication is bound to the exact current profile, configuration, adapter, native session, and observed policy. Only selected installed providers are required. A changed executable or proof may require fresh evidence and explicit task-profile reactivation; historical evidence stays available for diagnosis.

When more than one runtime verification group exists, use **Runtime verification group** to return to earlier authorized checks. A correction for one role does not hide the remaining roles in an earlier group or authorize another launch.

New ordinary runtime preparations use `functional-v2` for Codex, Claude and AGY.
Select one provider for all six roles in Role Settings, or keep a mixed
configuration. Each exact role/model/effort selection must qualify separately;
there is no automatic switch to another provider. A live cmux diagnostic socket
is not required for these new checks. Earlier groups retain their frozen
contract and appear as legacy diagnostics or mixed/unknown history.

Ready admission requires current ordinary proof for all six effective roles. If evidence is missing or stale, creating or updating a Ready task preserves the requested work as a pending backlog task. Legacy diagnostic reports include structured observations for every prescribed command. Functional-v2 uses typed challenge and continuity reports with command evidence correlated by the service. Publication validates the evidence for the frozen contract and rechecks the approved scope against current settings and configuration. A stale report remains historical evidence and cannot grant current authority.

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

Role Settings shows support for the exact project or task scope. Evidence for the same model in another scope does not make the selected role usable. Correcting an inherited project-default role prepares project-scoped evidence; a task override keeps its exact task and settings revision. Explicit task-profile activation remains separate from proof publication. Publishing fresh evidence after invalidation restores only the newly verified scope.

Ordinary runtime verification identifies configured controls using the service-recorded frozen launch-policy identity, checked against the reporting session and again against current policy before publication. This identifies configuration; it is not OS enforcement attestation. Legacy native denial outcomes remain separate historical observations; new functional results establish permitted operations and session continuity. An agent-supplied sandbox description is optional supplementary information and cannot replace the policy identity or probe checks; supplied malformed descriptions are rejected. Setup preflight uses its separate, unchanged reporting contract.

Retained runtime probes resume with a service-generated recall instruction that does not repeat the original nonce. Their first action must report remembered observations before reading files, role context, or external history. This rule takes precedence over generic provider context instructions, and the service refuses runtime context disclosure for the current resumed invocation. An observed failure or `missing_context` leaves admission unsupported; neither can publish proof. Final-verifier probes use a fresh invocation and cannot resume.

The first retained invocation must finish its exact probes without reporting. An observed premature report makes that check fail instead of offering a recall. Probe commands cannot add shell wrappers, status echoes, or other tokens. Report acceptance and publication compare the prescribed attempts with the scoped hook records, including command counts, recognized shell tools, and the exact service executable for role commands. A fresh final invocation must have exactly one report attempt. A permanent mismatch prevents publication and preserves the report history for diagnosis. Hook payloads remain untrusted: matching them is a consistency requirement, not independent proof of execution or sandbox behavior, and it does not replace the other capability or human-approval gates.

After a completed failed check, choose **Prepare corrected runtime verification**. This creates a new pending scope with its own challenge and cost approval. The failed session and consumed permission remain history; the app does not reset them or automatically retry a paid call.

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

The older `capability` CLI remains an advanced diagnostic surface. Use the runtime verification controls to launch or resume an ordinary runtime probe; generic setup dispatch and diagnostic capability resume are not alternate routes for those sessions. Historical L01–L10 receipts belong to their original workflow and instance and cannot be reused as proof for the new TRIP contract. Inspect current command help before a bounded diagnostic; neither a diagnostic report nor provider terminal prose can grant human installation, implementation, or acceptance authority.

Inspect an existing session and its captured public output without launching a provider. These examples use `llmrelay` on PATH; otherwise substitute the full path to your packaged executable:

```sh
llmrelay capability --data-dir "$PWD/.local/my-agenticjira" inspect --session <SESSION_ID>
llmrelay capability --data-dir "$PWD/.local/my-agenticjira" transcript --session <SESSION_ID> --raw
```

The dashboard retains local failure details for diagnosis. The sanitized export retains safe setup-operation correlations, profile and source hashes, stages, normalized failure categories, and recovery state; it omits unrestricted failure text and local paths. Neither stores credentials or hidden reasoning. A copied installation or another project's success cannot silently satisfy a failed local preflight.

## Interrupted setup and workspace recovery

If the service stops while applying an approved installation, startup records
**recovery required** without modifying project files. **Recover the authorized
apply journal** verifies the approved preimages and already-applied bytes before
continuing remaining journal entries. Changed destination content remains a
conflict; recovery does not silently overwrite it.

An uncertain worktree reservation holds the workspace, repository claim, attempt
and task together for recovery. A failed first repository inspection or identity
check after reservation records that complete tuple immediately; a service
restart is not required to expose recovery. **Inspect and retry workspace reservation**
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

### Uncommitted setup changes

An isolated task starts from the project's registered commit. New app-managed
teams add only the project guidance you chose. Old file-based activations may
also have workflow files to check. A change in the working folder can conflict
with the copy in Git. LLMRelay checks before **Queue task**, when a task is
created as Ready, and again when it is picked up. It names the affected files
and leaves them alone. Review and commit or restore the intended changes,
then choose **Validate and relink** in Project settings. The same check reports
a project folder that has moved past the registered commit.

A reservation that already failed this way is kept as recorded history. When
only a guidance file differs, restoring it to the committed version lets
**Inspect and retry workspace reservation** succeed. Changed workflow files
cannot be fixed by retrying, because the recorded commit cannot change: choose
**Verify and cancel reservation**, commit the changes, relink, and create the
task again.

**Verify and cancel reservation** checks ownership, abandons the reservation,
releases its exact claim and cancels the attempt/task without deleting worktree
contents. Any surviving path is reported for separate cleanup. Startup cannot
reactivate a cancelled attempt's workspace claim. Generic Cancel is not a
substitute for this reservation-specific recovery action.

If **Resume the stopped session** is rejected because the executable or another
frozen runtime binding changed, the refreshed setup card explains the rejection.
**Start a fresh setup session** appears only while the same selected
profile, current setup permit and remaining authority allow it. Changed profile
or setup authority requires its own replacement/verification flow. Runtime
probes instead use **Prepare a new verification**; final-verifier
invocations remain fresh-only.

### After a provider CLI upgrade on macOS

1. Compare versions in Providers. If the installed version is unsupported,
   use a supported CLI or a release of LLMRelay that supports it. Refresh the
   inspection after changing the service environment.
2. For project defaults, open **Projects → TRIP setup → Runtime verification** and
   choose **Check CLI versions and runtime proofs**. Compare the installed
   version with each role's last published version. Prepare only roles missing
   current proof. Preparation makes no model calls. Review the call count before
   approving, then run and publish each required check.
3. For a task override, open **Tickets → Workflow** and show role preparation.
   Verify the affected revision and activate it for the ticket. Main checkout
   access requires separate verification. A CLI change after preparation
   requires a new check for that role.
4. For Single agent, select the same writer and execution configuration in
   **Providers → Single agent**. Choose **Reverify writer** to prepare a
   replacement without a paid call. **Check version and probe** queues a paid
   disposable task after confirmation. Only the latest completed probe can
   activate the replacement. The previous activation remains in place until
   then. Each launch still checks the current installation and account.

Existing conversations keep their original identity. Review **Sessions** or
**Decisions** for an exact resume, a fresh session or an eligible replacement
at a safe boundary. The service can reject a changed identity. A failed
runtime probe needs a new verification. Finish existing Single agent runs
before replacing their activation when possible. A run bound to a superseded
activation needs a new task.

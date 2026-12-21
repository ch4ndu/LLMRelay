# AgentPane

Open a Git project, describe a task and review the result. AgentPane is a native macOS app with a board, a persistent queue and live agent sessions. You can use one agent for a small fix and a saved team for a larger change in the same project.

AgentPane uses Codex, Claude Code and Google Antigravity (AGY) through their command-line tools. Sign in with each tool you want to use. Model calls use your account’s allowance. The Mac app connects to a local service through private sockets. There’s no web dashboard or browser sign-in.

## Start AgentPane

1. Extract the [ZIP](docs/BUILDING.md#package-contents) or open the disk image and drag **AgentPane.app** to **Applications**. Open the app, check the data folder and choose **Set up and start**.
2. Choose **Add project** in the sidebar. Select an existing local Git repository or paste its full path. Use a repository without submodules. Keep AgentPane and its data folder outside the project.
3. Choose **Review project**. Check the name, folder, branch, starting commit and local changes, then confirm **Add project**. Importing opens the board with automatic start off and uses no model credits.
4. Choose **New task** (⌘N). If you’re viewing **All projects**, select the project first. Describe what you want to change and how you’ll know it works.

## Choose how you want to work

Choose a workflow and a workspace **on each task**. The default in **Project settings → Repository & defaults** only affects new tasks.

| Workflow | Who does the work | What you review |
| --- | --- | --- |
| **Single agent** | One agent makes the change in a separate workspace. | The result and any checks you selected. |
| **TRIP** | A Manager coordinates an Explorer, Plan Reviewer, Implementer, Code Reviewer and a fresh Final Verifier. | The plan, permission to change files, checks and final result. |

Save a team in **Team presets**, then select it on a TRIP task. Mix providers or choose the same one for all six roles. A preset saves the provider, model and effort for each role. Access checks stay with the project. AgentPane includes its own TRIP workflow. You can leave standalone skills and CLI preferences alone.

Under **Where to work**, choose where edits should appear.

- **Separate workspace** starts from the project’s registered commit. Uncommitted edits stay in your original folder. Use this for Single agent, for teams that require it, or when you want to review before applying changes.
- **Original folder** lets compatible TRIP teams change the actual project, including files with local edits. Save a backup or commit work you want to keep. Cancelling a task leaves its edits on disk.

## Create a useful first task

> **Make empty search results easier to understand**
>
> When a search has no matches, show “No results found” and the search text. Confirm that matching results still appear normally.

Choose **Save draft** to keep editing later. Choose **Add to To do** to prepare and queue the task. For a saved project draft, open **Task settings → Prepare and queue**.

### When AgentPane asks to check access

Keep AgentPane open. Once you approve the checks for a saved task, you can browse the board or write another draft. The banner shows progress. Choose **Return to task** when a decision is needed. **A check can make several paid requests even with automatic start off.**

- **Single agent** tests the selected agent on a separate copy. After a successful test, review and approve activation for this project. Choose **View agent check** from the task to inspect a waiting test.
- **TRIP** starts the Manager and collects the team’s reports after you approve the check. Keep only test commands you trust and choose **Use these checks**. When saving the team, you can choose **Also check task access automatically** if offered. This covers one extra set of checks for this task. You still review queueing.

Choose **Review permission** for a waiting request. For a provider prompt, choose **Open terminal** or **Open session** in the banner. Check the exact folder and any hooks before granting trust. A separate workspace can require its own trust decision. Choose **Return control** when finished. **Stop preparing** prevents the next step. Sessions already running can continue. See [preparation recovery](docs/PROJECT_SETUP.md#interruptions-during-preparation).

### Let one task run through review

In **New task**, select **Separate workspace** and a supported Codex or Claude writer or TRIP team. Turn on **Full access for this task**. If the project needs new agent checks, review those first. For an existing draft, choose **Review full access…**. Saving a draft or preset grants no access.

Check the folder, agents and exact commands, then choose **Authorize and queue**. This task can start even with **Automatic start** off. Project checks run directly on your Mac and can execute scripts the agent edits. Only authorize checks you trust. If you prefer to approve each step, leave full access off.

Open the card to **Pause** or **Revoke access**. For a failed check, open **Decisions**. A provider may ask about the test folder and task folder separately. Access ends at **Review**. You still decide whether to mark the task done and apply the changes. See [what the grant covers](docs/SECURITY.md#full-access-for-this-task).

To find an unfinished request, choose **Local drafts** beside the project’s queue counts. If a restart left the draft read-only, **Copy text to new draft** keeps the original and lets you review the agent and permissions again.

### Start the queue

**To do** includes drafts and queued tasks. Look for a queue number to tell which tasks are waiting to run. Turn on **Automatic start** to let eligible tasks in that project begin and use provider quota. To keep the rest waiting, use **Run just this task** when offered, prepare its workspace and choose **Continue**.

Two tasks using the original folder take turns. After you mark the first done, the next eligible task can start. To run another task alongside it, choose **Separate workspace** and enable **Allow this task to run alongside another task**. The service also checks available agent slots.

## Follow the work and review the result

Open any board card, including a task in progress. **Overview** shows the request, reports and checks. **Activity** shows what happened. **Context** shows the information attached to the task.

- **Watch** appears when sessions are live. In a supported [Manager terminal](docs/TASKDECK_MANAGER.md), choose **Take keyboard** to ask a question or redirect the current turn. Choose **Return control** so automatic steps can continue. Closing a pane leaves the agent running. If you disconnect, check the latest output before typing again.
- **Decisions** shows what needs your input. With the usual prompts in TRIP, **Approve plan** confirms the scope and **Allow file changes** authorizes edits. Read the command and folder before choosing **Allow one check**. Typing in Watch cannot grant these approvals.
- **Changes → View changes** opens a separate comparison window. Compare the edits and check results with your request. Choose **Request changes** to give feedback or **Mark done** to accept the result.
- **Reports** collects the workflow’s reports and the Markdown and HTML documents agents submit. Choose **Open in New Window** to read one beside the diff. Press **⌘F** to find text. **History → Reports** keeps [earlier copies](docs/WORKFLOWS.md#task-reports-and-documents) after the workspace is gone.

**Mark done** records your decision. AgentPane never automatically commits, merges or pushes changes. Original-folder edits are already in the project. For a separate workspace, open the completed task’s **Accepted changes**. With the original project idle, clean and still at the starting commit, choose **Apply to project** and confirm the file list. You can also use **Save copy…** or, for supported text changes, **Save patch…**. See [Apply, Undo and recovery](docs/TASKDECK_LEDGER_DELIVERY.md#applying-a-result).

## Reuse what the team learned

Search **Project ledger** for a file, agent or earlier task. Open the source, **Add correction** or **Use in new task** within the same project. The ledger draws on reports, checks, decisions and approved notes. Private provider histories and terminal recordings stay out of it.

Agents receive cited findings and may get up to three observations from accepted work when a related task has matching files. The Final Verifier starts fresh, so include every requirement in the task or approved plan. Check that earlier findings still match today’s files. See [shared project history](docs/TASKDECK_LEDGER_DELIVERY.md#shared-project-history) and [Project notes](docs/WORKFLOWS.md#project-knowledge-with-explicit-provenance).

Open a task’s **Context → Lesson delivery history** to see which hints AgentPane sent. In **Project ledger → Lessons**, compare sources, correct a finding, stop using it or draft a guide from multiple tasks. Manage automatic memory in **Projects → Repository & defaults**. [Learn how withdrawal and project guides work](docs/TASKDECK_LEDGER_DELIVERY.md#manage-project-memory).

## After updating a provider CLI

Choose **Providers → Overview → Check again** beside the provider, or choose it on a new task. AgentPane checks eligible newer versions on your Mac without using model credits. You can turn off **Check new CLI versions on this Mac** in Providers. Keep the previous installation intact while tasks still use it.

Check each feature separately. A Codex version can work for writing while **Conversations** still needs its own read-only profile. If a feature stays unavailable, try **Check for compatibility updates** and check the provider again. See [local checks and signed updates](docs/PROVIDER_COMPATIBILITY.md#check-an-installed-cli).

Sign-in, writing files and managing a team have separate checks. The table summarizes earlier **Separate workspace** checks on macOS. Each project still needs matching access checks.

| Provider | Model at high effort | Versions and limits |
| --- | --- | --- |
| Codex | `gpt-6.3-astra` | [0.177.4](docs/provider-qualification-20261011.md#codex-01774-structured-writer) and [0.178.0](docs/provider-qualification-20261011.md#codex-01780-structured-writer) support Single agent. Interactive Watch uses the 0.178.0 Manager profile. Signed update 2 covered [0.179.0](docs/provider-qualification-20261011.md#december-20-compatibility-checks) on Apple Silicon for sign-in checks, Single agent and all six TRIP roles. Update the app and service for interactive Watch and recheck the team. |
| Claude Code | `claude-opus-5-5` | [2.1.347](docs/provider-qualification-20261011.md#claude-21347-trip) and [2.1.351](docs/provider-qualification-20261011.md#claude-21351-trip) have Single agent and TRIP checks. [2.1.325](docs/provider-qualification-20261011.md#claude-21325-single-agent-writer) and [2.1.346](docs/provider-qualification-20261011.md#claude-21346-single-agent-writer) support Single agent only. For [2.1.352](docs/provider-qualification-20261011.md#december-20-compatibility-checks) on Apple Silicon, signed update 2 adds six TRIP roles to the [earlier sign-in and Single agent checks](docs/provider-qualification-20261011.md#claude-21352-single-agent-writer). Update the app and service for automatic Manager shutdown at Review. |
| Google Antigravity | `gemini-4-neon-high` | 1.5.25, 1.5.30, 1.5.31, [1.5.32 and 1.6.0](docs/provider-qualification-20261011.md#antigravity-1532-and-160-trip-verification) have Single agent and TRIP checks. Check each selected role. |

Earlier TRIP checks covered a different interaction path. [Full interactive Manager qualification for Claude and AGY](docs/NEXT_MILESTONE_PLAN.md#next-after-the-redesign) is still pending. Check the exact version and role before choosing a team. See [provider compatibility](docs/PROVIDER_COMPATIBILITY.md) and [experimental read-only conversations](docs/SECURITY.md#experimental-structured-conversations).

## Pause, restart and recover

- **Pause now** or **Cancel task** stops work on a task. Wait for confirmation. Turning off automatic start leaves running tasks and preparation requests active.
- **Close window** (⌘W) leaves the service running. **Quit AgentPane** (⌘Q) stops the selected service and waits for it to exit. **Stop service** keeps the app open.
- After restarting, open the task and choose **Resume after restart** when offered. If an action’s outcome is unclear, refresh and inspect the recorded result before trying again. See [restart and recovery](docs/OPERATIONS.md#restart-and-restore).
- If the database is incompatible, **Start fresh…** creates a separate empty instance and preserves the old folder. Use **Service details** to inspect a startup problem.

### Data and command-line tools

This beta starts with a fresh database in `~/Library/Application Support/AgentPane/Instances/Default`. It reopens workspaces created by this beta. If you tried a development build, choose [**Recovery steps → Start fresh…**](docs/OPERATIONS.md#background-service-and-menu-bar) to keep its data in the old folder. Use an empty folder for a custom location.

The ZIP includes `bin/agentpane`. The app also includes the same CLI at `AgentPane.app/Contents/Helpers/agentpane`. Add the directory containing the CLI to your PATH or use the full path.

Use `agentpane status`, `agentpane service workspace` and `agentpane diagnostics` to inspect the service. To run it in the foreground, stop the background service first and run `agentpane serve`. For a planned shutdown, use `agentpane stop --drain`. Use the same `--data-dir` for every command if you selected a custom folder.

## More help

| Guide | What you will find |
| --- | --- |
| [Project setup](docs/PROJECT_SETUP.md) | Import a repository, choose agents and recover a paused check. |
| [Tasks and workflows](docs/WORKFLOWS.md) | Change an unstarted task, follow reviews and request rework. |
| [Permissions](docs/SECURITY.md#what-you-are-allowing) | Understand file access, approvals and provider limits. |
| [Operations](docs/OPERATIONS.md) | Inspect sessions, search history, back up and recover. |
| [Building](docs/BUILDING.md) | Build, test and package AgentPane from source. |
| [Current progress and limits](docs/NEXT_MILESTONE_PLAN.md) | See what still needs verification. |
| [Architecture plan](docs/MULTI_WORKFLOW_PLAN.md) | Read the original TRIP and Single agent design. |
| [Native verification record](docs/provider-qualification-20261011.md) | Inspect provider test evidence and its limits. |
| [Milestones](docs/MILESTONES.md) | Explore longer-term plans. |
| [Third-party notices](THIRD_PARTY_NOTICES.md) | Review bundled software notices. |

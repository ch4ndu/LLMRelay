# AgentPane

[Product requirements and hands-on checks](PRD.md) describe what you should be able to do and how to spot a regression.

Open a Git project, describe a task and review the result. AgentPane is a native macOS app with a board, a persistent queue and live agent sessions. You can use one agent for a small fix and a saved team for a larger change in the same project.

AgentPane uses Codex, Claude Code and Google Antigravity (AGY) through their command-line tools. Sign in with each tool you want to use. Model calls use your account’s allowance. The Mac app connects to a local service through private sockets. There’s no web dashboard or browser sign-in.

## Before you start

Use macOS 12 or later, Git and a build for your Mac’s processor architecture.
Each local package targets the architecture on which it was built. Install and
sign in to the provider tools you intend to use.

Local packages are not notarized. Open AgentPane from Applications. If macOS
blocks an unidentified developer, first verify the source and integrity of the
build. For a trusted copy, follow [Apple’s first-open instructions](https://support.apple.com/en-us/102445)
under **Privacy & Security**. Stop if macOS reports damage or malware.

## Start AgentPane

1. Extract the [ZIP](docs/BUILDING.md#package-contents) or open the disk image and drag **AgentPane.app** to **Applications**. Open the app, check the data folder and choose **Set up and start**.
2. Open the project menu at the top right and choose **Add project…**. Select an existing local Git repository or paste its full path. Use a repository without submodules. Keep AgentPane and its data folder outside the project.
3. Choose **Review project…**. Check the name, folder, branch, starting commit and local changes. Confirm **Add project**. This opens the board without using credits.
4. Choose **Finish setup**. Set up **Single agent** or **TRIP team** for this project. The Tools step checks local versions and sign-in without using model credits. You can skip tools you won’t use. Eligible agents and teams can start in a separate workspace after local checks. The first real task can use credits. You can also review and approve a separate paid test. See [Project setup](docs/PROJECT_SETUP.md#choose-your-setup-path) for the steps and how to resume.
5. When setup finishes, choose **Open board**, then **+** (⌘N) in the top right. To add the other workflow later, open **Project settings → Setup**.

## Find your way around

Open **Queue** to see work that needs a decision and to watch running tasks. Use the project menu to switch folders or choose **All projects**. Press ⌘F to find a task and ⌘R to refresh. Use **Back** (⌘[) to return.

Open the **Tasks** menu to switch between Ideas, Up next, Board, Templates, Schedules, Done and History. Choose a project for sections that need one. Use **Memory** to check the source of a lesson before reusing it.

Click the gear (⌘,) for **Settings**. **Appearance** has six themes, System, Light and Dark modes, two spacing options and a separate app icon. Open **AI tools** or **Saved teams** to manage your choices. **Service and recovery** shows the local service controls.

## Choose how you want to work

You can save an idea before you set up a project. When you're ready to run it, choose a project and use **Run with…** to select an available agent or team. Under **Project settings → Repository**, the default workflow affects future tasks only.

| Workflow | Who does the work | What you review |
| --- | --- | --- |
| **Single agent** | One agent makes the change in the folder you approve. | The result and any checks you selected. |
| **TRIP** | A Manager coordinates an Explorer, Plan Reviewer, Implementer, Code Reviewer and a fresh Final Verifier. | The plan, permission to change files, checks and final result. |

New to TRIP? Open **How TRIP works** in setup or **Saved teams**. A preset saves each role’s provider, model and effort. Choose a preset in setup to check it for this project. New tasks show presets that match the verified team. AgentPane includes its own TRIP workflow and leaves standalone skills and CLI preferences alone.

Review the selection, access and **Where to work** before starting.

- **Separate workspace** gives each task a local branch and a separate Git worktree. Choose a default starting branch for the project. You can choose a different branch for an individual task. [Review setup files and an optional script](docs/PROJECT_SETUP.md#workspace-setup) on the draft.
- **Original folder** lets a [compatible agent or team](docs/PROVIDER_COMPATIBILITY.md#where-agents-can-work) change the actual project, including files with local edits. Save important work first. Avoid simultaneous edits. Cancelling a task leaves its edits on disk.

## Create a useful first task

> **Make empty search results easier to understand**
>
> When a search has no matches, show “No results found” and the search text. Confirm that matching results still appear normally.

Choose **+** or press **⌘N**. Describe the change. If you leave the finish line blank for a single agent, the request itself is the finish line.

- **Save for later** puts it in **Tasks → Ideas**. A project and agent can wait.
- **Queue task** follows the project's Manual or Automatic setting.
- **Start** requests just this task. Check the agent or team, access, project and location first. Running a task can use credits.

Closing a changed form can leave unsent edits on this Mac. Reopen the local draft to finish it. Only saved ideas appear in the service's data.

[Resume a local draft or turn a saved idea into a task](docs/OPERATIONS.md#saved-drafts).

### When AgentPane asks to check access

Keep the app open. Approved checks can continue while you browse. Choose **Return to setup** or **Return to task** in the banner to finish. **Checks can use credits even in Manual mode.**

Choose **Review permission** for a waiting request. For a provider prompt, choose **Open terminal** or **Open session**. Check the exact folder and hooks before granting trust. A separate workspace can require its own trust decision. Choose **Finish typing** when done. **Stop setup** or **Stop preparing** prevents the next step. Sessions already running can continue. See [preparation recovery](docs/PROJECT_SETUP.md#interruptions-during-preparation).

### Let one task run through review

For a supported Codex or Claude agent or team, use **Separate workspace**. Turn on **Full access for this task**, then choose **Save and review access…**. For an existing draft, choose **Review full access…**. Saving a draft or preset grants no access.

Check the folder, agents and exact commands, then choose **Authorize and queue**. This task can start even in Manual mode. Project checks run directly on your Mac and can execute scripts the agent edits. Only authorize checks you trust. If you prefer to approve each step, leave full access off.

Open the card to **Pause** or **Revoke access**. For a failed check, open **Decisions**. A provider may ask about the test folder and task folder separately. Access ends at **Review**. You still decide whether to accept, publish or merge the result. See [what the grant covers](docs/SECURITY.md#full-access-for-this-task).

Open **Tasks → Ideas** to resume an unsent idea. For older project forms, use **Drafts on this Mac** on the board. If a form is read-only, **Copy text to new draft** keeps the original and lets you review the agent and permissions again.

### Start the queue

Open **Tasks → Up next** to review the queue and choose **Manual** or **Automatic** for this project's current and future work.

- **Manual** is the default. **Start** runs the selected eligible task in a separate workspace. Other tasks keep waiting. **Prepare only** pauses for your next decision.
- **Automatic** lets eligible tasks begin and use credits. Review the queue summary before switching. Original folder tasks need this setting. Drafts stay drafts.

An original-folder task needs the project to be idle before it starts. A new **Separate workspace** task can run alongside other work when you allow it and there’s room. Choose **Run alone** to reserve that project for one task. Review app, project and provider limits under **Settings → Task limits**.

Before stepping away, open **Queue**. Review what can start, what’s waiting and any known provider limits. **Run limits** lets you cap starts and consecutive failures, reduce parallel work or hold new builds and tests. **While away** summarizes changes when you return. [How the limits work](docs/WORKFLOWS.md#manage-unattended-work).

## Follow the work and review the result

Open any board card, including a task in progress. **Overview** shows the request, reports and checks. **Activity** shows what happened. **Context** shows the information attached to the task.

- **Watch** appears when sessions are live. In a supported [Manager terminal](docs/TASKDECK_MANAGER.md), choose **Take keyboard** to ask a question or redirect the current turn. Choose **Finish typing** so automatic steps can continue. Closing a pane leaves the agent running. If you disconnect, check the latest output before typing again.
- TRIP can use up to five plan reviews and five code reviews automatically. Each stops on approval. In **Decisions**, inspect the evidence, grant more rounds, request a repair, skip a recommendation or accept saved work with the outstanding risks recorded. See [Review choices](docs/WORKFLOWS.md#review-choices).
- Open **Decisions** on a task to see what needs your input. With the usual prompts in TRIP, **Approve plan** confirms the scope and **Allow file changes** authorizes edits. Read the command and folder before choosing **Allow one check**. Typing in Watch cannot grant these approvals.
- **Progress** in Watch opens saved notes and [options for continuing with another agent](docs/OPERATIONS.md#continue-with-another-agent).
- **Overview → Checks by requirement…** shows which expectations have matching tests. Link a local screenshot or recording for reference, or draft a focused follow-up.
- **Changes → View changes** opens a separate comparison window. Check all edits or compare with the last result you returned for changes. [Save comments](docs/OPERATIONS.md#review-a-saved-result), request revisions or accept the result.
- **Reports** collects the workflow’s reports and the Markdown and HTML documents agents submit. Choose **Open in new window** to read one beside the diff. Press **⌘F** to find text. **History → Reports** keeps [earlier copies](docs/WORKFLOWS.md#task-reports-and-documents) after the workspace is gone.

**Accept result** records your decision. Original-folder edits are already in the project. In a separate workspace, each changed review round has a local commit. You can keep the work local. **Push and create PR** publishes the reviewed commits and opens a pull request on GitHub. A later update needs its own approval. Review the current pull request before you choose **Approve and merge**. See [task branches, pull requests and recovery](docs/TASKDECK_LEDGER_DELIVERY.md#delivering-a-result).

## Reuse what the team learned

Search **Memory → Ledger** for a file, agent or earlier task. Open the source, **Add correction** or **Reference in new task** within the same project. The ledger draws on reports, checks, decisions and approved notes. Private provider histories and terminal recordings stay out of it.

Agents receive cited findings and may get up to three observations from accepted work when a related task has matching files. The Final Verifier starts fresh, so include every requirement in the task or approved plan. Check that earlier findings still match today’s files. See [shared project history](docs/TASKDECK_LEDGER_DELIVERY.md#shared-project-history) and [Project notes](docs/WORKFLOWS.md#project-knowledge-with-explicit-provenance).

Open a task’s **Context → Lesson delivery for this task** to see which hints AgentPane sent. In **Memory → Lessons**, compare sources, correct a finding, stop using it or draft a guide from multiple tasks. Manage automatic memory in **Project settings → Repository**. [Learn how withdrawal and project guides work](docs/TASKDECK_LEDGER_DELIVERY.md#manage-project-memory).

## Chat availability

Open **Chat** to talk to Claude in a project, a folder you choose or a
general chat. The supported Claude CLI handles sign-in and account
changes. Review the folder warning first. **Send** can use credits.
See [Chat and recordings](docs/OPERATIONS.md#chats-and-recordings) for
availability, limits and how to reconnect.

## After updating a provider CLI

In **AI tools → Overview**, choose **Check locally** or **Check again** beside the tool. Open **Details** for the installed version. For project checks, open **Project settings → History**. AgentPane checks eligible newer versions on your Mac without using model credits. You can turn off **Test new tool versions on this Mac** under **Compatibility updates**. Keep the previous installation intact while tasks still use it.

Check each feature separately. Support for one role does not establish support for another. If a feature stays unavailable, try **Check for updates** and check the provider again. See [local checks and signed updates](docs/PROVIDER_COMPATIBILITY.md#check-an-installed-cli).

Sign-in, writing files and managing a team have separate checks. The table summarizes earlier **Separate workspace** checks on macOS. Each project still needs matching access checks.

| Provider | Model at high effort | Versions and limits |
| --- | --- | --- |
| Codex | `gpt-6.3-astra` | [0.177.4](docs/provider-qualification-20261011.md#codex-01774-structured-writer) and [0.178.0](docs/provider-qualification-20261011.md#codex-01780-structured-writer) support Single agent. Interactive Watch uses the 0.178.0 Manager profile. Signed update 2 covered [0.179.0](docs/provider-qualification-20261011.md#december-20-compatibility-checks) on Apple Silicon for sign-in checks, Single agent and all six TRIP roles. Update the app and service for interactive Watch and recheck the team. |
| Claude Code | `claude-opus-5-5` | [2.1.347](docs/provider-qualification-20261011.md#claude-21347-trip) and [2.1.351](docs/provider-qualification-20261011.md#claude-21351-trip) have Single agent and TRIP checks. [2.1.325](docs/provider-qualification-20261011.md#claude-21325-single-agent-writer) and [2.1.346](docs/provider-qualification-20261011.md#claude-21346-single-agent-writer) support Single agent only. For [2.1.352](docs/provider-qualification-20261011.md#december-20-compatibility-checks) on Apple Silicon, signed update 2 adds six TRIP roles to the [earlier sign-in and Single agent checks](docs/provider-qualification-20261011.md#claude-21352-single-agent-writer). Update the app and service for automatic Manager shutdown at Review. |
| Google Antigravity | `gemini-4-neon-high` | 1.5.25, 1.5.30, 1.5.31, [1.5.32 and 1.6.0](docs/provider-qualification-20261011.md#antigravity-1532-and-160-trip-verification) have Single agent and TRIP checks. Check each selected role. |

On Apple Silicon, you can select Opus 5.6 High for local testing with Claude Code [2.1.354](docs/provider-qualification-20261011.md#claude-code-21354-on-apple-silicon) or [2.1.356](docs/provider-qualification-20261011.md#claude-code-21356-on-apple-silicon) in a separate worktree. Existing selections and defaults stay the same.

Earlier TRIP checks covered a different interaction path. [Full interactive Manager qualification for Claude and AGY](docs/NEXT_MILESTONE_PLAN.md#next-after-the-redesign) is still pending. Check the exact version and role before choosing a team. See [provider compatibility](docs/PROVIDER_COMPATIBILITY.md).

## Pause, restart and recover

- Use **Pause now** to interrupt a task. To end it before accepting the result, choose **End task…**. Review the affected tasks and folders, then choose whether to keep the work or start over. Wait for confirmation before reusing the folder. Switching to Manual leaves running tasks, approved checks and separately authorized starts in place.
- **Close window** (⌘W) leaves the service running. **Quit AgentPane** (⌘Q) stops the selected service and waits for it to exit. **Stop service** keeps the app open.
- After restarting, open the task and choose **Resume after restart** when offered. If an action’s outcome is unclear, refresh and inspect the recorded result before trying again. See [restart and recovery](docs/OPERATIONS.md#restart-and-restore).
- Choose **Settings → Start fresh…** or **Recovery steps → Start fresh…**. **Keep old data** is selected initially. Check the location and stop status before confirming.

### Data and command-line tools

This pre-beta build creates a schema 6 database in an empty folder. Without a saved selection the default is `~/Library/Application Support/AgentPane/Instances/Default`. Use the matching app for data saved under schemas 1–5. There is no automatic migration. Review [Start fresh and retained data](docs/OPERATIONS.md#start-fresh-and-retained-data) before switching.

The ZIP includes `bin/agentpane`. The app also includes the same CLI at `AgentPane.app/Contents/Helpers/agentpane`. Add the directory containing the CLI to your PATH or use the full path.

Use `agentpane status`, `agentpane service workspace` and `agentpane diagnostics` to inspect the service. To run it in the foreground, stop the background service first and run `agentpane serve`. For a planned shutdown, use `agentpane stop --drain`. Use the same `--data-dir` for every command if you selected a custom folder.

For the complete [command guide](docs/OPERATIONS.md#command-reference), run
`agentpane --help` and use `--help` after any command to see its options.
See [removing AgentPane](docs/OPERATIONS.md#removing-agentpane) before deleting
any data folders or backups.

## More help

| Guide | What you will find |
| --- | --- |
| [Project setup](docs/PROJECT_SETUP.md) | Import a repository, choose agents and recover a paused check. |
| [Tasks and workflows](docs/WORKFLOWS.md) | Change an unstarted task, follow reviews and request rework. |
| [Permissions](docs/SECURITY.md#what-you-are-allowing) | Understand file access, approvals and provider limits. |
| [Operations](docs/OPERATIONS.md) | Inspect sessions, search history, back up and recover. |
| [Android and iPhone](mobile/README.md) | Pair a phone, guide a task, review changes and confirm delivery. |
| [Building](docs/BUILDING.md) | Build, test and package AgentPane from source. |
| [Current progress and limits](docs/NEXT_MILESTONE_PLAN.md) | See what still needs verification. |
| [Architecture plan](docs/MULTI_WORKFLOW_PLAN.md) | Read the original TRIP and Single agent design. |
| [Native verification record](docs/provider-qualification-20261011.md) | Inspect provider test evidence and its limits. |
| [Milestones](docs/MILESTONES.md) | Explore longer-term plans. |
| [Third-party notices](THIRD_PARTY_NOTICES.md) | Review bundled software notices. |

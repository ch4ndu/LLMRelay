# Argus Prime

[Current milestones](docs/MILESTONES.md) · [Release checklist](docs/STABILIZATION_CHECKLIST.md) · [Product requirements](PRD.md) · [Android and iPhone](mobile/README.md)

Open a Git project, describe a task and review the result. Argus Prime is a native macOS app with a board, a persistent queue and live agent sessions. You can use one agent for a small fix and a saved team for a larger change in the same project.

Argus Prime uses Codex, Claude Code and Google Antigravity (AGY) through their command-line tools. Sign in with each tool you want to use. Model calls use your account’s allowance. The Mac app connects to a local service through private sockets. There’s no web dashboard or browser sign-in.

The app appears as **Argus Prime**. The installed file is still
`AgentPane.app`, the command is `agentpane` and your existing data stays
in the same folder. Service messages and saved records can still say
AgentPane.

## Before you start

Use macOS 12 or later, Git and a build for your Mac’s processor architecture.
Each local package targets the architecture on which it was built. Install and
sign in to the provider tools you intend to use.

Local packages are not notarized. Open Argus Prime from Applications. If macOS
blocks an unidentified developer, first verify the source and integrity of the
build. For a trusted copy, follow [Apple’s first-open instructions](https://support.apple.com/en-us/102445)
under **Privacy & Security**. Stop if macOS reports damage or malware.

<a id="start-agentpane"></a>

## Start Argus Prime

1. Extract the [ZIP](docs/BUILDING.md#package-contents) or open the disk image and drag **AgentPane.app** to **Applications**. Open the app, check the data folder and choose **Set up and start**.
2. Open the project menu at the top right and choose **Add project…**. Select an existing local Git repository or paste its full path. Use a repository without submodules. Keep the app and its data folder outside the project.
3. Choose **Review project…**. Check the name, folder, branch, starting commit and local changes. Confirm **Add project**. This opens the board without using credits.
4. Choose **Finish setup**. Set up **Single agent** or **TRIP team** for this project. The Tools step checks local versions and sign-in without using model credits. You can skip tools you won’t use. Eligible agents and teams can start in a separate workspace after local checks. The first real task can use credits. You can also review and approve a separate paid test. See [Project setup](docs/PROJECT_SETUP.md#choose-your-setup-path) for the steps and how to resume.
5. When setup finishes, choose **Open board**, then **+** (⌘N) in the top right. To add the other workflow later, open **Project settings → Setup**.

## Find your way around

Open **Queue** to see work that needs a decision and to watch running tasks. Use the project menu to switch folders or choose **All projects**. Press ⌘F to find a task and ⌘R to refresh. Use **Back** (⌘[) to return.

Open the **Tasks** menu to switch between Ideas, Up next, Board, Templates, Schedules, Done and History. Choose a project for sections that need one. Use **Memory** to check the source of a lesson before reusing it.

Click the gear (⌘,) for **Settings**. In **Appearance**, choose Jade, Vermilion or Periwinkle for a matching accent and Dock icon. Choose **Classic** for the earlier themes and icons. Set the mode and density separately. Open **AI tools** or **Saved teams** to manage your choices. **Service and recovery** shows the local service controls.

Choose which projects and events can send [Slack alerts](docs/OPERATIONS.md#slack-alerts) in **Settings → Notifications → Slack**. **Send generic test** checks the connection. Project setup and validation prompts, including requests to approve a one-time report, appear only on your Mac. Open [project setup](docs/PROJECT_SETUP.md#capability-checks-and-setup-recovery) to review them.

## Choose how you want to work

You can save an idea before you set up a project. When you're ready to run it, choose a project and use **Run with…** to select an available agent or team. Under **Project settings → Repository**, the default workflow affects future tasks only.

| Workflow | Who does the work | What you review |
| --- | --- | --- |
| **Single agent** | One agent makes the change in the folder you approve. | The result and any checks you selected. |
| **TRIP** | A Manager coordinates an Explorer, Plan Reviewer, Implementer, Code Reviewer and a fresh Final Verifier. | The plan, permission to change files, checks and final result. |

New to TRIP? Open **How TRIP works** in setup or **Saved teams**. A preset saves each role’s provider, model and effort. Choose a preset in setup to check it for this project. New tasks show presets that match the verified team. Argus Prime includes its own TRIP workflow and leaves standalone skills and CLI preferences alone.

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

<a id="when-agentpane-asks-to-check-access"></a>

### When Argus Prime asks to check access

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

Open a task’s **Context → Lesson delivery for this task** to see which hints the app sent. In **Memory → Lessons**, compare sources, correct a finding, stop using it or draft a guide from multiple tasks. Manage automatic memory in **Project settings → Repository**. [Learn how withdrawal and project guides work](docs/TASKDECK_LEDGER_DELIVERY.md#manage-project-memory).

## Chat availability

Open **Chat** to talk to Claude in a project, a folder you choose or a
general chat. The supported Claude CLI handles sign-in and account
changes. Review the folder warning first. **Send** can use credits.
See [Chat and recordings](docs/OPERATIONS.md#chats-and-recordings) for
availability, limits and how to reconnect.

In a project chat, disconnect the terminal and choose **Plan tasks** to
group requests you enter. [Review and approve a plan](docs/OPERATIONS.md#plan-tasks-in-a-project-chat),
then choose **Create selected drafts** to save editable Ideas. Nothing starts.

## After updating a provider CLI

In **AI tools → Overview**, choose **Check locally** or **Check again** beside the tool. Open **Details** for the installed version. For project checks, open **Project settings → History**. Argus Prime checks eligible newer versions on your Mac without using model credits. You can turn off **Test new tool versions on this Mac** under **Compatibility updates**. Keep the previous installation intact while tasks still use it.

Check each feature separately. Support for one role does not establish support for another. If a feature stays unavailable, try **Check for updates** and check the provider again. See [local checks and signed updates](docs/PROVIDER_COMPATIBILITY.md#check-an-installed-cli).

Check [supported roles and folders](docs/PROVIDER_COMPATIBILITY.md#where-agents-can-work)
for your exact CLI build. Sign-in, Chat, writing and running a team have
separate checks. [Interactive Manager qualification](docs/TASKDECK_MANAGER.md#which-managers-accept-input)
for Claude Code and AGY Neon remains open. The [provider evidence](docs/provider-qualification-20261011.md)
records what each tested build demonstrated.

## Pause, restart and recover

- Use **Pause now** to interrupt a task. To end it before accepting the result, choose **End task…**. Review the affected tasks and folders, then choose whether to keep the work or start over. Wait for confirmation before reusing the folder. Switching to Manual leaves running tasks, approved checks and separately authorized starts in place.
- **Close window** (⌘W) leaves the service running. **Quit Argus Prime** (⌘Q) asks the selected service to stop and waits for it to exit. If the app can’t confirm that it stopped, refresh the service status. **Stop service** keeps the app open.
- If [workspace cleanup](docs/OPERATIONS.md#review-workspace-cleanup) takes too long to reply, choose [Check request status](docs/OPERATIONS.md#requests-with-an-uncertain-result) before trying again. If a copy changed, keep it and review the changes on your Mac.
- After restarting, open the task and choose **Resume after restart** when offered. If an action’s outcome is unclear, refresh and inspect the recorded result before trying again. See [restart and recovery](docs/OPERATIONS.md#restart-and-restore).
- Choose **Settings → Service and recovery → Start fresh…** or **Recovery steps → Start fresh…**. **Keep old data** is selected initially. Check the location and stop status before confirming.

### Data and command-line tools

This pre-beta build creates a schema 6 database in an empty folder. Without a saved selection the default is `~/Library/Application Support/AgentPane/Instances/Default`. Use the matching app for data saved under schemas 1–5. There is no automatic migration. Review [Start fresh and retained data](docs/OPERATIONS.md#start-fresh-and-retained-data) before switching.

The ZIP includes `bin/agentpane`. The app also includes the same CLI at `AgentPane.app/Contents/Helpers/agentpane`. Add the directory containing the CLI to your PATH or use the full path.

Use `agentpane status`, `agentpane service workspace` and `agentpane diagnostics` to inspect the service. To run it in the foreground, stop the background service first and run `agentpane serve`. For a planned shutdown, use `agentpane stop --drain`. Use the same `--data-dir` for every command if you selected a custom folder.

For the complete [command guide](docs/OPERATIONS.md#command-reference), run
`agentpane --help` and use `--help` after any command to see its options.
See [removing Argus Prime](docs/OPERATIONS.md#removing-agentpane) before deleting
any data folders or backups.

## More help

| Guide | What you will find |
| --- | --- |
| [Project setup](docs/PROJECT_SETUP.md) | Import a repository, choose agents and recover a paused check. |
| [Tasks and workflows](docs/WORKFLOWS.md) | Change an unstarted task, follow reviews and request rework. |
| [Permissions](docs/SECURITY.md#what-you-are-allowing) | Understand file access, approvals and provider limits. |
| [Operations](docs/OPERATIONS.md) | Inspect sessions, search history, back up and recover. |
| [Android and iPhone](mobile/README.md) | Pair a phone, guide a task, review changes and confirm delivery. |
| [Building](docs/BUILDING.md) | Build, test and package Argus Prime from source. |
| [Manager input](docs/TASKDECK_MANAGER.md) | Check which sessions accept input and how to hand back control. |
| [Permission signals](docs/PERMISSION_SIGNAL_MATRIX.md) | Tell a waiting prompt from a delivered reply or a native decision. |
| [Project memory and PR delivery](docs/TASKDECK_LEDGER_DELIVERY.md) | Inspect lessons, review commits, approve publication and verify a merge. |
| [Third-party notices](THIRD_PARTY_NOTICES.md) | Review bundled software notices. |

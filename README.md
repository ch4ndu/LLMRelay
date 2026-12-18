# LLMRelay

LLMRelay is a native macOS app for assigning development tasks to coding agents. Describe a change, choose a workflow, answer questions and permission requests, and review the result before accepting it.

LLMRelay uses your existing CLI sign-in on your Mac. TRIP roles can use Codex, Claude Code, or Google Antigravity (AGY), individually or in combination. AGY 1.5.25, 1.5.30, 1.5.31, 1.5.32 and 1.6.0 require a successful project check for each selected TRIP role in an isolated worktree. These versions support Single agent writing after profile verification and activation. Model calls use your account’s allowance and go through the selected CLI.

## Choose how you want to work

A **workflow** is the sequence of steps a task follows.

| Workflow | What happens | When to choose it |
| --- | --- | --- |
| **Single agent** | One agent works on the task, submits a result, and runs any checks you selected. You review and accept it or request changes. | A small fix, a focused change, or your first task. No TRIP installation is needed. |
| **TRIP** | Separate agent sessions plan, implement and review the change. You approve the plan and implementation, then review the final result. | A larger change where you want a structured plan and independent reviews. |

Both workflows are implemented. Single-agent execution has native verification records for Codex, Claude Code, and AGY. For Codex CLI [0.177.4](docs/provider-qualification-20261011.md#codex-01774-structured-writer) or [0.178.0](docs/provider-qualification-20261011.md#codex-01780-structured-writer), use `gpt-6.3-astra` at high effort in an isolated macOS worktree. Both versions support Single agent writing and [all six TRIP roles](docs/provider-qualification-20261011.md#codex-01780-supervised-trip). For AGY, use `gemini-4-neon-high` with high effort in an isolated worktree. Complete TRIP tasks have also reached acceptance using only Codex and only Claude. Claude Code [2.1.325](docs/provider-qualification-20261011.md#claude-21325-single-agent-writer) and [2.1.346](docs/provider-qualification-20261011.md#claude-21346-single-agent-writer) support only the Single agent writer with Opus 5.5 at high effort in an isolated worktree. For Claude Code [2.1.347](docs/provider-qualification-20261011.md#claude-21347-trip) or [2.1.351](docs/provider-qualification-20261011.md#claude-21351-trip), use `claude-opus-5-5` at high effort for TRIP in an isolated macOS worktree. Both versions support Single agent writing with the same profile. Your own project profiles still need fresh matching setup checks before they can run.

Recipes and draft schedules support TRIP and the ordinary Single agent writer. The unqualified Repository research and Build and review presets, and automatic recipe execution, are retired. Historical records remain readable. Codex and Claude provider support remains available under their qualified contracts. Custom workflow editing is not available.

A separate read-only conversation runtime has experimental split-evidence qualification on macOS for exact Codex CLI 0.167.0 with `gpt-6.1-sol` at medium effort. Real-model lifecycle checks and same-server standalone enforcement probes support this scope; denied execution through the model-tool path was not directly observed. Each project still needs its own probe and activation. The Conversations dashboard provides explicit admission setup, retained conversations and promotion into source-linked draft tasks. See the [security contract](docs/SECURITY.md#experimental-structured-conversations) for the evidence boundary. Existing task workflows retain their own compatibility requirements.

## Start LLMRelay

You need macOS, Git, and an installed CLI signed in to the provider you selected. A CLI is a program you run in a terminal. Rust and Deno are needed only if you [build LLMRelay from source](docs/BUILDING.md).

Extract the local package and open **LLMRelay.app**. Check the data folder, then choose **Set up and start** on first use. Choose **Add project…** in the sidebar and select a Git repository. Use the gear beside the project to return to setup.

Choose **New ticket** (⌘N) to describe the work. You can start writing before you choose an agent. **Finish later** keeps a local copy. To return, select the project and open **Browse → Tickets → Local drafts**. **Save draft on server** creates a ticket in the local service. Queue it when you are ready for work to start.

Use **Inbox** to see what needs your attention. **Board** shows progress across tickets. Selecting a card opens that ticket.

Select a ticket to review saved files, verification and agent activity. **Show on board** highlights that ticket on its **Project board**. Select a timeline row to inspect the matching session, or choose **Sessions** for output, permissions and cmux access. Choose **Browse → Decisions** for all approval controls. Use **Settings** for service details, recovery and browser access.

LLMRelay includes its own TRIP workflow. You can add a Git project without installing a TRIP skill globally or in the repository. Team setup saves the selected roles in LLMRelay and uses your normal provider CLIs. See [Project setup](docs/PROJECT_SETUP.md) for verification and activation.

Opening the app leaves the service in its current state. If the service is already installed but stopped, choose **Start service**. Login startup and notifications are separate choices. See [background service and menu bar](docs/OPERATIONS.md#background-service-and-menu-bar) for instance selection, stopping the service and cmux pairing.

To run the dashboard in the foreground from a terminal instead, use the packaged CLI.

```sh
/path/to/llmrelay-0.1.0-macos/bin/llmrelay serve --port 0
```

Replace `/path/to` with the folder where you extracted the package. If you built it in this checkout, use:

```sh
.local/dist/llmrelay-0.1.0-macos/bin/llmrelay serve --port 0
```

Keep the terminal open. The app chooses a free local port and opens your browser with a signed-in dashboard. It does not install a background login service.

For live agent output that opens directly from the dashboard, start the app inside **cmux**, the terminal application used for those views. Another terminal can host the app too, with [manual terminal attachment](docs/OPERATIONS.md#attach-from-a-terminal).

If the browser does not open, use the one-use login link printed in the terminal. Opening the dashboard's clean URL in another browser does not sign that browser in. You can also start with `serve --no-open` and use the printed link yourself.

## Find your next step

The [native workflow guide](docs/WORKFLOWS.md#choose-a-workflow) maps each step to the Mac sidebar. The following instructions use dashboard labels.

For TRIP, **Approve plan** confirms the
proposed work. **Allow file changes** lets the agent edit the files in that plan.
Read the command and folder before you choose **Allow one check**. After
verification and final review, choose **Accept result** if the work meets your
criteria. Accepting records your decision in LLMRelay.

If a response is lost, open the saved request. In **Conversations**, choose
**Check request status** to look up its outcome. In **Project setup**, refresh
the settings first. **Recover saved** sends the original request again with the
same identity.

## After updating a provider CLI

Open **Providers** and select **Check for compatibility updates**. This downloads a signed file from [LLMRelay Compatibility](https://github.com/ch4ndu/LLMRelay-Compatibility/releases). The check costs no model credits. To work offline, select **Import signed update…** and choose `compatibility.signed.json`. You can turn on daily checks in the same panel.

Inspect the provider again. A version can support one feature while another still needs review. Keep using the CLI for sign-in. When LLMRelay asks for new project verification, review the model cost before you continue. Start a new session if the provider files have changed. See [Provider compatibility](docs/PROVIDER_COMPATIBILITY.md) for the release process.

The first signed update covers [Claude Code 2.1.352](docs/provider-qualification-20261011.md#claude-21352-single-agent-writer) on Apple Silicon Macs for sign-in checks and Single agent writing. Select Opus 5.5 at high effort in an isolated worktree. For TRIP, use a version listed for that workflow.

## Set up your first project

A **project** is an existing local Git repository. Keep the LLMRelay executable and its data directory outside the repository you are setting up.

1. On **Workspace**, choose **Choose a project folder**. You can also open **Add project** in the sidebar. Enter a name and the repository's full folder path.
2. In **Projects**, choose **Default workflow for new tasks**. Choose **Single agent** for the shorter setup, or **TRIP** for the planning and review process. Save the choice.
3. Follow the matching setup below. Adding a repository alone does not start an agent.

### Single agent setup

1. Open **Single agent profiles and configuration** in the project's settings.
2. Save an **Execution configuration**: instructions the agent should follow and any test commands you want available.
3. Add an **Agent profile**: your provider, exact model name, reasoning effort and instructions. A profile is a saved set of agent settings.
4. Choose **Prepare admission**, then **Probe this profile…**. Review the prompt before choosing **Queue the probe run**. This runs a small trial task and uses your provider allowance.
5. After the trial records its evidence, choose **Activate admission**. This makes that checked profile available for its matching configuration.

If a button is unavailable, read the reason beside it. A model name entered in a form is not enough to prove that your account and installed tool can use it. See [Single agent setup](docs/PROJECT_SETUP.md#single-agent-setup) for changes to profiles and configurations.

### TRIP setup

1. Open project setup and launch the discovery manager. It reads the project's guidance and suggests settings.
2. Review the suggested instructions, test commands and profiles for the six roles.
3. Authorize the profile checks. Review the proposed file changes before approving and applying the TRIP installation.
4. Complete the separate runtime checks and publish their valid results to make the checked roles available. Here, **publish** means activate verification evidence inside LLMRelay; it does not upload your code.

Setup preserves replaced files, but does not automatically merge custom instructions. Checks use provider allowance. See the [TRIP setup steps](docs/PROJECT_SETUP.md#trip-setup) for the full sequence.

If the provider asks you to trust a folder or its hooks, use **Take keyboard control** to read and answer the prompt. Hooks are small commands that tell LLMRelay when an agent starts, stops or needs attention. Press **Ctrl-]** to detach and release keyboard control when finished.

## Create a useful first task

Choose **New task**, select the project and workflow, and write the desired change. Include **acceptance criteria**: specific things you will check before calling the task finished.

For example:

> Title: Make empty search results easier to understand
>
> Change: Show a helpful message when a search has no matches.
>
> Acceptance criteria: The message says “No results found”; it includes the search text; existing matching results still display normally.

Choose **Save draft** if you are still deciding, or **Create and queue task** once setup is complete. **Ready means queued**, not finished. New project queues start paused; enable pickup when you want eligible tasks to begin.

Single agent follows this path:

```text
Agent work → Result → Selected checks, if any → Your review → Done
```

TRIP follows this path:

```text
Planning → Plan review → Your plan and implementation approvals
→ Implementation → Code review → Checks → Fresh final review
→ Manager handoff → Your acceptance → Done
```

TRIP's Manager coordinates the task. Explorer investigates when needed, Implementer changes the code, and the review roles assess the plan and result. All of these roles can use the same provider while keeping separate sessions and responsibilities.

Different repositories can run work at the same time within configured limits. One repository has one active coding task. TRIP can use parallel implementers inside that task only when its reviewed plan assigns separate areas of work.

## Follow the work and review the result

Open **Workspace**. **Needs your attention** and **Approvals** show questions, permission requests and decisions that need you.

| Place or action | Use it to |
| --- | --- |
| **Overview** | Read the task and its progress. |
| **Changes** | Inspect the proposed code changes and integration status. |
| **Checks** | Review test commands, authorize them and inspect results. |
| **Roles** | See agent settings and the task's workflow choice. |
| **Activity** | Follow sessions, read task history, and add human notes. |
| **View output** | Watch a live agent without taking keyboard control. |
| **Take control** / **Release control** | Answer a terminal prompt, then let automation continue. |
| **View recorded output** | Read, search or download saved output from an ended session. |

Use **Edit** or **Cancel** for eligible queued Manager guidance, and **Add comment** for a note that stays with the task without instructing an agent. See [task controls and activity](docs/WORKFLOWS.md#dashboard-workspace). The approval scope dialog can also [preview a sample command’s coverage](docs/SECURITY.md#action-permissions) before you decide.

In **History**, use **Search** to find saved text across archived tasks and earlier attempts, then open the exact historical source. **Observed usage and comparisons** compares task/run outcomes, recorded execution identities, checks, repairs, timing and partial token observations, with exact historical evidence drilldowns and explicit coverage. See [history search](docs/OPERATIONS.md#history-search) and [workflow comparisons](docs/OPERATIONS.md#workflow-and-provider-comparisons) for coverage and limits.

Closing an output view does not stop the agent. Releasing keyboard control does not restart or resume a task.

Single agent recipes pin the ordinary writer. Historical Research and Build and review records retain their original identity, but cannot start or resume execution. See [retired presets](docs/WORKFLOWS.md#research-and-independent-review-presets).

For Single agent, use **Resume agent** when offered to send an answer and continue its conversation. **Request changes** starts a linked new run with your feedback and preserves the previous result.

Read the changes and check the acceptance criteria before choosing **Accept result**. A successful test or an agent saying “done” does not accept the task for you. Acceptance records your decision; it does **not** commit, merge, push or release the code. Integration into your repository is a separate step.

See [tasks and workflow details](docs/WORKFLOWS.md) for switching an unstarted task's workflow, reviews and rework.

## Why the app needs permissions

LLMRelay runs real development tools on your machine. It needs access to the chosen repository, working copies, its own saved state and the agent processes it manages. Agents need permission to edit the intended files and run the commands you allow. A **worktree** is a separate working copy of your Git repository used for a task.

Review what an approval covers. Allowing a test command, trusting a folder, approving a plan and accepting a result are different decisions. Some permissions are handled by the provider's terminal prompt; supported requests appear in **Approvals**. Reusable approvals apply to the matching scope shown on screen.

The app does not require blanket administrator access or permission to every repository. Its setup checks confirm supported behavior; they do not prove that every possible unsafe action is blocked. See the [plain-language permission guide](docs/SECURITY.md#what-you-are-allowing) and the technical details below it.

## Pause, restart and recover

Closing the browser leaves the app running. Use the task's **Pause now** or **Cancel** control when you want to stop its work, and wait for the app to confirm that its processes have stopped.

In the macOS app, **Quit LLMRelay** (⌘Q) stops the selected service and waits for it to exit. Close the window (⌘W) to keep work running. For a planned shutdown from another terminal, run the same executable.

```sh
/path/to/llmrelay-0.1.0-macos/bin/llmrelay stop --drain
```

Start it again with `serve`, using the **same data directory**. In **Workspace → Waiting after restart → Open task**, follow **Resume after restart** or the recovery action shown. Resume is available only when the app can safely continue the saved session. Automatic resume is off by default.

If an action's result is unknown, refresh and check what happened before repeating it. Some completed Claude Manager turns have needed an explicit stop before the workflow could continue. Fully unattended completion is not guaranteed; the [current limitation](docs/NEXT_MILESTONE_PLAN.md#claude-manager-idle-boundary-follow-up) remains tracked.

Controlled restart has been tested. That does not establish recovery from every crash, machine reboot or sleep interruption. See [recovery instructions](docs/OPERATIONS.md#restart-and-restore) when work cannot continue.

## Find settings, logs and more help

New installations use `~/Library/Application Support/LLMRelay/Instances/Default`. The app and CLI keep using an existing `AgenticJira` folder until you select a new instance. If installation fails because the database is incompatible, choose **Start fresh…** to create a separate empty instance. Your original folder stays intact. If you choose a different absolute path with `--data-dir`, use it consistently for every command for that instance.

Use **Service details** to investigate problems. Diagnostic exports omit credentials, raw agent transcripts, repository source and native provider history. Optional [scheduled backups](docs/OPERATIONS.md#scheduled-backups-while-the-service-runs) can be enabled with `--backup-every-hours 24`; restoring a backup requires the service to be stopped.

The **Providers** page checks local installation and sign-in information. It does not start a model session or authorize coding in a project. Supported versions and account restrictions are in the [provider compatibility guide](docs/SECURITY.md). Unsupported configurations show a reason instead of silently switching providers.

| Guide | What you will find |
| --- | --- |
| [Project setup](docs/PROJECT_SETUP.md) | Set up Single agent or TRIP and prepare profiles. |
| [Tasks and workflows](docs/WORKFLOWS.md) | Understand task stages, reviews, checks and acceptance. |
| [Permissions](docs/SECURITY.md) | Understand access, approvals and supported provider versions. |
| [Operations](docs/OPERATIONS.md) | Start, stop, attach terminals, back up and recover. |
| [Building](docs/BUILDING.md) | Build, test and package the app from source. |
| [Current progress and limits](docs/NEXT_MILESTONE_PLAN.md) | See what is completed and what still needs work. |
| [Architecture plan](docs/MULTI_WORKFLOW_PLAN.md) | Read the original TRIP plus Single agent design. |
| [Native verification record](docs/provider-qualification-20261011.md) | Inspect detailed provider test evidence and its limits. |
| [Milestones](docs/MILESTONES.md) | Explore longer-term plans, including distribution work. |
| [Third-party notices](THIRD_PARTY_NOTICES.md) | Review bundled software notices. |

## Project knowledge

Use **Project notes** to save project notes with exact source references, review drafts and explicitly approve revisions. Reports, findings and confirmed conversation messages can become drafts. Approval and source freshness are shown separately; an edited draft does not replace an approved revision until you approve the replacement.

Select knowledge explicitly for a task or each conversation input, preview the included revisions and omissions, then confirm. Attachments retain their original revision and provenance. Knowledge is reference material, not permission to execute work. See [knowledge workflows](docs/WORKFLOWS.md#project-knowledge-with-explicit-provenance) and [recovery behavior](docs/OPERATIONS.md#knowledge-history-and-recovery).

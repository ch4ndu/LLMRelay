# AgentPane milestones

**Now · Start fresh with [TRIP 0.19.0](#trip-explorer-workflow-upgrade).**
Check the team on the Mac, then run the [joint trial](#joint-trial) with
Android and iPhone. Record results in the [release checklist](STABILIZATION_CHECKLIST.md).
Test the [Slack Remote pilot](#slack-remote) alongside native alerts.
The [compact UI redesign](#compact-ui-redesign) is a follow-up.

## Now and next

Numbers match the [interactive review (local)](../.local/AGENTPANE_NEXT_STEPS.html).
Use the status column for timing. Local links open optional files in the
Git-ignored `.local/` folder.

| No. | Plan | Status and next step |
| --- | --- | --- |
| 01 | [Interactive Managers](#interactive-managers) | Next · Verify Claude Code and AGY Neon independently in Watch. |
| 02 | [Permissions and overnight waits](#permissions-and-overnight-waits) | Next · Account for every request and find missed prompts. |
| 03 | [Compact UI redesign](#compact-ui-redesign) | **Approved** · Four densities, resizable Queue, result review, live team and diff viewer. |
| 04 | [Slack Remote](#slack-remote) | **Local pilot** · Compare [Slack 1](SLACK_REMOTE.md) with phone alerts. |
| 05 | [Git worktrees and PR follow-up](#git-worktrees-and-pr-follow-up) | Proposed · Connect the reviewed commit to CI, comments and repair drafts. |
| 06 | [New CLI versions (R11)](#new-cli-versions-r11) | Proposed · Establish which builds can be qualified on this Mac. |
| 07 | [Shared activity and ACP](#shared-activity-and-acp) | Proposed · Pilot streamed activity with AGY. |
| 08 | [Task Reports and Documents](#task-reports-and-documents) | Phase D · Add more previews, search and permanent links. |
| 09 | [Native task intake](#native-task-intake) | Backlog · Create drafts from issues, screenshots and Shortcuts. |
| 10 | [Compare approaches](#compare-approaches) | Backlog · Evaluate alternative proposals before funding parallel work. |
| 11 | [Original folder (R12)](#original-folder-r12) | Owner decision · Keep both folder options through real project trials. |
| 12 | [Compose Desktop for Linux and Windows](#compose-desktop-for-linux-and-windows) | Later · Stabilize all three current apps first. |
| 13 | [Product identity and appearance](#product-identity-and-appearance) | Design only · Review the name, theme choices and matching icons. |
| 14 | [CLI Chat and Ask separately](#cli-chat-and-ask-separately) | Conditional · Prove isolation before expanding support. |
| 15 | [First beta and data upgrades](#first-beta-and-data-upgrades) | Owner decision · Verify upgrades, backups and restore. |
| 16 | [Signing, distribution and updates](#signing-distribution-and-updates) | Separate release decision · Qualify distribution and recovery. |
| 17 | [TRIP Explorer workflow upgrade](#trip-explorer-workflow-upgrade) | In the local build · Test 0.19.0 with a fresh project before running the next milestones. |

## Joint trial

- **Android and iPhone.** Follow the [mobile rollout](MOBILE_ARCHITECTURE.md#qualification)
  on each phone. Start with LAN monitoring (1A), then Manager guidance and one-time
  decisions (1B), activity and alerts (3), saved work (4), conversations and
  comments (5), task control and delivery (6), then Tailscale (2). Test competing
  replies, lost Wi-Fi, revocation and recovery. The Mac validates and runs Git.
- **Mac.** Complete the [Focus Queue walkthrough](STABILIZATION_CHECKLIST.md#mac-walkthrough),
  including Start fresh, login, accessibility, Watch, Chat, unattended work,
  requirement evidence, agent handoff, [memory](STABILIZATION_CHECKLIST.md#project-memory)
  and [large diffs and saved reports](STABILIZATION_CHECKLIST.md#saved-diffs-and-reports).
  Verify [worktrees, review commits, PR approvals and cleanup](STABILIZATION_CHECKLIST.md#worktrees-and-pull-requests)
  on a real disposable repository. Track live results separately from simulations.

[Phone setup and trial](../mobile/README.md#joint-trial-on-android-and-iphone) · [Integration report (local)](../.local/trip-explorer/agentpane_merge_20261225/report.html)

Local design references · [Original Focus Queue gallery](../.local/mockups-20261223/index.html) · [Mobile concept](../.local/MOBILE_PRODUCT_PREVIEW.html)

## Compact UI redesign

**Approved follow-up to Focus Queue.** The current Mac app offers two spacing choices.
Implement the five changes below in order. Preserve the current themes, keyboard
access, VoiceOver, independent font choices, draft recovery and delivery approvals.

1. **Density.** Offer Comfortable, Trim, Compact and Dense across windows in Settings → Appearance. Preserve saved choices and use Compact for new users.
2. **Queue sidebar.** Allow dragging, keyboard resizing, collapse and reset. Remember the width after relaunch and restore it after a narrow window. Keep group counts and the reason for each decision visible.
3. **Result review.** Show the summary, branches, checks, file totals and a preview in Queue. Open the exact reviewed file and revision directly.
4. **Live team.** Show stage progress, elapsed time and task controls. Offer automatic or single-column terminals, expansion and clear keyboard ownership.
5. **Diff viewer.** Add viewed-file progress, inline word changes, individual folds, a change overview, keyboard navigation and editable line or range comments. Recheck viewed files on each revision. Viewing never approves a change.

Local design references · [Approved plan](../.local/AGENTPANE_COMPACT_REDESIGN.md) · [Four densities](../.local/compact-review-1224/index.html) · [Live team](../.local/compact-review-1224/index.html#team) · [Large diff](../.local/compact-review-1224/index.html#diff)

## Slack Remote

**Ready for a private-channel trial.** Compare wait, alert and response times on
locked and backgrounded phones, on LAN and over Tailscale. Keep Android polling
unchanged. Record channel delivery and phone receipt separately.

- **Slack 1.** Opt into one-way alerts from the Mac for Manager questions, permissions, blockers, provider limits, review and local results awaiting a pull request decision. Choose projects, privacy, events and quiet hours. Completion is optional.
- **Slack 2.** Consider links that reopen the current task after an access check, plus delayed alerts and digests.
- **Slack 3.** Let a selected message become an editable draft. Saving it starts no agent.
- **Deferred.** Reassess team sharing (Slack 4) after the pilot. Evaluate Slack MCP separately for authorized discussion context. Keep Manager replies, permissions, paid work and Git approvals inside AgentPane.

[Slack Remote plan](SLACK_REMOTE.md) · [Laptop setup](SLACK_REMOTE.md#one-time-laptop-setup) · [Alert comparison](SLACK_REMOTE.md#decide-after-the-joint-trial)

## Follow-up milestones

### Interactive Managers

Qualify Claude Code and AGY Neon on exact builds and mixed teams. Check trust,
tool availability, steering, resume, keyboard handback, handoff and the next
queued task. Recheck Codex after changes. [Watch](TASKDECK_MANAGER.md) · [Provider tests](STABILIZATION_CHECKLIST.md#provider-checks)

### Permissions and overnight waits

Show total requests, native resolutions, delivered decisions, pending requests,
unknown outcomes and grants. Verify Claude Single agent **Allow once** and
**Deny** against real file outcomes. Identify terminal-only waits and missing
approvals in **While away**. [Permission signals](PERMISSION_SIGNAL_MATRIX.md)

### Git worktrees and PR follow-up

Use [Review target changes](TASKDECK_LEDGER_DELIVERY.md#when-the-target-branch-moves)
on the Mac to verify a combined result or prepare a linked TRIP repair.
Review [extra rounds and the total limit](WORKFLOWS.md#extra-reviews-after-a-target-change)
before starting replacement work.

Build on [existing delivery](TASKDECK_LEDGER_DELIVERY.md#delivering-a-result).
Show the worktree, base, branch and saved revision in Queue. Preserve review
evidence after cleanup. Track one linked PR’s exact head, target, CI, open
comments and last refresh. Flag changed revisions and stale checks. Recheck
each issue before offering an editable repair draft. Evaluate capped repairs
separately. Preserve the existing approval steps for publication, updates
and merge.

Local studies · [Git delivery and review](../.local/GIT_DELIVERY_AND_REVIEW.html) · [Interactive PR example](../.local/GIT_DELIVERY_AND_REVIEW.html#loop) · [Recommended order](../.local/GIT_DELIVERY_AND_REVIEW.html#next) · [Worktrees and remote access](../.local/WORKTREES_AND_REMOTE_ACCESS.html)

### New CLI versions (R11)

Keep free local checks. Require reliable isolation and observable outcomes
before offering a paid fresh and resumed turn with consent. Limit a pass to
matching rules and recheck expiry and withdrawals. [R11 checks](STABILIZATION_CHECKLIST.md#new-cli-versions)

### Shared activity and ACP

Align messages, tools, previews and decisions across Chat, Watch and Needs you.
Keep native Codex and Claude transports, including Claude Chat’s `stream-json`.
Pilot the Agent Client Protocol (ACP) with AGY for streaming, permissions and
cancellation. Verify session, worktree and child-process restrictions on reconnect.
[ACP assessment and Watch example (local)](../.local/AGENTPANE_ACP_ASSESSMENT.html)

### Task Reports and Documents

[Reports A–C](WORKFLOWS.md#task-reports-and-documents) are integrated locally.
Phase D would add PDF, image, plain text and JSON previews, cross-report search,
stable revision links and project memory references that respect withdrawal.

### Native task intake

Turn selected text, screenshots, logs, GitHub or Linear issues and Mac Shortcuts
into editable drafts. Reuse successful tasks as templates and prepare a local
PR summary. Creating a draft grants no access and starts no agent.

### Compare approaches

Compare proposals against shared criteria. Preview added usage before approving
isolated implementations. Coordinate related repositories through separately
authorized tasks.

### Compose Desktop for Linux and Windows

After Mac, Android and iPhone stabilize, prototype Linux and Windows using
Compose Multiplatform and the [shared delivery model](MOBILE_ARCHITECTURE.md#one-delivery-engine).
Keep Git, workflow state and policy in Rust. Preserve native SwiftUI on macOS.
Revisit migration only after both new clients pass the same workflows.

### Product identity and appearance

Review the proposed name and theme-linked app icons separately from the compact
redesign. Agree how current theme and icon preferences carry forward before
changing defaults or identifiers. [Design decisions and mockups (local)](../.local/AGENTPANE_NEXT_STEPS.html#appearance)

### CLI Chat and Ask separately

Keep [current provider limits](PROVIDER_COMPATIBILITY.md#separate-chat-on-macos).
Expand Chat only after verifying tool and child-process isolation. Require
enforceable read-only access for Ask separately. Use each installed CLI’s
account and permitted tools. Explain lost history and offer a fresh session
when resume fails. Never replay an uncertain message or approval.

### TRIP Explorer workflow upgrade

**Ready for a fresh trial.** Use an empty AgentPane data folder. Add the
project, [check the team](PROJECT_SETUP.md#trip-setup) and queue a small task.
Verify that paid checks name the affected roles, a second task keeps its own
assignments and decisions show evidence, risks and remaining reviews.

Check the [Explorer rules](WORKFLOWS.md#how-agentpane-runs-trip) on a larger
change. A complete list of consumers and checks can remove the size trigger.
Temporary conversation-wide assignments remain specific to the standalone
workflow. New provider versions still follow [R11](#new-cli-versions-r11).
[Adoption assessment (local)](../.local/AGENTPANE_TRIP_UPGRADE.html)

## Decisions after hands-on use

### Original folder (R12)

Keep the choice until real projects cover Chat, selected unfinished edits,
parallel work, dependent starts, PR updates and cleanup. Require [owner approval](STABILIZATION_CHECKLIST.md#before-removing-original-folder)
and finish or end outstanding tasks before retirement.

### First beta and data upgrades

Until beta approval, breaking schema changes require a new empty folder.
[Verify upgrades and recovery](STABILIZATION_CHECKLIST.md#before-beta) with
automatic pre-update backups, optional schedules and interrupted restores.

### Signing, distribution and updates

Decide on [release verification](BUILDING.md#release-verification), signing and
distribution independently of beta. Keep verified update activation, restart
checks and rollback as a later step (M8B).

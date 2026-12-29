# AgentPane release checklist

[Current milestones](MILESTONES.md) · [Product requirements](../PRD.md#hands-on-regression-checklist) · [Phone trial](../mobile/README.md#joint-trial-on-android-and-iphone)

Use a disposable project and compatible data folder. Keep one copy of the
results per candidate in the task ledger. Record the build, device, OS, CLI
version, role, folder, action, expected result, observation and remaining gap.
Mark each case **passed**, **failed**, **blocked** or **untried**. A checked
case covers only the configuration actually exercised.

The merged implementation includes local host checks, selected Mac walkthroughs
and simulated GitHub operations. Repeat the applicable journeys on the installed
candidate. Record provider, GitHub, signing, device and owner acceptance separately.
Use [Building](BUILDING.md#requirements-and-verification) for automated checks.

## Joint phone trial

Start with an awake Mac. Repeat on Android and iPhone. Follow the
[phone setup and trial](../mobile/README.md#connect) and the
[route and grant checks](MOBILE_ARCHITECTURE.md#qualification).

- [ ] **Phone appearance.** Before pairing, offline and after pairing, open
  **Settings** and change Jade, Vermilion and Periwinkle. Check dark and
  light modes, a narrow screen, large text and a screen reader. Dismiss
  Settings with a typed or scanned pairing offer and then with an unsent
  message. Keep input and focus intact. Expect colors only during editing.
- [ ] **Phone icon.** Use **Apply icon** from the idle Mac tab or empty
  pairing screen. Interrupt a change, return, retry and relaunch. Check for
  one usable launcher on Android 26–32 and 33+ with system tint off and on.
  Check the iPhone system notice and an unsupported or declined change.
  Confirm no prompts on restart. Upgrade without restarting the Mac service.
  Check the same grant and projects, existing widget and notification taps,
  revoked access and fresh Inbox data. Stop for lost input or access.
- [ ] **Pair and monitor.** Verify the six digits and selected projects on LAN.
  Refuse an incorrect or expired offer. With monitoring alone, confirm there
  are no action controls. Try manual pairing and denied camera or network access.
- [ ] **Guide a Manager.** Grant guidance separately. Send to the current
  Manager, inspect delivery on the Mac and replace the Manager during a wait.
  A stale message must never reach the replacement.
- [ ] **Decide once.** Enable individual requests. Try Allow once and Deny.
  Race the Mac, disconnect before a reply and refresh. Confirm a single
  decision, no saved rule and no automatic replay. Check tool outcome separately.
- [ ] **Measure alerts.** Record wait, alert and action times with each phone
  open, locked, backgrounded and in low power mode. Exercise quiet hours,
  widget expiry, denied alerts and multiple waits. Count misses, duplicates
  and stale notices for the [Slack comparison](SLACK_REMOTE.md).
- [ ] **Private-channel trial.** Save a dedicated webhook in Settings. Confirm
  the generic test in the intended channel and on the phone. Enable one
  project, close the Mac window and trigger a new request. Check privacy
  and duplicate suppression. Resolve a second wait during quiet hours.
  Restart with an existing request and verify it stays quiet. Disable alerts,
  remove the webhook and revoke the test URL in Slack.
- [ ] **Inspect and supervise.** Reopen a saved report and long diff. Replace
  the result after a line comment. Check the Mac-only route for selected
  inputs. Try an offline idea, a changed base, a draft schedule, authorized
  Chat and task controls. Chat must not send Manager guidance.
- [ ] **Confirm delivery and recovery.** Inspect each outgoing commit. Change
  the PR head after review. Verify separate authorizations and that only the
  Mac runs Git. Check an uncertain outcome on the Mac before acting again.
  Switch to Tailscale last. Refuse the wrong peer. Revoke access and verify
  both routes stop. Repeat after sleep, restart and loss of Wi-Fi.

## Mac walkthrough

Use the [PRD regression cases](../PRD.md#hands-on-regression-checklist) for
expected results. Keep existing navigation available until its replacements
cover the same actions in the installed app.

### Desktop background checks

- [ ] **Measure process starts.** Use one desktop and an isolated instance on
  the same Mac for each build. Compare service only, deliberately stopped with
  the app open, online idle and active work. Start with 30–60 minutes per case.
  Separate builds and hook bursts. Attribute helper and inspection starts to
  their parent and operation. Record verification time and bytes read, CPU,
  wakeups, memory, descriptors, sockets and available port counts. Investigate
  persistent growth or another restart before proceeding.
- [ ] **Reconnect.** Drop an idle connection, then add a request on the same
  service. Check for one alert. Repeat across a new boot, wake, missed
  snapshots and delayed Slack delivery. Verify prompt clicks, login changes,
  interrupted setup and independent shutdown confirmation. No pending action
  should run again.
- [ ] **Unattended work.** After focused checks pass, repeat approved 8–12 hour
  runs on the exact installed build with idle and active periods. Compare
  alerts, delays, unrelated progress and **While away** to actual outcomes.
  Record observed hours, build and workload. These checks cannot identify the
  cause of a kernel panic.

### Resource and Stop baseline

Use a disposable account and a private absolute data directory on one Mac.
A separate `--data-dir` still uses the account’s Library for recovery records
and app preferences. Keep credentials, other builds and hook traffic out of
the trial. Label synthetic workloads and isolated build changes.

1. Save the commit, binary hashes, hardware, service profile, workload,
   sampling interval, results and exceptions under `.local/qualification/<build>/A2/`.
   Start `AGENTPANE_BASELINE=1 agentpane serve --data-dir "$ROOT"`.
   Drain standard error continuously. Retain only the `agentpane_baseline`
   JSON summary emitted on exit. Never retain prompts or terminal content.
2. Run the four background cases above for 30 minutes each. Use one desktop
   pointed at the same root. Repeat online idle and active work with the host
   variable unset. Match the queue, output rate and child count. Sample host,
   desktop and children separately. Compare queue state and resources after
   drain. Record helper starts and inventory and PID checks by purpose.
3. Start a fresh root and host for each trial. Once warm, issue one new
   operation against one known target. Time **Pause now** from the desktop
   and with
   `agentpane progression --data-dir "$ROOT" control --task "$TASK" --expected-version "$VERSION" --operation-id "$NEW_ID" --action pause_now`.
   Run five trials per route and counter setting. Record monotonic client
   time, including failures. Run five separate service-drain trials per
   setting with `agentpane stop --drain --data-dir "$ROOT"` and confirm host exit.
4. Allow **1,000 ms** from a complete task Stop frame to the full reply.
   A person needs prompt feedback before deciding whether to try again.
   Verify a successful reply against the durable receipt. Count proven
   precommit refusals separately. A timeout, uncertain result or error after
   commit misses the deadline. Check saved state before retrying.
5. Match the attempt and session. Separate permit and store waits, SQLite
   acquisition, commit, reply, signal and observed exit. With counters on,
   use the successful `pause_now_commit` and Stop frame end times, then
   `session_interrupt` end for signal delivery and `session_exit` start for
   observed quiet. Its end confirms persistence. Keep the actual order if
   exit preceded reply. Confirm quiet process groups, terminal drain and
   settled queue. Record each latency and maximum. The deadline excludes
   child exit. Phone **Pause after role** is a separate control.
6. In a disposable diagnostic build, delay the permit, store lock, SQLite
   acquisition, process scan and child exit one at a time. Verify the
   matching interval grows. Summary times are monotonic microseconds.
   Check `in_flight`, `overflow` and `contended` before using event times or
   percentiles. Exclude timings with missing or ambiguous critical markers.
   Keep counts and failures. `store_lock` includes the task-specific waits
   and keeps totals only. Desktop and CLI status polls share one wire request.

### Queue, actions and sessions

- [ ] **Shell.** Add, relink, archive and switch projects. Test Help, Back,
  offline mode, incompatible data, storage problems, restore holds, updates,
  unsent edits and unconfirmed requests. No hidden warning should look clear.
- [ ] **Queue.** Search and filter across projects. Verify counts, multiple
  decisions per task, earlier blockers, folder warnings and checks without
  a task. Leave a wait unchanged overnight. In While away, distinguish
  never started, attempted and finished work while independent tasks run.
- [ ] **Decisions.** Find pending and past decisions. Request exploration or
  revision, approve the plan and authorize files separately. Exercise Single
  agent resume, guidance edit and cancel, stale replies, sensitive requests,
  one-time, run and project rules, denial, revocation and separate service checks.
- [ ] **Recovery.** Pause now and after a step, step once, continue, retry,
  cancel and stop verification. Reconcile a lost launch or reply, a workspace
  reservation and a confirmed process. Preserve unsent edits. Require a
  separate choice for a new paid attempt when exact resume is unavailable.
- [ ] **Review.** Exercise feedback, rework, follow-up, a fresh plan,
  extending a budget and accepting with exceptions. Require consent before
  replacing a failed reviewer. Keep independence, prior charges and holds.
- [ ] **Running.** Try Single agent and TRIP with one and two columns.
  Expand and restore equal-height panes. Verify off-screen output, page and
  terminal scrolling, Take keyboard, Finish typing, escape, reconnect and
  rejection of input after handoff. Never give a waiting placeholder a terminal.
- [ ] **Session details.** Open setup, ended and unavailable sessions. Inspect
  recorded output, paging, usage, prompts, trust, failure, cmux attachment,
  checkpoint and progress. Try wide characters, combining marks, cursor
  movement and split line endings in Watch and History. Distinguish private
  notes from agent instructions.
- [ ] **Shell controls.** Exercise the menu bar, notification routing and denial,
  project switcher, Settings, +, Quick add without a project and shortcuts for
  create, find, refresh, navigation, save and confirm. Preserve edits and input ownership.
- [ ] **Mac appearance.** Confirm Argus Prime in the window, menu and About.
  Check Jade on a fresh install. Switch to Vermilion and Periwinkle offline.
  Verify the running Dock, menu symbol and distinct stopping and attention
  badges. Check first setup, empty Queue and filtered results. Quit and
  confirm Jade in Finder and the closed Dock.
- [ ] **Upgrade.** Reopen usual and explicit folders. Confirm the same
  service, saved choices and `agentpane` command. Check all six Classic
  themes and icons independently, including Flare. Switch away and back.
  Check System, Light and Dark after reconnect, relaunch and Start fresh.
  Verify focus order, keyboard, VoiceOver, large text, small
  windows, scrolling, contrast and text cues. Keep decisions distinguishable
  from terminal and diff colors. Change all four density settings and
  verify earlier choices and independent font settings in open windows.
  Use the keyboard and VoiceOver at narrow and wide sizes and with larger text.
- [ ] Resize, hide and restore Queue. Relaunch, move to a smaller screen and
  return. Restore automatic width for one density only. Collapse each group,
  open an urgent task from a long list and refresh during a live session.
  Check that the selected task and keyboard owner stay current.
- [ ] Mix priorities within a wait type and include denied and overdue waits.
  Keep global holds visible and blocked tasks waiting. Set priority on a new
  task, change it before the first attempt and check that cards, Ideas and
  templates show a read-only value. Check the phone Inbox across two pages.

### Setup, tasks and history

- [ ] **TRIP 0.19.0.** In an empty data folder, add a project and check a
  team. Compare saved, local and paid checks. A stale saved result outside
  the approved list needs a new decision. Start two tasks and confirm that
  changing an assignment on one leaves the other unchanged. Inspect the
  Manager’s [Explorer decision and report](WORKFLOWS.md#how-agentpane-runs-trip).
  Verify that skipping exploration on size alone preserves all review limits.
- [ ] **Service and recovery.** Test [Start fresh](OPERATIONS.md#start-fresh-and-retained-data)
  from Settings and offline recovery. Verify Keep old data, a matching older
  build, an explicit folder, shutdown refusal, interrupted deletion and
  return without replay. Check login, appearance, saved teams, safety passes
  and signed withdrawals. Exercise install, real login, restart, diagnostics,
  backup, restore, supported import and uninstall with disposable data.
  Inspect an exported diagnostic copy for task text and private access details.
- [ ] **AI tools and Saved teams.** Test a missing CLI, trust, local checks,
  usage limits, signed updates, withdrawals and cancellation. Compare eligible
  free setup with a separately approved paid check. Resume interrupted setup.
  Create, duplicate, edit, archive and restore a team without changing saved tasks.
- [ ] **Tasks.** Paste and preview ideas, save without setup, recover local
  drafts, resolve stale edits and edit a queued task. Check priority, workflow,
  folder, effort, checks, dependencies and access. Verify a Single agent
  request used as its finish line. Distinguish saving, preparing, queueing and starting.
- [ ] **Up next.** In a Manual queue of five, start the sixth task only.
  Test double submission, a lost reply, withdrawal, reorder, preview, counters,
  limits and held checks. Repeat with Automatic and inspect the reason for each wait.
- [ ] **Templates and Schedules.** Save a template with an exact team,
  review required checks, edit and archive it. Change time zones, pause and
  resume a schedule. New occurrences create drafts only. Older grants stay inactive.
- [ ] **Project settings.** Review the folder, branch, saved guides, test
  suggestions, defaults, setup history, reminders, permission rules and
  memory preferences. Change a selection before confirmation and verify refusal.
  Try a folder with an equivalent physical path. Interrupt setup and check
  that recovery preserves unrelated files and explains any missing record.
- [ ] **Task detail.** Open Overview, Changes, Reports, Activity, Context
  and past decisions. Check earlier attempts, access revocation, evidence for
  each requirement, media, repeated or missing checks and a regression draft.
  Test a stopped Implementer switch and reject a stale checkpoint.
- [ ] **Changes and Report windows.** Perform the [revision checks](#saved-diffs-and-reports)
  in both workflows. Keep the main window and unsent feedback usable.
- [ ] **Done and History.** End work with a blocked dependent. Try Start over
  and check one new draft. Verify archive, restore, supported deletion, activity,
  saved filters, search, usage, comparisons, recording export and paging.
- [ ] **Memory.** Exercise notes, lessons, ledger filters, version comparison,
  corrections, approved guides and ordered references. Run [memory checks](#project-memory).
  Check General and Notifications settings separately.
- [ ] **Chat.** On a supported build, try each folder choice, persistent
  warnings, normal CLI sign-in, Unicode, Send, Escape and switching. Disconnect
  during Send and check no replay. Exercise recording gaps, quota warnings,
  history, sleep, logout and quit. Keep Chat out of task slots and task context.
  Keep unsupported Chat providers and Ask separately unavailable.
- [ ] **Delivery.** Exercise the [worktree and PR checks](#worktrees-and-pull-requests)
  with both an independent and a dependent task.

## Provider checks

Follow [Watch](TASKDECK_MANAGER.md), the [compatibility guide](PROVIDER_COMPATIBILITY.md)
and the [permission signals](PERMISSION_SIGNAL_MATRIX.md). Record the installed
executable, model, effort, workflow and folder for each case.

- [ ] **Interactive Managers.** Check Claude Code and AGY Neon separately
  on mixed teams. Recheck a supported Codex Manager. Start and resume,
  handle folder trust and missing tools, ask an idle question, steer an active
  turn, return the keyboard and interrupt a connection. Verify Explorer,
  plan revision, new candidate, review and final handoff. Confirm the next
  task starts only when eligible. Record independent review per build.
- [ ] **Writer decisions.** In a disposable Claude Single agent workspace,
  allow one file write once and deny another through AgentPane. Verify both
  replies, first file contents, second file absence and no persistent rule.
  Distinguish native resolutions from delivered replies, still-actionable
  requests, unknown outcomes and grants. Count a native resolution only once.
- [ ] **Unattended work.** Test a sign-in or permission wait before the first
  model call, a provider-only prompt, missing approval and lost contact after
  submission. Inspect Watch, Needs you and While away. A quiet session cannot
  establish progress. Test another eligible task and the user’s notification path.

### New CLI versions

R11 is proposed. Existing free local checks and exact withdrawals still apply.

- [ ] For Claude and AGY, prove which terminal, tool, child-process and resume
  signals are reliable. Require consent for each paid test. Use one fresh
  and one resumed turn in a disposable folder. Check working positive controls,
  matching tool requests and outcomes, protected data and control-channel isolation.
- [ ] An unexpected access fails the test. Missing evidence or incomplete cleanup
  is inconclusive. Limit a pass to that build and identical rules, check expiry
  and signed withdrawals, and verify the declared version range and model sent.
  Retain maintainer qualification when evidence is inadequate. Check Codex’s
  sandbox separately. A Chat result gives no task-role approval.

## Saved diffs and reports

- [ ] From Queue, open a large result and switch between the embedded
  comparison and its separate window. Check the same selected file, notes
  and Viewed state. Test directory filters, wrapped lines, local folds,
  jumps across pages, shortcuts while typing, and a changed revision.
  No open, close or Viewed action can accept, repair or publish a result.

- [ ] Open View changes from the task and review screen. Inspect a file beyond
  the first 100, an original-folder edit, a binary, a deletion and a replaced
  result. Try split and unified views, search, wrap, context, font, syntax and
  whitespace. Export patch and copy where offered. Check omitted files.
- [ ] Save comments, restart, request rework and compare Since last review.
  Preserve old notes on their revision. Try a follow-up draft with an unavailable
  writer. Opening or closing a window must leave files and approvals unchanged.
- [ ] Open Markdown and HTML from results and Reports. Check Overview’s TRIP
  reports, tables, code, search, source, Finder, external opening and exports.
  Submit a revision with the same name. Restart and clean up the worktree.
  Reopen both saved versions with the right revision and author.
- [ ] Try missing, out-of-project and escaping paths, scripts and remote content.
  Keep previews inert. Verify interrupted delivery and unsent notes after recovery.

## Project memory

- [ ] In [project memory](TASKDECK_LEDGER_DELIVERY.md#manage-project-memory),
  verify eligible lesson delivery in both workflow directions and across
  providers. Check the actual receipt, independent verifier exclusion and
  handling of a changed file, different project or unconfirmed delivery.
- [ ] Correct or stop using a lesson between roles. Recheck older citations,
  rework, retries and approved guides. With sensitive or misleading input,
  missing evidence or a slow index, keep ordinary work and explicit notes
  available without extra model calls, added authority or withdrawn hints.

## Worktrees and pull requests

Use the [delivery guide](TASKDECK_LEDGER_DELIVERY.md#delivering-a-result).
Use a disposable remote and explicit approval for live operations. Record
simulated GitHub, actual GitHub and real signing as separate outcomes.

- [ ] Try the project branch and a draft override. Move the branch before and
  after reservation. Check private setup and selected staged versus working
  versions. Preserve the open checkout and index. Confirm one input commit,
  one commit per changed review round and none for an unchanged retry.
- [ ] Test supported hooks and signing, rejected or changed hook output,
  a locked index and interruptions. Verify binary and executable changes,
  [size limits](TASKDECK_LEDGER_DELIVERY.md#file-limits) and private exclusions.
  Accept locally and confirm no push.
- [ ] Review every outgoing commit, visibility and target. Require selected
  inputs on the remote target and separate consent to share them. Test
  create, update and merge approvals, a changed head, CI and review rules,
  moved target and external merge. Reconcile uncertain operations without replay.
- [ ] Leave a managed task open and change its local target in Git.
  Check that the notice updates with no task edit, duplicate alert or Git
  process on routine refresh. Repeat during an open comparison. Return to
  the original target and check the displayed commits again.
- [ ] Advance a shared target during a code review. Let the verdict settle,
  open **Review target changes** and verify a clean combination and a
  conflicting change. Move the target again before the next paid step.
  Confirm that the saved result survives and old approval cannot be used.
- [ ] Compare an unchanged target after code approval. Have final review
  request a correction. Confirm the repair can reach the same code reviewer
  with its own allowance. Close an unanswered paid recheck, compare again
  and select **Keep on hold**. Choose **Release target hold**. Verify the
  charge remains, no verdict appears and no work starts until authorized.
- [ ] Use one task slot with a linked TRIP repair. Add one missing code review,
  then raise the total limit separately. Confirm that neither starts work.
  Reopen, cancel an unused draft and try a replacement through **Queue task**.
  Confirm the original branch remains and only the replacement can spend.
  Verify Full access ends on the original. Withdraw a Start request or
  revoke access on a queued replacement. Check that a new attempt needs
  new authorization.
- [ ] Inspect and record a local squash. Verify the actual effects on the
  dependent branch. Revert a file and check the hold. An interrupted PR
  stays unconfirmed until the Mac can establish the remote result.
- [ ] Test two Original folder tasks, a separate parallel task, both directions
  of Run alone, capacity limits, released review slots and rework. Check worker
  capacity, conflicting Git operations and independent progress. Dependents
  must wait for the merged change in their own starting commit.
- [ ] Check [cleanup](OPERATIONS.md#review-workspace-cleanup) after merge, End
  and discard. Try an unexpected file, a substituted path, active use, a
  pending phone receipt and a restored backup. Preserve branches, merge
  evidence, reports and decisions. Never revive old approvals or delete a remote branch.

## Before removing Original folder

Keep both folder choices until the owner accepts real projects covering Chat,
setup and ignored files, selected inputs, parallel implementers, branch movement,
PR updates, recovery, cleanup and retained history. Finish or end outstanding
original-folder tasks before any approved retirement. Do not convert them silently.

## Before beta

Until the owner approves beta, keep incompatible data in its original folder
with a matching build. For beta, establish the supported upgrade baseline,
verify automatic backups before updates and optional schedules, interrupt an
upgrade and restore an older backup. Confirm tasks, history, memory and pending
operations remain consistent. Verify distribution and signing independently.
Run the [package materials check](BUILDING.md#package-contents) and review
any dependency flagged for missing license text before distribution.

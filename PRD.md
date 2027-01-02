# AgentPane product requirements

AgentPane lets me give an agent a job on my Mac, decide where it can work,
follow its progress and keep or reject the result. I should be able to
answer four questions at any time.

- Which project, files and agents are involved?
- What has actually happened, and what will happen next?
- Is anything waiting for me? What can keep going while I am away?
- How do I stop, recover or finish without losing my work?

These are the promises we test when changing the product. Some agents and
versions support fewer choices. The [current limits](#current-limits) are
gaps or conditions to explain to the user. They do not retire a promise.

### Find my work

I can move between Queue, Tasks, available Chat sessions and Memory in
one main window. Changes and Reports can open alongside it. Quick add
has its own space at the top right. I can use the keyboard, VoiceOver
and larger text without losing access to an action.

I can choose Comfortable, Trim, Compact or Dense in Settings → Appearance.
Compact is the default when I have no saved choice. I can resize or hide the
Queue list. Each density remembers its width until I restore automatic sizing.

In Argus Prime I can choose Jade, Vermilion or Periwinkle for the accent
and running Dock icon. Jade is the default on a new Mac. If I saved an
earlier theme or icon, I start in Classic. Returning to Classic restores
my separate choices. Mode and density stay independent of the theme.
The decision highlight tells me where I need to act. Terminal output and
diff colors keep their meaning across themes. Color alone cannot carry a
decision or warning.

I can choose Folio Dark with 13 or 15 pt text independently of density.
Folio opens Queue as a full list with Running first. I can open an item,
watch a live task and return to the full list. A direct link still opens
its item. Choosing Ordinary restores my saved colors and text sizing.

On Android and iPhone I can change the accent before pairing or offline.
Each phone follows its own light or dark mode. If the icon cannot change
yet, I can see which colors apply and finish editing before I try again.

## 1. Get ready without spending credits by surprise

I can open an existing Git project and see its real folder, starting version,
setup status and tasks. I can work with one agent without setting up a team.
I can save a team and choose it again. Each task keeps its own choices even
if I later change the defaults.

I sign in with each provider through its own tool. AgentPane tells me
separately whether it found the tool, recognizes its version, sees my sign-in
and has checked the features I want. A local check should be safe to run
without asking an AI to do any work. Before a paid check I see what it
will do, where, with which account and how much it can use.

For a supported agent in a separate workspace, I can finish setup with
local checks and spend credits on the task itself. I can see whether the
agent is ready to try, has delivered a result on this task or passed an
independent check. An unexpected response pauses the affected work. I can
inspect the result before deciding whether to try again.

## 2. Describe the job and choose who does it

I can open **Quick add** with ⌘N from any project or from **All projects**.
One line is enough to save an idea. I can also paste a list and review the
items before saving. In **Tasks → Ideas** I can finish the request, choose
a project and use **Run with…** to pick an agent or a team. For a single
agent, I can use the request itself as the finish line.

I can set priority in **New project task…**. To change it before the first
attempt, I open the task and choose **Task settings → Edit task**. For an
idea, I create a draft first if I want to change its priority. Starting
directly uses the saved priority. The Queue and Inbox
show the reason for a wait. Higher priority comes first within the same
kind of request. Raising priority cannot bypass a dependency.

Saving can’t start work. Saved ideas live in the selected instance. Unsent
edits stay on this Mac. If I lose the reply, I can check which ideas were
saved or turned into tasks without creating a second copy. Before starting
I see the agent or team, folder, checks and any full access.

- **Single agent** lets me choose a tool, model and effort in project
  setup. I can select a saved agent for a task, choose checks and review
  the result without a team planning process.
- **TRIP** lets a Manager coordinate exploration, planning, implementation,
  review and a fresh final opinion. I can see who does each job, which
  model they use, what they concluded and where they disagree. A message
  cannot change the assigned team. Before a paid check, I can see which
  roles may use credits and which results can be reused. With Astra 6.3
  and Opus 5.6 I can switch between Medium and High for an otherwise
  unchanged role. I can see the effort tested and the effort I selected.
  I can also select Astra 6.3 Ultra for a TRIP role on a supported Codex
  installation. This effort needs its own check and stays selected on resume.

I choose which project guidance, files, prior findings and checks apply.
I can inspect the information sent along with the task. Advice in a document
cannot give an agent permission to act. Changing the request, team or files
after review must bring affected decisions back for review.

I can reuse task text, agent settings and checks in a template. A schedule
creates drafts for me to review. Changing the template does not change
drafts or schedules I already approved. I can find a lesson from an earlier
task, check its source, correct it or stop using it. Private conversations
stay separate from shared project history.

## 3. Choose where work happens

Each new managed task uses its own Git worktree and task branch. This
applies to Single agent and TRIP. I choose a project’s default local branch
and can change the starting branch for one task. I see the commit and can
review setup steps, individual ignored files and specific staged or working
versions of unfinished edits. Unselected edits and my index stay in my
checkout. Recovery and rework keep the agreed starting point.

Personal CLI Chat can run in my original checkout while a managed task
works in its separate worktree. I can edit my files and make commits.
Linked worktrees share Git references. A branch change can invalidate a
review. Check the checkout, branch and reviewed result again before acting.
Leave my work in place and explain any hold. Never open a managed worktree
as a personal terminal or silently change folders.

**Run alone** waits for other managed tasks in the project and keeps
their places free while it runs. If I allow parallel work, eligible tasks
can share the project up to its limits, each in a separate worktree. The
app tells me which task or limit is holding up a start.

## 4. Set limits and step away

I can choose **Manual** or **Automatic** for each project. **Queue task**
uses that setting. **Start** asks to run the selected task even if five
others are ahead of it in a manual queue. It leaves those five alone.
I can see what is holding my request up and withdraw it before the task
starts. **Prepare only** still pauses the selected task for me.

I can see the order, the limits on starts and simultaneous work, and what
would stop the queue. I can hold new builds and tests, pause new starts,
or stop a specific task.

I can limit running tasks across the app and within each project. Both
start at two. A separate task waiting for review or a PR decision frees
its place only when its processes have stopped. Its branch and workspace
stay reserved. A repair needs a place again. I can also limit provider
sessions and Managers. Leave room for a worker and give eligible projects
a turn. Lowering a limit never interrupts work already running.

I can review a single request or, where available, give **Full access for
this task** within stated limits. I can revoke it. My decision does not
authorize another task, a different folder or a permanent provider rule.
AgentPane must respect separate provider decisions about sign-in, folder
trust and tools.

I should only have to approve the same scope once. When an approved agent
asks AgentPane to run another covered command, reuse the task decision and
record what it allowed. If it asks for more access, explain what changed
and who needs to approve it. A one-time decision stays one-time. Revoking
access must stop a pending approval from being delivered.

**The overnight test.** Before I leave, show known blockers and actions
that may still need me. If an agent never starts, show that separately
from an agent working or waiting for input. Show the last confirmed progress,
when the wait began, what is blocked and how to continue or cancel. For an
unrecognized wait, say what is unknown and let me inspect the session.
Alert me to supported requests when notifications are enabled. Keep unrelated
eligible work moving within my limits. When I return, **While away** should
distinguish work completed, work attempted and work that never started.
Silence is never approval or evidence of success.

**Optional Slack alerts.** I can choose projects and events for a private
channel in [Slack settings](docs/OPERATIONS.md#slack-alerts).
Alerts start off. I can send a generic test before enabling them. I choose
which projects can share names, titles or fixed summaries. Quiet hours
defer new waits and resolved requests drop out. The Mac checks current
work before sending. I still answer and approve in AgentPane.

### Start over safely

I can open Start fresh from Settings or offline recovery. I see both folders,
active work, results awaiting a confirmed merge, saved requests, drafts and
known backups.
Unavailable information is clear. Keep is the default. The app verifies the
stop before switching and can tell me what happened if the reply is lost.
Deleting verified items takes separate confirmation. I can review remaining
work after an interruption. An explicit launch leaves my usual folder alone.
If an older offline workspace lacks a verified shutdown, I can open a
separate window with an empty folder and reopen it later. This leaves the
old service and its data alone.
Retained data can include earlier chat text. A reset preserves appearance,
saved teams and my login preference. I can clear Mac-wide safety passes.
Signed withdrawals stay in force. New projects need their own checks.

## 5. Follow, steer and finish the work

I can see the current step, session, decisions and progress on the task.
I can open a running task in Queue and see its live sessions together.
One task owns each grid. Panes have equal heights and use one or two
columns as space permits. I can keep a single column or restore automatic
layout. I can expand a pane and restore the grid.
I can tell a private note from a message that will reach an agent.
I can review a supported permission request beside the terminal that
raised it. I see which session owns the request, what it asks for and
which answer I am about to send. If someone answers elsewhere or the
session changes, my old confirmation can’t answer a different request.
I can tell a saved decision from delivery and from the command’s result.
I can scroll without sending input. Take keyboard lets me type in one eligible
session. Finish typing or ⌘. gives the keyboard back. Closing the viewer
leaves the job running. After a session change, input for the old session
must never reach the new one.
The app tells me whether guidance is queued, delivered or acknowledged.
Before accepting a result, I can choose **End task…**. I see the affected
tasks and what happens to my files. I can keep the workspace or start
over with a new draft. AgentPane checks that processes have stopped,
keeps the history and leaves any pull request unchanged. Changes already
made in the original folder stay there.

In **Chat → New chat**, I choose between three experiences. Each leaves
task places free. Terminal text stays out of task context and project memory.

- **Claude session** opens my installed CLI. I can use my sign-in, skills,
  commands, tools and the CLI’s own prompts. I see which build, model and
  effort are supported. I can ask Claude to continue the same conversation
  in the same folder, with no fallback to a fresh conversation.
- **Workspace terminal** starts my login shell. It needs no model.
- **Text-only chat** lets me choose a supported model and effort. I review
  each message before sending. I can pause, save or delete its recording.
  I see gaps or storage limits before relying on a saved conversation.

For a personal terminal, I review the starting folder, program, environment
and account access before confirming. I can use my original checkout. My
commands can affect other files and shared Git history. I take the keyboard
to type and release it to use app controls. Program prompts belong to the
CLI. They grant no task permission. The app keeps no recording of either
personal terminal. Claude and my shell may keep their own history.

I can reconnect to a running chat. Uncertain input is never replayed.
If a Close reply is lost, I can check its status. My folder remains held
while tracked work is still running or exit is uncertain. A normal exit
needs no extra approval. Detached jobs may continue.

In a project chat I can group requests I enter, choose prerequisites and
save a plan for review. Approving one version records my decision.
**Create selected drafts** puts editable Ideas in the same project. A
later plan keeps my edits and the original links, even after rejection.
I can return to the decision from an Idea or task. If a prerequisite is
missing, I see why conversion is on hold. Only a separate **Create draft**
action turns an Idea into a Backlog task.

TRIP helps me decide. It should never trap me at a review limit. New tasks
allow up to five plan reviews and five ordinary code reviews automatically,
stopping on approval. If reviewers disagree or the allowance runs out, I
can inspect the work, extend reviews, ask for corrections, waive a
recommendation or accept the saved result with exceptions recorded. If a
reviewer fails, I decide whether to start a replacement on the same revision.
I can start a fresh plan. A skipped or failed check stays visible. Waiving advice
does not grant access to files or turn a failed check into a pass.

### Share selected information with a local tool

I match a request code and review one project in the Mac app. I can
limit a local command or MCP client to the project name or include tasks.
I can choose task attempts, tool decisions, agent sessions, workspaces
and past check results separately. I can approve search or structured
export independently. I can inspect each category and stop sharing.
Access ends when the approved information changes, time runs out or the
connection closes. My messages, project knowledge and reports stay private.

### Check in from my phone

I can opt in on an awake Mac, pair one Android phone or iPhone on the
same private network and see only selected projects. I can separately
allow Manager guidance and one-time tool decisions. I can see when a
request still needs the Mac, when an answer is uncertain and when it is
safe to act. If the Mac saved my decision but delivery is unknown, the
phone tells me both facts. A changed guidance message stays unresolved
until I check it. Removing a reminder never resends an answer. I can
revoke the phone or turn off access from the Mac.

With the relevant grants I can catch up since my last review, opt into
private alerts, use a widget and inspect saved work and agent output.
I can comment on a reviewed line or have a separate conversation without
directing a running task. I can save an idea offline, create and start a
task separately, schedule drafts and pause eligible work.

Before I queue an eligible task I see the starting branch, its current
commit and the task branch. If the branch moves before I confirm, I review
it again. When the Mac reserves the worktree, it can use that commit or a
later one that includes it. A branch rewrite that drops my confirmed
commit puts the task on hold. I see how many places this project is
using and its limit. Other projects share the app limit. I use the Mac
for returned drafts. When I select staged or working edits, I also use
the Mac to start the task, inspect its diff and publish the result.

For an eligible accepted result I can inspect each reviewed commit and
the combined changes. I confirm pushing those commits, opening or updating
the pull request and merging the approved pull request separately. My phone
sends each approval to the Mac, which checks the revision and performs the
action. If I cannot review the complete change on my phone, I finish
on the Mac.
An uncertain action stays visible until checked. I can switch to a configured
Tailscale connection without expanding my permissions.

## 6. Recover without guessing

After a restart, lost connection, provider limit or interrupted action, I
can tell which tasks and sessions survived. Show me the last confirmed step
and the safe options for continuing, changing agents or stopping. Keep
drafts, decisions, reports and existing edits. If the app cannot tell whether
an action ran, it must resolve the uncertainty or ask me before repeating it.
Do not release a folder to another writer while the previous one might
still be active.

## 7. Decide what to keep

I can review changes in Queue or in a separate window. Both show the
same saved comparison, selected file and feedback. I can mark files
Viewed and return to the places that still need review. A new result
starts with a fresh checklist. Opening a diff or marking a file Viewed
does not accept the result, approve a repair or publish changes.

I can compare the result with where it started, inspect checks against my
expectations, read reports, leave comments and ask for revisions. I can
tell which changes predated the task. I can accept a specific result.
Accepting records my decision. It never automatically commits, merges,
pushes or publishes my work.

For a managed task I can see the starting branch, the commit used to start the task, the task
branch and the local commit at each review. An unchanged retry keeps the
same commit. Work stays local through review and verification.

If I selected unfinished edits, show the local input commit separately
from the agent’s work. I can see each selected version in the outgoing
history even if a later change removed it. Before publication I have to
approve its inclusion. Verify those exact inputs on the current remote
target. A local commit alone is insufficient.

If another task moves my target branch, let the current round finish and
save its verdict. At the next decision point I can compare the saved work
with the new target, review the combined files and choose whether to run
checks in a private copy. If I need a repair, show the reviews still available
and the smallest increase needed. Let me keep the task on hold. If the
target is unchanged, I can lift that hold on the same saved work. Reviews,
charges and other pauses stay in place. I decide separately how to continue.

I can preserve an accepted result and review a linked TRIP replacement.
Show which work came from the earlier task, which files conflicted and what
still needs review. Starting a replacement, approving the comparison,
accepting a result, opening a PR and merging it each need their own decision.
For a verified change of target, confirm the branch push and PR creation
separately. If either commit changes, show me the changes and ask for a
fresh decision.

I can keep the result local. For an unchanged target, I can choose
**Push and create PR** after reviewing the repository, target branch,
outgoing commits, files and PR text. I approve later updates separately.
Tell me which steps succeeded. Did my branch reach GitHub, did a PR open
or did the change merge? I can review the PR, request changes or approve
a merge. If the head or effective change
moves, I must see the new review before I decide again. If an operation
stops, the app must show what it confirmed and which steps remain
uncertain. I can find past decisions and saved reports after cleanup.

After a verified merge, AgentPane can remove a worktree when it can prove
ownership, confirm work stopped and account for every file. I can inspect
leftovers, review unexpected files and decide what to remove. Show what
I lose and keep before I delete an ended task’s workspace or discard an
unmerged result. Keep the branch, history and evidence. A discarded
result cannot be published or satisfy a dependency. Restoring a backup
cannot restart discarded work or repeat a push.

Private conversations, credentials and unrelated project data should stay
out of notifications and shared diagnostics.

## Current limits

- Availability depends on the installed provider, model, job and folder.
  A check in a separate workspace does not prove the original folder works.
  See [provider compatibility](docs/PROVIDER_COMPATIBILITY.md).
- **Full access for this task** applies only to eligible task worktrees.
  A personal terminal grants no permissions to a managed task.
- A Mac that sleeps cannot keep local work moving. A provider can ask for
  input inside its terminal. The app cannot guarantee detection or a
  notification for every such prompt. Open **Watch** to inspect a quiet
  session. Reliable identification of all overnight waits remains a goal.

## Hands-on regression checklist

Use a disposable project. Record the app and agent versions, workflow,
folder, expected result and what you observed. Mark untried cases openly.

| Check | What to try | What must happen |
| --- | --- | --- |
| 1. Setup | Open a project with one signed-in agent and one unavailable agent. Repeat local checks. | See the reason for each unavailable feature. No paid work starts. The usable agent still works. |
| 2. Drafts | Save an idea without a project. Paste three lines, uncheck one and save. Choose a project, try Single agent with no finish line, then switch to TRIP. | The saved list contains only the selected items. Unsent edits stay on this Mac. I can review the finish line. Nothing starts. |
| 2. Start | Queue five eligible tasks in Manual. Select the sixth. Choose Start, withdraw while waiting and try again. | I see the choices and cost warning first. Only the selected task starts once. The project stays in Manual. |
| 3. Managed work | Leave staged, unstaged and new files in my checkout. Start both workflows without selecting those changes. | Each managed task works in a separate worktree. My files and index stay unchanged. |
| 3. Parallel | Allow two tasks to share a project. Queue a third with Run alone. Restart during the wait. | The first two need capacity and separate worktrees. The third identifies its blocker and waits for the project. |
| 3. Personal terminal | Use my original checkout while a task works in a separate worktree. Move the target branch after reviewing a result. | Personal edits stay in place. The task must refresh stale evidence. A personal terminal cannot claim the task worktree. |
| 4. Away | Leave a permission unanswered before launch and another during a session. Queue independent eligible work. Return after a pause. | Identify each wait, show what actually ran, allow independent progress and offer a safe next action. Record any invisible terminal wait as a gap. |
| 4. Limits | Set a start limit, revoke task access and pause the queue. | Show which tasks can continue. Respect all limits without cancelling unrelated work. |
| 4. Reuse | With Full access, request two ordinary builds with different tool options, then ask for more access. | Covered commands do not ask twice. Extra access needs a separate decision. Other tasks inherit nothing. |
| 5. Reviews | Reach the plan or code review allowance. Extend one review, then waive a recommendation and inspect the result. | I can finish. The record distinguishes my decision from independent approval. |
| 5–6. Control | Take and return the keyboard. Disconnect during a request, reopen the app and cancel. | No duplicate submission, guessed permission or second writer. Existing edits remain available. |
| 5. End | End a task that has a dependent. Choose Start over and reopen the app. | I see both tasks before confirming. I can find the history, the blocked dependent and one new draft. Nothing applies. |
| 5. Chat | Choose Opus 5.6 Medium. Send twice. Open a second chat with a different selection. Switch the CLI account. Reconnect, pause and resume recording. Cancel a lower limit. Disconnect during Send. | Each conversation keeps its model and effort. An account change alone never stops Chat. No automatic resend. Gaps are visible. Cancel preserves saved output. No task place is used. |
| 5. Chat plans | Group four requests into three Ideas with one prerequisite. Approve, then create. Lose the reply, reopen and check it. Edit one Idea, reject another and revise the plan. | Approval creates no drafts. Rechecking or retrying returns the same three IDs. Edits and rejection survive. Converting the dependent waits for the prerequisite task. Nothing starts. |
| 7. Starting branch | Select `release/2` in a project with staged and unstaged edits on `main`. Override it on a draft, then change the project default. Move the draft’s branch before and after reservation. | The draft remembers my choice. The task can use a newer commit with the same approved inputs until reservation. It keeps that commit through rework. My files, branch and index do not change. |
| 7. Delivery | Inspect two review rounds, retry a round, accept the result and reopen. Review and approve the PR, request changes, review the update and approve merging separately. Interrupt one step. | Each changed round has one local commit. No push precedes my approval. A different revision invalidates the old approval. The app checks the actual PR after an interruption. Dependents wait for the merged change in their own starting commit. Reports and decisions remain readable. |
| 7. Selected edits | Give one file different staged and working versions. Choose one and change it before starting. Review again, then edit it in the task. | I have to review the changed input. The agent diff starts at my selection. My index stays untouched. Publication needs the exact input on the remote target and my approval. |
| 7. Cleanup | Add an ignored file after review. Try cleanup, replace the worktree at the same path and restore an earlier backup. | Unexpected content needs my review. A replacement remains untouched. No work or approval comes back to life. |

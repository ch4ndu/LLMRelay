# Project memory and accepted changes

Open a card from the board. **Overview** shows the request and decisions,
**Changes** lists saved files, **Context** shows the project
history and **Activity** shows the timeline. Use [Watch](TASKDECK_MANAGER.md)
to follow live sessions.

## Shared project history

Choose a project and open **Memory → Ledger**. Search by file name, task,
agent or text. Use the calendar to limit results to one local day. **Older
entries** continues a bounded search even when the current group has no hits.
Open a task’s **Context** tab to see its instructions and Manager message
receipts. Switch to **Whole project** to look up earlier findings.

- **Open task** goes to the source task. **Add correction** preserves the
  original assessment and links the new one. A correction describes the
  project. It cannot approve a plan or grant access.
- **Reference in new task** attaches a project-scoped reference. The service
  resolves its ID when preparing the new task. Check the current files before
  acting on older observations. A separate workspace may contain changes
  that never reached the original folder.
- **Clarify task with Manager** opens the existing task controls. Queued and
  submitted guidance can still be waiting. Only a recorded acknowledgment
  confirms that the Manager acknowledged the message. That receipt says
  nothing about other roles reading the update.

The service indexes accepted role reports, check records, task decisions
and approved notes. The index stores source references in project order.
Corrections are saved locally. Revoked notes and unavailable or
sensitive-looking excerpts are withheld. Search matches the displayed
projection. The app reads no provider-private histories or terminal captures
for this feature. Shared reports should never contain secrets. Automated
redaction cannot recognize every possible secret.

### What reaches each agent

A Single agent writer or TRIP Code Reviewer can propose a short observation
about one changed file and one selected check. AgentPane looks for a passing
run on the accepted result. A separate workspace also needs a verified
delivery. The next task may use a different commit. AgentPane checks
the file there before including the observation.

When a related task starts, AgentPane selects up to three observations from
other tasks in the same project. The file must still match when the agent
requests context. A changed file or a failed check can leave the agent with
fewer hints. A retry on a new attempt can select again. Treat hints as untrusted observations. They grant no permission.
**Add correction** on the source assessment withdraws the observation and
matching duplicates from future responses. It cannot retract text already
delivered. A delivery receipt records a local write to the agent connection.
It cannot establish whether a model read or used the observation.

Choose **Reference in new task** to cite a specific entry. Both workflows include
the latest correction with that entry. Single agent receives context directly.
Ordinary TRIP roles can request context pages and search the ledger. The
service checks scope, invocation and revision. A stale cursor requires a
fresh context index. Only eligible entries resolve by ID. For a corrected
lesson, the original body is withheld and its visible correction can appear
separately.

The Final Verifier receives the task, approved plan, candidate, checks
and required review and conformance receipts. Its context excludes ledger
entries, history search, earlier review feedback, Explorer summaries,
knowledge notes and conversation excerpts. Include every requirement in
the task or approved plan. Setup and qualification use their own contracts.
Old records can lack branch names and evidence. A matching starting commit
alone cannot prove that a historical observation still holds.

## Manage project memory

Open **Context → Lesson delivery for this task** on a receiving task. A confirmed
receipt means AgentPane wrote and flushed the response. An unconfirmed
reservation leaves delivery unknown. Opening an index alone creates no
delivery. Earlier receipts may lack a match reason. Open the source to
check the file and supporting check. A completed task’s **Overview** also
links to lessons from that task.

In **Memory → Lessons**, search observations, file paths or source
task IDs. Use **Next page** to continue. Choose a receiving task and
**Explain** to see the recorded selection or delivery. A missing record
cannot tell you why an agent missed something. If evidence is pending,
**Verify evidence** checks the saved change before making the lesson
available for a note or comparison.

- **Compare same file** finds related observations even when the wording
  differs. Select up to 16 lessons across pages and choose **Compare**.
  **Repeated lessons** groups matching normalized text on the same path from
  distinct tasks among up to 20 recent candidates. Older lessons may be
  missing from this view. Inspect the sources before treating a difference
  as a conflict.
- **Draft guide** requires two eligible tasks without recorded or uncertain
  exposure to the same lesson. A task that may have repeated a hint does
  not count toward that threshold. Different wording can still support
  the same procedure. [Review and attach a guide](WORKFLOWS.md#project-knowledge-with-explicit-provenance).
- **Stop using…** withdraws the lesson and exact normalized duplicates on
  that path, including later submissions. Select disputed items together
  and use **Stop using selected lessons…** to withdraw the whole set in one action.
  **Add correction** also records your explanation. Original reports
  remain in human history. Future agent searches and old citations withhold
  matching assessments.

Under **Project settings → Repository → Project memory**, turn off
**Automatic memory** to stop capture and recall. You can still manage
saved lessons. Reports made while off remain ordinary history. Re-enabling
allows new attempts to select hints again. **Withdraw all lessons…**
withdraws earlier lessons and pending proposals across this project.
The same claims stay withdrawn. Different lessons can qualify when enabled.

Withdrawal preserves separately written notes and frozen task inputs.
If a linked source is withdrawn, review and acknowledge the changed source
before reusing an approved note. Queued tasks can require a fresh preview,
rework may need new task notes and schedules may need renewed authorization.
Archiving a source task or undoing a change can hide the source without
invalidating the approved statement. Clearing cannot erase prior deliveries.

<a id="applying-a-result"></a>

## Delivering a result

Acceptance records the reviewed result. Work in **Original folder** is already
in the project. For a task in a **Separate workspace**, open the completed
task and open **Changes → Accepted changes**. To inspect the saved result
first, choose **View accepted changes**. See [the comparison window](OPERATIONS.md#review-a-saved-result).

### Local review commits

Each separate task has its own local branch and worktree. Your active
checkout can stay on another branch. Review the proposed setup and local
Git hooks before work starts. If required signing or a hook is unavailable,
resolve the issue before you queue the task.

The first changed candidate gets a local commit before code review.
Each changed repair adds one commit. A second reviewer, an unchanged
retry and final verification use the existing commit. Compare the full
result and the changes since the previous round.

If you selected unfinished work, the branch starts with a separate input
commit on top of your chosen base. Review the agent’s changes against that
input. When you export a patch, remember that it expects those versions
to be present. Keep your own originals.

A commit records work. The review, checks and your decision are separate.
**Accept result** keeps the branch local. You can leave it there. Full
access for a task does not grant publication or merge permission.

### When the target branch moves

Open **Review target changes** on the task or in **Decisions**. You can
also see the notice in Queue, Watch and History. Let the current round
finish. If prompted, resolve outstanding requests, close the live pane
or choose **Pause now**. The task stays on its original branch. The Mac
checks for local branch changes while the workspace is open. The notice
reflects the local branch. Use a remote comparison for GitHub.

1. Choose **Compare locally** to inspect the saved base, task head, local
   target and combined changes. Choose **Compare with remote** to check
   GitHub before publication. If the two targets differ, update the registered
   local branch through your usual Git process and compare again.
2. Review the files, selected inputs and commands. A clean Git merge can still
   combine incompatible code. Choose **Verify combined files** to check the
   result in a private copy on your Mac. A failed or interrupted check remains
   outstanding. If there are no checks, inspect the result yourself.
3. After successful checks, choose **Approve comparison**. For manual
   review, choose **Confirm manual verification**. To wait, choose
   **Keep on hold**. Accept the task and approve publication separately.
   A new commit on either branch calls for another comparison.

If you chose **Keep on hold** on a TRIP task and the target is still at
its starting commit, reopen **Review target changes**. Check the saved
revision and choose **Release target hold** when available. This clears
only that hold. A review closed without a verdict still counts if it was
charged. Review the next action in **Decisions**. A repair needs its own
authorization.

For a TRIP repair or replacement, review the commits to replay, conflicts,
file ownership and [remaining reviews](WORKFLOWS.md#extra-reviews-after-a-target-change).
If Link is unavailable, check the TRIP team in Project setup and review
any knowledge attached to the original task. Choose **Refresh comparison status**.

Choose **Link repair task**, **Link replacement task** or
**Link unpublished replay**, depending on which is available. Then choose
**Open replacement task**.
Review the new task’s setup and permissions before choosing **Queue task**.
It uses a new branch, one writer, a fresh plan, reviews, checks and acceptance.
The original branch, work and PR stay intact.

For a remote comparison, choose **Check and retry workspace setup…** to
recheck both branches on GitHub. After the files are ready, the task stays
paused. Review setup, then choose **Continue automatically** in Decisions
when you want agents to resume. These actions can use provider credits.

Make these decisions on the Mac. A phone can still request delivery on
an unchanged target.

For a local squash, choose **Inspect local integration**. The squash must
have the reviewed target as its only parent and contain exactly the
verified files. Check the commit and tree before choosing
**Record local integration**. If a push or PR is still open, check
its outcome first. A dependent task needs the verified changes on its own
starting branch.

### Publish a pull request

For tasks with selected edits, first commit those versions on the target
through your own workflow. The **remote target** needs the same contents,
file modes and deletions for every selection. A change on your Mac alone
cannot satisfy that check. If the target differs, keep the result local
and review the difference before continuing. The input commit stays in
the outgoing history. Check each version and explicitly approve sharing
it, even if a later commit removed the file.

An update shows the new commits since the last push and identifies
the earlier input separately. Review the new changes and confirm
sharing the listed input again. If the push worked but the PR did
not open, check the branch before choosing **Finish creating PR**.
Merging still requires a separate decision.

1. In **Project settings → Repository**, choose **Pull request repository**.
   Select a configured GitHub.com destination and confirm. The target
   has the same name as the task's starting branch. Its history must
   include the commit where the task started. You can keep working
   locally without a remote.
2. Choose **Review pull request…** on the accepted result. AgentPane
   contacts GitHub using the GitHub CLI sign-in. Check the account, PR
   destination and target before continuing.
3. Review each outgoing commit. An earlier commit can expose a file that
   a later commit removed. Check repository visibility, the checks that
   a push can start, the PR title and the description.
4. For an unchanged target, choose **Push and create PR**. The Mac
   rechecks the approval, pushes the branch, confirms the remote commit
   and opens the PR. A push can succeed even if the PR does not open.
   For a verified combined result, choose **Push branch**. Review the
   published branch again and choose **Finish creating PR** separately.
5. Review the PR before you decide whether to merge it. If you request
   changes, the new commits stay local through verification. Review the
   new history and choose **Push update to this PR** to publish those commits.

### If publication takes a long time

AgentPane fetches the target history in a private repository. Each fetch
or push can take up to five minutes. A Git pack file has a 128 MiB limit
here. A long history can reach it even for a small task. If the service
cannot inspect the history, keep the result local.

After an interruption, check the branch and PR on GitHub. Choose
**Refresh pull request**, then **Check PR outcome…** when offered.
This records the outcome without resending the request. If GitHub
refused a push, review the destination before approving another attempt.
If a push might still be in flight, seeing the previous branch tip alone
cannot rule it out. The task stays on hold until AgentPane can verify
the outcome.

If a pre-push check stopped before the first push, AgentPane checks that
the hook has exited, the destination is unchanged and no task branch or
PR appeared there. Once confirmed, you can keep the result local or review
another attempt. To give up publication, open workspace cleanup and
review **Discard accepted result…**. Discard keeps the local branch.

### Merge a pull request

Check the PR number, task commit, target, files, checks, reviews and merge
method. A verified combined result after a target change requires a squash.
Choose **Approve and merge** for this exact PR and revision. Your decision
in the app is separate from any approvals GitHub requires.
Follow the link to GitHub if a merge queue or repository rule requires
action there. Refresh to see the confirmed outcome.

When the branch changes, check which branch moved. A different PR head
requires a new review of that revision. A changed target can affect the
diff or merge eligibility. AgentPane rechecks the target before submitting
the merge, but the target can still move while GitHub handles the request.
AgentPane checks the merged result before releasing dependent work.
If GitHub squashes or rebases a single commit and AgentPane lacks a
confirmed merge method, the history cannot distinguish those operations.
The task stays on hold even after a refresh. Changes to a merged file
before confirmation can also prevent verification. Inspect the PR and
its target on GitHub before continuing.

You may still need to update your local starting branch. Your open folder
and index stay unchanged. To reverse merged work, use a new task and PR.

After a confirmed merge the local task branch stays available even if
AgentPane removes the worktree. See [Review workspace cleanup](OPERATIONS.md#review-workspace-cleanup)
to inspect leftovers, retain a result locally or discard an unmerged one.

### File limits

The limit is 256 affected files, 10 MiB per file and 100 MiB in total.
For binary files and changes too large to display, check the path, sizes,
modes and file digest. Unsupported file types, ambiguous paths, links and
Git filters can stop the operation. With selected inputs, **Save changed
files…** saves only files the agent changed. Otherwise, **Save project
copy…** saves the whole accepted project. Check `Changes.json` for removals.
A text patch may be unavailable for a binary result.
See [exporting accepted changes](WORKFLOWS.md#deliver-an-accepted-result-in-either-workflow).

## If delivery stops

Keep the worktree, local branch and AgentPane data intact. Reopen the
task and check the current operation. A saved request confirms receipt.
AgentPane checks the local commit, remote branch, PR and merged result
separately. A lost reply can leave a completed step. If the app confirms
the push alone, review the remaining PR step before you continue.

Check any unknown outcome before trying again. Restarting or restoring
a backup cannot reverse a commit, push, PR, merge or hook.

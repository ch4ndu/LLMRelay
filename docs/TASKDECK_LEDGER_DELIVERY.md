# Project memory and accepted changes

Open a card from the board. **Overview** shows the request and decisions,
**Changes** lists saved files, **Context** shows the project
history and **Activity** shows the timeline. Use [Watch](TASKDECK_MANAGER.md)
to follow live sessions.

## Shared project history

Choose a project and open **Project memory → History**. Search by file name, task,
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
run on the accepted result. For a separate workspace, **Apply to project**
must also have completed. Applying leaves changes in the original folder.
A new workspace based on the earlier commit can still have the old file.

When a related task starts, AgentPane selects up to three observations from
other tasks in the same project. The file must still match when the agent
requests context. **Undo**, a changed file or an unavailable check of the
file can leave the agent with fewer hints. A retry on a new attempt can
select again. Treat hints as untrusted observations. They grant no permission.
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

In **Project memory → Lessons**, search observations, file paths or source
task IDs. Use **Next page** to continue. Choose a receiving task and
**Explain** to see the recorded selection or delivery. A missing record
cannot tell you why an agent missed something. If evidence is pending,
**Verify evidence** checks the saved change before making the lesson
available for a note or comparison.

- **Compare same file** finds related observations even when the wording
  differs. Select up to 16 lessons across pages and choose **Compare**.
  **Recurring** groups matching normalized text on the same path from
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

## Applying a result

Acceptance records the reviewed result. Work in **Original folder** is already
in the project. For a task in a **Separate workspace**, open the completed
task and open **Changes → Accepted changes**. To inspect the saved result
first, choose **View accepted changes**. See [the comparison window](OPERATIONS.md#review-a-saved-result).

1. Wait for other tasks and conversations on this repository to stop. Keep the
   original checkout on its starting commit, with no staged or local changes.
2. Choose **Apply to project**. Read the complete file list, including any
   setup files hidden in the normal comparison. Confirm the destination.
3. Use **Show in Finder** to inspect the project. AgentPane creates no commit
   and pushes nothing. **Undo** restores the original contents only if the
   applied files, checkout, branch and starting commit still match.

Apply supports additions, edits and deletions of regular, non-executable
UTF-8 text files in existing directories. The first implementation requires
ordinary 0644 permissions, unambiguous ASCII paths, a previewable diff and
the same filesystem as the private backup. It accepts up to 256 changed
files, 512 KiB per side and 8 MiB across both sides. Symbolic links, hard
links, submodules, unsupported modes, binary content and missing directories
can block the whole result. Use **Save project copy…** or **Save patch…** to keep or
integrate a result separately.

## If delivery stops

**Check project again** rechecks the checkout. Preserve any later edits before
retrying. AgentPane saves a private backup under the instance’s
`artifacts/delivery-<operation-id>` directory. The zero-based list in
`files.json` maps each path to its `before-<index>` backup, if previously
present. Keep these folders private and intact while investigating a failure.

Delivery moves one file at a time. An interrupted operation can leave some
changes in place. Its durable reservation keeps queued work from starting on
that repository. Archiving the task and relinking its project must also wait.
Reopen the same task and choose **Continue applying changes** or **Continue undoing changes**. AgentPane
checks the complete backup, staged files and every destination before moving
another file. If changes conflict, compare the project and backup. **Stop and keep current files…** explicitly releases the reservation while preserving
the files exactly as they are. Choose **Manual** under **Start queued tasks** first
if you still need to reconcile a partial result. Request retries use the saved operation ID.

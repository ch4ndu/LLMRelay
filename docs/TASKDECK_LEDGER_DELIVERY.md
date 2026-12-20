# Project ledger and accepted changes

Open a card from the board. **Overview** shows the request and decisions,
**Changes** lists saved files, **Context** shows the project
history and **Activity** shows the timeline. Use [Watch](TASKDECK_MANAGER.md)
to follow live sessions.

## Shared project history

Choose a project and open **Project ledger**. Search by file name, task,
agent or text. Use the calendar to limit results to one local day. **Older
entries** continues a bounded search even when the current group has no hits.
Open a task’s **Context** tab to see its instructions and Manager message
receipts. Switch to **Whole project** to look up earlier findings.

- **Open task** goes to the source task. **Add correction** preserves the
  original assessment and links the new one. A correction describes the
  project. It cannot approve a plan or grant access.
- **Use in new task** attaches a project-scoped reference. The service
  resolves its ID when preparing the new task. Check the current files before
  acting on older observations. A separate workspace may contain changes
  that never reached the original folder.
- **Clarify with Manager** opens the existing task controls. Queued and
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

AgentPane shares a small amount of recent history. Choose **Use in new task**
to point to a specific earlier finding. Automatic extraction and matching of
lessons is a [future proposal](TASKDECK_SHARED_MEMORY_PLAN.html).

### What reaches each agent

Ordinary TRIP roles receive recent excerpts and the cited reference. They
can request further entries through authenticated context pages. The service
checks scope, invocation and revision before returning those results.
A stale cursor requires a fresh context index. An exact entry ID retrieves
that entry. Single agent runs receive recent and cited excerpts without
interactive search. Both workflows include the latest correction alongside
a cited entry, even if the correction is older than the recent entries.

The Final Verifier receives the task, approved plan, candidate, checks
and required review and conformance receipts. Its context excludes ledger
entries, history search, earlier review feedback, Explorer summaries,
knowledge notes and conversation excerpts. Include every requirement in
the task or approved plan. Setup and qualification use their own contracts.
Old records can lack branch names and evidence. A matching starting commit
alone cannot prove that a historical observation still holds.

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
can block the whole result. Use **Save copy** or **Save patch** to keep or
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
Reopen the same task and choose **Resume Apply** or **Resume Undo**. AgentPane
checks the complete backup, staged files and every destination before moving
another file. If changes conflict, compare the project and backup. **Keep current
files and stop delivery** explicitly releases the reservation while preserving
the files exactly as they are. Pause automatic start first if you still need
to reconcile a partial result. Request retries use the saved operation ID.

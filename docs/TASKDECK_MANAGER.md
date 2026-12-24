# Interactive Manager in Watch

1. Select a running TRIP task in **Queue** or choose **Watch** on the task.
2. Find the Manager pane. **Terminal** accepts input. **Activity** shows
   output only. Use **Details** to inspect the session.
3. Clicking in a pane lets you scroll. Choose **Take keyboard**. Type a question
   or correction and press Return. A follow-up can use provider quota.
4. Choose **Finish typing** (⌘.) in the same pane before switching agents or
   going back to the task. The Manager can continue working.

If the connection drops, check the latest output before sending a message
again. AgentPane never retries uncertain keystrokes. If another terminal
has the keyboard, release it there first.

## When a session is waiting

| What you see | What to do |
| --- | --- |
| A question or folder trust prompt inside a terminal | Read the prompt in that pane. Verify the displayed path before trusting it. A separate workspace has its own path. |
| Antigravity cannot see the task tools | In the AGY terminal, enter `/mcp`, wait for the tools to appear, press Escape to close the panel, then choose **Finish typing**. |
| An AgentPane permission request | Choose **Review permission** on the task or in the preparation banner. You can also find requests under **Tasks → Sessions and permissions → Needs you**. Opening a request leaves the decision to you. |
| A plan or result is ready | Choose **Finish typing** and open the task to review the exact plan or saved changes. |

## Which Managers accept input?

| Session | What to expect |
| --- | --- |
| Structured Codex Manager using the 0.178.0 profile, after the team is rechecked | The native Codex terminal accepts plain-text questions between turns and steering during the current turn. A new turn can use provider quota. |
| A qualified terminal-based Manager | Watch connects to the supervised provider terminal. Availability depends on the exact provider version and role. |
| Older structured Codex Manager or an earlier saved session without terminal support | **Activity** is read-only. Use plan or result feedback. Upgrading a CLI cannot convert a running session. |

AgentPane includes the Codex 0.178.0 profile. For Codex 0.179.0, update
both the app and service and choose **Check again** beside Codex in
**Providers**. [Local checks or a signed update](PROVIDER_COMPATIBILITY.md)
must cover the Manager on your exact build. Recheck the team and start a new task.
Earlier app versions require 0.178.0 for interactive structured Managers.

Claude Code 2.1.352 needs its own TRIP Manager check. Update the app and
service to close the Manager automatically at final handoff. On older
versions, a Manager can remain open at Review and hold a session slot.
Return the keyboard in Watch if the service is waiting to close the session.
See the [separate interactive Manager checks for Claude and AGY](NEXT_MILESTONE_PLAN.md#next-after-the-redesign).

The interactive Codex path is for the Manager working on a TRIP task.
Discovery, access checks, other structured Codex roles and the Single agent
writer keep their own input rules. When the Manager asks you a question,
reply in Watch. The terminal stays open for your answer. Choose **Finish
typing** when you’re done so the next automatic step can start.
The terminal closes on a completed report or handoff.
A later authorized Manager invocation has its own connection. Review pending
tool requests in AgentPane. Typing in the terminal cannot grant permission,
approve a plan, authorize edits or accept the result.

## What the app enforces

Watch starts read-only. The service checks the instance, session, role
generation, recording epoch and process identity before granting exclusive,
renewable keyboard control. Only the focused pane receives input. Use
**Finish typing** before leaving. Hiding the window can leave the keyboard
claimed. A disconnect releases the lease without confirming handback.

The [Codex bridge](../src/providers/codex/structured_writer.rs) remains the
only client of the real provider app server. It retains the role credential,
tool dispatch and permission decisions. A separate [terminal adapter](../src/providers/codex/structured_writer/manager_terminal.rs)
starts the native Codex `--remote` text interface with a temporary home
and a private Unix socket. It checks the connecting process and binds the
interface to the current thread. Raw keystrokes never reach the app server’s
standard input. The adapter reconstructs only text for that thread, with an
exact turn match for steering. The terminal cannot switch threads, change
permissions, select another model or answer tool calls.

An idle interactive Codex Manager can receive a workflow update on the
same thread when Explorer finishes, the plan needs revision, or a change
is ready for review. These updates can use provider quota. AgentPane waits
for the Manager to finish its turn and for you to return the keyboard.
The service rechecks the task, session, outstanding approvals and exact
work still needed before sending a message. It never types the message
into Watch. Acknowledging an update does not trigger another automatic
attempt at the same step in that session. If the Manager still needs
direction, use **Take keyboard** and ask it to continue.

The Mac renderer supports common terminal controls, scrollback, color and
bracketed paste. It ignores requests to open links, set the clipboard or
generate input. Mouse reporting, some terminal extensions and full input
method support remain outside its scope.

## Release checks

Recheck the team on a Mac and exercise an idle question, active steering,
a separate permission request, handback, disconnect, handoff and restart.
Verify another task cannot receive the text. Earlier role checks and a
standalone terminal connection do not establish live interactive behavior.

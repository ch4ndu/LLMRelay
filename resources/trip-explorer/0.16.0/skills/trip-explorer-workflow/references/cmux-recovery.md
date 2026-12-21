# cmux access and workspace recovery

Run `cmux_observer.py --mode auto probe` before selecting the route (use the
configured mode instead of `auto` when different). This read-only command reports
executable, exit code, bounded stderr, timeout or socket access evidence, and
workspace context. `cmux-access-denied` means blocked access, not missing cmux;
`cmux-connection-failed` does not by itself prove a stopped server or ACL denial.
For a blocked probe, use the host's approval mechanism for one read-only probe
outside the sandbox when permitted. Never bypass a denial or change cmux access
settings as automatic recovery. If that succeeds, subsequent observer operations
need the same approved execution path; child roles retain their configured sandboxes. If it still fails,
record both results and use the supported direct-role fallback only when no role
delivery is unresolved. Do not retry a launch whose delivery is ambiguous.

A daemon-backed tool may have neither cmux process ancestry nor its terminal
environment even when the user starts in cmux. Its `cmuxOnly` access policy can
therefore still reject a host-side connection. Preserve the originating workspace
from `CMUX_WORKSPACE_ID` or a previously verified task ledger and pass it explicitly
with `start --workspace` across execution boundaries. Never guess it from the
currently focused workspace. Without that context, startup returns
`workspace-required`; recover the original target or use direct-role fallback.
Use `start --new-workspace` only when a separate workspace is intended. Missing
hook variables, including hook-disabled sessions, no longer create one implicitly.

For a daemon blocked by `cmuxOnly`, offer the documented same-user setup:
`automation.socketControlMode: "automation"` in `~/.config/cmux/cmux.json`.
This permits other processes of the current macOS user to control cmux, so obtain
explicit approval before changing it. Back up the file, preserve unrelated
settings (including Codex hooks), reload, and require both `cmux ping` and the
observer probe to succeed through the approved host execution path. Do not use
`allowAll`, disable the agent sandbox, or restart active terminals automatically.
If context was lost, inspect live workspace/surface metadata to establish the
exact task target; ask when ambiguous. Save the verified workspace in the ledger
and pass it to `start --workspace` and every role launch. Directory or focus alone
is insufficient when multiple tasks share a workspace.

For a targeted wait, prepare [exact role results](maintenance.md#exact-role-results)
before launch. In global mode use the trusted observer and explicit state.

## Manager notifications

Only the manager asks for attention. Use the manager host's existing alert
when a decision or approval is required, an unresolved blocker stops progress,
or the manager reports the verified or incomplete outcome. Combine a blocker
and its request for input into one message. On resume, check the task report
before repeating a request or outcome. Keep routine progress in the manager's
status, progress bar and logs.

Leave role panes visible. Never pass `--notify-workspace` on managed launches,
including direct fallback, repairs and resumes. Never send role notices to
the manager pane. Wait for the original result and receipt in the active turn.
If the manager exits, reconcile those records once on resume.

Check alert behavior in the intended host and workspace before rollout.
A role receipt proves no desktop delivery. If a provider alerts independently
or manager alerts are missing, duplicated or misdirected, hold activation and
identify the source. Preserve unrelated hooks and interactive sessions.
Do not add a second sender or infer the manager's target from focus.

## Role consoles and recovery

The ledger and normal workflow always operate without cmux. Read
`observability.cmux`; `TRIP_CMUX=auto|on|off` may override it. Invoke
`.agents/trip-explorer/bin/cmux_observer.py` best-effort at workflow start,
role launches, phase changes, and terminal handoff. Record its returned
workspace and diagnostics in the ledger. Visibility failures do not decide
engineering state. Resolve blocked startup as below before choosing fallback;
never repeat an ambiguous role delivery.

Before selecting the cmux route, follow [access and workspace recovery](#cmux-access-and-workspace-recovery):
run the read-only probe, resolve permitted host access, and preserve the explicit
originating workspace. Missing terminal context must not create a workspace.

Use one cmux workspace with the manager pane plus one unfocused plain terminal
pane per active role. Launch each role through `cmux_observer.py launch`, which
runs `cmux_role_runner.py`. Codex retains the selected provider's ordinary console.
Claude uses `--output-format stream-json --verbose` with `claude_console.py` to
display public text/tool events as they arrive; save only its final result text.
Never display/store private reasoning or replace events with generated summaries.
Do not inject extra Git status/diff commands or launch a second display agent.

Keep user interaction and authority decisions in the manager pane. Role panes
are passive observation surfaces by convention; do not add input locks, key
interception, or custom terminal security. Report links follow [reports.md](reports.md);
otherwise never open previews and never call `cmux markdown` or `cmux diff`.
Leave completed panes and their scrollback open for inspection.

Store each role prompt, final response and completion receipt under the active
ignored `.local/trip-explorer/<context_id>/` runtime on unique paths. Only the
runner writes its authoritative status and receipt. A custom adapter receives
the prepared `{prompt_file}` and its `{result_file}` and `{completion_file}`
destinations under `.local/trip-explorer/.runner-staging/<invocation_id>/`.
Result and completion keep their requested basenames. The prepared prompt
keeps the `.direct` suffix appended to the requested prompt basename. All
three paths retain their directory layout relative to the runtime root.
`{project}` and the working directory still point to the project root.
Adapters that rely on exact absolute paths, project-relative paths, or siblings
outside the three staged paths must adapt and requalify the affected profiles.
Custom adapters that write a result file must receive `{result_file}` in their
arguments. The stdout path uses exclusive runner writes. The runner treats
custom completion output as private adapter data. Codex also
writes its final message to staging. The runner publishes the requested result
exclusively and preserves any file already occupying that destination.
Before creating output directories or status files, the runner rejects tracked
runtime files and verifies Git ignores the prompt and all output paths.
A failure here exits without a receipt. Inspect the original process and
diagnostics before proceeding. A missing receipt alone never permits a retry.
After claiming the invocation status, the runner checks staging and verifies
that Git ignores each exact staged file path before writing any staged content.
Unusable staging, overlapping paths, and exposed paths produce a pre-dispatch
rejection. Correct any ignore rules that expose staging before starting
another invocation. Runtime reporting excludes private staging and accepts
authoritative historical receipts with any suffix.

Receipt `result_file` identifies the requested absolute result path even when
it is missing or occupied by another attempt. Before reading any partial or
collided output, match the authoritative runner receipt to the original
invocation and requested path, then verify that `result_artifact` identifies a
regular file on the expected path with no symlink components and that its bytes
match `result_sha256`. On a publication collision the attributable artifact may
remain in staging. If console forwarding fails after the runner observes
provider termination, the runner can still collect a verified file result from
Codex or a file-writing custom adapter. The receipt records a failed outcome.
A null artifact, a missing or mismatched digest, or a legacy receipt without
these fields requires independent provenance for the exact bytes before
treating them as role output. Path existence alone supplies no provenance.

A successful pane launch acknowledges console handling. Verify actual provider
dispatch using the runner's `dispatched_at` observation. After the child
terminates, `provider_exited_at` and `provider_exit_code` reflect the observed
provider process, including after stream or session errors. Receipt `exit_code`
is the runner outcome. Only an explicit `pre-dispatch-failed` marker in a
matching terminal runner receipt with intact persistence proves a runner
rejection before execution, including a setup rejection after exclusive status
creation and before provider execution. A pending marker,
closed pane, killed launcher, absent receipt or failed persistence is
ambiguous. Legacy receipts keep their established status but lack these
delivery observations. Consult [review budgets](review-budgets.md) for the
separate assessment and replacement decisions.

Reuse a role pane only after the prior process exits and only through `cmux_observer.py launch
--surface`. Never send prompt, correction, stop or follow-up prose directly to
the pane. The shell could execute it after the process exits. Keep writers
and inspectors separate. Resolve an already-held serial lease before starting
nested work. cmux never owns workflow state.

Follow the [blocking wait procedure](maintenance.md#completion-driven-waits).
Check the terminal receipt, invocation identity and result provenance once.
Before replacing a stopped writer, verify termination, attribute its partial
diff and remaining work, protect existing changes and give the next generation
only the unfinished scope. Uncertain process state or ownership pauses affected
work. A missing result never justifies duplicating it.

Report role starts, material progress, phase changes, failures and recovery
with elapsed time and last useful evidence. Continue independent authorized work
while waiting. Waiting for the user is never a stall. Elapsed time
alone never proves one. Inspect public activity, process state, and receipts
when a failure, deadline, or other evidence warrants investigation. Recover
only under the exact identity/accounting rules. After two materially identical
stalled attempts, narrow the check or report the infrastructure boundary;
never make an unchanged third attempt.

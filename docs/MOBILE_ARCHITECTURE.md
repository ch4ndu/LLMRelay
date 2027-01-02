# AgentPane Mobile

The Rust service on the Mac owns tasks, provider sessions and decisions.
The phone acts in the foreground. Background checks read attention counts.
See [setup](../mobile/README.md)
and the [v1 contract](../contracts/mobile/v1/api.yaml).

## Enable and pair

The native Mac settings panel uses the bound desktop exchange for
`POST /desktop/mobile`. This is a local administrative route. The separate
HTTPS listener exposes the mobile API only. It starts disabled.
Choose a directly connected private IPv4 address, port and projects.
Monitoring is required. Guidance and individual decisions are opt-in.

The QR and manual offer carry the same single-use secret, address, host
identity, expiration and certificate fingerprint. The phone checks the
leaf, address and validity before presenting the offer. Compare the digits
on the two screens. The Mac must confirm the pending phone before it can
claim a credential with its exchange secret. The grant lasts at most for
the service boot. Revoke to remove the device or disable to stop listening.
A network interruption alone does not grant a new identity.

LAN and Tailscale share a grant for one listener generation. Once the
listener marks its last route inactive, even a retained grant cannot
authorize a new claim. Disable revokes the grant before joining the
listener outside the control lock. During that wait,
status shows access off and competing changes return `BUSY`. A confirmed
stop cancels a pending restart. Shutdown waits for the listener and its
outstanding work. An old failure callback cannot revoke a new pairing.

Android checks the connected socket and local route. iPhone checks the
route before the request and again during TLS authentication. The Darwin
client cannot bind the underlying URLSession socket to that interface.
Verify route changes on hardware before relying on this boundary.

The Mac holds the verifier in memory. The phone keeps pairing state and
unresolved operation identities in Keystore-backed encrypted storage on
Android or the device Keychain on iPhone. The phone does not persist a
task feed or outgoing messages for automatic delivery. Saved ideas,
review markers and alert preferences use protected phone storage.
Keep private data out of titles and
commands. Anyone who can use an unlocked paired phone can exercise its grant.

## Review and act

Queue, Inbox, supervision and current evidence resolve the latest attempt
before applying the desktop returned-parent rule. Fresh plan leaves the
cancelled isolated TRIP parent in history and comparison facts. Backlog
and ready show the task lifecycle without resurrecting that parent's
approval. Setup and work access checks contribute only a generic status to
the owning shared project. All setup permissions remain on the Mac.

The service scopes queue counts and pages to selected projects. Task detail
uses the effective attempt and current team. A role count cannot tell you
how far the task has progressed. The phone refreshes on return, on request
and every five seconds while active. Unconfirmed state disables decisions.

| Action | What the Mac checks | What the result means |
| --- | --- | --- |
| Guide or reply | Current Manager, attempt, generation, session, task version and exact question for a reply | Queuing, writing and submission are distinct from acknowledgement. |
| Edit or cancel | Same grant, eligible ordinary guidance and matching revision before reservation | A held reply or a reserved message stays locked. |
| Allow once or deny | Exact supported tool request, boot, session, generation, revision and workspace | Recording the choice precedes delivery. Neither proves command success. |

A decision status can include `decisionRecorded: true` when the Mac
can match the stored choice to the original operation, device grant,
request and revision but cannot establish delivery. The phone shows that
the Mac saved the choice. Delivery stays `UNKNOWN`, the reminder stays
open and no command outcome is implied. An absent field gives no extra
evidence. A changed guidance revision stays `UNCERTAIN` with `REPLACED`.
Neither case triggers another submission.

Only supported running Managers can receive guidance. Use Watch on the Mac
for terminal-only input. Role results carry a free-form summary. Only a
small list of fixed standalone questions can be shown without exposing
that report. All other questions stay on the Mac. Before a Manager switch
transfers queued desktop guidance, the service cancels messages created
on the phone. Receipt lookup checks the original message revision.

The catalog Codex Manager bridge can wait between turns on a recognized
question. The phone echoes an opaque invocation binding. After a committed
human reply, the service wakes the existing bridge. Its private claim checks
the grant, native turn, report, task version, revision and live invocation
at a safe Stop. It sends one private turn on the original thread and effort.
A claim without a correlated submit remains uncertain. Only the matching
submit makes the body and acknowledgement ID available to that invocation.
An explicit Manager acknowledgement is separate from workflow decisions.
Terminal-only sessions, unsupported versions and workspace policies that
prevent the bridge from waiting require the Mac.

For tool decisions, the initial command list in `src/mobile/actions.rs`
covers specific literal commands at the managed workspace root, including
`git status` and `cargo test`. A supported command can execute project code.
Review the task and workspace before approving. Other commands and requests
with unsupported options require the Mac.

The phone records a new operation ID before sending. The service rechecks
the target in the workflow transaction and binds the receipt to the grant,
project, action and payload. Accepted commands remain human actions in the
audit trail. When the response is lost the phone checks the original
receipt. A missing receipt stays uncertain. After a service restart or
new pairing, reconcile unresolved requests on the Mac. Do not resubmit
on the assumption that the earlier request failed.

## Companion operations

The [companion contract](../contracts/mobile/v1/companion.yaml) binds each
read or action to a project, feature and target. The Mac owns permission
checks and current versions. Compose discards bindings on route or pairing
changes. Background callbacks request navigation after a fresh Queue read.

Automatic and manual checks use the saved request ID. On an `APPLIED`
result the phone saves the receipt, then refreshes Queue and the selected
task before enabling actions. A failed refresh leaves the recorded outcome
intact and the stale view unavailable for actions.

| Contract | State and limits |
| --- | --- |
| [Inbox](../contracts/mobile/v1/inbox.yaml) | Review markers cover up to 150 tasks per Mac instance and project. Renewed grants require explicit comparison. A partial comparison leaves gaps visible. |
| [Evidence](../contracts/mobile/v1/evidence.yaml) | Line feedback references the exact saved version. The Mac withholds comparisons and line feedback for tasks that started with selected edits. Output has its own grant. |
| [Conversation](../contracts/mobile/v1/conversation.yaml) | The Mac retains bounded context in memory per grant and project. Each turn launches a restricted print process. No provider session resume. |
| [Delegation](../contracts/mobile/v1/delegation.yaml) | Recheck the configuration and branch on start. Show occupied places and the project task limit. The Mac also enforces the app limit and separate controls for automatic starts. |
| [Delivery](../contracts/mobile/v1/delivery.yaml) | Reserve the repository for each pending change. A restart preserves the reservation. The Mac can query the recorded operation with phone access disabled. |
| [Routes](../contracts/mobile/v1/routes.yaml) | The optional listener shares the original pin, grant and limits. Switching addresses preserves unresolved operation IDs. |

Conversation consent binds the independent print model and effort through
launch. If the receipt update fails, the original operation stays uncertain.
Recovery requires separate in-memory evidence of the worker finishing and
the child being reaped with its process group gone, or proof of nonlaunch.
Only explicit acknowledgement and separate confirmation of a new message
can retire that reservation atomically. Status lookup never sends a turn.
Preparing a new conversation requires both a current `RECOVERABLE` view
and a matching, unacknowledged `UNCERTAIN` receipt. A failed check leaves
the reminder in place.

Watch reuses only an empty follow result and its gap flag at an unchanged
positive cursor. The writer generation, epoch, sequence, retention revision
and file metadata must agree. Changes and uncertain identity use full
prefix decoding. Foreground cadence and role and grant checks still apply.

## One delivery engine

The phone sends the review ID, action and proof to the Mac. The Rust host
checks the grant and the current revision, then uses Git and the Mac’s
signed-in GitHub CLI. The phone never needs a GitHub credential. SwiftUI
and the companion share the host’s task branch, accepted snapshot, commit
history, destination checks, operation journal and recovery. Starting
returned drafts and approving selected staged or working edits remain
Mac actions. The host excludes tasks with selected edits from phone
publication and merge.

The host applies [additional limits](../contracts/mobile/v1/delivery.yaml)
to remote approvals, including checks on the Mac’s GitHub account.
Each approval authorizes one action. Pushing stops at the reviewed commits.
Opening the pull request, updating it after rework and merging it each
require a new review.

Both peers stop preparation at 90 seconds. Pending still carries exactly
`id` and `phase` for v1 peers. A complete review reserves its preparation
time plus 30 seconds for revalidation. The host advertises the shorter
confirmation window in `validForMs`. The original three-minute expiry and
120-second execution deadline still bound the second fetch. A refused
operation directs the user to the Mac without guessing why it failed.

An unresolved phone receipt holds competing publication, cleanup of the
local repository's task copies and new backups. Live GitHub reads run
outside the journal lock. Before acting, the host checks the receipt,
source and current history again.

After a lost reply, the Mac can check the original request without
sending it again. An unrelated advance on the target branch can still
leave enough evidence to confirm publication. If the Mac saved the pull
request ID before losing confirmation, it can verify creation even after
someone closes or merges that exact pull request. The published commit
must match the review. The Mac verifies any observed merge separately.
Approval to open a pull request never authorizes a merge.

If the pull request closes without merging, the Mac reports a pending
merge as refused. It confirms an update only if the reviewed head reached
the linked branch. Missing or conflicting evidence keeps a request on hold.

The common Kotlin delivery model describes the host's versioned review.
It has no dependency on pairing, device APIs or presentation. The mobile
adapter handles polling, lifecycle and approval. A future Compose desktop
client can consume this model with its own local authorization and transport.
Keep changes to Git, provider policy and reconciliation in the Rust host.
The SwiftUI client continues to use its existing local commands.

The [versioned delivery examples](../contracts/mobile/v1/examples.json)
cover review, polling, held and ready responses and confirmation. Update
the Rust and Kotlin contract checks together when the shape changes.

## Qualification

The Mac and both phone clients implement the following slices. Exercise them
in this order during the [joint device trial](../mobile/README.md#joint-trial-on-android-and-iphone).
The numbers retain the original milestone names. Host tests and unsigned
builds leave real device behavior open.

| Order | Verify on Android and iPhone | Boundary |
| --- | --- | --- |
| Mobile 1A | Pair over LAN and inspect selected projects, roles and waits. | Monitoring is the default. The Mac runs the work. |
| Mobile 1B | Guide the current Manager or answer one tool request. | Grant each action separately. Keep unsupported requests on the Mac. |
| Mobile 3 | Review activity, alerts, history and widget counts. | Check review markers, best-effort refresh, quiet hours and expiry. |
| Mobile 4 | Read saved reports, checks, diffs and selected output. | Review and output require separate grants. |
| Mobile 5 | Start a conversation and comment on a saved revision. | Both are separate from Manager guidance. |
| Mobile 6 | Draft, schedule, start and supervise work. Review outgoing commits. | A schedule creates drafts. The Mac checks each approval to push, open, update or merge a PR. |
| Mobile 2 | Select Tailscale, reconnect and revoke the phone. | Both routes use the same grant. Never silently switch routes. |

Run `cargo test --locked --lib -- mobile:: delivery::` at the repository root, then
the [phone checks](../mobile/README.md). Before enabling real use, verify
on both phone platforms that wrong, expired and mismatched certificates
fail before any offer or credential is sent. Exercise camera denial and
manual pairing, local network denial, unselected projects, sleep and
resume, concurrent Mac decisions, stale confirmations, revoke and restart.
Verify provider receipt separately from workflow acceptance.

During development, use `python3 -B scripts/test_groups.py run mobile-reconnect`
for the Mac-side listener, pairing and recovery cases. The `mobile-qualification`
group selects the same library cases as the command above and runs the slow
cleanup case alone. See [selected test groups](BUILDING.md#selected-test-groups).
Neither group covers the phone checks or issues a package receipt.

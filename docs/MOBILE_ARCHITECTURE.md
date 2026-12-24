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

The service scopes queue counts and pages to selected projects. Task detail
uses the effective attempt and current team. A role count cannot tell you
how far the task has progressed. The phone refreshes on return, on request
and every five seconds while active. Unconfirmed state disables decisions.

| Action | What the Mac checks | What the result means |
| --- | --- | --- |
| Guide or reply | Current Manager, attempt, generation, session, task version and exact question for a reply | Queuing, writing and submission are distinct from acknowledgement. |
| Edit or cancel | Same grant, eligible ordinary guidance and matching revision before reservation | A held reply or a reserved message stays locked. |
| Allow once or deny | Exact supported tool request, boot, session, generation, revision and workspace | Recording the choice precedes delivery. Neither proves command success. |

Only supported running Managers can receive guidance. Use Watch on the Mac
for terminal-only input. Role results carry a free-form summary. Only a
small list of fixed standalone questions can be shown without exposing
that report. All other questions stay on the Mac. Before a Manager switch
transfers queued desktop guidance, the service cancels messages created
on the phone. Receipt lookup checks the original message revision.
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

| Contract | State and limits |
| --- | --- |
| [Inbox](../contracts/mobile/v1/inbox.yaml) | Review markers cover up to 150 tasks per Mac instance and project. Renewed grants require explicit comparison. A partial comparison leaves gaps visible. |
| [Evidence](../contracts/mobile/v1/evidence.yaml) | Review uses saved material. Output has its own grant. Line feedback references the exact saved version. |
| [Conversation](../contracts/mobile/v1/conversation.yaml) | The Mac retains bounded context in memory per grant and project. Each turn launches a restricted print process. No provider session resume. |
| [Delegation](../contracts/mobile/v1/delegation.yaml) | Recheck the configuration and workspace on start. A schedule creates drafts. Automatic starts and explicit starts have different controls. |
| [Delivery](../contracts/mobile/v1/delivery.yaml) | Reserve the repository for each pending change. A restart preserves the reservation. The Mac can query the recorded operation with phone access disabled. |
| [Routes](../contracts/mobile/v1/routes.yaml) | The optional listener shares the original pin, grant and limits. Switching addresses preserves unresolved operation IDs. |

## Qualification

Run `cargo test --locked --lib mobile::` from the repository root, then
the [phone checks](../mobile/README.md). Before enabling real use, verify
on both phone platforms that wrong, expired and mismatched certificates
fail before any offer or credential is sent. Exercise camera denial and
manual pairing, local network denial, unselected projects, sleep and
resume, concurrent Mac decisions, stale confirmations, revoke and restart.
Verify provider receipt separately from workflow acceptance.

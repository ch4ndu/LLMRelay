# Mobile engineering

## Dependency injection and ownership

Use explicit constructor injection and manual wiring. Prefer small interfaces,
functions and concrete constructors. Inject clocks, ID generators, dispatchers
and native capabilities when they affect correctness. Verify every affected
entry point after wiring changes.

| Owner | Responsibility and lifetime |
| --- | --- |
| Android and iPhone entry points | Assemble native implementations. Keep scanners, permission callbacks and Activity references within their native lifetimes. Release `AndroidPlatform` with its Activity. |
| Foreground and background adapters | Support background reads without a screen. Share process-wide storage coordination and revocation checks even across separate adapters. Bind clients to their endpoint and close them on every exit. |
| Mobile session owner | Coordinate foreground access, pairing, request admission and receipts. Never treat process-wide grants, credentials or permissions as authority. Revocation tracking may keep only the identity needed to reject revoked grants. |
| Shared factories | Wire app operations and feature owners. Keep platform lookups, mutable service registries and dependency resolution out of features and content. |

Preserve the [companion screen signatures](../../contracts/mobile/v1/companion.yaml).
At the screen boundary, pass the binding-scoped `CompanionState` to a shared
factory. Wrap its narrow guarded operations in the relevant use cases and
inject them into the feature holder. Supply extra dependencies explicitly
through the factory or entry point. Keep platform services and general
dependency lookup out of `CompanionState`. Update the phone contract for
interface changes.

## Feature state and drafts

Use feature-scoped Model–View–Intent for drafts, confirmation, paging,
retry and competing results. Passive displays can take values and callbacks.

1. Give each feature one state holder per binding and route entry. Expose
   coherent read-only UI state through observable Compose state with private
   setters or a read-only `StateFlow`.
2. Translate screen input into typed intents. Use a sealed family for
   interacting choices. Handle them exhaustively and synchronously before
   starting work. Keep transitions pure and admit one operation at a time.
3. Return asynchronous outcomes to the same owner. Recheck the binding,
   route and relevant project, task, attempt, revision or selection on
   completion. Reject late results after cancellation or replacement.
4. Distinguish initial load, missing data, confirmed empty, stale content,
   read failure and retry. Track read availability, permission to mutate
   and work in progress separately. Keep dismissal and recovery available.
   Retain critical results until the exact consumer acknowledges them.
   Use transient effects only for disposable feedback.

The feature holder keeps a private draft in memory above compact and expanded
layouts for the valid editor lifetime. Discard it when the editor ends or
its binding, session epoch or target changes unless the feature contract
permits retention. Preserve the in-memory project idea across disconnect
and reconnect for the same grant and eligible project. Revalidate approval
independently of the draft.

Broader retention across reconnect, activation or Activity recreation needs
a product and privacy decision. Never save secrets or private drafts in
restorable UI state or restore them from it. Use protected persistence only
for explicitly permitted records.

## Use cases and data access

Inject focused reads and side-effecting actions into the feature owner.
Name them for outcomes such as `LoadConversation` or `SubmitReviewedTurn`.
Reserve the standalone name `Action` for the wire type. Reuse a guarded
operation directly when it already meets the contract. Introduce a use case
when it owns validation, transformation, sequencing, reconciliation or policy.
A function or method can suffice. Return pure results directly, suspend for
one-time work and use `Flow` for ongoing observation.

Adapters or repositories own data access, validation and mapping. Keep JSON,
transport, storage and native APIs out of content. Map wire values when their
meaning differs. Reuse validated app models when they fit. Retain the reviewed
identity for revalidation. Keep protocol polling and reconciliation with the
operation or state owner. Compose may start and stop screen work.

Check where parsing, I/O and large projections run. Move blocking or costly
work off Main. Apply small atomic UI updates, propagate cancellation and
bound concurrency and retries.

## Submission and recovery

Preserve guarded writes. The Boolean submit result reports only whether
the phone admitted the request. Reservation and transmission can still fail,
so admission cannot prove the host replied or the action was delivered.

| Stage | What the owner should do |
| --- | --- |
| Local rejection or admission | Keep unsent input recoverable in the valid editor until durable reservation. |
| Reservation | Persist the operation identity before sending. Allow editing again only under the same valid owner once the operation is proven unsent and its reservation safely released. Require fresh confirmation. |
| Possible transmission, lost reply or unresolved reservation | Check status using the original operation identity. Never replay automatically. |
| Host receipt | Match the exact operation. Explain what an applied receipt establishes for this feature and check downstream completion separately. |

For example, the Mac can [record a tool decision](../../docs/MOBILE_ARCHITECTURE.md#review-and-act)
before delivery. Delivery still leaves command success unconfirmed.

When changed behavior needs a specific result, expose its identity through
a deliberate phone contract change and check existing consumers. This alone
requires no wire change. Differences between operation lists cannot reliably
identify the matching result or establish that a result went to the wrong consumer.

## Platform data, time and trust

- Use `MobilePlatform` for native trust, secure storage, lifecycle and QR.
  Release delegates, cameras and temporary resources on every exit. Treat
  picker cancellation as neutral.
- Scope data before paging. Keep Rust, Kotlin and shared examples aligned
  on wire semantics. Use UTC epoch milliseconds at boundaries, localize
  only for display and use named durations for elapsed intervals. Recheck
  expiration when acting.
- Trace grants from Mac settings through host admission to the visible
  action. Recheck after route or pairing changes. Widgets and notifications
  may request fresh navigation only.
- Keep offers, credentials, private messages and request bodies out of logs,
  diagnostics, fixtures and backups. Use synthetic data. Limit diagnostics
  to predefined stages and safe reasons. Exclude raw content and identifiers.

## Focused review

Follow the [mobile audit and verification gates](../AGENTS.md#focused-audit)
and [build instructions](../README.md#build-from-source). Exercise public
feature intents or existing behavior seams. Check duplicate taps, cancellation,
replacement, refusal, retry, lost responses and lifecycle transitions where
relevant. Review ownership, invalidation and native wiring.

Report each finding with its trigger, source, consequence and smallest fix.
Rate severity separately from evidence. Mark evidence as confirmed, a risk
or needing measurement.

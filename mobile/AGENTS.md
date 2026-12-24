# AgentPane Mobile engineering guide

Follow the root engineering gates. Use this guide for Kotlin, Compose,
native phone adapters and shared protocol work. Read the relevant section
and the code it points to before editing.

| Task | Start here |
| --- | --- |
| Architecture and trust | [Mobile architecture](../docs/MOBILE_ARCHITECTURE.md) and [security](../docs/SECURITY.md) |
| Feature or bug fix | [Implementation](#implementation) and [state and ownership](#state-and-ownership) |
| Screens, previews or recomposition | [Compose](#compose) |
| Storage, networking or dates | [Data and time](#data-and-time) and the [v1 contract](../contracts/mobile/v1/api.yaml) |
| Review and verification | [Focused audit](#focused-audit) and [build commands](README.md#build-from-source) |

## Implementation

- Identify the user action, expected outcome and failure case. Surface
  assumptions that change behavior. For multi-step work, give each step
  a check. Reproduce a bug at its existing seam where practical.
- Read neighboring code and reuse its utilities, models, components and
  dependencies. Prefer commonMain. Keep the Gradle project independent
  of the Mac build.
- Solve the current problem with the smallest complete change. Keep
  unrelated cleanup out of the diff. Remove anything your change makes
  obsolete. Get approval before adding a framework or a substantial
  integration fixture.
- Use typed choices, exhaustive handling and explicit null checks.
  Never use Kotlin `!!`. Prefer smart casts, early returns or a meaningful
  unavailable state. Explain non-obvious ownership and platform constraints.
- Update the relevant contract, guide or build instructions when a durable
  rule changes. Keep a single source for each rule.

## State and ownership

- Follow the flow from a screen event through MobileState to the relevant
  read or action and MobileClient. Return state to the screen. The Rust
  service owns workflow decisions. Keep transport, storage and native APIs
  out of composables.
- Model interacting choices as explicit intents and state transitions.
  Use small read projections and write actions. When introducing a screen
  ViewModel, inject those operations and expose read-only state. Keep
  passive displays simple.
- Bind drafts, effects and callbacks to the current host, grant, task and
  revision as applicable. Reject stale results after a switch, replacement
  or cancellation. Admit one operation at a time and keep a critical result
  until its matching consumer has handled it.
- Tie collectors and polling to the foreground owner. Preserve coroutine
  cancellation. Release delegates, network clients, camera sessions and
  temporary resources on every exit. A cancelled picker is a neutral result.

## Compose

- Use the shared Material 3 theme, typography, color scheme and spacing.
  Reuse components and resource strings. Prefer shared string resources
  for new copy. Keep raw backend text out of errors.
- Give each component one job. Separate the screen that owns state from
  content accepting values and callbacks. Share repeated controls, dialogs
  and status rows. Keep dismissal available after a failed read.
- Collect state close to its consumer. Prepare grouping, sorting and
  expensive projections outside composition. Use stable item keys and lazy
  lists for long collections. Key effects and local drafts by identity.
  Use remember for local state or measured performance needs. Never save
  secrets or private drafts in restored UI state.
- Keep compact rows readable at large text sizes and in both color modes.
  Preserve 48 dp interaction targets independently of glyph size. Label
  icon actions, expose selection semantics and avoid gestures that swallow
  child taps. Give safe areas, navigation and keyboard insets one owner.
- Put Android previews in androidMain. Supply fixed synthetic state and
  time. Previews must work without storage, network or a real pairing.

## Data and time

- Use MobilePlatform for native trust, secure storage, lifecycle and QR.
  Move blocking work off the UI thread. Distinguish missing data, read
  failure, a confirmed empty result and a stale snapshot.
- Keep wire changes synchronized across Rust, Kotlin and the shared
  examples. Scope data before paging. Use UTC epoch milliseconds at the
  boundary, localize only for display and use named durations for elapsed
  intervals. Check expiration again when acting.
- Persist the operation identity before sending. On uncertainty query the
  original receipt. Keep offers, credentials, private messages and request
  bodies out of logs, diagnostics, fixtures and backups. Use synthetic data.

## Focused audit

For companion work, follow the [feature envelope](../contracts/mobile/v1/companion.yaml)
and the affected feature contract beside it. Trace the grant from Mac
settings through host admission to the visible phone action. Include a
changed route or pairing in stale-state checks. A widget or notification
can request fresh navigation only.

1. Trace every changed action through the state owner, actual consumer and
   visible result. Check duplicate taps, cancellation, retry, stale responses
   and lifecycle transitions where relevant. Verify platform bindings and
   both sides of any protocol change.
2. Check changed Compose paths for recomposition, list identity, state
   ownership, accessibility, insets and navigation. Check time conversions,
   access scope and failure handling on data paths. Fix open defects or
   identify the outstanding decision before calling the work complete.
3. Run focused host tests for valid and invalid paths. Compile affected
   platforms using the README. Check both for shared changes. Use the root
   checks for Mac or Rust changes. The build owner coordinates Gradle cleanup.
   Use `./gradlew --stop` only when it cannot interrupt another build.
4. Report behavior evidence separately from tests and compilation. State
   what remains unobserved. Obtain explicit authorization for live service,
   device, simulator or emulator checks.

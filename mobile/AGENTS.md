# AgentPane Mobile engineering guide

Follow the [root engineering workflow](../docs/ENGINEERING_WORKFLOW.md).
Read the relevant guide and neighboring code before editing. Use both
engineering and Compose guidance for interactive features. The Rust host
owns permissions, workflow decisions and execution.

| Task | Start here |
| --- | --- |
| Architecture and trust | [Mobile architecture](../docs/MOBILE_ARCHITECTURE.md) and [security](../docs/SECURITY.md) |
| Kotlin, platform adapters or feature state | [Mobile engineering](docs/MOBILE_ENGINEERING.md) and [state and ownership](#state-and-ownership) |
| Screens, previews, accessibility or performance | [Compose guidelines](docs/COMPOSE_GUIDELINES.md) |
| Storage, networking or dates | [Data and time](#data-and-time) and the [v1 contract](../contracts/mobile/v1/api.yaml) |
| Review and verification | [Focused audit](#focused-audit) and [build commands](README.md#build-from-source) |

## Implementation

- Identify the user action, expected outcome and failure case. Surface
  assumptions that change behavior. Give each step a check. Reproduce
  bugs at an existing seam where practical.
- Prefer shared Kotlin in `commonMain`. Reuse utilities, models, components,
  dependencies and contracts. Keep the Gradle build independent of the Mac.
- Make the smallest complete change. Remove what it makes obsolete and
  leave unrelated code alone. Get approval before adding a framework or
  substantial integration fixture.
- Handle typed choices exhaustively and nulls explicitly. Never use Kotlin
  `!!`. Prefer smart casts, early returns or a meaningful unavailable state.
  Explain non-obvious ownership and platform constraints.
- Update the relevant contract, guide or build instructions when a durable
  rule changes. Keep a single source for each rule.

## State and ownership

Trace events through the feature owner and guarded operations to
`MobileState` and `MobileClient` where applicable. Return results to the
same owner. Follow [feature state and draft lifetimes](docs/MOBILE_ENGINEERING.md#feature-state-and-drafts)
when handling replacement, cancellation or reconnect.

## Compose

Separate the route from content that takes values and callbacks. Follow
the [Compose guidelines](docs/COMPOSE_GUIDELINES.md) for layout changes,
effects, list identity, navigation, insets and accessible controls.

## Data and time

Use [platform data and trust rules](docs/MOBILE_ENGINEERING.md#platform-data-time-and-trust)
for native access, privacy and expiry. Follow [operation recovery](docs/MOBILE_ENGINEERING.md#submission-and-recovery)
when a write may have reached the host.

## Focused audit

Follow the [feature envelope](../contracts/mobile/v1/companion.yaml) and
the affected feature specification beside it.

1. Trace each changed action through its state owner, guarded operation
   and actual consumer to the visible result. Verify failure and stale
   state using the [focused review](docs/MOBILE_ENGINEERING.md#focused-review).
2. Check changed Compose paths against the rendering and interaction guide.
   Check data scope, time conversions, platform bindings and both sides
   of protocol changes. Fix defects or identify the outstanding decision.
3. Run focused host tests for valid and invalid paths. Compile affected
   platforms using the [build guide](README.md#build-from-source). Compile
   Android and iPhone for shared changes. Use root checks for Mac or Rust
   changes. Coordinate Gradle cleanup with the build owner. Use
   `./gradlew --stop` only when it cannot interrupt another build.
4. Obtain explicit authorization for live service, device, simulator or
   emulator checks. Report source evidence, tests, compilation and authorized
   runtime observations separately. State what remains unobserved.

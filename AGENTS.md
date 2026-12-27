# AgentPane Project Instructions

AgentPane has a native SwiftUI and AppKit macOS app, a local Rust workflow host
with SQLite state and Compose Multiplatform companions for Android and iPhone.
Read the current implementation and only the guides relevant to the task.

## Contract Routing

| Area | Guide |
| --- | --- |
| Product promises, user journeys and regression checks | [Product requirements](PRD.md) |
| Scope, completion verification, Git identity/authority, completion-driven waits | [Engineering workflow](docs/ENGINEERING_WORKFLOW.md) |
| General code quality, external references, Swift client rules, deslop | [Coding standards](docs/CODING_STANDARDS.md) |
| Rust implementation, tests and review | [Rust host](docs/RUST_HOST.md) |
| Product architecture and design decisions | [Research and plan](RESEARCH_AND_PLAN.md) |
| Application TRIP workflow, roles and review gates | [Workflows](docs/WORKFLOWS.md) |
| Project initialization and configuration | [Project setup](docs/PROJECT_SETUP.md) |
| Sessions, recovery, startup and diagnostics | [Operations](docs/OPERATIONS.md) |
| Authentication, permissions and isolation | [Security](docs/SECURITY.md) |
| Build, test commands and local packaging | [Building](docs/BUILDING.md) |
| Roadmap and open decisions | [Milestones](docs/MILESTONES.md) |
| Installed Mac, Android, iPhone and release acceptance | [Release checklist](docs/STABILIZATION_CHECKLIST.md) |
| Companion setup, architecture and Kotlin guidance | [Phone guide](mobile/README.md), [Mobile architecture](docs/MOBILE_ARCHITECTURE.md), [Mobile engineering](mobile/AGENTS.md) |

## Required Gates

All engineering tasks follow [Engineering workflow](docs/ENGINEERING_WORKFLOW.md)
and the applicable [Coding standards](docs/CODING_STANDARDS.md).
Check affected [product requirements](PRD.md) before changing behavior and
verify the corresponding user journeys before reporting completion.
Completion requires verifying the actual requested behavior, separately from build success.

For Rust implementation, tests and review, also follow the relevant
[Rust host rules](docs/RUST_HOST.md). If work can outlive a request, identify
who owns completion and how to determine the outcome after interruption.

Keep test coverage moderate. Run failures and related cases during repairs.
Use `./scripts/verify.sh --quick` for routine cross-cutting checks. Reserve
the full `./scripts/verify.sh` for a stable release candidate or changes
that need the full suite. Reuse a matching receipt when packaging.

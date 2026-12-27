# Engineering workflow and authority

These requirements apply to every engineering task in this repository.
Follow the global engineering baseline at
`~/.codex/skills/trip-explorer-workflow/references/engineering-baseline.md`
for planning, feasibility, complexity, proportional verification, and completion.
Apply it proportionately; this does not activate the full TRIP workflow or add
routine approval gates. Existing project constraints and authorization apply.
Use [Coding standards](CODING_STANDARDS.md) for implementation and review guidance.
When explicitly requested, use the global TRIP Explorer workflow at
`~/.codex/skills/trip-explorer-workflow/SKILL.md` for development.
Its role settings, review limits and approval gates apply to that run.
The application’s embedded workflow has its own [contract](WORKFLOWS.md).

## Default Engineering Gate

Before changing behavior, identify affected [product requirements](../PRD.md)
and the user journeys that must keep working. Include those checks in the
plan and review. If a proposed change removes an existing choice, makes it
unreachable or changes its default, surface that tradeoff for an explicit
product decision. Keep an unmet requirement visible as a gap.

For [Rust host changes](RUST_HOST.md), identify the user action and the
failure that matters. For concurrent or persistent work, trace admission,
when the action can take effect, cancellation, durable evidence and recovery.
Verify the supported path and the relevant refusal or interruption. Confirm
the selected tests exercise the changed path. Report compilation, behavior
checks, fixture evidence, live observations and open acceptance gaps separately.

For a provider or workflow change, compare the old and new supported
combinations of agent, role, version and folder. Trace creation, editing,
queueing, actual launch, interruption and recovery for the affected paths.
Exercise a supported case and a refusal. A passing separate-workspace run
cannot establish original-folder support. Record which checks used a real
provider, which used a fixture and which still need a person. Keep the PRD,
operator instructions and focused regressions aligned with approved changes.

Before calling any coding task complete, verify the delivered work against the user's actual request.

- Re-read the latest user request and the constraints added during the task.
- Check each named behavior, screen, flow, and platform path against the implementation.
- For UI work, trace the exact clicks/actions the user mentioned and confirm they are wired, not just that the project compiles.
- Treat build/compile success as necessary but not sufficient.
- If anything remains incomplete or descoped, state it explicitly and continue working unless the user has explicitly accepted the gap.
- Final responses should separate request verification from build/compile verification.

## Git Identity and Attribution

- Use only the configured Git `user.name` and `user.email` when creating or amending commits and tags.
- Never add AI attribution to commit messages, annotated tags, pull-request descriptions, release notes, or generated changelogs.
- Never add `Co-Authored-By`, `Generated-By`, `Generated with`, `Claude-Session`, or similar attribution for Codex, OpenAI, Claude, Anthropic, or any other AI system.
- Before creating a commit, inspect the complete proposed commit message for prohibited attribution.
- After creating or amending a commit, run `git log -1 --format=%B` and immediately amend it if prohibited attribution is present.

## Completion-driven engineering waits

Keep the manager active. Continue independent work, then block on the
running process, a native agent wait or the exact completion receipt.
For external roles, use unique result and atomic completion paths under
the project’s ignored `.local/` directory. Verify the invocation, session,
exit status and result digest before recording each outcome. Read the
result once. Check the original invocation if evidence is missing or
ambiguous. Completion alone grants no approval.

Do not start detached watchers, queue wake-up messages, poll unchanged
logs or repeat work after an uncertain delivery.

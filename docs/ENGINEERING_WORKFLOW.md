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

For global TRIP Explorer runs, keep the manager active and wait directly for
the role or its exact receipt. Skip the watcher and queue instructions below.

### Other workflows

- Prefer supported completion notifications or a blocking tool wait over repeated
  model turns that sleep, read unchanged logs, and check again.
- For external CLI roles/jobs, save the result and atomic completion receipt,
  then use a local watcher to call `codex queue --thread <manager-session-UUID>
  --message <completion-reference>` once. Bind the exact task/generation and
  result paths; never infer success from a wake-up message.
- Use the shared helper `/Users/murali/.codex/bin/codex-completion-wakeup.py`
  after reading `/Users/murali/.codex/COMPLETION_WAKEUPS.md`. The older
  `.local/trip-explorer/completion-wakeup/notify.py` is retained local tooling,
  not the default launcher. Neither helper is shipped application code. Use a
  unique receipt per invocation, explicit parent thread UUID, and the real Codex
  executable. Keep its `.wake.json` delivery record.
- A watcher's `watching` state proves only that receipt monitoring started;
  it does not prove that `codex queue` can deliver. Detachment does not broaden
  the launch environment's permissions. Queue submission needs write access to
  Codex's local state database outside this repository. A previous
  `attempt to write a readonly database` delivery failure rules out relying on
  another watcher launched in the same sandbox. For a new job, use an approved,
  narrowly scoped helper launch outside that sandbox, or use a supported direct
  completion wait. Never bypass permissions or edit the queue database directly.
- Read the latest relevant delivery record before reusing a notification route.
  Do not equate an armed watcher with verified delivery or promise automatic
  resumption while queue access is unresolved. A failed or ambiguous submission
  is not authorization to resend the old notification, restart the worker, or
  repeat completed work; recover its saved result once and record it as handled.
- Do independent useful work while waiting. Once exhausted, leave only safely
  detached work running and yield; the completion message should resume the
  manager. Do not promise automatic resumption until the notification path has
  been verified. Progress updates should follow actual events, not model polling.
- On wake-up, inspect the receipt/result once and continue under existing role,
  approval, review, and accounting gates. A duplicate wake-up must not repeat work.
- A watcher deadline requests inspection; it never kills or retries the worker.
  Failed or ambiguous queue delivery remains visible in its delivery record and
  must not be retried automatically. This helper is not machine-restart recovery.

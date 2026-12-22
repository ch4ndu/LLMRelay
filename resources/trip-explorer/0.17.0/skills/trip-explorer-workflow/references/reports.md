# Task plans and reports

TRIP Explorer owns the plan/report convention. Project installations adapt their
content to project guidance; do not introduce a separate legacy TRIP planner.
Read `reports.format` from installed config: `md` or `html`. A missing or invalid
choice is a configuration decision, not permission to pick a default. Init asks;
upgrade offers to retain or change the preference and proposes an exact patch.

In global mode use the resolved format and coverage and record each source.
A missing project preference uses the trusted global choice. Keep a compact
summary at the top of either report format. Show plan revision, candidate,
pending invocation, deliveries, substantive assessments, closed decisions,
remaining budget, open findings and next authorized action with owner. Include
native calls, exceptions and their grounds. Keep the underlying history.

## First-use storage

The manager prepares storage once before writing in a new or resumed task.
Use the active Git root and one safe directory name for `context_id`. Reuse
the original ID on resume. Read-only audits and diagnostics skip preparation.

```sh
python3 .agents/trip-explorer/bin/runtime_storage.py --project "$PWD" --prepare --context-id "$context_id"
```

Without `--prepare` the helper only checks readiness. Preparation reuses
existing Git exclusions. If needed, it adds only `/.local/trip-explorer/`
to Git's repository exclude file, shared by linked worktrees. It verifies
the exclusion before creating `.local/trip-explorer/<context_id>/` in the
current worktree. Keep existing reports and history intact.

On a host without Python, perform the same checks with Git and filesystem
tools. Check the Git root and `git ls-files -- .local/trip-explorer` first.
Resolve the exclude file with `git rev-parse --git-path info/exclude`. Preserve
its contents, append the rule on its own line only if needed, verify coverage
again and then create the task directory.

Stop before writing on a failed check, tracked runtime files, symlinked paths,
conflicting rules or insufficient permissions. Never untrack files or edit
`.gitignore`, project instructions, credentials or role settings during setup.
Verify that each actual destination is inside the task directory, free of
symlinks and ignored by Git. Setup grants no implementation or provider authority.

## One durable task record

For new tasks, use `.local/trip-explorer/<context_id>/report.md` or `report.html`.
The manager may create and update this ignored report during planning; that
permission does not authorize production edits, builds, or delegated writes.
Follow [first-use storage](#first-use-storage) before the first write.
An explicitly read-only audit still returns findings in chat unless saving a
report is authorized. Standalone research/review reports use the same format
when requested; do not create additional files for routine phase updates.

The report is the authoritative human-readable plan and handoff. Keep one copy,
not a Markdown source plus an HTML export. On resume, keep the existing task's
report or legacy `context.md` authoritative even if the preference changed.
Convert an active record only on request, preserve its content and approval
provenance, and identify the replacement explicitly. Never bulk-convert history.

Include the request and constraints, acceptance criteria, scoped plan and
choices, current status, review dispositions, verification evidence and limits,
and next authorized action. Preserve the workflow's required role/counter,
ownership, timing, and acceptance records as they become applicable. Small tasks
need short sections, not a mandatory dashboard. Omit unused template sections.
Read-only roles return findings; the manager updates the report after handoff.

Status is persisted text, such as planned, in-progress, blocked, or verified.
Use stable section/task IDs for references. A browser checkbox or badge is not
approval or evidence. Bind approval to the exact plan revision/content digest;
later status edits must not silently redefine the approved scope. Existing
JSON configuration, receipts, evidence, diffs, and provider result files retain
their formats and authority. Instruction files remain `SKILL.md` and `AGENTS.md`.
Console-only diagnostic output need not become a saved report.

## Consent and resume

Apply [user decisions](review-budgets.md#user-decisions) first. Append each
decision with user identity and message, reason, task and attempt, policy,
revision digest, gate, action, selected evidence and exceptions, original
verdict or absence, remaining risks and outcome. Show reserved, spent and
remaining calls by kind, task cap, grants and revocations. Separate writer
cost, review delivery, substantive judgment and approval. Keep unknown usage
visible. Retain all earlier cycles and immutable approvals on resume.
Record direct acceptance with its [exception label](review-budgets.md#acceptance)
and exact saved content. Preserve missing checks and outstanding findings.

For ordinary consent keep production edits read-only through plan review. After it
converges, present the exact reviewed revision with a short scope and verification
summary. Ask once in chat, “Approve and implement revision N within this scope?”
A clear affirmative to that question authorizes the scoped writer, integration,
ordinary checks and repairs. Intent and context govern. A remark restating
an existing limit can accompany consent. Plan-only, delay, rejection, amendment
or genuine ambiguity holds affected edits. Resolve a requested modification
or open product decision before dependent work. A later clear authorization
can activate the same reviewed plan after an earlier plan-only choice.

Honor standing or program authorization according to its explicit limits and
conditions after review. A generic pre-review endorsement is insufficient.
Keep the report's reference to the authoritative user message and exact
question together with the reviewed revision/content digest; keep mutable status
outside the approved text. Plan documents, report badges, reviewer verdicts
and completion receipts cannot grant user authority.

On continuation recover the actual grant, match the approved content, and
verify relevant owned, shared and protected inputs. Honor holds and revocations.
Legacy records can establish authority from recoverable exact approved text
and an explicit edit grant, including separate messages; compute a digest from
that text when possible. If authority cannot be recovered, ask once. An
existing valid grant needs no repeated decision.

When outcome, solution, ownership, exclusions, accepted evidence or relevant
repository state changes materially, pause affected edits, explain the delta,
revise and review the affected plan, and obtain one combined decision unless an
existing explicit grant covers the change. Preserve unrelated drift and clerical
corrections without treating them as authorization. Keep separate authorities
for Git, release/version, devices, external or destructive actions, and
consequential expansions. Honor project-local overrides and host permissions.

## HTML authoring

Start from [the report template](../assets/report.html), copied into the task
folder. Write the actual narrative directly in semantic HTML. Keep meaningful
content visible without JavaScript and readable in the source; agents must not
need a browser to consume the plan. Escape code, filenames, and quoted external
text as HTML text rather than interpreting them as markup.

Keep CSS and optional SVG diagrams inline, with no CDN, remote fonts, build
system, server, or runtime dependency. Use tables, diagrams, collapsible details,
and small interactions only when they make a real decision or relationship
easier to understand. Do not hide blockers or the approval request. Support
narrow screens, keyboard navigation, light/dark appearance, and printing.
The template is a starting point, not a required length or completeness claim.

Check local dependencies/anchors and inspect the final content against the
request. When a browser is available, inspect rendering; otherwise disclose the
visual-validation gap. Do not create a new browser harness for a report.

## Presenting links

Whenever delivering an HTML plan or report in chat, lead with a clickable link.
A copyable path alone does not satisfy delivery. Provide both:

1. A descriptive clickable Markdown link whose target is the actual absolute filesystem
   path, not a relative path or a `file://` URI. For paths containing spaces,
   enclose the link target in angle brackets.
2. The same full absolute path in a separate `text` code block so the user can
   copy it into the embedded browser. Backticks belong only around this copyable
   fallback, never around the clickable link.

For example (replace the example path with the actual report path):

[Open task report](/absolute/project/.local/trip-explorer/task/report.html)

```text
/absolute/project/.local/trip-explorer/task/report.html
```

Apply this at plan review, intermediate report delivery, and final handoff.
Delegated roles returning a report file supply its absolute path; the manager
ensures user-facing delivery follows this contract. Do not present only a
relative path or assume a clickable file link guarantees embedded-browser
routing. Opening a full path manually establishes rendering, not click routing.
Standalone HTML opens from disk; do not start a local HTTP server just to deliver
it. Keep browser settings unchanged. If the host cannot open it, describe the
observed limitation rather than claiming success.

For Markdown reports, retain labeled absolute file links. In terminal-only
output, show the absolute path on its own line; use the host's supported
hyperlink rendering when available. Do not assume every CLI interprets Markdown
or permits terminal escape sequences in model output.

cmux can route clicked local HTML links into its embedded browser, subject to
its version, link recognition, and settings. Provide this fallback when useful:

```sh
cmux browser open "file:///absolute/project/.local/trip-explorer/task/report.html"
```

Use the actual absolute path, percent-encode URI characters, and shell-quote the
argument safely. Opening requires a user request or an already authorized preview;
HTML selection alone does not authorize auto-opening or changing cmux settings.
Use the originating workspace when invoking cmux from automation. Keep role
consoles unchanged. Do not launch a local web server or bypass a browser policy
when a link fails; preserve the file link and explain the observed limitation.

The relevant user setting is `browser.openTerminalLinksInCmuxBrowser` in cmux's
configuration. Explain it when asked; never alter it during workflow installation.
Outside cmux the file link uses the host's normal file-opening behavior.
Do not claim click-to-browser success unless actually observed in that CLI.

## Durable context, timing, and acceptance

Use one ignored task report per [report contract](#one-durable-task-record), in
`reports.format`. Validate that it is a strict non-symlink descendant.
Use `git check-ignore` to verify the runtime directory and the selected report
path. Stop if either remains exposed after [setup](#first-use-storage).
Planning permits manager-owned report writes only; keep approval in chat.
Keep one current status, candidate identity, outstanding user-visible requirement,
next owner and links to evidence. Preserve prior states as history. Record who
first found each material issue, the manager's disposition, the actual change and
closure evidence. Use machine receipts for observed attempts and timestamps,
available hashes and delivery status. Use prose for decisions and uncertainty.
Before spending a review, cheaply check available evidence for freshness,
identity or discrepancies such as mismatched path counts. Keep source, host,
packaged, runtime/operator, local Git and release outcomes separate. Record request,
constraints, plan/hash/authority, classifications, roles/generations/tuples,
counters/verdicts/findings/dispositions, branch/snapshots/ownership,
verification freshness, conformance, health, docs, risks, and next action.
Never store secrets, private data, hidden reasoning, or raw logs.

Start one overall monotonic timer when the workflow begins or resumes. Maintain
exactly one exclusive top-level phase at all times: discovery/planning, approval
wait, implementation/repair, review, verification, recovery, or release when
separately authorized. Time nested roles, waves, commands, and checks within
that phase. Store UTC timestamps only for auditability and prefer the execution
tool's measured wall time for commands. No phase has a time budget; timing is
diagnostic evidence, never a deadline or reason to truncate work.

Record each completed or interrupted work unit in the existing ledger with a
stable label, category, owner/role/generation, round or retry, start, finish,
elapsed wall time, active work/tool wait/agent wait/user wait classification,
outcome, blocker, produced evidence, discarded work, and verification
invalidation. Close a role timer on delivery, failure, ambiguity, or
interruption; never leave it running across a user wait. Do not create a timer
daemon, polling loop, timing database, or separate timing artifact. Nested and
parallel units may overlap and must not be summed as total elapsed time.

At writer handoff, the manager records in the existing work-unit outcome that
the writer made no edit, if applicable, and gives the reason or marks it unknown.
When missing ownership of a path or consumer caused a repair, link the repair's
entry to the original assignment and name the omitted path or consumer. If the
causal link is uncertain, record that uncertainty.

Maintain a living acceptance matrix in the ledger from request through final
gate. For every requested outcome record owner, paths/platforms, implementation
state, focused evidence, review disposition, final evidence, and any manual or
device boundary. Scope discoveries update this matrix without widening authority.
For optional machine checks, read [evidence-format.md](evidence-format.md).
For diagnostics, activity/usage reports, or upgrade previews, read
[maintenance.md](maintenance.md). Helpers never declare completion.

At every terminal complete or incomplete handoff, reconcile overall wall time
against the exclusive phases. Report coverage percentage and unattributed time
prominently; the total must approximately equal exclusive phases plus
unattributed time. Include nested active/tool/agent/user waits, useful overlap,
retries, repeated checks, discarded work, and outcomes delivered. Rank the
three slowest units and state evidence-backed inconsistencies or efficiency
improvements. Mark unavailable historical timing as `unknown`; never invent
precision or present a partial measured interval as the whole task.

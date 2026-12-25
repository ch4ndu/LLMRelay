# Adaptation contract

The generic package owns workflow roles, approval boundaries, proportional
ownership/dependency mapping, review accounting, scoped snapshot safety,
verification pacing, final-repair semantics, task duration and optional timing diagnostics, and
optional cmux projection.
A project installation owns repository-specific guidance, delegated-role
profiles/adapters, preflight evidence, documentation ownership, build/test
commands, platform gates, and final report language.

In [explicit global mode](../assets/templates/trip-explorer-workflow/references/maintenance.md#global-setup-and-discovery),
the trusted user installation owns role selection, adapters, qualification
and default preferences. The checkout still owns engineering rules and
verification. Project instructions and a TRIP installation are optional.
Use the active worktree for reports and recheck local evidence on every task.
Never inherit permission, counters or approval from another project.

## Required invariants

- After independent review, ask once whether to approve and implement the
  exact revision within the stated scope. Record the user's original decision
  against that plan. Honor plan-only replies, holds, revocations, explicit
  standing grants and deliberately stricter project policies. Recover legacy
  grants on resume. A material change outside the grant needs a new decision.
  The manager may write local planning records while production is read-only.
- Before the first authorized task write, follow [first-use storage](../assets/templates/trip-explorer-workflow/references/reports.md#first-use-storage).
  Keep read-only audits and diagnostics free of setup writes.
- Require an explicit `reports.format` choice (`md` or `html`) during installation
  and offer to retain or change it during upgrades. Use the shared
  [report contract](../assets/templates/trip-explorer-workflow/references/reports.md)
  for task plans, reviews, handoffs, and clickable report links.
- Use one retained writer by default. Use several only for disjoint exact
  ownership after shared seams are frozen, with one manager integration owner.
- Name one serialized build owner per checkout; other writers do not run
  competing write-producing build, test, formatter, generator, or cleanup work.
- Require one installed `testing.coverage` selection and honor it for every task:
  `minimal` defaults to zero new tests and allows at most one justified cheap
  causal test; `moderate` expects focused causal coverage of each meaningful
  deterministic changed behavior or accepted defect using existing seams; and
  `extensive` expects comprehensive relevant success, failure, boundary,
  regression, and interaction coverage wherever deterministic existing seams
  permit. Carry the selection through planning, writer/repair prompts, review,
  verification, and final conformance. It is not a percentage or count quota.
  Reuse or repair sufficient tests; new bug-fix tests require a genuine behavior
  coverage gap. Follow the workflow’s [behavior-testing rules](../assets/templates/trip-explorer-workflow/references/behavior-testing.md)
  for TDD, causal evidence, and existing-test changes.
  Every profile pauses before a test-only production seam, new fake/helper
  framework, dependency, permanent harness, exhaustive low-value permutations,
  or materially disproportionate test growth. Do not run a device, emulator,
  simulator, or live runtime path unless explicitly authorized.
- Preserve [user decisions](../assets/templates/trip-explorer-workflow/references/review-budgets.md#user-decisions)
  across all recommendations above and below. Keep explicit exceptions
  separate from verdicts, execution authority and approval evidence.
  Install the unchanged workflow asset `assets/progression-policy.json`.
  Grant five plan and five ordinary code deliveries once per task, one
  initial final and one conditional cycle with separate retained recheck
  and fresh follow-up. Stop on approval. Offer extensions or overrides
  when blocked. Count ambiguous and delivered reviews across the lineage
  toward any user cap. Never silently retry or reset spend.
- Track drift in owned/shared/protected paths and freeze the aggregate candidate
  once; unrelated outside-scope drift does not invalidate every lane.
- Run focused invalidated checks during development and one post-review final
  matrix for an unchanged candidate. Later repairs rerun only invalidated
  dimensions unless a shared/build/release input invalidates the aggregate.
- Reconcile total wall time against exclusive phases and report unattributed
  time, waits, overlap, retries, and discarded work. Timing measures work; it
  never imposes a phase time budget.
- Keep cmux optional and observational. Missing or failed cmux must never block
  the workflow, and cmux must never hold authoritative state. When active, use
  one manager pane on the left and one shared split on the right. Open
  each CLI-backed role in its own unfocused terminal tab on the right to show
  Codex console output, Claude public activity or the validated AGY response. Never replace these
  with generated summaries, inject Git status/diff
  commands or add pane-locking machinery. Report presentation follows the report
  contract; other Markdown, diff, browser, or simulator previews remain excluded.
- Launch each role directly through the installed cmux role runner. Never route
  it through another `TRIP-*` or `codex-*` orchestration wrapper, and require
  every role prompt to prohibit nested delegation or agent launches.
- Reuse an idle role tab only through the observer's launch action. Never send
  prompt or control prose directly to a pane because its shell will execute the
  text after the prior agent process exits.
- Report meaningful state changes. Keep the manager turn active and use
  native agent waits or block on the process or exact receipt. Do not queue
  completion messages into the conversation.
- Require causal controls for focused behavior tests.
- Do not infer commit, push, merge, tag, version, publish, release, device, or
  destructive authorization from implementation authorization.
- Follow the project's documentation conventions, including required public API
  comments. Keep explanations accurate when behavior changes.
- For a reversible diagnostic, record the hypothesis, representative artifact,
  control and restoration path. Follow the ordinary gates on production promotion.
  Recommend fresh verification for production changes. Disclose exceptions.

## Project configuration

`.agents/trip-explorer/config.json` contains:

- `project_name`
- `guidance`: project-relative regular files or directories to read when relevant
- `verification.focused`: development and repair commands
- `verification.broad`: broad/project-wide final commands
- `verification.cleanup`: cleanup commands after verification
- `reports.format`: `md` or `html`; user-selected task plan/report format
- `documentation.no_change_text`
- `observability.cmux`: `auto`, `on`, or `off`; `TRIP_CMUX` may override it
- `roles`: exact mappings for Explorer, Plan reviewer, Implementer, Code
  reviewer, and Final verifier
- `profiles`: user-selected adapter, provider, model, effort, authority, and
  session contracts referenced by roles
- `testing.coverage`: `minimal`, `moderate`, or `extensive`; required and
  binding for every task

Commands are declarative evidence for the manager, not an automatic pipeline.
Select only checks applicable to the candidate and record freshness and
invalidation.

`.agents/trip-explorer/adapters.json` defines built-in CLI, native-agent, and
structured custom-CLI adapters without credentials. `preflight.json` preserves
the installation's manual receipts and any compatible initial evidence.
Only when every required capability has matching portable user proof
may an installation supply `{"receipts":[]}`. Include manual receipts for
native, custom and AGY roles in mixed setups. Never fabricate a receipt or
repeat a covered probe to populate this file.
Keep live capability updates in the trusted external store. Reuse proof for
supported effort changes only under the [qualification rules](../assets/templates/trip-explorer-workflow/references/maintenance.md#optional-provider-qualification).
The active host agent remains manager. Never substitute another adapter,
provider, model, effort, authority, or session mode.

`auto` uses cmux when its CLI and socket are reachable. `on` requests the same
best-effort integration explicitly. Fall back to direct collaboration only
when no delivery is unresolved. `off` skips probing. The installed `cmux_observer.py` attaches
to hook-disabled current workspaces and opens passive role terminals backed by
`cmux_role_runner.py`. The provider-aware runner invokes the selected CLI
adapter, writes the clean final response, atomic status metadata and completion
receipt for manager orchestration, and does not auto-approve commands. Native-agent profiles remain
owned by the active host manager rather than the CLI runner.

Preserve the workflow's direct launch and approval reuse contract when adapting
the skill. Keep the absolute installed launcher, action, project, global state
when selected, workspace when applicable, role and any explicit
`--session-profile` and `--session-effort` ahead of attempt-specific arguments.
Keep preparation, verification and logs outside the host execution
request. Preserve native trust decisions and independent review gates.

Keep saved role assignments as defaults. Apply [session role overrides](../assets/templates/trip-explorer-workflow/SKILL.md#session-role-overrides)
from the current manager conversation only. Pass the selected profile ID
and requested effort through the direct and cmux routes. For a retained override resume include
`--resume-from` with the matching prior completion receipt. Preserve the
logical role, exact permissions and remaining review counts.

CLI compatibility is capability-based. The package release notes record dated
qualification results with the CLI versions and profiles that were exercised.
An unlisted version is eligible when its selected adapter passes exact-profile
preflight for model acceptance, enforced authority, required session behavior,
and clean final-result capture. No guarantee covers every past or future CLI:
missing capabilities or incompatible invocation/output formats require a
qualified native-agent mechanism or structured custom CLI adapter selected
through the existing configuration process. Never silently remove authority
flags, substitute profiles, or retry a failed call to make it work.

At task start, compare CLI profiles' selected executable canonical identity,
CLI version, and adapter fingerprint with recorded preflight evidence, using
the optional workflow doctor or equivalent host checks; custom CLIs use their
documented safe identity check. Native profiles record available host identity
as `native_runtime_identity` and the same adapter fingerprint; disclose absent
stable identity rather than inventing it or a version command. The manager
compares available host evidence and assesses native continuity. An absent
stable identifier alone is not drift or failed capability evidence, but must
not be presented as verified continuity.
The role runner validates stored profile receipts. For AGY it also checks
the canonical executable, version and adapter fingerprint before dispatch. Missing required CLI identity, runtime drift,
or unestablished native continuity requires affected profiles' live preflight
before reuse; drift invalidates prior proof, not the CLI version's eligibility.
Preserve project-selected models, efforts, authority, and session
contracts. Updating this workflow does not install or upgrade any CLI.
Resume built-in retained calls with `--resume-session <UUID>` from the same logical
role/profile/lane's completion receipt; pass it through observer `launch` too.
Custom retained calls require the independently verified handoff procedure
documented during init; the generic runner does not discover their first session ID.
Fresh verifiers reject resume. Each invocation needs unused result/completion
paths. Claude retained calls persist; its read-only roles use restricted mode,
safe mode, strict MCP configuration, and only Read/Grep/Glob tools with no
permission prompts. Codex reapplies sandbox and approval policy on resume.
Google Antigravity uses the built-in `agy` adapter and per-call permission
settings. Preserve the reader write denial, writer workspace limits and
command, MCP and URL denials on resume. Accept only a successful JSON
response with a conversation UUID matching any requested resume. Keep raw
JSON out of the result and validate requested edits independently.
Receipts distinguish provider exit from runner/result/session failures and
record the native ID source; Codex uses its ordinary console header and Claude
validates the session ID in stream events against its explicit CLI UUID. These
are not model self-attestations or approval. Keep stderr separate from results.
Bundle the complete `runtime-files.json` helper set with the runner. Claude's `stream-json --verbose`
events supply public text, tool invocation details, and completion/failure to
the activity display. Only a successful final result event supplies the result
file; malformed/missing/duplicate results and session mismatches fail closed.
Do not persist raw event logs or expose private reasoning. This is a readable
event display, not Claude's interactive UI or an agent-generated summary.

Optional maintenance helpers remain evidence producers. The doctor compares
safe installation inventories and recorded CLI identity without running model
preflight or repairs. Saved upgrade previews bind sources, protected project
state, and staged artifacts; drift invalidates a proposal, and rollback restores
actual customization snapshots. Manifest `skills_root` identifies the host skill
directory, defaulting to `.agents/skills` for older manifests.

Run reports use matching final receipts as authority; missing terminal evidence
is unknown and never authorizes retry. Status and usage metadata exclude raw
messages and tool arguments. Cumulative Claude usage is attributed once per
compatible session. Older or custom CLI output must establish whether usage is
per invocation or cumulative before totals are interpreted; otherwise report
those metrics as unknown rather than applying unproven accounting semantics.
Managed launches, including fallback and resume, keep role completion silent.
Only the manager requests user attention through the verified host. A standalone
runner may opt into one notice after saving the receipt. Notification delivery
never changes the role outcome or wakes the manager. The
optional acceptance checker
distinguishes requested-outcome evidence from builds/tests and checks scoped
freshness; it never substitutes for manager review or completion.

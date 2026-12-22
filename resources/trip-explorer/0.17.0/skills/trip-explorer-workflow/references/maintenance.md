# Optional maintenance helpers

Use these when diagnosing an installation, reviewing an upgrade, or inspecting
saved role runs. Python is optional; the manager can inspect the same evidence
directly. Commands are run from the target project root. No helper authorizes
provider calls, configuration changes, retry, or workflow completion.

## Guidance audit

Ask for `$trip-explorer-workflow audit guidance` to inspect configured project
guidance against current source. The manager follows the
[read-only audit entry](guidance-quality.md#guidance-drift-audit), reports stale
claims, coverage gaps, and runtime claims that remain unverified, then returns.
This does not launch roles, run tests, or change guidance. It complements the
installation doctor, which checks package/configuration health rather than
the truth of documentation claims.

## Installation doctor

```sh
python3 .agents/trip-explorer/bin/workflow_doctor.py --project .
```

Add `--json` for a saved structured report. The doctor checks installed files,
base and runtime hashes, project configuration, role preflight, and executable
identity. Built-in adapters receive a bounded `--version` check only. Missing
older CLI identity evidence is unverified; version agreement is not a new live
model/authority preflight. Native agents and unsupported custom version checks
are reported without launching an agent. Follow the reported repair or
re-preflight action through the manager; the doctor makes no repairs.

Expected skill customization is distinguished from missing or damaged package
state. Manifest `skills_root` identifies a non-default host skill directory;
legacy manifests default to `.agents/skills`.

## Saved upgrade proposal

Read the installed upgrade skill. A newer package's helper can create a saved
proposal even when the older installed runtime lacks it:

```sh
candidate=/path/to/new/trip-explorer-install
target_version=$(cat "$candidate/VERSION")
python3 "$candidate/scripts/upgrade_preview.py" \
  --project . --candidate "$candidate" \
  --output .local/trip-explorer/upgrade-preview/"$target_version"
```

The preview follows `reports.format`; use `--report-format md|html` for a newly
selected preference or a legacy installation without one. Review its `review.md`
or `review.html`, `proposal.json`, `changes.diff` (old-to-active and old-to-incoming),
`final.diff` (active-to-proposed and incoming-to-proposed), and all conflicts.
Final comparisons are unavailable until a complete candidate exists. The helper binds
the old base, active customization, protected state, and new candidate to
hashes. Recheck `--check <path/to/proposal.json>` immediately before an approved
activation. Any drift requires a new proposal. Conflicts require explicit
resolution and review; the helper does not apply the upgrade. Preserve the
actual active files for rollback, including their customizations.

For a manually reconciled complete candidate, the upgrade skill documents
`--resolved-candidate` and `--resolutions`. Generate a fresh preview; do not
edit the old one. Each conflict needs an explicit disposition, both final
comparisons remain reviewable, and `--check` detects candidate or disposition
drift. This creates evidence only, not approval or automatic activation.

## Completion-driven waits

Keep the manager turn active while required work runs. Continue independent
authorized work, then use native agent waits or block on the CLI process,
build or exact invocation receipt. For parallel roles, wait for all required
results. Do not start detached watchers or queue completion messages into
the conversation. Avoid repeated status checks and rereading unchanged logs.

- Use distinct result and receipt paths per external invocation under the
  project's ignored `.local/` directory. Close the result
  before publishing the atomic terminal receipt, including failures.
- Verify the invocation, exit status and result once. Record the outcome
  in the existing task report before moving on. Skip already handled work.
- If a wait times out or evidence is missing, check the original process and
  saved artifacts. Report unresolved status without promising automatic
  resumption. Completion grants no approval. Silence or a timeout alone
  never justifies terminating or repeating work.

## Saved activity and usage

The CLI runner saves an atomic status companion beside each unique completion
receipt as public activity arrives. Completion receipts remain authoritative.
Missing completion evidence means unknown completion, even if a status file
previously reported activity. Do not infer that a retry is safe.

Run `python3 .agents/trip-explorer/bin/run_report.py --project .` for readable
status/history and usage; add `--format json` for structured output. Reports
contain metadata such as duration, first activity, tool counts, and supported
provider usage. They do not archive raw events, prompts, tool arguments, tool
outputs, or private reasoning. Existing results remain separate artifacts.
AGY, Codex and custom adapters report unsupported usage as unknown.

Managed roles report to the active manager through their results and
receipts. Follow the [manager notification policy](cmux-recovery.md#manager-notifications).
Only a standalone runner caller outside the workflow may explicitly request
a notice with `--notify-workspace`. Its `.notice.json` records one attempt
after receipt publication. Never retry an ambiguous notice. Old notices are
historical records and do not wake the manager or authorize work.

Claude cost and per-model usage may describe the whole retained session. Use
one cumulative snapshot per session rather than adding every invocation's
totals. Missing fields remain unknown; provider cost is an estimate, not a bill.
The summary separates `unavailable_usage_sessions` (no cumulative metrics in
the latest authoritative snapshot) from `ambiguous_usage_sessions` (cross-role
attribution, unreliable ordering/completion, or regressing cumulative values).
Both remain excluded from cumulative totals. Invocation main-loop tokens stay
separate and may still be available. Only sessions with a known ID enter these
session counters. The legacy `unattributable_or_uncertain_sessions` field remains
their combined count for existing consumers.
Nested/parallel role durations do not equal total workflow elapsed time. Keep
exclusive workflow phases, manual timing, and acceptance decisions in the
manager's existing ledger.

## Global setup and discovery

Select this mode explicitly from a trusted user skill. Set `BIN` to that
workflow's absolute `bin` directory. Set `STATE` to a trusted absolute
directory outside every target checkout, with regular, non-symlink
`config.json`, `adapters.json` and `preflight.json`. Use the profile,
adapter, preference and evidence contracts in the sibling
[init skill](../../trip-explorer-init/SKILL.md#invocation-preflight) at
machine setup. Skip project adaptation and installation. Confirm the selected
profiles, proof and trusted CLI paths before use. Changing an adapter, even
to normalize an old custom installation, requires matching proof. Never
rewrite a fingerprint to make old evidence match.

Run from the active Git root. Use these tools from the same distribution.

```sh
python3 "$BIN/workflow_doctor.py" --project "$PWD" --global-state "$STATE" --json
python3 "$BIN/project_context.py" --project "$PWD"
```

Record setting origins. Only `reports.format`, `testing.coverage` and
`observability.cmux` may come from the project's optional
`.agents/trip-explorer/config.json`. Project role pins, proof and adapter
paths cannot select a global provider. Pass `--global-state "$STATE"`
to the runner and observer launch. Omission selects project mode. Use the
trusted bin directory for all other command examples, including first-use
storage. Do not use project installation checks or upgrade on global state.
Without Python, inspect these sources and evidence manually under the same
selection rules. Never run a role without sufficient proof and permission.

On each task look for current root and scoped instructions, README, manifests,
build files, scripts and CI. Inspect relevant code, direct callers and tests.
Record paths, applicable checks, permissions and uncertainties. Check commands
against their definitions before use. A checkout without agent instructions
needs no questionnaire or generated files. A missing applicable verification
matrix still blocks verified completion. Ask only about consequential gaps.

The optional discovery helper lists common root files. It does not cover
every build system or nested guide. Only after authorized storage preparation,
`--refresh` may save up to 32 positive source pointers and hashes in the
ignored worktree-local `.local/trip-explorer/project-context.json` outside
task records. It never prepares exclusions. Missing, malformed or unsafe
hints do not block discovery. Recheck additions, removals and changes even
when a match is reported. Never cache instructions, runnable commands, grants,
provider state or the absence of a file. Current evidence and user instructions
take precedence.

## Review inputs

Before writing, declare literal root-relative file lists in a private scope
JSON object with `owned`, `shared`, `protected` and `reviewable`. Only the
last list authorizes inclusion of text from HEAD, index and worktree, including
removed lines and new files. Name both sides of a rename. Exclude sensitive
content. Use prepared task storage, a committed HEAD and a fresh packet ID.

```sh
python3 "$BIN/candidate.py" --project . --context-id "$task" --packet entry freeze --scope "$scope"
python3 "$BIN/candidate.py" --project . --context-id "$task" --packet entry compare --phase handoff --sha256 "$entry_digest"
```

Keep the returned digest in the report. At handoff inspect owned changes and
unrelated path/status drift. Stop on changed base, shared or protected inputs.
Freeze again with a new ID for review. Check that the reviewer can read
`manifest.json` and `changes.patch` and identify any omitted prerequisites.
A hash alone cannot establish behavior. Compare the new digest with
`--phase frozen` before reusing evidence. A changed scoped input requires
reassessment. Preserve unassigned work.

## Exact role results

Before dispatch, reserve a new canonical UUID and fresh absolute result and
completion paths per CLI attempt. Record these, the expected profile and
any requested resume ID. Pass the UUID via `--invocation-id` to the runner
or observer launch. An echoed ID alone establishes no delivery. Use matching
helper versions. Native calls stay in the host and report.

Write an ignored JSON array in the task directory before launching. Each
object contains `project` (absolute root), `invocation_id`, `role`, `profile`,
`provider`, `adapter`, `model`, `reasoning_effort`, `service_tier`, `authority`,
`session`, `resume_session`, `completion_file` and `result_file`. Use JSON null
for unset effort, tier or resume. Hash the file and keep the digest in the
report. Verify it before waiting and on resume. Follow the
[direct launch contract](cmux-recovery.md#direct-launch-and-approval-reuse)
between preparation and verification. Never combine either with the
privileged command.

```sh
python3 "$BIN/run_report.py" --project . --expect "$expect" --wait-seconds 600 --format json
```

One foreground wait covers all named operations. Zero seconds checks once.
Exit 0 means all executions verified, 1 confirms failure and 2 indicates
uncertainty and takes precedence. Check identity, delivery, runner outcome
and artifact separately. A collision may preserve a private staging result
without success. Timeout and interruption leave providers running. Reconcile
the original attempts and their digests once in the report before advancing.
No result authorizes retries or establishes reviewer approval.

## Optional provider qualification

Global dispatch requires exact evidence, including `continuity: true` and
`capability` equal to `read-only` or `read-write` for the selected authority.
Require actual nonce, tool and session evidence before recording these fields.
Retained roles must recall a hidden value in the exact original session.
Fresh roles must start a distinct session without it. Verify the executable,
version, adapter fingerprint and model evidence for each profile. Unknown
continuity, a mismatched runtime or an unverified execution context requires
manual resolution before use. Do not copy old proof into a changed profile.

Use this offline quota preview for explicitly selected profiles.

```sh
python3 "$BIN/qualify.py" --state "$STATE" --profile "$profile_id"
```

Repeat `--profile` as needed. Only after specific authorization for the
selected live calls, add both `--authorize-live` and `--output` with a new
absolute evidence path beneath the trusted state directory. Each distinct
missing or drifted profile may use two provider turns. The helper checks
runtime versions and uses disposable workspaces. Review its separate results
and reconcile matching receipts manually. It never activates profiles.

Automation supports Codex writers and Claude profiles with exact model and
tool metadata. Use manual preflight for aliases without exact evidence,
read-only Codex, AGY, native or custom profiles, and unsupported contexts.
Do not substitute roles or infer permission from a preview or a failed probe.

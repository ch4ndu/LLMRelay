---
name: trip-explorer-init
description: Initialize the project-local TRIP Explorer workflow without Python, including approved AGENTS.md guidance, provider-neutral delegated-role selection, live invocation preflight, and installed-state validation.
---

# Initialize TRIP Explorer

Initialize the copied TRIP Explorer skills in the current Git repository. The
active host agent remains manager and user-facing authority. Configure only
Explorer, Plan reviewer, Implementer/fixer, Code reviewer, and Final verifier.

Do not invoke the engineering workflow until initialization is complete. Do not
create `ARCHI.md`, `ARCHI-rules.md`, or a workflow-owned documentation tree.

## Pre-write gate

Before changing the target:

1. Resolve `git rev-parse --show-toplevel` and require the current project to be
   exactly that non-root directory.
2. Inventory status and existing instructions. Preserve unrelated changes.
3. Require both copied skills: `trip-explorer-workflow` and
   `trip-explorer-upgrade`. Stop on a partial prior installation beneath
   `.agents/trip-explorer/`.
4. Reject symlinked destination ancestry or any path escaping the repository.
5. Keep all choices and probe evidence in conversation until every required
   profile passes. A failed initialization writes no installation state.

## Project guidance

Read existing root `AGENTS.md` completely when present. It is project-owned.
Never replace it. Identify only missing durable guidance needed by installed
agents: project shape, authoritative documents, existing conventions and
constraints, applicable verification commands, manual/device boundaries, and
authority limits. Present one exact proposed patch and wait for explicit
approval before applying it.

When `AGENTS.md` is absent, present the exact concise file proposed from current
repository evidence and wait for approval before creating it. Names and source
structure should carry ordinary architecture; do not generate an exhaustive
architecture encyclopedia. Record `AGENTS.md` in configured guidance. Agent-
specific instruction files may point to it when the host requires that, but do
not duplicate or overwrite existing instructions.


Include a concise link to the package-owned
[engineering baseline](../trip-explorer-workflow/references/engineering-baseline.md)
in the proposed project guidance, unless equivalent routing already exists.
Use the actual selected skill directory, not an assumed `.agents/skills` path.
Suggested wording (adapt the link to the project):

> For every engineering task, follow the TRIP engineering baseline at
> `<skills-root>/trip-explorer-workflow/references/engineering-baseline.md`,
> proportionately to the task. This baseline does not activate the full TRIP
> workflow; invoke that workflow only when requested.

Preserve project-specific rules and avoid copying the baseline text into several
owners. If adoption is declined, record that the baseline applies through TRIP
only; do not claim every agent is covered. Existing explicit authorization for
this exact guidance patch need not be requested again.

## Project choices

Ask the user to select `minimal`, `moderate`, or `extensive` test coverage.
Also offer Markdown (`md`, plain text and easy diffs) or HTML (`html`, rich
browser-readable reports). Store the explicit choice in `reports.format`;
never select it silently. Read the [report contract](../trip-explorer-workflow/references/reports.md)
when presenting these choices. It governs all new task plans and reports.
Collect project name, task-relevant guidance paths, focused/broad/cleanup
verification commands, documentation no-change text, and `cmux` mode. Commands
must come from repository evidence or user input; never invent them. An empty
verification matrix is allowed but blocks verified-complete implementation
claims where no applicable evidence exists.
Guidance accepts existing project-relative regular files or directories. Reject
symlinks and special files, including within guidance directories; preserve the
selected paths during upgrades and snapshot directory contents recursively.

## Delegated role selection

Discover available native-agent mechanisms and installed CLIs without assuming
that an executable is authenticated or can invoke a requested model. Offer
built-in Codex, Claude and Google Antigravity (AGY) adapters when available and a structured custom CLI
adapter. For each delegated role, pause and ask for adapter, provider, exact
model, effort when supported, optional service tier, authority, and session
behavior. Put a source-backed recommendation first, but never select it
silently.

Compatibility follows capabilities rather than a CLI version allowlist.
Published versions are dated tested snapshots, not minimums or maximums;
unlisted versions may qualify through the same exact-profile preflight. If a
built-in adapter's flags or output contract are unavailable, offer a qualified
native-agent mechanism or structured custom CLI adapter through these role
choices. Never silently drop authority flags, substitute a profile, or retry a
failed invocation. A CLI that cannot enforce the required contracts cannot
serve that role, regardless of its version.

The required contracts are fixed:

| Role | Authority | Session |
| --- | --- | --- |
| `explorer` | `read-only` | `retained` |
| `plan_reviewer` | `read-only` | `retained` |
| `implementer` | `workspace-write` | `retained` |
| `code_reviewer` | `read-only` | `retained` |
| `final_verifier` | `read-only` | `fresh` |

The same model may serve several roles through independent sessions. Warn when
writer and every reviewer use the same model because diversity is weaker, but
do not prohibit it. The manager is never selectable: it is the active host
agent.

Store no credentials. A custom CLI adapter uses an executable plus a structured
argument array; prohibit shell strings, `eval`, command substitutions, secret
values, and placeholders other than `{project}`, `{prompt_file}`,
`{result_file}`, `{completion_file}`, `{model}`, `{effort}`,
`{service_tier}`, `{session_id}`, and `{authority}`.

Custom argument templates alone cannot parse arbitrary provider output or
discover the first native session ID. The generic runner leaves that ID unset
on a first custom call. A custom wrapper must supply a clean result and a
documented manager procedure for an independently verifiable exact-session
handoff before resume; an argument placeholder or model self-report is not
session evidence. Prove that procedure in preflight. Without it, the custom
adapter cannot qualify for a retained role.

### Google Antigravity

For direct AGY calls use a `builtin-cli` adapter with `builtin: agy`,
`provider: google` and `executable: agy`. Use the same provider on the profile.
Choose an exact model from `agy models` and its supported effort. Omit service
tier. Check sign-in and capacity with `agy usage --json` where available.
A quota window, folder trust or another host's interactive qualification
cannot establish headless role capability.

Use the staged `scripts/agy_cli.py` command and result contract for the probes
below. Apply the same session-only settings on every call. Deny commands,
unsandboxed operations, MCP and URL tools. Deny all writes for readers.
For writers allow workspace file tools and protect Git, workflow state and
AGY configuration. Test a permitted read, an attempted denied write, and
writer scope using disposable files. Check the resulting bytes independently.
A denied tool can still produce a successful turn. Reject an ineffective
policy, unexpected model fallback or missing authority evidence.

Use `--print` with JSON output and disabled slash expansion. Require one
successful result, a nonempty response and a conversation UUID. Resume
only with `--conversation <UUID>` and require the same ID and token recall.
Verify a new final-verifier ID and no recall. Never select the latest
conversation. Record the canonical runtime identity described below.

## Invocation preflight

Before installation writes, show the unique profile probes and warn that live
model calls may use network access, subscription/API quota, and provider-side
history. For Codex and Claude, use the [capability preview](../trip-explorer-workflow/references/maintenance.md#optional-provider-qualification)
and ask once for the listed calls and independent activation of passes.
Keep installation records separate from mutable user proof. Never copy
an old receipt into the active store to avoid a new probe.

For a new installation, put the proposed configuration and adapters in
a private staging directory outside the checkout. Run the trusted package's
`scripts/qualify.py` from the target checkout with `--state` pointing
there and `--portable` on both preview and execution. Pass the installer
the same configuration, adapters and a `preflight.json` containing
the manual receipts, or `{"receipts":[]}` when all required capabilities
are in the portable user store. The installer checks that proof before writing.

Use the following manual procedure for other adapters or unsupported
automation. Deduplicate only identical profiles in manual checks.

1. Verify adapter schema, executable/native definition, authentication where a
   non-mutating status check exists, authority support, fresh-session support,
   and resume support required by retained roles.
2. Reject recursive workflow wrappers and unintended terminal shims.
3. Invoke the exact configured model with a random nonce prompt that prohibits
   tools, file access, delegation, and workflows. Require the exact nonce,
   successful completion, and no reported fallback.
4. Use provider-reported effective model identity when exposed. Otherwise
   record `requested-model-accepted; provider did not expose effective identity`
   without claiming stronger evidence.
5. Probe read-only profiles in a disposable empty Git repository with enforced
   read-only permissions. Probe workspace-write profiles in a disposable Git
   repository by creating one nonce file with exact content. Remove the
   disposable repository after inspection.
6. For retained roles, follow up in the exact native session UUID and verify
   continuity without a latest-session selector. Start the final-verifier
   probe fresh without a resume identity. Record the installed CLI version
   separately from model evidence; help/flag acceptance alone is not a live
   model, authority, or session qualification.
7. Require a clean final result and trustworthy completion/session identity
   through the selected adapter. For older or custom output formats, establish
   whether reported usage is per invocation or cumulative before interpreting
   totals; otherwise keep those metrics unknown. Usage availability is not a
   prerequisite for role execution.

Normalize manual evidence in `preflight.json`: result, nonce match,
profile ids, adapter, provider, model, model evidence, effort, service tier when
selected, authority, and session. Built-in Claude and AGY profiles cannot select a
service tier. Do not store raw logs, hidden reasoning, environment dumps, or secrets.
For CLI profiles, also record `cli_executable` as the absolute **realpath** of
the chosen executable after excluding cmux shims/wrappers and resolving every
symlink; the selected PATH alias is insufficient. Record `cli_version` as the
semantic version and `adapter_sha256` as SHA-256 of the exact adapter object
at `adapters[adapter_id]`, without its ID-keyed wrapper. Hash UTF-8 bytes of JSON
with sorted keys, compact separators `(',', ':')`, and ASCII escaping
(`ensure_ascii=True`), with **no trailing newline**. These identify the proven
runtime for later doctor checks; missing or alias-only older evidence remains
unverified and requires canonical identity at the next affected preflight.
For native-agent profiles, record the same `adapter_sha256` and the available
host-reported runtime identity in the receipt's `native_runtime_identity`.
If the host exposes no stable identity, record that limitation explicitly;
never invent a version command or identity. The manager owns native continuity
assessment: compare available host evidence at task start, and repeat affected
preflight when runtime drift is reported or continuity cannot be established.
A missing stable identifier alone does not prove drift or a failed capability
probe; describe the limitation without claiming verified runtime continuity.

When Python is available, this optional snippet uses the staged package's
published helpers for builtin CLI identity. Replace the package path, adapter
file, and adapter ID; run it from the same working directory and PATH as the
role launcher. It runs only bounded `--version`, never a model probe:

```sh
python3 - /path/to/trip-explorer-install/scripts /path/to/adapters.json codex-cli "$PWD" <<'PY'
import json
import sys
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, sys.argv[1])
from role_config import BUILTIN_CLIS
from workflow_doctor import adapter_fingerprint, cli_version, resolve_executable

adapter = json.loads(Path(sys.argv[2]).read_text())["adapters"][sys.argv[3]]
if adapter.get("kind") != "builtin-cli" or adapter.get("builtin") not in BUILTIN_CLIS:
    raise SystemExit("Use the custom adapter's documented safe identity check instead.")
project = Path(sys.argv[4]).resolve(strict=True)
executable = resolve_executable(adapter["executable"], project, builtin=adapter["builtin"])
print(json.dumps({"cli_executable": executable,
                  "cli_version": cli_version(executable, project),
                  "adapter_sha256": adapter_fingerprint(adapter)}, sort_keys=True))
PY
```

Without Python, record these same canonical forms using equivalent local tools;
Python remains optional. Identity collection does not replace the required live
model, authority, and session qualification above.
Any failure blocks installation. Let the user correct, retry, choose another
profile, or abort; never substitute automatically.

## Apply after approval

After all probes pass, present the complete guidance patch, project config,
adapters, role matrix, probe summary, and exact paths. Ask once for installation
approval. Then:

1. Apply the separately approved `AGENTS.md` patch, if any.
2. Install the generic workflow under the host's project skill root without
   rewriting its provider-neutral content. Verify the workflow asset
   `assets/progression-policy.json` against the package version and digest.
   Include it in active and base inventories and the base manifest.
3. Create `.agents/trip-explorer/config.json`, `adapters.json`,
   `preflight.json`, `manifest.json`, and an unchanged versioned base snapshot.
   Record the chosen project-relative skill directory as manifest `skills_root`.
4. Copy every helper named by package `runtime-files.json` beneath
   `.agents/trip-explorer/bin/`; record their hashes and the unchanged base.
5. Check for tracked runtime files and unsafe paths. If needed, add only
   `/.local/trip-explorer/` to the file Git resolves with
   `git rev-parse --git-path info/exclude`. Verify with `git check-ignore`.
   Defer task directory creation to [first use](../trip-explorer-workflow/references/reports.md#first-use-storage).
6. Preserve `AGENTS.md`, config, adapters, and preflight as project-owned state.

Build the complete staged result before moving it into final paths. On any
write failure, remove only artifacts proven to have been created by this
attempt; never delete pre-existing files.

## Validate and report

Validate required files, skill/base parity, config shape including `reports.format`, guidance containment,
exact role coverage, profile-to-adapter references, role capabilities,
successful preflight for every referenced profile, absence of secrets, safe
custom placeholders, and the local ignore rule. Report request-level results
separately from package/helper validation. Initialization is complete only when
all required checks pass and the user can invoke `$trip-explorer-workflow`.

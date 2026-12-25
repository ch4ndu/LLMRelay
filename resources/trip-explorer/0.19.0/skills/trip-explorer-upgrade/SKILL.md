---
name: trip-explorer-upgrade
description: Stage, review, and apply a TRIP Explorer package upgrade without overwriting project-owned AGENTS.md, role selections, custom adapters, or configuration.
---

# Upgrade TRIP Explorer

Upgrade a copied and initialized project-local workflow from a user-supplied
staging directory. Never download an upgrade implicitly. Prepare review
artifacts in unused staging paths; leave the active installation unchanged
until the user approves the exact proposal.

## Immutable ownership boundary

`AGENTS.md` is project-owned. Upgrade never edits it, including to add new
workflow guidance. Preserve `config.json`, role mappings, profiles, custom
adapters, and preflight evidence. A required schema migration is a proposed
project-config patch, not an automatic package replacement.

## Inventory

Resolve the Git root and reject escaping or symlinked paths. Require a complete
initialized installation and a staged package version newer than the installed
version. Inventory:

- old generic base;
- active workflow and runtime;
- staged new generic workflow and runtime;
- project-owned config/adapters/preflight;
- extra files that exist only in the active installation.

Classify package files as added, removed, unchanged, upstream-only, local-only,
both-changed, or conflicting. Leave active-only files in place and warn; never delete a
user-created file. Validate that every package producer/consumer pair—role
names, profile fields, adapter schema, runtime helpers, receipts, and paths—comes
from one coherent staged version.

## Proposal

Offer Markdown (`md`) or HTML (`html`) for task plans and reports on every
upgrade. Show the installed `reports.format` and offer to keep it; change it
only on the user's selection. For older installations without a valid value,
require a choice before activation. Include the exact config patch in the
upgrade proposal. This report-only change does not invalidate role preflight.
Existing task records keep their format when resumed; no bulk conversion or
parallel Markdown/HTML copies. Follow the [report contract](../trip-explorer-workflow/references/reports.md).

If active package-owned files match the recorded base, propose replacing them
with the staged package as one atomic unit. If they are customized, build a
three-way proposal from old base, active customization, and new base entirely
in staging. Preserve semantics and show every conflict. Do not apply a guessed
resolution.

When Python is available, the staged package's optional helper saves this
comparison without executing candidate code or changing the active installation:

```sh
candidate=/path/to/trip-explorer-install
target_version=$(cat "$candidate/VERSION")
python3 "$candidate/scripts/upgrade_preview.py" \
  --project /path/to/project \
  --candidate "$candidate" \
  --output /path/to/project/.local/trip-explorer/upgrade-preview/"$target_version"
```

The complete candidate must include `runtime-files.json`. For an already staged
generic tree, replace `--candidate` with `--new-base /path/to/new-base
--target-version "$target_version"`. Use the candidate's actual version and a fresh output
directory. Missing or unverifiable old bases require explicit migration, never
an assumed three-way merge. The optional manifest `skills_root` identifies the
host's skill directory; its default is `.agents/skills`.

Pass `--report-format md` or `--report-format html` to the preview helper when
using the newly selected preference before its config patch is applied. Without
that option the helper uses the installed preference; a missing value requires
an explicit choice. This selects preview presentation only, not config approval.
Review the resulting `review.md` or `review.html`, both input comparisons in `changes.diff`, `final.diff`, and
`proposal.json`. For a complete candidate, `final.diff` shows active-to-proposed
changes and incoming-to-proposed preserved customization. With unresolved
conflicts it explicitly reports that no complete candidate is available; it
never presents omitted conflict files as intended deletions.
`snapshot/active` and `snapshot/state` preserve actual installed customizations;
`snapshot/guidance` preserves protected guidance. `proposed/` contains only
unambiguous choices and is incomplete if conflicts exist. Divergent edits, even
in different lines of a file, require manager reconciliation. No helper verdict
proves schema compatibility, successful preflight, or approval. Record resolved
conflicts and migrations as a separate exact final candidate/diff with fresh
source and candidate inventories; never silently edit a saved preview in place.

For explicit conflict reconciliation, copy `proposed/` to a separate directory
under the project's `.local/`, then supply every resolved conflicting path in
that complete `bin/` and `skills/` tree. Create a separate JSON object mapping
each path in the original proposal's `conflicts` list to its resolution reason:

```json
{"skills/trip-explorer-workflow/SKILL.md": "Preserve the project verification commands and incorporate the new waiting contract."}
```

Generate a new preview from the same source package and add these arguments:

```sh
--resolved-candidate /path/to/project/.local/reconciled-workflow \
--resolutions /path/to/project/.local/resolutions.json \
--output /path/to/project/.local/trip-explorer/upgrade-preview/"$target_version"-resolved
```

Replace the original `--output`; do not pass it twice. The helper requires a
nonempty disposition for every conflict, rejects extra paths or changes to
non-conflicting decisions, and binds the resolution file and complete candidate
to hashes. It preserves the original input comparisons and adds both final
comparisons. `--check` rechecks these inputs and the proposed snapshot. A
recorded reason is not proof of semantic correctness or user approval; the
manager still reviews the resolution and validates the complete candidate.
For a broader config/schema migration, use the separately reviewed migration
path above rather than treating extra files as a conflict resolution.

Without Python, use the same agent-native comparison, snapshots, hash inventories,
conflict report, and pre-activation drift check. Python is an optional evidence
producer, not a prerequisite or a separate approval authority.

If the staged version needs new configuration fields, show an exact config or
adapter patch and identify affected profiles. Never change selected providers,
models, efforts, authorities, or session modes automatically. Compare current
runtime identity with saved preflight evidence using the optional workflow
doctor or equivalent host checks, including the custom adapter's documented
safe identity check when applicable. For native profiles compare the available
host identity and adapter fingerprint, disclose missing stable identity, and
assess continuity as described in [init preflight](../trip-explorer-init/SKILL.md#invocation-preflight).
For custom CLI wrappers, compare how both runner versions supply the prompt,
result and completion paths. The incoming runner mirrors their names and
runtime-relative layout inside a private per-invocation directory. Check wrappers
that use an absolute directory, read unstaged siblings or publish receipts
directly. A wrapper that writes its result must accept `{result_file}`. Exercise the configured
arguments and result collection in the affected profile's preflight.

Adding the Google Antigravity (AGY) adapter leaves existing assignments
unchanged. For an approved switch, include `agy_cli.py` in the runtime and
follow [AGY preflight](../trip-explorer-init/SKILL.md#google-antigravity).
Never reuse another host's receipts or convert a custom wrapper implicitly.

For 0.19.0 include `capability_store.py` and `prepare_launch.py`. Preserve
the original installation evidence. Use the [qualification preview](../trip-explorer-workflow/references/maintenance.md#optional-provider-qualification)
to identify missing launcher, collector or runtime identity. Do not rewrite
old receipts or run probes on upgrade consent alone. Supported effort changes
can reuse compatible proof.

Re-run live preflight only for profiles affected by an adapter invocation change,
an approved adapter/schema change, unverified required identity, executable/CLI-version or native-runtime
drift, or unestablished native continuity, under existing live-call
authorization, and require success before activation. An absent stable native
identifier alone is not evidence of drift; do not invent a version check.

Published CLI versions are tested snapshots, not an allowlist or version range.
An unlisted version can qualify through the same exact-profile capability
checks. A changed version invalidates saved proof without making the release
intrinsically unsupported. If the built-in interface is incompatible, propose
a native-agent or custom CLI adapter through the existing configuration process;
do not silently remove authority flags, substitute profiles, or retry calls.
Retain exact-model acceptance, enforced authority, retained/fresh session
contracts, and clean-result capture. Treat older or custom usage metrics as
unknown unless their accounting semantics are established.

Present installed and target versions, package actions, preserved project-owned
paths, conflicts, config migrations, profiles requiring re-probe, validation
plan, and exact final diff. Ask for explicit approval.

## Baseline adoption during upgrades

Read the incoming package's engineering baseline and compare its init/upgrade
instructions with the installed version before finalizing the proposal. The
baseline reference and workflow handoff/review links are package-owned and must
be included in the complete candidate, including when upgrading from a version
that predates them. Reconcile customized workflow files without dropping these
requirements; disclose any unresolved semantic conflict before activation.

Check whether project instructions already route every engineering task to
`<skills-root>/trip-explorer-workflow/references/engineering-baseline.md` using
the actual skill directory. Reuse equivalent existing guidance. If routing is
missing or conflicts, include a separate exact project-guidance proposal using
[init's baseline wording](../trip-explorer-init/SKILL.md#project-guidance).
Upgrade still never edits `AGENTS.md`: apply an authorized guidance change as a
separate project-owned edit after package activation, outside the package
transaction. Reuse existing explicit authority for the exact edit; otherwise
present it for approval. Never silently amend or overwrite project guidance.

Report package delivery and project-wide adoption separately: baseline installed;
project routing already present, separately applied, declined, or pending. A
pending/declined routing change does not block a valid package upgrade, but it
prevents claiming that non-TRIP agents have adopted the baseline. No provider
preflight is invalidated by this documentation-only change. Preserve all other
existing drift checks and approval boundaries.

## Apply and validate

For 0.19.0 verify `trip-explorer-workflow/assets/progression-policy.json`
against the trusted package before and after activation. Include its digest
in the incoming inventory and base manifest. Resolve any local conflict
explicitly. Keep old reports, decisions, role bindings and charges. Continue
existing tasks on their recorded terms until explicit adoption between calls.
Carry only remaining allowances and verify current profiles before new work.

After approval, assemble the complete candidate in staging, validate it, then
move package-owned files into place. Record the new base and manifest only
after the active package is coherent. Do not mutate `AGENTS.md`. Preserve the
old installation until the new candidate is ready. Immediately before activation,
recheck all source and candidate inventories. For an unchanged helper proposal
with no unresolved conflicts, run:

```sh
python3 /path/to/trip-explorer-install/scripts/upgrade_preview.py \
  --check /path/to/project/.local/trip-explorer/upgrade-preview/"$target_version"/proposal.json
```

The helper fails on source or artifact drift and on unresolved conflicts. If
inputs changed, regenerate in a new staging directory and review again. Check
manually reconciled candidates against their separately recorded inventories.
The bound candidate inventory includes caches and editor files. Running tests
inside the staged package can therefore invalidate a preview; finish candidate
validation before generating it, or regenerate afterward.
The check grants no activation authority. On failure restore package-owned files
and their prior manifest from the snapshot of the actual active installation,
including customization; the generic old base is not a rollback snapshot. Leave
project configuration and guidance alone unless an exact migration was approved,
in which case restore their captured pre-activation state if that migration fails.

Validate required files, unresolved placeholders, workflow/runtime references,
role/profile/adapter schema, successful preflight, guidance containment, base
parity, installed version, and ignore rules. Show the final diff and ask before
removing staging. Upgrade does not authorize commit, push, tag, release, or
other Git mutation.

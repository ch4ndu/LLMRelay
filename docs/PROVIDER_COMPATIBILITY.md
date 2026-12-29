# Provider compatibility releases

For an installed tool, check [Chat](#separate-chat-on-macos),
[role and folder support](#where-agents-can-work) and
[local verification](#check-an-installed-cli). Use [Watch](TASKDECK_MANAGER.md)
for interactive Manager input. The [evidence record](provider-qualification-20261011.md)
documents specific tested builds. Catalog publishing is a maintainer task.

The [public repository](https://github.com/ch4ndu/LLMRelay-Compatibility)
distributes one signed data file per release. Each entry maps an exact CLI
build and feature to a profile shipped in AgentPane. Protocol, launcher and
permission changes outside those profiles still need an app release. A new
catalog cannot sign a user in, grant folder trust or carry project verification
to a changed executable.

Codex CLI 0.180.0 can run Astra 6.3 Ultra for TRIP roles in a separate
workspace. Check the installed CLI and compatible profile in **AI tools**,
then verify each role at Ultra. The structured Single agent writer
continues to support Medium and High.

For Opus 5.6 Medium or High, check Claude Code locally on Apple silicon.
[2.1.354](provider-qualification-20261011.md#claude-code-21354-on-apple-silicon),
[2.1.356](provider-qualification-20261011.md#claude-code-21356-on-apple-silicon)
and [2.1.358](provider-qualification-20261011.md#claude-code-21358-on-apple-silicon)
have separate evidence. An eligible CLI can still need a paid role test
when the installed version lacks an approved first-use mapping. A local
check cannot publish a signed compatibility update.

## Separate chat on macOS

Chat supports the verified Apple silicon builds of Claude Code 2.1.357
and 2.1.358. For each new chat, choose Opus 5.6 Medium or High, or
Opus 5.5 High. AgentPane matches each build to its
own executable digest. The CLI handles sign-in. AgentPane checks the live
conversation, then validates the chosen model, any reported effort
and the empty tool list on each turn. It ignores account details. Each new build needs a separate
Chat check. Task roles have their own requirements.

Codex 0.180.0 and Antigravity 1.6.3 could redraw a terminal. The checks
didn't establish the same restrictions for child processes. Those
providers stay unavailable for Chat. **Ask separately** also stays
unavailable until read-only access can be enforced for a CLI and its
tools. See [Chat limits and controls](OPERATIONS.md#chats-and-recordings).

## What a local check proves

The service checks the installed files and the rules for your chosen
provider, version and role. When the rules permit first use, you can finish
setup for a separate workspace without a paid test. The first real task can
use credits. A successful result belongs to that run. It does not qualify
a different CLI, role or policy.

Clearing saved safety passes lets you check a previously successful
setup again. It keeps recorded failures and signed withdrawals. A fresh
local check cannot override either one.

For a new CLI build without a matching rule, choose a listed version or wait
for a reviewed update. The app cannot yet verify the required tool decisions
and their outcomes on both new and resumed sessions for an unknown build.

## Where agents can work

**Separate workspace only** means AgentPane has no approved way to use
that agent or role in your original folder with its current protections.
It can still work in a copy. This describes AgentPane's support for the
installed tool. It does not limit how you use the provider outside the app.

The desktop can offer these original-folder checks on Apple silicon Macs.
Each needs a matching local or signed compatibility record, the selected
model and effort, and current project setup. A version match alone cannot
start work. These are eligibility conditions, not evidence that a particular
task or team has passed.

| Agent and job | Original folder |
| --- | --- |
| Codex CLI 0.179.0, Single agent, 0.178.0 profile | Check the real folder locally before the task starts. Requires the project's own Git directory. A linked working copy or linked private directory can prevent verification. |
| Claude Code 2.1.356, TRIP, 2.1.351 profile | Check each selected role in the approved folder. These checks use credits. The Manager must also be able to resume. |
| Codex CLI 0.179.0 in TRIP, Claude Code 2.1.356 as Single agent, AGY 1.6.2 in either workflow | Choose a separate workspace. |

The service also retains earlier exact-version checks, including Claude
Code 2.1.328 for TRIP. A check for that version cannot qualify a later CLI.

For a team, every role must support the chosen folder. With the guarded
Claude roles, browse one directory or search an individual file at a time.
Only the authorized Implementer can write files in existing directories.
Choose a separate workspace for new directories, deletion, renaming or
general shell access. Builds and tests use the project's saved checks.

New provider releases need their own access checks. Keep the selected
folder and choose another eligible agent, or explicitly select a separate
workspace. Earlier manual checks stay attached to their original tasks.

## Check an installed CLI

Sign in through the provider’s own CLI. In **AI tools → Overview**,
choose **Check locally** or **Check again**. Expand **Details** to see
the version. Check sign-in, Single agent writing and TRIP separately. **Project settings → History** shows past project
checks. Use **Setup** there to review new checks and their cost.

**AI tools** summarizes support for the whole CLI. During TRIP setup,
AgentPane checks each selected role against the installed version, model,
effort, folder and requested access. A CLI can run the Manager even if it
cannot run every worker. Choose another tool for an unavailable role.
A local check does not grant project access or replace role verification.
To type in **Watch**, the Manager also needs a supported interactive
terminal. A read-only session still shows its output.

Expand **Compatibility updates** in **AI tools** to change these options.
**Test new tool versions on this Mac** is on by default. For an eligible
newer release, the service checks the publisher’s Mac signature and tests
whether it can reuse a profile shipped with AgentPane. This uses no model
credits. The result applies on this Mac to those files and features only.
See [what the service checks](SECURITY.md#provider-compatibility-updates).

If a feature remains unavailable, choose **Check for updates**
and inspect the provider again. **Check GitHub daily** is
optional. For an offline update, choose **Import signed file…** and select
the signed JSON file. Turning off local checks leaves bundled and signed
support available. A local check cannot reverse a signed withdrawal.

- AgentPane includes the Codex 0.178.0 profile for [interactive Watch](TASKDECK_MANAGER.md).
  To use Codex 0.179.0 in Watch, update the app and service. The signed
  catalog or local check must match your exact build and Manager role to
  that profile. Recheck the team before starting a new session. Earlier
  app versions still require 0.178.0 for the interactive structured Manager.
- The first Claude Code 2.1.352 update covered sign-in and Single agent on
  Apple Silicon. TRIP needs separate coverage for each selected role using
  the 2.1.351 profile. Update the app and service for automatic Manager
  shutdown at final handoff. Older services can retain an idle Claude session
  at Review. See the [interactive Manager limits](TASKDECK_MANAGER.md#which-managers-accept-input).

The proposed [R11 tests](MILESTONES.md#new-cli-versions-r11) for newer versions
would require consent for a paid fresh and resumed turn. The current free
local check does not run those turns.

The remaining steps are for maintainers publishing a catalog. Passing a
local check does not qualify a build for distribution.

## Signing keys

On a trusted Mac, build the maintainer tool once in a private directory.
For a new signing slot, run the following commands. Use `public-key` to check
an existing slot. Never generate a replacement under the same name.

```sh
mkdir -p .local
swiftc -O scripts/compatibility-signer.swift -o .local/compatibility-signer
.local/compatibility-signer create publishing-1
.local/compatibility-signer public-key publishing-1
```

The output is a public Ed25519 key in hexadecimal. Verify it independently
before including it in `resources/provider-compatibility/trusted-keys.txt`,
one key per line. The private key stays in the maintainer’s local macOS
Keychain. Only grant Keychain access to the reviewed signer on a trusted Mac.
Keep the publishing environment separate from provider jobs.

For recovery, create an independent slot on a protected offline Mac and ship
its public key in advance. Keep the recovery Mac and its encrypted backup
separate from the publishing Mac. During a planned rotation, first release
an app trusting both public keys. Move to the new signer after deployment.
If a key is compromised, ship a trusted app update removing it and review
cached catalogs and revocations. A release signed with a different key cannot
remove a compromised key from older installations.

## Prepare and review

Keep the original `pack_id` and revision values such as `launch_revision`
even when they contain a former product name. They identify the exact
contracts covered by the [qualification evidence](provider-qualification-20261011.md).

Run from this repository using a reviewed release build of AgentPane. Pass
`--host PATH` before the command to select a different release executable.
For **every command** after the first release, add
`--previous PATH` with the latest signed asset. The previous file must pass
signature validation even if it expired. Only a fresh release may grant access.

Use a signed mapping when the new executable works with an existing
profile. Leave the embedded selectors unchanged. The service rejects a
mapping that replaces a built-in contract. For a new protocol or permission
contract, qualify the changed adapter and ship it in the app first.

Set `PREVIOUS` to the path of the latest signed file. Use the same file
through publication. This example compares a new Claude build with its
embedded baseline on an Apple Silicon Mac. Choose a candidate whose scopes
are absent from the previous catalog. Omitting `--previous` is only for
creating the first release.

```sh
python3 scripts/provider-compatibility.py prepare --previous "$PREVIOUS" --provider claude \
  --baseline ~/.local/share/claude/versions/2.1.351 --candidate ~/.local/bin/claude \
  --scope writer --scope diagnostics --out .local/catalog.json
python3 scripts/provider-compatibility.py review .local/catalog.json --previous "$PREVIOUS"
```

Preparation runs the local version and help commands, reports changed flags
and records file hashes. Inspect any change and run the applicable disposable
[qualification checks](BUILDING.md#claude-writer-diagnostic) separately.
For the Claude writer fixture, pass `--candidate ~/.local/bin/claude` and
the exact `--version` to `scripts/claude_writer.py`. Match the reported hash
to the catalog before authorizing a paid run. Terminal wrappers such as
cmux shims can forward the right version while reporting different bytes.
For Codex, [compare the full packages](BUILDING.md#check-a-codex-candidate-locally).
Each writer and TRIP entry records the SHA-256 digests of the CLI,
`codex-code-mode-host` and `codex-exec-server` on the target architecture.
Verify each claimed feature in its actual mode, including retained sessions
where applicable. A successful sign-in
check covers diagnostics alone. The scripts never request a model turn
during catalog preparation, signing or upload.

The file is a complete catalog. To renew or withdraw entries, edit a copy
of the prior payload, increment its sequence by one and set new UTC issue
and expiry dates. Preserve existing revocations. To withdraw a version,
remove affected entries and append the provider and version to
`revoked_versions`. For a specific defective build, use `revoked_digests`.
Review all changes again. Schedule renewal before the expiry date.

Have an independent reviewer inspect the catalog and local evidence.
Save the decision in a private file such as `.local/review.json`.
Include one evidence reference per new or changed entry. This example
shows the fields for a single diagnostic entry.

```json
{
  "approved": true,
  "reviewer": "<reviewer identity>",
  "payload_sha256": "<digest printed by review>",
  "evidence": [{
    "provider": "claude",
    "version": "2.1.352 (Claude Code)",
    "profile": "2.1.351 (Claude Code)",
    "os": "macos",
    "arch": "aarch64",
    "scope": "diagnostics",
    "path": "diagnostics.json",
    "sha256": "<digest of the evidence file>"
  }]
}
```

Use paths relative to the decision file. For Claude writer qualification,
reference the native `writer-evidence.json` from the paid pair. Both turns
must match the executable digest, profile and writer policy from this build.
For other features reference the reviewed check record with `passed` set
to true, `provider`, `version`, `profile`, `os`, `arch`, `scope`, the executable
`sha256` and any `helpers` hashes. Include the observed `policy_binding_hash`
for other writers. Retain the original evidence privately. The script checks
consistency and hashes. The reviewer remains responsible for authenticity
and sufficiency.

## Publish

Set `APPROVED` to the exact payload SHA-256 from the independent decision.
The signer uses the [DSSE envelope](https://github.com/ch4ndu/LLMRelay-Compatibility/blob/master/SIGNING.md).
AgentPane verifies the resulting file before the upload.

```sh
python3 scripts/provider-compatibility.py sign .local/catalog.json \
  --previous "$PREVIOUS" --slot publishing-1 --review .local/review.json --approve "$APPROVED" \
  --out .local/compatibility.signed.json
python3 scripts/provider-compatibility.py publish .local/compatibility.signed.json \
  --previous "$PREVIOUS" --review .local/review.json --approve "$APPROVED"
```

Publish uses your GitHub CLI account to create a draft, attach the verified
asset, mark the release as latest, and check the anonymous download byte for
byte. If interrupted, check the repository before trying again. An existing
draft or a failed download may mean the upload already succeeded. Verify
online refresh and offline import on the same release build.

## Local checks

Run `python3 -B scripts/test_provider_compatibility.py` for the offline release
guards. For disposable interoperability tests, use `compatibility-signer test-sign
CATALOG NEW_PUBLIC_KEY_FILE`. It writes the public key to a new file, emits
the signed envelope on standard output and discards the ephemeral private key.
Never include a test key in a release.

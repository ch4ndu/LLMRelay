# Building AgentPane

[Back to README](../README.md)

These instructions are for contributors and anyone building a local package. To use an already-built package, follow [the README](../README.md#start-agentpane). The Mac package includes the local service. Run the commands below from the repository root unless a command changes directory.

## Requirements and verification

- macOS 12 or later with Git. Build separately on each target architecture.
- Rust and Cargo 1.86.0. `rust-toolchain.toml` requests this exact version with rustfmt. Provision it before offline work. A rustup override takes precedence, so check `rustc --version` and `cargo --version` in the checkout.
- Python 3 for the installed-workflow validator exercised by the contract suite.
- Xcode Command Line Tools with Swift and the macOS SDK for the native workspace.

Ordinary verification needs no signed-in provider. For real tasks or live
qualification, install and sign in through each selected CLI (Codex, Claude
Code or Google Antigravity). Start a task from the board and review checks
for the chosen provider, role and workspace. See [Workflows](WORKFLOWS.md).

### Day-to-day checks

For a fix, start with the failing test and the related behavior. For example,
to check the original-folder queue, use `cargo test --locked --test contracts
original_queue_`. Confirm that the intended tests actually ran.

During a review or live repair, rerun the failure and the tests for the
behavior that changed. Include a nearby refusal or recovery case when it is
at risk. Group compatible filters in one Cargo command. Record the revision,
commands and results so unchanged checks can be reused during review. Rerun a
check if its code, inputs or environment changed. Save the full suite for
the stable integrated candidate. Only the matching full run can issue a
package receipt.

Use `./scripts/verify.sh --quick` for a broader development check. It covers
project import, team selection, queue order, task-scoped access, review and permissions, provider
compatibility, session control, recovery, the project ledger and saved changes.
Quick and full verification both run `python3 -B scripts/test_provider_compatibility.py`.
Quick verification runs the local Rust terminal tests and type-checks Swift
on macOS. It skips the macOS terminal screen replay, release compilation,
live service installation and the full Rust suite. It cannot issue a release
receipt.

The Rust cases come from the `quick` group described below. Serial cases in
the group run alone. Quick fails if a filter matches nothing, a selected case
is unexpectedly ignored or the source changes during the run. To preview the
cases, run `python3 -B scripts/test_groups.py plan quick`.

### Selected test groups

Use the test group helper to run Rust cases and confirm that each one passed.
To preview any selection, replace `run` with `plan`.

```sh
# One observation race
python3 -B scripts/test_groups.py run --target lib --exact \
    checks::tests::observation_races::trip_before_reload_grant

# All 24 observation races under the former test name
python3 -B scripts/test_groups.py run \
    checks::tests::observed_check_loses_to_exact_competing_work_at_each_window

# All 28 handoff races under the former test name
python3 -B scripts/test_groups.py run \
    checks::tests::marker_and_final_handoff_recheck_selected_authority

# Preview and run all 52 observation and handoff races
python3 -B scripts/test_groups.py plan check-race
python3 -B scripts/test_groups.py run check-race
```

Linux can list `check-race` with `plan`. Run the group on macOS to qualify
the behavior of these managed checks.

The former test names work only as group names. The helper rejects them
with `--exact` because that option requires a compiled test name.
Do not pass a former name to `cargo test` with `--exact`. Cargo reports
success after running zero tests.

| Selection | Cases |
| --- | --- |
| `check-race` | Check observation and final handoff against competing work |
| `mobile-reconnect` | Phone listener loss, revocation, pairing and recovery of pending actions |
| `mobile-qualification` | Every library case matched by the `mobile::` and `delivery::` filters |
| `quick` | The Rust cases in `verify.sh --quick`, including every `runtime` case |
| `--target lib --exact <name>...` | Fully qualified cases in `lib`, `contracts` or `runtime` |
| `--broad` | Every Cargo target and doctest, with the serial cases run alone at the end |

Both commands compile the needed test targets and list their cases. `plan`
stops before running them. A missing or unexpectedly ignored case, an
unclear result or a source change during the run fails the command.

Use `--broad` when you cannot tell which tests a change affects. It asks
Cargo to list every target and doctest, then requires one matching result
for each case in its own target, including ignored cases. A missing target
or result fails the run even if Cargo exits successfully. The serial cases
start only after the parallel results match.

Each attempt keeps its output, inputs and timings in a new folder under
`.local/test-groups/`. The helper also reports tests added or removed since
the previous local listing. These differences do not fail the run. Groups
and the serial cases are defined in `scripts/test_groups.json`.

A passing group is development evidence. It cannot replace full verification
or issue a package receipt.

### Mac test safety

On macOS, `.cargo/config.toml` starts each Cargo test program through
`scripts/macos-test-runner`. This applies to test groups and to direct
commands such as `cargo test --locked --lib`. The runner:

- Runs at most two tests at a time. It keeps a lower limit from
  `--test-threads=1` or `RUST_TEST_THREADS=1`, lowers a higher
  `RUST_TEST_THREADS` value and refuses a higher `--test-threads` value.
- Uses the system `/usr/bin/git`. It requires signed Apple Git 2.36 or later
  that is built for this Mac, and refuses to run under Rosetta.
- Runs one Cargo test program at a time for each user, across all checkouts.
  Listing tests does not wait.

The runner reports the thread limit and Git version it applied. Test groups
also save them in the attempt's `record.json`. A group fails if a test
program does not report the expected limit and Git, if a runner file is a
symlink or if the launcher is not executable. Groups also refuse
`CARGO_TARGET_*_RUNNER` variables and a Cargo `[env]` setting that changes
`RUST_TEST_THREADS`.

If the runner stops before a test, follow its message:

- **Another test program is running:** Wait for it to finish, then run the
  command again. The lock ends with the test program that holds it. Do not
  delete the lock file in `/private/tmp`.
- **Git was refused:** Run `xcode-select -p` to see which developer tools are
  selected. Update them or select a current version.
- **Rosetta was detected:** Use a native terminal and Rust toolchain.

These limits reduce load from repeated test runs. They do not cover builds,
other users or programs that a test starts. Doctests do not use the runner.
Test groups pass them the thread limit and the system Git path, but a direct
`cargo test` does not. The runner is also skipped if you run a test program
directly, start Cargo outside this checkout or override the Cargo runner.
The installed AgentPane service finds Git separately, so it can still use
an older copy.

macOS removes `DYLD_*` variables from programs started through the runner,
including `cargo run`. To test with those variables, start the built program
directly.

### Mac task status, role selection, background reads and alerts

Run these offline checks from the repository root on macOS after changing
Queue, Watch, Sessions, TRIP role selection, background reads, installation
checks or Slack alerts. They run separately from quick and full verification.
The block compiles once, runs each Swift fixture in its own process and then
runs the Rust companion test. It stops at the first failure. The fixtures use
a disposable local connection and simulated delivery.

```sh
python3 -B - <<'SWIFT_INPUTS' &&
import platform
import runpy
import subprocess
from pathlib import Path

Path(".local").mkdir(exist_ok=True)
swift_inputs = runpy.run_path("scripts/macos_sources.py")["swift_inputs"]
defines, sources = swift_inputs("production", fixture=True)
subprocess.run([
    "/usr/bin/xcrun", "swiftc", "-swift-version", "5", "-parse-as-library",
    *defines, "-j", "2", "-target", f"{platform.machine()}-apple-macosx12.0",
    *sources, "-o", ".local/check-macos-fixtures",
], check=True)
SWIFT_INPUTS
.local/check-macos-fixtures queue &&
.local/check-macos-fixtures watch &&
.local/check-macos-fixtures reads &&
.local/check-macos-fixtures trip-roles &&
.local/check-macos-fixtures background &&
.local/check-macos-fixtures slack tests/support/slack_waits.json &&
cargo test --locked --lib -- desktop_workspace_admits_only_an_unattached_human
```

### Checking the bundled TRIP policy

The 0.19.0 directory pins the upstream commit in `source-manifest.json`.
The inventory digest covers the sorted `files` object encoded as compact
JSON. The adaptation contract is reference material. The remaining files
make up the embedded package. Keep prior snapshots intact. Compare the policy in
`skills/trip-explorer-workflow/assets/progression-policy.json` under that
directory with the upstream template, the AgentPane workflow definition
and new task allowances. Run `cargo test --locked --lib workflow_resources::`
to check policy parity and the strict role declaration. Run `cargo test --locked --test contracts progression`
for the decision paths and check the number of matching tests.
A global skill update leaves the bundled files unchanged.

### Git timing and workspace cleanup

The full script runs the parallel tests first. Cargo reports failures across
test binaries in that group before the script stops. If the group passes,
the script runs six lesson cases and 13 macOS cleanup cases one at a
time. A failed parallel test can then be corrected before the long cleanup
tests start. Each selected test runs once on a passing build.

Lesson lookup and delivery
use the real 100 ms deadline. Unrelated work can use up that time while
the service rechecks a page before sending it. To diagnose a failure,
inspect the frozen selection before checking immediate recall.
See [missing lessons](OPERATIONS.md#diagnosing-missing-lessons).

The cleanup cases check open files, discarded or merged results, and ended
workspaces after a restore. Concurrent fixtures can cause a valid cleanup to
be held. The release run keeps the same ownership checks and requires each
case to pass.

On macOS, run these 11 cases after changes to discard, automatic cleanup
or recovery of merged history after a restore. The helper runs them one at
a time.

```sh
python3 -B scripts/test_groups.py run \
    delivery::tests::cleanup_discard_and_merged_history_survive_restore
```

Check that the command succeeds, then open the `lib-serial.stdout` file named
in its output and check for `11 passed`, `0 failed` and `0 ignored`. The
following command runs only the discard case.

```sh
python3 -B scripts/test_groups.py run --target lib --exact \
    delivery::tests::cleanup::discard
```

The group uses the former name of a single test. Do not pass that name to
`cargo test` with `--exact`. Cargo reports success after running zero tests.

### Release verification

Fetch the locked dependencies. Run the full check once the code and documentation are ready.

```sh
cargo fetch --locked
./scripts/verify.sh
```

On macOS, clear `CARGO_BUILD_TARGET` first and remove `build.target` from
your Cargo configuration. The script stops if Cargo does not build the
release executable at `target/release/agentpane`.

Without arguments, the verification script checks formatting, compiles locked Rust dependencies and runs the Rust suites. On macOS it also builds the optimized `agentpane` executable, runs a terminal screen replay and compiles the Swift sources under `macos/` for macOS 12 or later. Bundle verification checks the foreground app metadata, executable identities and bundled CLI, then records source, build configuration and artifact hashes in `.local/native-menu/verification.json`.

The macOS verification step requires a logged-in desktop session with access
to launchd. Before writing the receipt it runs `python3 scripts/check-macos-startup.py`
with the release service. It registers a temporary service for a unique
`.local/` instance, checks the workspace across restarts and replacement,
simulates temporary folder cleanup and a failed launch, and uninstalls the
test service. It leaves the default instance and start at login unchanged.
On failure, the script reports the retained test path and instance-specific
commands. To check a packaged copy, pass the path to `AgentPane.app/Contents/Helpers/agentpane`.

The Mac app displays **Argus Prime**. Keep the bundle, executable and
short name `AgentPane`, identifier `com.agentpane.menu` and helper
`Contents/Helpers/agentpane`. The bundle check expects exactly the 15
files in `macos/Icons/`. It compares each resource with its source and
records the hashes in the verification receipt.

- `SwitchboardJade.icns` is the bundled default. The running Dock can
  also use Switchboard Vermilion, Switchboard Periwinkle or one of the
  six Classic icons. Each ICNS must contain all ten sizes.
- Scope Double and Lookout each have three PNGs. Keep them identical to
  their counterparts in `mobile/branding/`.

Check the file icon in Finder on macOS 26 for an extra frame around the tile.

The service communicates through private local sockets. Building AgentPane requires no JavaScript toolchain or web assets.

Reuse a successful verification to create the local ZIP.

```sh
./scripts/package.sh --verified-receipt
```

This reuses verification only when the current inputs and produced artifacts
still match its receipt. `./scripts/package.sh` without an argument runs
verification first. There is no unchecked packaging mode. Clear custom Cargo
target directories and compiler wrappers before verification. The receipt is
bound to the source, resources, lockfile, toolchain and packaged documentation.
Editing the README, research plan, notices or files in `docs/` invalidates it.
The archive is
written beneath `.local/dist`; an older distribution without a matching ownership
record is retained and must be moved aside explicitly before packaging.
The publisher builds and hashes a replacement ZIP before replacing the previous one. If publication is interrupted, rerun the same command. It checks the staged files, published files, and ownership receipt before finishing the interrupted publication. If any have been edited, it stops and preserves them for inspection.
The ZIP command does not install, sign, notarize, publish, or upload the app. See
[THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md) before distributing a package
outside this machine.

Open `.local/dist/AgentPane-0.1.0-macos/AgentPane.app` from Finder or extract the matching ZIP. Use a separate empty data folder for this build. See [data and command-line tools](../README.md#data-and-command-line-tools).

### Local disk image

After full verification, run `./scripts/package.sh --verified-dmg` to create
`.local/dist/AgentPane-<version>-macOS-<architecture>.dmg`. It uses the same
receipt as the ZIP. It ad hoc signs a separate copy for local testing, adds an
Applications shortcut and verifies the image. Move any existing image with the
same name aside first. The image has no Developer ID signature or notarization.

## Check a Codex candidate locally

This comparison is for maintainers preparing a release. For normal use,
choose **AI tools → Overview → Check again** in AgentPane. The service can
[check an installed CLI](PROVIDER_COMPATIBILITY.md#check-an-installed-cli)
without a separate baseline installation or a model request.

Extract the complete, verified Codex package to a separate directory.
For both the baseline and candidate on macOS, keep `codex-code-mode-host`
and `codex-exec-server` beside the resolved CLI. Each helper must be an
executable file. The check rejects symlinked helpers. The standalone CLI
can generate schemas even when it cannot start a managed turn.
This example compares a 0.179.0 candidate with an installed 0.178.0
baseline on an Apple Silicon Mac with Homebrew and Python 3.9 or newer.

```sh
python3 scripts/check-codex-upgrade.py --baseline /opt/homebrew/bin/codex \
  --candidate /path/to/codex-package/bin/codex --version 0.179.0
```

The script checks exact versions, reports changed fields in app-server
schemas, replays protocol events and tests local read and write permissions.
It uses the baseline executable's reported version to select a qualified
structured writer contract. The order of selectors in the pack is immaterial.
It requests no model turns. Any schema change, including a description edit,
produces a nonzero exit even when the replay and policy tests pass. Review
the reported JSON paths before live qualification. Running this check leaves
the supported versions unchanged.

If the candidate uses an existing contract, follow the [signed catalog
process](PROVIDER_COMPATIBILITY.md#prepare-and-review). Keep the embedded
versions and selectors unchanged. Verify each feature against the exact
candidate and both helpers. For interactive Watch on 0.179.0, test the
updated app and service with the 0.178.0 Manager profile and a rechecked team.

### Build the isolated Codex qualification host

For a new structured writer, set `QUALIFICATION_VERSION` in
`src/providers/codex.rs` to the exact CLI string under review. Leave the
released versions and both runtime packs unchanged. Prepare the host in its own output directory.

```sh
cargo build --locked --release --bin agentpane --features codex-qualification \
  --target-dir .local/codex-qualification
```

For a candidate mapped to the current structured profile, set
`AGENTPANE_NATIVE_QUALIFICATION_CATALOG` to the absolute path of the
signed test catalog. Use an isolated copy with the same test public key
for the fixture and the host. Keep that key out of production builds.
The writer fixture imports the catalog into its disposable instance and
checks the exact CLI version, both helpers and the expected policy hash
before the first turn. Put the matching package on its private PATH.
The provisional contract cannot activate a project. The separate Explorer
fixture accepts the full version in
`AGENTPANE_CODEX_TRIP_PAIR_VERSION`. Both live fixtures use model quota.

When shipping a new built-in contract, add its reviewed version to
`STRUCTURED_VERSIONS`, clear `QUALIFICATION_VERSION` and add separate selectors for the workflows with
reviewed evidence. Keep existing selector IDs and contract IDs stable.
Changing an existing contract requires fresh project proof. A new sibling
selector leaves that proof intact.

## PTY failure regression checks

The existing `tests/runtime.rs` recursive child fixture exercises dropped Enter,
`StopFailure` without a later `Stop`, an accepted turn that never completes,
and a `permission_prompt` notification through a real managed PTY and role IPC.
Run it with `cargo test --locked --test runtime`. The fixture launches its own
test executable, not a model session. It checks exact input bytes, accepted hook
identity, unchanged launch inventories, attention routing and owned-process cleanup.
These tests leave native provider compatibility and Claude’s handling of a
bare image path unverified. See [prompts and waits](PERMISSION_SIGNAL_MATRIX.md#prompts-and-waits-outside-the-permission-list)
to interpret a notification without a corresponding permission request.

The ordinary contract and managed-PTY fixtures supply a test-only Codex executable
for version inspection. It reports the contract's pinned version and refuses every
other invocation; it cannot launch a provider session. These tests exercise the
host's policy and lifecycle logic independently of the installed Codex version.
They do not qualify that installed version. Production admission and the explicitly
ignored live-provider qualification tests retain their exact-version requirements.

The separate `native_manager_steer_and_follow_up` fixture is ignored by
default. It exercises the installed Codex terminal against a simulated
session with an isolated home, outbound network disabled and a PTY driver.
It cannot establish live [Manager behavior in Watch](TASKDECK_MANAGER.md).
See the [release checklist](STABILIZATION_CHECKLIST.md#mac-walkthrough)
for the task-level checks.

## Codex capacity observation checks

Run `cargo test --locked --lib codex_capacity_` for the bounded reader and its
managed-session attribution, audit and attention projection. These existing
provider/store unit fixtures exercise structured overload versus other failures,
file and turn boundaries, a FIFO with no writer, stale observations, immutable
deduplication, business-state preservation and targets beyond display windows.
They use disposable files and stored hooks; they do not launch a model session
or establish a real upstream outage.

## Fresh database and restore checks

This pre-beta build creates schema 6 from `migrations/001_initial.sql`.
Exercise startup, recovery and reopen on disposable folders. Keep a schema 5
build and its stopped folder. Check that each version refuses the other
folder before changing its files. Preserve unsent drafts and verify that
switching back never resends pending requests. There is no migration.

Run `cargo test --locked --lib database::tests::` for backup and storage
checks and `cargo test --locked --lib store::interruption_tests::restorepoint_new_current_`
for startup and locking. Use `cargo test --locked --test contracts m4a_`
for snapshot verification, quarantine and interrupted restore.

## Package contents

Both the ZIP and disk image include `AgentPane.app` with bundle identifier
`com.agentpane.menu`. The app runs `AgentPane.app/Contents/Helpers/agentpane`.
The ZIP also provides the CLI as `bin/agentpane`. Both formats keep the
README, product requirements, selected guides, MIT license, third-party
notices and `licenses/index.json` with available dependency texts in
`share/agentpane/` outside the app. The [Android and iPhone guide](../mobile/README.md)
is included at `mobile/README.md`. Build the phone apps separately.

The package keeps links between the included guides. References to the
roadmap, release checklist, mobile architecture, provider evidence and
source files become plain text. Read those documents in the repository.

Run `./scripts/package.sh --check-materials` to stage these inputs temporarily
and print their digest without publishing. Populate the locked Cargo cache
first. The collector uses offline metadata for the target Mac. Inspect review
flags and third-party permissions before distribution. The verification
receipt binds the license and material digest as well as the source inputs.

Native compilation and static bundle
checks do not establish installed launchd behavior, login startup, notification
delivery or cmux endpoint access; those require separate runtime acceptance.
Local packaging does not grant release or publication authority.

AgentPane compiles provider profiles and public verification keys from
`resources/provider-compatibility/`. New launch behavior or a key change
requires a rebuild. Local compatibility checks can match newer Mac builds
to existing profiles on the checking Mac. A [signed compatibility update](PROVIDER_COMPATIBILITY.md)
can distribute a reviewed mapping for an exact build and feature. Local
and fixture checks alone cannot qualify a new profile for release.

## Matched local clients

Build and distribute the native app with its matching CLI. The service negotiates generation 6 and its features on the private socket. For a version mismatch, check that the app and service came from the same build. See [local protocol recovery](OPERATIONS.md#local-client-protocol-compatibility).

## Claude writer diagnostic

Run `python3 scripts/claude_writer.py --version 2.1.356 --preflight` to check
the exact installed Claude Code version, cmux connection, host build and
test tools. This accepts any stable X.Y.Z version and makes no model call.
It does not test sign-in or authorize a writer. Trust, paid and offline diagnostic modes accept
2.1.346, 2.1.347, 2.1.351, 2.1.352, 2.1.354, 2.1.356 and 2.1.358. The default is 2.1.346. Specify the exact version for every step, including offline checks.
If cmux puts a launcher first in PATH, pass `--candidate ~/.local/bin/claude`
for preflight, trust and paid runs. Both turns must use the same executable.

The examples use 2.1.356. Substitute the installed version consistently,
including when checking saved evidence. On Apple Silicon, the diagnostic
for 2.1.354, 2.1.356 and 2.1.358 requests `claude-opus-5-6` at High with the
2.1.351 policy. AgentPane also offers Medium for this model. The diagnostic
queues its disposable task through the current probe command,
replaces the task instructions for the writer test and
leaves the admission pending. Earlier versions use Opus 5.5 and can stop
before submission because their old fixtures lack the queue receipt.
Historical evidence remains readable. An offline check never approves a release.

With authorization for one paid initial turn and one retained resume, run
`python3 scripts/claude_writer.py --version 2.1.356 --run-paid`. It repeats
preflight, creates a disposable repository and opens **Claude writer · trust**
in cmux. Review the repository shown there. This restricted CLI receives no
model prompt or role credential and has no tools. It waits up to 30 minutes
for interactive startup.
Declining trust or timing out stops the run before any writer submission.

After startup the helper stops Claude. The runner checks the session, worktree
and executable, then automatically launches the writer in that **same**
worktree. Each managed turn opens a separate cmux attachment and requires its
own audited SessionStart. Inspect the hooks and one-time permission prompts.
The runner sends no keystrokes and never retries. Each turn has up to ten
minutes for startup, eight minutes for work (including tool approvals), and
four minutes for cleanup. A safe final Stop without an authenticated report
ends the test.

The diagnostic reads the matching local Claude session transcript
after each turn to check the tools advertised to the model. The session ID,
worktree, version and request timestamps must match. The evidence records
the request count and tool names. Missing request records or an advertised
MCP tool block further progress even if the writer never called that tool.

For a standalone rehearsal, run
`python3 scripts/claude_writer.py --version 2.1.356 --test-trust`.
This only runs preparation in a separate disposable repository.
It cannot start a writer or carry trust over to another run.

After the first turn, the test prints the deadline for manager review.
Follow the current `operator-<epoch>.json` disposition contract within 120
seconds. Resume requires an independently inspected first turn. Keep the
private files under the printed `.local/claude-writer-*/` directory.

For read-only diagnosis, run
`python3 scripts/claude_writer.py --version 2.1.356 --check <path-to-writer-evidence.json>`.
It cross-checks each turn's startup hook, launch profile, policy binding and
tool inventory. It also compares identities across turns and matches the
final report to the resumed invocation and epoch.
These consistency checks cannot authenticate an edited evidence file.

The runner saves `result.json` and then
`completion.json` beside the `native/` directory, including the Rust test
exit code. The ignored Rust test deliberately fails while independent
checks are outstanding. The paid command returns a nonzero exit code on
test failure, even when the offline checks find the pair ready for review.
The best result, `pending_independent_review`, still
requires review of actual tool outcomes, model identity and native trust.
Neither command enables a profile or queues an app task.

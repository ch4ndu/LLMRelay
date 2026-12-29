#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
host_os=$(uname -s)
if [ -z "$host_os" ]; then
    echo "uname -s returned an empty operating system name." >&2
    exit 1
fi
case "$#:${1:-}" in
    0:) ;;
    1:--quick)
        # Development checks never create or refresh a package receipt.
        python3 -B scripts/test_provider_compatibility.py
        cargo fmt --check
        cargo check --locked
        cargo test --locked --lib -- service::tests:: catalog::tests:: permissions::tests:: task_access_ \
            ledger::tests:: store::manager_notice:: manager_terminal::tests:: \
            snapshot::comparison::tests:: restorepoint_new_current_ interrupted_apply_recovery_tests::
        cargo test --locked --test contracts -- taskdeck_ project_registration_binds_ \
            trip_team_and_parallel_ trip_review_budgets_ single_agent_runs_without_trip_ \
            single_agent_native_permission_ task_access_
        cargo test --locked --test runtime
        if [ "$host_os" = Darwin ]; then
            /usr/bin/xcrun swiftc -swift-version 5 -parse-as-library -typecheck \
                -j 4 -enable-batch-mode -driver-batch-count 16 \
                -target "$(uname -m)-apple-macosx12.0" macos/*.swift
        fi
        echo "AgentPane development checks passed. Release verification is separate."
        exit 0 ;;
    *) echo "Usage: ./scripts/verify.sh [--quick]" >&2; exit 2 ;;
esac
if [ -n "${CARGO_TARGET_DIR:-}" ] || [ -n "${RUSTC_WRAPPER:-}" ] || [ -n "${RUSTC_WORKSPACE_WRAPPER:-}" ]; then
    echo "Exact package verification requires the repository target directory and direct Rust compiler. Clear target/wrapper overrides for this command." >&2
    exit 2
fi
if [ "$host_os" = Darwin ]; then
    sh "$root/scripts/build-macos-menu.sh" prepare
fi
python3 -B scripts/test_provider_compatibility.py
python3 -B scripts/test_test_groups.py
cargo fmt --check
cargo check --locked
# Lesson cases share a 100 ms deadline and cleanup cases need exclusive files, so both run alone last.
python3 -B scripts/test_groups.py run --broad
if [ "$host_os" = Darwin ]; then
    cargo build --locked --release
    sh "$root/scripts/build-macos-menu.sh" compile
    python3 "$root/scripts/check-macos-startup.py"
    sh "$root/scripts/build-macos-menu.sh" receipt
fi
echo "AgentPane source and Rust tests verified."

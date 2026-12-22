#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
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
        if [ "$(uname -s)" = Darwin ]; then
            /usr/bin/xcrun swiftc -swift-version 5 -parse-as-library -typecheck \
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
if [ "$(uname -s)" = Darwin ]; then
    sh "$root/scripts/build-macos-menu.sh" prepare
fi
python3 -B scripts/test_provider_compatibility.py
cargo fmt --check
cargo check --locked
# This contract rebuilds missing proof with real Git inside the 100 ms lesson
# budget. Run it once without competing repositories, then the rest of the suite.
lesson=trip_lesson_binds_only_the_reviewed_freeze_even_after_same_byte_repair
cargo test --locked --test contracts -- --exact "$lesson"
cargo test --locked -- --exact --skip "$lesson"
if [ "$(uname -s)" = Darwin ]; then
    cargo build --locked --release
    sh "$root/scripts/build-macos-menu.sh" compile
    python3 "$root/scripts/check-macos-startup.py"
    sh "$root/scripts/build-macos-menu.sh" receipt
fi
echo "AgentPane source and Rust tests verified."

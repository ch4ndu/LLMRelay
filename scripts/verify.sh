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
        python3 -B scripts/test_groups.py run quick
        if [ "$host_os" = Darwin ]; then
            arch=$(uname -m)
            python3 -B - "$arch-apple-macosx12.0" <<'PY'
import os, runpy, sys
from pathlib import Path

helper = Path('scripts/macos_sources.py')
if helper.parent.is_symlink() or helper.is_symlink() or not helper.is_file():
    raise SystemExit('Expected regular scripts/macos_sources.py')
_, swift_paths = runpy.run_path(str(helper))['swift_inputs']('production')
xcrun = '/usr/bin/xcrun'
os.execv(xcrun, [xcrun, 'swiftc', '-swift-version', '5', '-parse-as-library', '-typecheck',
    '-j', '4', '-enable-batch-mode', '-driver-batch-count', '16',
    '-target', sys.argv[1], *swift_paths])
PY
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
    if [ -n "${CARGO_BUILD_TARGET:-}" ]; then
        echo "Exact package verification requires the default Cargo target. Clear CARGO_BUILD_TARGET for this command." >&2
        exit 2
    fi
    sh "$root/scripts/build-macos-menu.sh" prepare
fi
python3 -B scripts/test_provider_compatibility.py
python3 -B scripts/test_test_groups.py
if [ "$host_os" = Darwin ]; then
    python3 -B scripts/test_macos_test_runner.py
fi
cargo fmt --check
cargo check --locked
# Lesson cases share a 100 ms deadline and cleanup cases need exclusive files, so both run alone last.
python3 -B scripts/test_groups.py run --broad
if [ "$host_os" = Darwin ]; then
    # User Cargo settings can redirect the build and leave an older executable at the packaged path.
    python3 - "$root" <<'PY'
import json, pathlib, subprocess, sys
root = pathlib.Path(sys.argv[1]).resolve()
build = subprocess.run(['cargo', 'build', '--locked', '--release', '--message-format=json-render-diagnostics'],
    cwd=root, stdout=subprocess.PIPE, encoding='utf-8')
if build.returncode: raise SystemExit(build.returncode)
messages = [json.loads(line) for line in build.stdout.splitlines() if line.startswith('{')]
built = [message['executable'] for message in messages
    if message.get('reason') == 'compiler-artifact' and message['manifest_path'] == str(root / 'Cargo.toml')
    and message['target']['kind'] == ['bin'] and message['target']['name'] == 'agentpane']
expected = str(root / 'target/release/agentpane')
if built != [expected]:
    raise SystemExit(f'Cargo did not build exactly one release executable at {expected}. '
        f'Reported: {built or "none"}. Remove target settings from your Cargo configuration.')
PY
    sh "$root/scripts/build-macos-menu.sh" compile
    python3 "$root/scripts/check-macos-startup.py"
    sh "$root/scripts/build-macos-menu.sh" receipt
fi
echo "AgentPane source and Rust tests verified."

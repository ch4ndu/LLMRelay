#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
# Only verify.sh writes the receipt after its complete matrix succeeds.
python3 -B - "$root" "${1:-compile}" "${2:-}" <<'PY'
import hashlib, json, os, pathlib, plistlib, platform, shutil, subprocess, sys, tempfile, time
root = pathlib.Path(sys.argv[1]).resolve()
mode = sys.argv[2]
if mode not in ('prepare', 'compile', 'receipt', 'validate'):
    raise SystemExit('Expected prepare, compile, receipt, or validate')
if platform.system() != 'Darwin': raise SystemExit('Native bundle checks require macOS')
receipt_path = root / '.local/native-menu/verification.json'
started_path = receipt_path.with_name('verification-inputs.json')
for directory in (root / '.local', receipt_path.parent):
    if directory.is_symlink(): raise SystemExit('Native output directory must not be a symlink')
    directory.mkdir(exist_ok=True)

def digest(path):
    if path.is_symlink() or not path.is_file(): raise SystemExit(f'Expected regular input: {path.relative_to(root)}')
    return hashlib.sha256(path.read_bytes()).hexdigest()

def inputs():
    settings, scripts = root / '.cargo', root / 'scripts'
    runner = scripts / 'macos-test-runner'
    required = (settings / 'config.toml', scripts / 'macos_test_runner.py', runner)
    if (any(path.is_symlink() for path in (settings, scripts, *required))
            or not all(path.is_file() for path in required)
            or os.path.lexists(settings / 'config') or not os.access(runner, os.X_OK)):
        raise SystemExit('Mac test runner inputs are missing, redirected, overridden or not executable')
    files = [root / 'LICENSE']
    for folder in ('src', 'tests', 'migrations', 'resources', 'macos', 'scripts', 'docs', 'contracts', '.cargo'):
        directory = root / folder
        if folder == 'contracts' and directory.is_symlink():
            raise SystemExit('Contract input directory must not be a symlink: contracts')
        for path in directory.rglob('*'):
            if folder == 'scripts' and (
                path.name.endswith('.pyc') or '__pycache__' in path.relative_to(directory).parent.parts
            ):
                continue
            if path.is_file() or path.is_symlink():
                files.append(path)
    for name in ('Cargo.toml', 'Cargo.lock', 'build.rs', 'rust-toolchain.toml', 'README.md', 'RESEARCH_AND_PLAN.md', 'THIRD_PARTY_NOTICES.md'):
        if (root / name).exists(): files.append(root / name)
    return {str(path.relative_to(root)): digest(path) for path in sorted(set(files))}

def tool_identity(name, arguments, directory=root):
    executable = shutil.which(name)
    if executable is None: raise SystemExit(f'Required build tool is unavailable: {name}')
    path = pathlib.Path(executable).absolute()
    version = subprocess.run([str(path), *arguments], cwd=directory, check=True,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=10)
    if not version.stdout.strip(): raise SystemExit(f'Build tool returned no version: {name}')
    return {'path': str(path), 'resolved_path': str(path.resolve(strict=True)),
        'version': version.stdout.strip(), 'version_stderr': version.stderr.strip()}

swiftc = subprocess.run(['/usr/bin/xcrun', '--find', 'swiftc'], check=True,
    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=10).stdout.strip()
source = inputs()
materials = subprocess.check_output(['sh', 'scripts/package.sh', '--check-materials'], text=True).strip()
if mode == 'validate' and sys.argv[3] and materials != sys.argv[3]:
    raise SystemExit('Package documentation or dependency notices changed during staging')
build_config = {'architecture': platform.machine(), 'swift_target': f'{platform.machine()}-apple-macosx12.0',
    'package_materials_sha256': materials,
    'tools': {'rustc': tool_identity(os.environ.get('RUSTC') or 'rustc', ['--version', '--verbose']),
        'cargo': tool_identity('cargo', ['--version', '--verbose']),
        'swiftc': tool_identity(swiftc, ['--version'])},
    'environment_hashes': {name: hashlib.sha256(os.environ.get(name, '').encode()).hexdigest()
        for name in ('SDKROOT', 'DEVELOPER_DIR', 'MACOSX_DEPLOYMENT_TARGET', 'RUSTUP_TOOLCHAIN', 'RUSTC', 'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'CARGO_TARGET_DIR', 'RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER')}}
release_cli = root / 'target/release/agentpane'
release_hashes = {} if mode == 'prepare' else {release_cli.name: digest(release_cli)}
candidate = hashlib.sha256(json.dumps([source, build_config, release_hashes], sort_keys=True).encode()).hexdigest()
bundle = root / '.local/native-menu' / candidate / 'AgentPane.app'
app_executable = bundle / 'Contents/MacOS/AgentPane'
bundled_cli = bundle / 'Contents/Helpers/agentpane'
plist = bundle / 'Contents/Info.plist'
resources = bundle / 'Contents/Resources'
icon_directory = root / 'macos/Icons'
icon_names = (
    'Flare.icns', 'Ember.icns', 'Tide.icns', 'Grove.icns', 'Iris.icns', 'Porcelain.icns',
    'SwitchboardJade.icns', 'SwitchboardVermilion.icns', 'SwitchboardPeriwinkle.icns',
    'ScopeDoubleJade.png', 'ScopeDoubleVermilion.png', 'ScopeDoublePeriwinkle.png',
    'LookoutJade.png', 'LookoutVermilion.png', 'LookoutPeriwinkle.png',
)
if (icon_directory.is_symlink() or not icon_directory.is_dir()
        or {path.name for path in icon_directory.iterdir()} != set(icon_names)
        or any(f'macos/Icons/{name}' not in source for name in icon_names)):
    raise SystemExit('Unexpected native artwork inputs')
icons = {resources / name: icon_directory / name for name in icon_names}
bundle_files = [app_executable, bundled_cli, plist, *icons]
products = [*bundle_files, release_cli]
for path in (bundle.parent, bundle, bundle / 'Contents', app_executable.parent, bundled_cli.parent, resources):
    if path.is_symlink(): raise SystemExit('Native bundle output path must not be a symlink')

def valid_timestamp(value):
    # Timestamps record provenance; unchanged verified inputs do not expire.
    return type(value) in (int, float) and 0 < value <= time.time()

def checked_verification_start():
    if started_path.is_symlink(): raise SystemExit('Verification start record must not be a symlink')
    started = json.loads(started_path.read_text())
    if started.get('root') != str(root) or not valid_timestamp(started.get('started_at')):
        raise SystemExit('Verification start is absent, foreign, or invalid; rerun verify.sh')
    if started.get('source') != source or started.get('build_configuration') != build_config:
        raise SystemExit('Source or build configuration changed during verification; rerun verify.sh')

def inspect_bundle():
    actual = {path for path in bundle.rglob('*') if not path.is_dir()}
    if actual != set(bundle_files): raise SystemExit('Unexpected bundle content')
    for path in bundle.rglob('*'):
        if path.is_symlink(): raise SystemExit('Bundle symlink refused')
    info = plistlib.loads(plist.read_bytes())
    if (info.get('CFBundleName') != 'AgentPane' or info.get('CFBundleDisplayName') != 'Argus Prime'
            or info.get('CFBundleExecutable') != 'AgentPane' or info.get('CFBundleIdentifier') != 'com.agentpane.menu'
            or info.get('CFBundleIconFile') != 'SwitchboardJade.icns'
            or info.get('CFBundlePackageType') != 'APPL' or info.get('LSMinimumSystemVersion') != '12.0'
            or info.get('LSUIElement') is not False or info.get('LSBackgroundOnly', False) is not False):
        raise SystemExit('Native bundle contract mismatch')
    if digest(bundled_cli) != digest(release_cli): raise SystemExit('Bundled CLI differs from the verified release executable')
    if digest(plist) != digest(root / 'macos/Info.plist'): raise SystemExit('Bundled plist differs from the reviewed resource')
    for destination, icon in icons.items():
        if digest(destination) != digest(icon): raise SystemExit(f'Bundled icon differs from the reviewed resource: {icon.name}')
    if not all(os.access(path, os.X_OK) for path in (app_executable, bundled_cli)): raise SystemExit('Bundled programs are not executable')

if mode == 'prepare':
    if started_path.is_symlink(): raise SystemExit('Verification start record must not be a symlink')
    started_path.write_text(json.dumps({'root': str(root), 'started_at': time.time(),
        'source': source, 'build_configuration': build_config}, sort_keys=True))
elif mode == 'compile':
    import runpy
    checked_verification_start()
    helper = root / 'scripts/macos_sources.py'
    if helper.parent.is_symlink() or helper.is_symlink() or not helper.is_file():
        raise SystemExit('Expected regular scripts/macos_sources.py')
    # Read the checked source directly. The receipt excludes Python bytecode.
    _, swift_paths = runpy.run_path(str(helper))['swift_inputs']('production')
    with tempfile.TemporaryDirectory(dir=receipt_path.parent, prefix='terminal-') as output:
        check = str(pathlib.Path(output) / 'check-terminal')
        subprocess.run(['/usr/bin/xcrun', 'swiftc', '-swift-version', '5', '-target', build_config['swift_target'],
            'macos/TerminalScreen.swift', 'scripts/check-macos-terminal.swift', '-o', check], check=True)
        subprocess.run([check], check=True)
    if bundle.exists(): inspect_bundle()
    app_executable.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(['/usr/bin/xcrun', 'swiftc', '-swift-version', '5', '-parse-as-library', '-target', build_config['swift_target'],
        '-O', '-framework', 'AppKit', '-framework', 'SwiftUI', '-framework', 'UserNotifications', '-framework', 'CryptoKit',
        *(str(root / path) for path in swift_paths), '-o', str(app_executable)], check=True)
    bundled_cli.parent.mkdir(exist_ok=True)
    shutil.copy2(release_cli, bundled_cli)
    shutil.copy2(root / 'macos/Info.plist', plist)
    resources.mkdir(exist_ok=True)
    for destination, icon in icons.items():
        shutil.copy2(icon, destination)
    inspect_bundle()
elif mode == 'receipt':
    checked_verification_start()
    inspect_bundle()
    receipt = {'schema': 1, 'verified_at': time.time(), 'root': str(root), 'candidate': candidate,
        'source_build_config': source, 'build_configuration': build_config, 'bundle': str(bundle.relative_to(root)),
        'artifacts': {str(path.relative_to(root)): digest(path) for path in products}}
    output = tempfile.NamedTemporaryFile(mode='w', dir=receipt_path.parent,
        prefix='verification-', suffix='.pending', delete=False)
    temporary = pathlib.Path(output.name)
    try:
        with output:
            json.dump(receipt, output, sort_keys=True)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, receipt_path)
    finally:
        temporary.unlink(missing_ok=True)
    fd = os.open(receipt_path.parent, os.O_RDONLY)
    try: os.fsync(fd)
    finally: os.close(fd)
else:
    if receipt_path.is_symlink(): raise SystemExit('Verification receipt must not be a symlink')
    receipt = json.loads(receipt_path.read_text())
    if receipt.get('schema') != 1 or receipt.get('root') != str(root) or not valid_timestamp(receipt.get('verified_at')):
        raise SystemExit('Verification receipt is absent, foreign, or invalid; rerun verify.sh')
    if receipt.get('candidate') != candidate or receipt.get('source_build_config') != source or receipt.get('build_configuration') != build_config or receipt.get('bundle') != str(bundle.relative_to(root)): raise SystemExit('Source/build/configuration changed after verification; rerun verify.sh')
    expected = {str(path.relative_to(root)): digest(path) for path in products}
    if receipt.get('artifacts') != expected: raise SystemExit('Verified products changed; rerun verify.sh')
    inspect_bundle()
    print(bundle)
PY

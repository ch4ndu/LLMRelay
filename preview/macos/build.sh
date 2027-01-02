#!/bin/sh
set -eu
umask 077
export LC_ALL=C PATH=/usr/bin:/bin
# Set only after review, to the digest declines.sh expects. Empty refuses every mode.
reviewed_proof='3e154f2664e70964ca278a3d94c840a49fc256e138e8d1bbb3aaafedc7810eda'
root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd -P)
cd "$root"
if [ "$#" -ne 1 ]; then
    echo "Usage: ./preview/macos/build.sh --check | --build | --open" >&2
    exit 2
fi
exec /usr/bin/python3 -I -B - "$root" "$1" "$reviewed_proof" <<'PY'
import hashlib, json, os, pathlib, platform, plistlib, re, runpy, shutil, signal, stat, subprocess, sys, tempfile, time

Path = pathlib.Path
root, mode, proof = Path(sys.argv[1]), sys.argv[2], sys.argv[3]
STAGE = Path('.local/mac-preview')
BUILDS = STAGE / 'builds'
RECIPE, PINS, SCRIPT = 'preview/macos/declines.sh', 'preview/macos/declines.sha256', 'preview/macos/build.sh'
PLIST, ENTITLEMENTS = 'macos/Preview/Info.plist', 'macos/Preview/Preview.entitlements'
ROUTES = 'macos/Preview/Examples/routes.json'
FOLDERS = {'macos', 'macos/Icons', 'macos/Production', 'macos/Preview', 'macos/Preview/Examples'}
SCRIPTS = ('scripts/build-macos-menu.sh', 'scripts/check-macos-fixtures.swift', 'scripts/macos_sources.py', 'scripts/verify.sh')
# The seed mirrors service contracts. Whole roots catch nested and embedded inputs without pinning them in the recipe.
HOST = ('Cargo.lock', 'Cargo.toml', 'build.rs', 'contracts', 'migrations', 'resources', 'rust-toolchain.toml', 'src', 'tests')
OMITTED = {'AcceptedExport.swift', 'ReportReader.swift'}
FIXTURE_RESULTS = ('Preview review and report metadata passed', 'Preview confirmation and export refusals passed',
                   'Preview saved plan and Chat playback passed', 'Preview fixture passed')
IDENTIFIER, EXECUTABLE = 'com.agentpane.preview', 'AgentPanePreview'
IDENTITY = {'CFBundleIdentifier': IDENTIFIER, 'CFBundleName': EXECUTABLE, 'CFBundleExecutable': EXECUTABLE,
            'CFBundleDisplayName': 'Argus Prime Preview'}
SANDBOX = plistlib.dumps({'com.apple.security.app-sandbox': True})
TARGET = f'{platform.machine()}-apple-macosx12.0'
EMPTY = hashlib.sha256(b'').hexdigest()
PLAIN, PROGRAM = (0o600, 0o644), (0o700, 0o755)

FORBIDDEN_FRAMEWORKS = ('WebKit', 'UserNotifications', 'ServiceManagement')
FORBIDDEN_CLASSES = ('NSOpenPanel', 'NSSavePanel', 'NSAlert', 'WKWebView', 'NSURLSession', 'NSTask', 'NSAppleScript',
                     'NSXPCConnection', 'NSUserDefaults', 'UNUserNotificationCenter', 'SMAppService')
FORBIDDEN_FUNCTIONS = {'_posix_spawn', '_posix_spawnp', '_execv', '_execve', '_fork', '_system', '_popen',
                       '_socket', '_connect', '_bind', '_listen', '_getaddrinfo'}
FORBIDDEN_UI = ('5alert', '12fileImporter', '12fileExporter', '4LinkV')
FORBIDDEN_SELECTORS = {'openURL:', 'openURL:configuration:completionHandler:', 'openApplicationAtURL:configuration:completionHandler:',
                       'activateFileViewerSelectingURLs:', 'selectFile:inFileViewerRootedAtPath:', 'setString:forType:',
                       'clearContents', 'writeObjects:', 'runModal', 'beginSheetModalForWindow:completionHandler:',
                       'orderFrontStandardAboutPanelWithOptions:'}
FORBIDDEN_TYPES = ('CommandRunner', 'TerminalSocket', 'SlackKeychain', 'LiveJournal', 'LiveAlerts',
                   'ReportWindow', 'OutputDocument', 'AcceptedExport')

environment = {name: os.environ[name] for name in ('HOME', 'DEVELOPER_DIR', 'SDKROOT') if name in os.environ}
environment.update(PATH='/usr/bin:/bin', LC_ALL='C', GIT_OPTIONAL_LOCKS='0')
commands = []


def refuse(message):
    raise SystemExit(f'Preview refused: {message}')


def run(*command, timeout=60, show=False, **options):
    result = subprocess.run(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            encoding='utf-8', timeout=timeout, **{'env': environment, **options})
    if show or result.returncode:
        sys.stderr.write(result.stderr)
    if result.returncode:
        refuse(f'{Path(command[0]).name} {command[1]} exited {result.returncode}')
    return result


def text_digest(text):
    return hashlib.sha256(text.encode()).hexdigest()


def digest(path, modes=PLAIN):
    info = os.lstat(path)
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or stat.S_IMODE(info.st_mode) not in modes:
        refuse(f'expected one regular file with its reviewed mode: {path}')
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def require_directory(path):
    info = os.lstat(path)
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid():
        refuse(f'expected your own directory: {path}')


def walk(top):
    def failed(error):
        raise error
    folders, files = set(), []
    for folder, names, leaves in os.walk(top, onerror=failed):
        for path in (folder, *(os.path.join(folder, name) for name in names)):
            require_directory(path)
        folders.add(folder)
        files += [os.path.join(folder, name) for name in leaves]
    return folders, sorted(files)


def inventory():
    folders, app = walk('macos')
    if folders != FOLDERS:
        refuse('unclassified directory under macos')
    folders, preview = walk('preview')
    if folders != {'preview', 'preview/macos'} or preview != sorted((SCRIPT, RECIPE, PINS)):
        refuse('unclassified Preview build input')
    require_directory('scripts')
    return {path: digest(path, PROGRAM if path in (SCRIPT, 'scripts/verify.sh') else PLAIN)
            for path in (*app, *preview, *SCRIPTS)}


def reviewed_pins(files):
    pair = ''.join(f'{files[path]}  {path}\n' for path in (RECIPE, PINS))
    if text_digest(pair) != proof:
        refuse('the projection recipe or its pins differ from the reviewed pair')
    text = Path(PINS).read_text(encoding='ascii')
    rows = [re.fullmatch(r'([0-9a-f]{64})  (\./[A-Za-z][A-Za-z0-9_]*\.swift|(?:macos|scripts)/[A-Za-z0-9_./-]+)', line)
            for line in text.split('\n')[:-1]]
    if not rows or not text.endswith('\n') or not all(rows):
        refuse('malformed projection pins')
    paths = [row[2] for row in rows]
    if paths != sorted(set(paths)):
        refuse('projection pins are repeated or out of order')
    outputs = {row[2][2:]: row[1] for row in rows if row[2].startswith('./')}
    inputs = {row[2]: row[1] for row in rows if not row[2].startswith('./')}
    actual = {path: value for path, value in files.items() if not path.startswith('preview/')}
    if inputs != actual:
        changed = sorted(path for path in set(inputs) | set(actual) if inputs.get(path) != actual.get(path))
        refuse('inputs differ from the reviewed inventory: ' + ', '.join(changed[:12]))
    # Only shared sources can carry an exception, and each one must change its source.
    if not outputs or any(inputs.get(f'macos/{name}') in (None, value) for name, value in outputs.items()):
        refuse('a projection has no changed shared source')
    if len(inputs) != 139 or len(outputs) != 27 or {name for name, value in outputs.items() if value == EMPTY} != OMITTED:
        refuse('expected 139 inputs, 25 changed sources and the two reviewed omissions')
    return outputs


def host_inputs():
    host = {}
    for top in HOST:
        for path in walk(top)[1] if os.path.isdir(top) else [top]:
            value = digest(path, PLAIN + PROGRAM)
            host[path] = f'{stat.S_IMODE(os.lstat(path).st_mode):04o} {value}'
    return host


def checkout(files):
    git = ('/usr/bin/git', '-c', 'core.fsmonitor=false')
    top = run(*git, 'rev-parse', '--show-toplevel').stdout.rstrip('\n')
    revision = run(*git, 'rev-parse', '--verify', 'HEAD').stdout.strip()
    if not os.path.samefile(top, root) or not re.fullmatch('[0-9a-f]{40}', revision):
        refuse('could not identify this checkout')
    # Assume-unchanged and skip-worktree entries would hide local changes from status.
    if any(not row.startswith('H ') for row in run(*git, 'ls-files', '-v', '-z').stdout.split('\0')[:-1]):
        refuse('the Git index hides or conflicts on a tracked file')
    status = run(*git, 'status', '--porcelain=v1', '-z', '--untracked-files=all', '--ignore-submodules=none').stdout
    tracked = set(run(*git, 'ls-files', '-z').stdout.split('\0'))
    if any(path.split('/')[0] in HOST and path not in files for path in tracked):
        refuse('a tracked host input is missing')
    return revision, bool(status) or not set(files) <= tracked


def current_inputs():
    files = inventory()
    outputs = reviewed_pins(files)
    sources = swift_sources(files)
    host = host_inputs()
    revision, local_changes = checkout({**files, **host})
    tools = {'swiftc': run('/usr/bin/xcrun', '--find', 'swiftc').stdout.strip(),
             'version': run('/usr/bin/xcrun', 'swiftc', '--version').stdout.strip(),
             'sdk': run('/usr/bin/xcrun', '--show-sdk-path').stdout.strip(),
             'sdk_version': run('/usr/bin/xcrun', '--show-sdk-version').stdout.strip(),
             'host': run('/usr/bin/sw_vers', '-buildVersion').stdout.strip(),
             'overrides': {name: environment.get(name) for name in ('DEVELOPER_DIR', 'SDKROOT')}}
    if not all(tools.values()):
        refuse('could not identify the Swift toolchain')
    return {'schema': 2, 'root': str(root), 'revision': revision, 'local_changes': local_changes, 'proof': proof,
            'files': files, 'outputs': outputs, 'sources': sources, 'host': host, 'target': TARGET, 'toolchain': tools}


def swift_sources(files):
    select = runpy.run_path('scripts/macos_sources.py')['swift_inputs']
    production_defines, production = select('production')
    preview_defines, preview = select('preview')
    shared = [path for path in preview if not path.startswith('macos/Preview/')]
    if (production_defines or preview_defines
            or shared != [path for path in production if not path.startswith('macos/Production/')]):
        refuse('the production and Preview source sets differ outside their own directories')
    fixture_defines, fixture = select('preview', fixture=True)
    if (fixture_defines != ['-DAGENTPANE_PREVIEW_FIXTURE']
            or fixture != sorted([*preview, 'scripts/check-macos-fixtures.swift'])):
        refuse('unexpected Preview fixture inputs')
    if (any(paths != sorted(set(paths)) for paths in (production, preview, fixture))
            or (len(shared), len(production), len(preview), len(fixture)) != (104, 109, 111, 112)):
        refuse('expected 104 shared, 5 production and 7 Preview sources')
    leaves = {path for path in files if path.startswith('macos/')}
    resources = {path for path in leaves if path.startswith('macos/Icons/')} | {'macos/Info.plist', PLIST, ENTITLEMENTS, ROUTES}
    if leaves != {*production, *preview, *resources}:
        refuse('a file under macos is neither a selected source nor a known resource')
    return {'preview': preview, 'fixture': fixture}


def project(scratch):
    previous = set(os.listdir(STAGE))
    output = run('/bin/sh', RECIPE, proof).stdout
    match = re.fullmatch(r'\.local/mac-preview/(declines\.[A-Za-z0-9]{8})\n', output)
    if not match or match[1] in previous:
        refuse('the recipe did not return one new projection')
    require_directory(STAGE / match[1])
    projection = scratch / 'projection'
    os.rename(STAGE / match[1], projection)
    return projection


def check_projection(projection, outputs):
    folders, leaves = walk(str(projection))
    if folders != {str(projection)} or {Path(path).name: digest(path, (0o600,)) for path in leaves} != outputs:
        refuse('projected sources differ from their reviewed digests')


def compiler_paths(paths, projection, outputs):
    selected = []
    for path in paths:
        name = path[len('macos/'):]
        if name not in outputs:
            selected.append(path)
        # An empty reviewed output omits that source.
        elif outputs[name] != EMPTY:
            selected.append(str(projection / name))
    if (not set(outputs) <= {path[len('macos/'):] for path in paths}
            or len({Path(path).name.lower() for path in selected}) != len(selected)
            or len(selected) != len(paths) - len(OMITTED)):
        refuse('a projection is unused or repeats a source name')
    return selected


# Written out separately from the build steps, so a changed step or saved record cannot approve itself.
def expected_commands(inputs, scratch, signed):
    def sources(selection):
        names = [(path, path.split('/', 1)[1]) for path in inputs['sources'][selection]]
        return [f'{scratch}/projection/{name}' if name in inputs['outputs'] else path
                for path, name in names if name not in OMITTED]
    swift = ['/usr/bin/xcrun', 'swiftc', '-swift-version', '5', '-parse-as-library',
             '-target', f'{platform.machine()}-apple-macosx12.0',
             '-framework', 'AppKit', '-framework', 'SwiftUI', '-framework', 'CryptoKit']
    app = 'AgentPanePreview.app'
    program = f'{app}/Contents/MacOS/AgentPanePreview'
    fixture = [*swift, '-DAGENTPANE_PREVIEW_FIXTURE', '-o', f'{scratch}/fixture/{program}', *sources('fixture')]
    if not signed:
        return [fixture, [*swift, '-typecheck', *sources('preview')]]
    return [fixture,
            [*swift, '-O', '-o', f'{scratch}/candidate/{program}', *sources('preview')],
            ['/usr/bin/codesign', '--force', '--sign', '-', '--timestamp=none', '--identifier', 'com.agentpane.preview',
             '--entitlements', 'macos/Preview/Preview.entitlements', f'{scratch}/candidate/{app}']]


def run_planned(planned, command, **options):
    if len(commands) >= len(planned) or command != planned[len(commands)]:
        refuse(f'build command {len(commands) + 1} differs from the reviewed plan')
    commands.append(command)
    run(*command, **options)


def compile_swift(planned, paths, *options):
    command = ['/usr/bin/xcrun', 'swiftc', '-swift-version', '5', '-parse-as-library', '-target', TARGET,
               '-framework', 'AppKit', '-framework', 'SwiftUI', '-framework', 'CryptoKit', *options, *paths]
    run_planned(planned, command, timeout=3600, show=True)


def bundle_contents(inputs):
    expected = plistlib.loads(Path('macos/Info.plist').read_bytes())
    expected.pop('NSLocalNetworkUsageDescription')
    expected.update(IDENTITY)
    info = plistlib.loads(Path(PLIST).read_bytes())
    if plistlib.dumps(info) != plistlib.dumps(expected):
        refuse('Preview metadata differs from production beyond its identity')
    if plistlib.dumps(plistlib.loads(Path(ENTITLEMENTS).read_bytes())) != SANDBOX:
        refuse('Preview must request only the app sandbox')
    info.update(AgentPanePreviewRevision=inputs['revision'], AgentPanePreviewLocalChanges=inputs['local_changes'],
                AgentPanePreviewRoutesSHA256=inputs['files'][ROUTES])
    assets = [path for path in inputs['files'] if path.startswith('macos/Icons/')]
    if len(assets) != 15:
        refuse('expected the 15 shared artwork files')
    contents = {f'Contents/Resources/{Path(path).name}': Path(path).read_bytes() for path in (*assets, ROUTES)}
    contents['Contents/Info.plist'] = plistlib.dumps(info)
    return contents


def assemble(bundle, contents):
    program = bundle / 'Contents/MacOS' / EXECUTABLE
    program.parent.mkdir(parents=True)
    for name, data in contents.items():
        path = bundle / name
        path.parent.mkdir(exist_ok=True)
        with open(path, 'xb') as output:
            output.write(data)
    return program


def inspect_code(program):
    def tool(*command):
        return [line for line in run('/usr/bin/xcrun', *command, str(program)).stdout.splitlines() if line.strip()]
    libraries = [line.strip().split(' (')[0] for line in tool('otool', '-L')[1:]]
    imported = {line.split()[-1] for line in tool('nm', '-u')}
    symbols = '\n'.join(tool('nm'))
    selectors = {line.split()[-1] for line in tool('otool', '-v', '-s', '__TEXT', '__objc_methname')}
    # Swift abbreviates names that repeat a word from the module, so look for one that cannot.
    if not libraries or not imported or '14MenuController' not in symbols or len(selectors) < 2:
        refuse('could not inspect the linked Preview program')
    found = [path for path in libraries if not path.startswith(('/System/Library/', '/usr/lib/'))
             or any(f'/{name}.framework/' in path for name in FORBIDDEN_FRAMEWORKS)]
    found += [f'_OBJC_CLASS_$_{name}' for name in FORBIDDEN_CLASSES if f'_OBJC_CLASS_$_{name}' in imported]
    found += [name for name in imported if name in FORBIDDEN_FUNCTIONS or name.startswith(('_Sec', '_nw_'))
              or ('7SwiftUI' in name and any(part in name for part in FORBIDDEN_UI))]
    found += [name for name in FORBIDDEN_TYPES if f'{len(name)}{name}' in symbols]
    found += selectors & FORBIDDEN_SELECTORS
    if found:
        refuse('the linked program contains excluded code: ' + ', '.join(sorted(found)[:12]))
    return libraries


def inspect_bundle(bundle, contents):
    program = f'Contents/MacOS/{EXECUTABLE}'
    folders, leaves = walk(str(bundle))
    prefix = len(str(bundle)) + 1
    names = {path[prefix:] for path in leaves}
    if (names != {*contents, program, 'Contents/_CodeSignature/CodeResources'}
            or {path[prefix:] for path in folders} != {'', 'Contents', 'Contents/MacOS', 'Contents/Resources', 'Contents/_CodeSignature'}
            or any(stat.S_IMODE(os.lstat(path).st_mode) != 0o755 for path in folders)):
        refuse('unexpected Preview bundle content')
    artifact = {name: digest(bundle / name, (0o755,) if name == program else (0o644,)) for name in sorted(names)}
    if any(artifact[name] != hashlib.sha256(data).hexdigest() for name, data in contents.items()):
        refuse('bundled resources or metadata differ from this checkout')
    sign = '/usr/bin/codesign'
    run(sign, '--verify', '--strict', '--verbose=2', str(bundle))
    details = run(sign, '--display', '--verbose=4', str(bundle)).stderr.splitlines()
    if not {f'Identifier={IDENTIFIER}', 'Signature=adhoc', 'TeamIdentifier=not set'} <= set(details):
        refuse('unexpected Preview signature')
    granted = run(sign, '--display', '--entitlements', '-', '--xml', str(bundle)).stdout.rstrip('\0\n')
    if plistlib.dumps(plistlib.loads(granted.encode())) != SANDBOX:
        refuse('the signed entitlements are not exactly the app sandbox')
    return {'files': artifact, 'libraries': inspect_code(bundle / program),
            'signature': [line for line in details if line.startswith('CDHash=')]}


def validate(published, inputs):
    for path in (published.parent, published):
        require_directory(path)
    if sorted(os.listdir(published)) != [f'{EXECUTABLE}.app', 'manifest.json']:
        refuse(f'unexpected content in {published}')
    digest(published / 'manifest.json', (0o600,))
    manifest = json.loads((published / 'manifest.json').read_text(encoding='utf-8'))
    bundle = published / f'{EXECUTABLE}.app'
    scratch = manifest.get('scratch') if isinstance(manifest, dict) else None
    if not isinstance(scratch, str) or not re.fullmatch(r'\.local/mac-preview/build-[a-z0-9_]{8}', scratch):
        refuse(f'the saved evidence names no build folder for {bundle}')
    if manifest.get('commands') != expected_commands(inputs, scratch, signed=True):
        refuse(f'the saved commands do not match the reviewed plan for {bundle}')
    if (manifest.get('inputs') != inputs or manifest.get('candidate') != published.name
            or manifest.get('artifact') != inspect_bundle(bundle, bundle_contents(inputs))):
        refuse(f'the saved evidence does not match {bundle}')
    return bundle


def check_fixture(scratch, planned, paths, contents):
    program = assemble(scratch / 'fixture' / f'{EXECUTABLE}.app', contents)
    compile_swift(planned, paths, '-DAGENTPANE_PREVIEW_FIXTURE', '-o', str(program))
    home = scratch.resolve() / 'home'
    home.mkdir()
    isolated = {**environment, 'HOME': str(home), 'CFFIXED_USER_HOME': str(home)}
    result = run(str(program.resolve()), 'preview', timeout=300, show=True, cwd=str(home), env=isolated)
    if result.stdout != ''.join(f'{line}\n' for line in FIXTURE_RESULTS):
        sys.stderr.write(result.stdout)
        refuse('the Preview fixture did not report exactly its four expected results')


def build(scratch, inputs, published):
    (scratch / 'tmp').mkdir()
    environment['TMPDIR'] = str(scratch.resolve() / 'tmp')
    contents = bundle_contents(inputs)
    sources, outputs = inputs['sources'], inputs['outputs']
    planned = expected_commands(inputs, str(scratch), signed=published is not None)
    projection = project(scratch)
    check_projection(projection, outputs)
    check_fixture(scratch, planned, compiler_paths(sources['fixture'], projection, outputs), contents)
    check_projection(projection, outputs)
    preview = compiler_paths(sources['preview'], projection, outputs)
    if published is None:
        compile_swift(planned, preview, '-typecheck')
    else:
        staged = scratch / 'candidate'
        bundle = staged / f'{EXECUTABLE}.app'
        program = assemble(bundle, contents)
        compile_swift(planned, preview, '-O', '-o', str(program))
        # The build runs with a private umask. The bundle uses ordinary app modes.
        for path in (bundle, *bundle.rglob('*')):
            path.chmod(0o755 if path.is_dir() or path == program else 0o644)
        run_planned(planned, ['/usr/bin/codesign', '--force', '--sign', '-', '--timestamp=none', '--identifier', IDENTIFIER,
                              '--entitlements', ENTITLEMENTS, str(bundle)])
        (bundle / 'Contents/_CodeSignature').chmod(0o755)
        (bundle / 'Contents/_CodeSignature/CodeResources').chmod(0o644)
        artifact = inspect_bundle(bundle, contents)
        with open(staged / 'manifest.json', 'x', encoding='utf-8') as output:
            json.dump({'candidate': published.name, 'built_at': time.time(), 'inputs': inputs, 'scratch': str(scratch),
                       'commands': commands, 'artifact': artifact}, output, indent=2, sort_keys=True)
    if commands != planned:
        refuse('a planned build command did not run')
    check_projection(projection, outputs)
    if current_inputs() != inputs:
        refuse('the checkout or toolchain changed during this run')
    if published is not None:
        validate_staged(staged, published, inputs)


def validate_staged(staged, published, inputs):
    # Validation compares the directory name, so give the staged copy its final name first.
    named = staged.with_name(published.name)
    os.rename(staged, named)
    validate(named, inputs)
    if os.path.lexists(published):
        refuse(f'another build already published {published}')
    os.rename(named, published)


def main():
    if mode not in ('--check', '--build', '--open'):
        refuse('expected --check, --build or --open')
    if platform.system() != 'Darwin':
        refuse('Preview requires macOS')
    if not re.fullmatch('[0-9a-f]{64}', proof):
        refuse('no reviewed projection proof is recorded in preview/macos/build.sh')
    for path in ('.local', STAGE):
        if not os.path.lexists(path):
            os.mkdir(path)
        require_directory(path)
    inputs = current_inputs()
    candidate = text_digest(json.dumps(inputs, sort_keys=True))
    published = BUILDS / candidate
    if mode == '--open' and not os.path.lexists(published):
        refuse('no Preview matches this checkout. Run --build first')
    if mode != '--check' and os.path.lexists(published):
        bundle = validate(published, inputs)
        if current_inputs() != inputs:
            refuse('the checkout or toolchain changed during validation')
        if mode == '--open':
            # Without -n, macOS can activate an older running Preview instead.
            run('/usr/bin/open', '-n', '-F', str(bundle.resolve()))
        print(bundle)
        return
    if mode == '--build':
        BUILDS.mkdir(exist_ok=True)
        require_directory(BUILDS)
    scratch = STAGE / Path(tempfile.mkdtemp(prefix='build-', dir=STAGE)).name
    owned = os.lstat(scratch)
    try:
        build(scratch, inputs, published if mode == '--build' else None)
    finally:
        info = os.lstat(scratch)
        if stat.S_ISDIR(info.st_mode) and (info.st_dev, info.st_ino) == (owned.st_dev, owned.st_ino):
            shutil.rmtree(scratch)
    print(published / f'{EXECUTABLE}.app' if mode == '--build' else 'Preview inputs, fixture and types checked. No app was built.')


for number in (signal.SIGTERM, signal.SIGHUP):
    signal.signal(number, lambda received, _: sys.exit(128 + received))
try:
    main()
except (OSError, ValueError, KeyError, plistlib.InvalidFileException, subprocess.SubprocessError) as error:
    refuse(f'{type(error).__name__}: {error}')
PY

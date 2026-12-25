#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
case "${1:-}" in
    '') ;;
    --verified-receipt|--verified-dmg|--check-materials) [ "$#" -eq 1 ] || exit 2 ;;
    *) echo "Usage: package.sh [--verified-receipt|--verified-dmg|--check-materials]" >&2; exit 2 ;;
esac
python3 - "$root" "${1:-}" <<'PY'
import fcntl, hashlib, itertools, json, os, pathlib, posixpath, re, shutil, subprocess, sys, tempfile

root = pathlib.Path(sys.argv[1]).resolve()
version = re.search(r'^version = "([0-9.]+)"', (root / 'Cargo.toml').read_text(), re.M).group(1)
dist = root / '.local/dist'
stage = dist / f'AgentPane-{version}-macos'
archive = dist / f'{stage.name}.zip'
ownership = dist / f'.{stage.name}.owned.json'
publication = dist / f'.{stage.name}.publishing.json'
work_prefix = f'.{stage.name}.package-'


def present(path):
    return os.path.lexists(path)


def digest(path):
    if path.is_symlink() or not path.is_file():
        raise SystemExit(f'Expected a regular package file: {path}')
    return hashlib.sha256(path.read_bytes()).hexdigest()


PUBLIC_FILES = (
    'LICENSE', 'README.md', 'PRD.md', 'THIRD_PARTY_NOTICES.md', 'mobile/README.md',
    'docs/BUILDING.md', 'docs/OPERATIONS.md', 'docs/PROJECT_SETUP.md',
    'docs/PROVIDER_COMPATIBILITY.md', 'docs/SECURITY.md', 'docs/WORKFLOWS.md',
    'docs/TASKDECK_MANAGER.md', 'docs/TASKDECK_LEDGER_DELIVERY.md',
    'docs/PERMISSION_SIGNAL_MATRIX.md',
)
SOURCE_ONLY = {
    'docs/MILESTONES.md', 'docs/STABILIZATION_CHECKLIST.md', 'docs/MOBILE_ARCHITECTURE.md',
    'docs/provider-qualification-20261011.md', 'src/providers/codex/structured_writer.rs',
    'src/providers/codex/structured_writer/manager_terminal.rs',
}


def read_text_input(path):
    if path.is_symlink() or not path.is_file() or path.resolve(strict=True) != path:
        raise SystemExit(f'Expected an unlinked regular file: {path}')
    with path.open('rb') as source:
        data = source.read(1024 * 1024 + 1)
    if not data.strip() or len(data) > 1024 * 1024 or b'\0' in data:
        raise SystemExit(f'Empty, binary or oversized package text: {path}')
    if re.search(rb'/(?:Users|home)/[^/\s]+(?:/|\s|$)', data):
        raise SystemExit(f'Personal path in package text: {path}')
    return data


def public_files():
    for name in PUBLIC_FILES:
        data = read_text_input(root / name)
        if name.endswith('.md'):
            def packaged_link(match):
                label, link = match.groups()
                if link.startswith(('https://', 'http://', 'mailto:', '#')):
                    return match.group()
                target = posixpath.normpath(posixpath.join(posixpath.dirname(name), link.split('#')[0]))
                if target in SOURCE_ONLY:
                    return label
                if target not in PUBLIC_FILES and target != 'licenses/index.json':
                    raise SystemExit(f'Link outside packaged documents in {name}: {link}')
                return match.group()
            data = re.sub(r'\[([^\[\]]+)\]\(\s*<?([^>\s)]+)>?\s*\)', packaged_link,
                          data.decode('utf-8')).encode()
        yield name, data


def dependency_files():
    arch = os.uname().machine
    target = 'aarch64-apple-darwin' if arch == 'arm64' else f'{arch}-apple-darwin'
    metadata = json.loads(subprocess.check_output([
        'cargo', 'metadata', '--format-version', '1', '--locked', '--offline',
        '--filter-platform', target,
    ], cwd=root))
    packages = {package['id']: package for package in metadata['packages']}
    graph = metadata['resolve']
    notices = []
    for node in sorted(graph['nodes'], key=lambda item: item['id']):
        if node['id'] == graph['root']:
            continue
        package = packages[node['id']]
        key = f"{package['name']}-{package['version']}"
        if (package['source'] != 'registry+https://github.com/rust-lang/crates.io-index'
                or not re.fullmatch(r'[A-Za-z0-9_][A-Za-z0-9_.+-]*', key)):
            raise SystemExit(f'Unreviewed dependency source for {key}')
        directory = pathlib.Path(package['manifest_path']).parent
        if directory.name != key or directory.resolve(strict=True) != directory:
            raise SystemExit(f'Unexpected Cargo source directory for {key}')
        names = {entry.name for entry in directory.iterdir()
                 if re.fullmatch(r'(?:LICEN[CS]E|COPYING|NOTICE|COPYRIGHT)'
                                 r'(?:[-_.](?:MIT|APACHE(?:-?2(?:\.0)?)?|BSD|ISC|ZLIB|'
                                 r'UNICODE|MPL-2\.0|CC0|LLVM|UNLICENSE))?(?:\.(?:txt|md))?',
                                 entry.name, re.I)}
        if package['license_file']:
            declared = pathlib.Path(package['license_file'])
            names.add(str((directory / declared).relative_to(directory)))
        if len(names) > 16:
            raise SystemExit(f'Too many license files for {key}')
        for name in sorted(names):
            if any(not re.fullmatch(r'[\w][\w.+-]*', part) for part in name.split('/')):
                raise SystemExit(f'Unsafe license path for {key}')
            yield f'licenses/{key}/{name}', read_text_input(directory / name)
        notices.append({'name': package['name'], 'version': package['version'],
                        'source': package['source'], 'license': package['license'],
                        'files': sorted(names), 'review_required': not names or not package['license']})
    if not notices:
        raise SystemExit('No target dependencies found')
    for item in notices:
        if item['review_required']:
            print(f"Review license coverage for {item['name']} {item['version']}", file=sys.stderr)
    yield 'licenses/index.json', json.dumps(notices, indent=2, sort_keys=True).encode()


def package_materials():
    files = {}
    size = 0
    for name, data in itertools.chain(public_files(), dependency_files()):
        size += len(data)
        if size > 32 * 1024 * 1024 or name in files:
            raise SystemExit(f'Oversized or duplicate package material: {name}')
        files[name] = data
    return files


def materials_digest(hashes):
    return hashlib.sha256(json.dumps(hashes, sort_keys=True).encode()).hexdigest()


def stage_materials(share, files):
    for name, data in files.items():
        destination = share / name
        destination.parent.mkdir(parents=True, exist_ok=True)
        with destination.open('xb') as output:
            output.write(data)
    actual = {name: digest(share / name) for name in files}
    expected = {name: hashlib.sha256(data).hexdigest() for name, data in files.items()}
    if actual != expected:
        raise SystemExit('Staged package materials differ from their sources')
    return materials_digest(actual)


if sys.argv[2] == '--check-materials':
    local = root / '.local'
    if local.is_symlink():
        raise SystemExit('Refusing linked staging directory')
    local.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=local, prefix='package-materials-') as temporary:
        print(stage_materials(pathlib.Path(temporary), package_materials()))
    sys.exit(0)


def inventory(directory):
    if not present(directory):
        return None
    if directory.is_symlink() or not directory.is_dir():
        raise SystemExit(f'Expected a package directory: {directory}')
    result = {}
    for path in directory.iterdir():
        if path.is_dir() and not path.is_symlink():
            result[path.name + '/'] = 'directory'
            result.update({f'{path.name}/{name}': value for name, value in inventory(path).items()})
        else:
            result[path.name] = digest(path)
    return result


def read_record(path):
    if path.is_symlink() or not path.is_file():
        raise SystemExit(f'Expected a regular package record: {path}')
    try:
        record = json.loads(path.read_text())
    except (ValueError, OSError) as error:
        raise SystemExit(f'Cannot read package record {path}: {error}')
    if not isinstance(record, dict):
        raise SystemExit(f'Invalid package record: {path}')
    return record


def receipt_state(record):
    if record is None:
        return None, None, None
    if (not isinstance(record, dict) or record.get('stage') != stage.name
            or record.get('archive') != archive.name or not isinstance(record.get('files'), dict)
            or not isinstance(record.get('archive_sha256'), str)
            or not re.fullmatch(r'[a-f0-9]{64}', record['archive_sha256'])):
        raise SystemExit('Invalid distribution ownership receipt; existing files were retained')
    return record['files'], record['archive_sha256'], record


def distribution_state(directory):
    stage_path, zip_path, receipt_path = (directory / path.name for path in (stage, archive, ownership))
    return (inventory(stage_path), digest(zip_path) if present(zip_path) else None,
            read_record(receipt_path) if present(receipt_path) else None)


def resume_publication():
    record = read_record(publication)
    work_name = record.get('work')
    if (record.get('schema') != 1 or 'before' not in record or record.get('after') is None
            or not isinstance(work_name, str)
            or not re.fullmatch(re.escape(work_prefix) + r'[a-z0-9_]{8}', work_name)):
        raise SystemExit(f'Invalid package publication record: {publication}')
    work = dist / work_name
    backup = work / 'previous-stage'
    pending = work / 'publish.json'
    allowed = {stage.name, archive.name, ownership.name, backup.name, pending.name}
    if work.is_symlink() or not work.is_dir() or {path.name for path in work.iterdir()} - allowed:
        raise SystemExit(f'Package publication directory is missing or changed: {work}')
    if pending.is_symlink() or not pending.is_file() or not pending.samefile(publication):
        raise SystemExit(f'Package publication record does not belong to its working directory: {publication}')

    before = receipt_state(record['before'])
    after = receipt_state(record['after'])
    outputs = (stage, archive, ownership)
    candidates = tuple(work / path.name for path in outputs)
    moves = list(zip(candidates, outputs))
    if record['before'] is not None:
        moves.insert(0, (stage, backup))
    paths = outputs + candidates + (backup,)
    expected = dict(zip(paths, before + after + (None,)))
    current = dict(zip(paths, distribution_state(dist) + distribution_state(work) + (inventory(backup),)))

    # Only a prefix of these atomic moves may have run. Validate both copies
    # and the ownership records before performing any of the remaining moves.
    for index, (source, destination) in enumerate(moves):
        if current == expected:
            for remaining_source, remaining_destination in moves[index:]:
                os.replace(remaining_source, remaining_destination)
            break
        expected[destination], expected[source] = expected[source], None
    else:
        if current != expected:
            raise SystemExit('Interrupted distribution changed; package outputs and publication record were retained')

    # Retire the publication before cleanup so partial backup removal cannot
    # leave a completed distribution dependent on that backup for recovery.
    publication.unlink()
    shutil.rmtree(work)


def prepare_package(work, bundle):
    candidate = work / stage.name
    (candidate / 'bin').mkdir(parents=True)
    share = candidate / 'share/agentpane'
    shutil.copy2(root / 'target/release/agentpane', candidate / 'bin/agentpane')
    stage_materials(share, materials)
    shutil.copytree(bundle, candidate / bundle.name)
    files = inventory(candidate)
    zip_path = work / archive.name
    subprocess.run(['/usr/bin/ditto', '-c', '-k', '--sequesterRsrc', '--keepParent',
                    str(candidate), str(zip_path)], check=True)
    record = {'stage': stage.name, 'archive': archive.name, 'files': files,
              'archive_sha256': digest(zip_path)}
    (work / ownership.name).write_text(json.dumps(record, sort_keys=True))
    return record


def publish(bundle):
    if present(publication):
        resume_publication()
    current = distribution_state(dist)
    previous = current[2]
    if current != receipt_state(previous):
        raise SystemExit('Existing distribution is unowned or changed; move it aside before packaging')
    work = pathlib.Path(tempfile.mkdtemp(prefix=work_prefix, dir=dist))
    try:
        candidate = prepare_package(work, bundle)
        pending = work / 'publish.json'
        pending.write_text(json.dumps({'schema': 1, 'work': work.name, 'before': previous,
                                       'after': candidate}, sort_keys=True))
        # Link the complete record into place without overwriting an entry.
        os.link(pending, publication)
    finally:
        if not present(publication):
            shutil.rmtree(work)
    resume_publication()


def local_image(bundle):
    output = dist / f'AgentPane-{version}-macOS-{os.uname().machine}.dmg'
    if present(output):
        raise SystemExit(f'Move the existing disk image aside before packaging: {output}')
    with tempfile.TemporaryDirectory(dir=dist, prefix='.AgentPane-image-') as directory:
        content = pathlib.Path(directory) / 'content'
        stage_materials(content / 'share/agentpane', materials)
        app = content / bundle.name
        shutil.copytree(bundle, app)
        if inventory(app) != inventory(bundle):
            raise SystemExit('Disk image copy differs from the verified app')
        # Sign the nested helper before sealing the app, keeping the verified bundle intact.
        for target in (app / 'Contents/Helpers/agentpane', app):
            subprocess.run(['/usr/bin/codesign', '--force', '--sign', '-', '--timestamp=none', target], check=True)
        subprocess.run(['/usr/bin/codesign', '--verify', '--deep', '--strict', app], check=True)
        (content / 'Applications').symlink_to('/Applications')
        image = content.parent / output.name
        subprocess.run(['/usr/bin/hdiutil', 'create', '-quiet', '-volname', 'AgentPane',
                        '-srcfolder', content, '-format', 'UDZO', '-fs', 'HFS+', image], check=True)
        subprocess.run(['/usr/bin/hdiutil', 'verify', '-quiet', image], check=True)
        os.link(image, output)
    return output


# Hold the output directory lock across verification and recovery so packaging
# invocations cannot race on either the verified products or the publication.
for directory in (dist.parent, dist):
    if directory.is_symlink():
        raise SystemExit(f'Package output path must not be a symlink: {directory}')
    directory.mkdir(exist_ok=True)
lock = os.open(dist, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
try:
    fcntl.flock(lock, fcntl.LOCK_EX)
    if not sys.argv[2]:
        subprocess.run(['sh', str(root / 'scripts/verify.sh')], check=True)
    materials = package_materials()
    fingerprint = materials_digest({name: hashlib.sha256(data).hexdigest() for name, data in materials.items()})
    validation = subprocess.run(['sh', str(root / 'scripts/build-macos-menu.sh'), 'validate', fingerprint],
                                stdout=subprocess.PIPE, text=True)
    if validation.returncode:
        raise SystemExit(validation.returncode)
    bundle = pathlib.Path(validation.stdout.rstrip('\n'))
    if not bundle.is_absolute() or bundle.name != 'AgentPane.app':
        raise SystemExit('Expected a verified AgentPane.app bundle')
    if sys.argv[2] == '--verified-dmg':
        output = local_image(bundle)
    else:
        publish(bundle)
        output = archive
finally:
    os.close(lock)
print(output)
PY

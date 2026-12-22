"""Inspect release packaging independently of signing and notarization."""

import argparse
import hashlib
import json
from pathlib import Path
import plistlib
import subprocess
import tempfile
from stage_worker_brokers import ROLES as WORKER_ROLES, verify_bundle as verify_worker_brokers

ROOT = Path(__file__).resolve().parent.parent
MACH_MAGICS = {bytes.fromhex(value) for value in (
    'feedface', 'cefaedfe', 'feedfacf', 'cffaedfe', 'cafebabe', 'bebafeca',
    'cafebabf', 'bfbafeca',
)}
MODEL_SUFFIXES = {'.gguf', '.ggml', '.safetensors', '.onnx', '.pt', '.pth', '.ckpt'}
MODEL_MAGICS = {b'GGUF', b'ggml', b'ggmf', b'ggjt'}
REQUIRED_ARM64 = (
    'MacOS/zeta-desktop', 'MacOS/zeta-tokenizer', 'MacOS/zeta-whisper-helper',
    'MacOS/minutus-qwen4-worker',
    'MacOS/minutus-glimmer-worker',
    'MacOS/zeta-computation-broker',
    'Resources/ollama-runtime/ollama', 'Resources/ollama-runtime/llama-server',
    'Resources/ollama-runtime/qwen-accel/ollama',
    'Resources/ollama-runtime/qwen-accel/llama-server',
)
QWEN4_WORKER = 'MacOS/minutus-qwen4-worker'
GLIMMER_WORKER = 'MacOS/minutus-glimmer-worker'


def capture(*command):
    return subprocess.check_output(command, text=True).strip()


def digest(path):
    with path.open('rb') as source:
        return hashlib.file_digest(source, 'sha256').hexdigest()


def safe_files(root):
    """Reject external links, special files and recognizable weight artifacts."""
    root = root.resolve()
    files = []
    for path in sorted(root.rglob('*')):
        if path.is_symlink() and (not path.resolve().is_relative_to(root) or not path.is_file()):
            raise ValueError(f'Unsafe bundle link: {path.relative_to(root)}')
        if path.is_dir():
            if path.name.lower() in {'models', 'blobs', 'weights'}:
                raise ValueError(f'Model storage directory in bundle: {path.relative_to(root)}')
            continue
        if not path.is_file():
            raise ValueError(f'Unsupported bundle entry: {path.relative_to(root)}')
        with path.open('rb') as source:
            magic = source.read(4)
        if path.suffix.lower() in MODEL_SUFFIXES or magic in MODEL_MAGICS:
            raise ValueError(f'Model weights in bundle: {path.relative_to(root)}')
        files.append((path, magic))
    return files


def verify_manifest(directory, manifest):
    """Verify exact runtime contents against a repository-owned manifest."""
    directory = directory.resolve()
    expected = {}
    for line in manifest.read_text().splitlines():
        checksum, relative = line.split('  ', 1)
        relative = relative.removeprefix('./')
        path = Path(relative)
        if path.is_absolute() or '..' in path.parts or relative in expected:
            raise ValueError('Invalid runtime manifest path')
        source = directory / path
        if not source.is_file() or len(checksum) != 64 or digest(source) != checksum:
            raise ValueError(f'Runtime digest mismatch: {relative}')
        expected[relative] = checksum
    actual = {str(path.relative_to(directory)) for path, _ in safe_files(directory)
              if path != directory / 'payload.sha256'}
    if actual != expected.keys():
        raise ValueError('Runtime file set differs from the pinned manifest')
    if (directory / 'payload.sha256').read_bytes() != manifest.read_bytes():
        raise ValueError('Bundled runtime manifest differs from repository')


def qwen4_sbom(contents, version, source_commit, verify_unsigned):
    source = ROOT / 'src-tauri/qwen4-runtime'
    bundled = contents / 'Resources/qwen4-runtime'
    records = json.loads((source / 'components.json').read_text())
    notices = {record['notice'] for record in records}
    for name in sorted(notices | {'components.json', 'runtime.lock.json', 'NOTICE'}):
        if digest(bundled / name) != digest(source / name):
            raise ValueError(f'Bundled Qwen4 runtime input differs from repository: {name}')

    lock = json.loads((bundled / 'runtime.lock.json').read_text())
    worker_hash = digest(contents / QWEN4_WORKER)
    if not verify_unsigned and (bundled / 'worker.signed.sha256').read_text() != (
            f'{worker_hash}  {QWEN4_WORKER}\n'):
        raise ValueError('Bundled Qwen4 worker differs from its sealed digest')

    upstream = f"https://github.com/ggml-org/llama.cpp/blob/{lock['commit']}"
    worker_ref = 'minutus-qwen4-worker'
    libraries = []
    for record in records:
        name = record['name']
        licence = ({'id': record['license_id']} if 'license_id' in record
                   else {'name': record['license_name']})
        libraries.append({
            'type': 'library', 'bom-ref': f'{worker_ref}:{name}', 'name': name,
            'version': record.get('version', lock['commit']),
            'licenses': [{'license': licence}],
            'externalReferences': [{'type': 'vcs', 'url': f"{upstream}/{record['source']}"}],
            'properties': [{'name': 'minutus:bundle:licence-notice',
                            'value': f"Resources/qwen4-runtime/{record['notice']}"}],
        })
    worker = {
        'type': 'application', 'bom-ref': worker_ref, 'name': worker_ref, 'version': version,
        'hashes': [{'alg': 'SHA-256', 'content': worker_hash}],
        'licenses': [{'license': {'id': 'Apache-2.0'}}],
        'externalReferences': [{'type': 'distribution', 'url': lock['archive_url'],
                                'hashes': [{'alg': 'SHA-256', 'content': lock['archive_sha256']}]}],
        'properties': [
            {'name': 'minutus:source:commit', 'value': source_commit},
            {'name': 'minutus:bundle:path', 'value': QWEN4_WORKER},
            {'name': 'minutus:qwen4:protocol', 'value': str(lock['protocol'])},
            {'name': 'minutus:qwen4:runtime-lock-sha256', 'value': digest(bundled / 'runtime.lock.json')},
        ],
    }
    return {
        '$schema': 'https://cyclonedx.org/schema/bom-1.6.schema.json',
        'bomFormat': 'CycloneDX', 'specVersion': '1.6', 'version': 1,
        'metadata': {'component': worker}, 'components': libraries,
        'dependencies': [{'ref': worker_ref, 'dependsOn': [row['bom-ref'] for row in libraries]}],
    }


def glimmer_runtime(contents, verify_unsigned):
    source = ROOT / 'src-tauri/glimmer-runtime'
    bundled = contents / 'Resources/glimmer-runtime'
    for item in sorted(source.iterdir()):
        packaged = bundled / item.name
        if packaged.is_symlink() or not packaged.is_file() or packaged.read_bytes() != item.read_bytes():
            raise ValueError(f'Bundled Glimmer runtime input differs from repository: {item.name}')
    lock_file = bundled / 'runtime.lock.json'
    lock = json.loads(lock_file.read_text())
    checksum = digest(contents / GLIMMER_WORKER)
    if not verify_unsigned and (bundled / 'worker.signed.sha256').read_text() != (
            f'{checksum}  {GLIMMER_WORKER}\n'):
        raise ValueError('Bundled Glimmer worker differs from its sealed digest')
    return dict(path=GLIMMER_WORKER, sha256=checksum, commit=lock['commit'],
                protocol=lock['protocol'], runtime_lock_sha256=digest(lock_file))


def verify_dmg_volume(volume, application):
    """Check the installer layout and byte identity against the inspected app."""
    entries = {path.name for path in volume.iterdir()}
    image_app = volume / application.name
    shortcut = volume / 'Applications'
    if (entries != {application.name, 'Applications'} or image_app.is_symlink()
            or not image_app.is_dir() or not shortcut.is_symlink()
            or shortcut.readlink() != Path('/Applications')):
        raise ValueError('Unexpected content or shortcuts in Minutus disk image')

    def inventory(bundle):
        bundle = bundle.resolve()
        return {path.relative_to(bundle): digest(path) for path, _ in safe_files(bundle)}

    if inventory(image_app) != inventory(application):
        raise ValueError('Disk image app differs from the inspected application')


def verify_dmg_payload(dmg, application):
    with tempfile.TemporaryDirectory(prefix='minutus-inspect-image-') as directory:
        mount = Path(directory) / 'volume'
        mount.mkdir()
        subprocess.run(['hdiutil', 'attach', '-readonly', '-nobrowse', '-noautoopen',
                        '-mountpoint', str(mount), str(dmg)], check=True)
        try:
            verify_dmg_volume(mount, application)
            subprocess.run(['codesign', '--verify', '--deep', '--strict',
                            str(mount / application.name)], check=True)
        finally:
            subprocess.run(['hdiutil', 'detach', str(mount)], check=True)


def inspect(application, verify_unsigned=False):
    verify_worker_brokers(application, unsigned=verify_unsigned)
    contents = application.resolve() / 'Contents'
    files = safe_files(contents)
    info = plistlib.loads((contents / 'Info.plist').read_bytes())
    package = json.loads((ROOT / 'package.json').read_text())
    config = json.loads((ROOT / 'src-tauri/tauri.conf.json').read_text())
    for key, expected in {
        'CFBundleIdentifier': config['identifier'],
        'CFBundleName': config['productName'],
        'CFBundleShortVersionString': package['version'],
        'CFBundleVersion': package['version'],
        'NSHumanReadableCopyright': config['bundle']['copyright'],
        'LSMinimumSystemVersion': '13.3',
    }.items():
        if info.get(key) != expected:
            raise ValueError(f'Incorrect application metadata: {key}')
    if digest(contents / 'Resources/_up_/LICENSE') != digest(ROOT / 'LICENSE'):
        raise ValueError('Bundled application license differs from repository')
    source_commit = capture('git', '-C', str(ROOT), 'rev-parse', 'HEAD')
    worker_sbom = qwen4_sbom(contents, package['version'], source_commit, verify_unsigned)
    glimmer = glimmer_runtime(contents, verify_unsigned)
    if verify_unsigned:
        verify_manifest(contents / 'Resources/ollama-runtime',
                        ROOT / 'src-tauri/ollama-runtime/payload.sha256')
        verify_manifest(contents / 'Resources/computation-service',
                        ROOT / 'src-tauri/computation-service/payload.sha256')
        for name in ('zeta-tokenizer', 'zeta-whisper-helper', 'minutus-qwen4-worker',
                     'zeta-computation-broker', 'zeta-computation-runner'):
            if digest(contents / 'MacOS' / name) != digest(
                    ROOT / 'src-tauri/binaries' / f'{name}-aarch64-apple-darwin'):
                raise ValueError(f'Bundled helper differs from staged input: {name}')
    native = []
    for path, magic in files:
        if magic not in MACH_MAGICS or path.is_symlink():
            continue
        architectures = capture('lipo', '-archs', str(path)).split()
        dependencies = []
        if 'arm64' in architectures:
            lines = capture('otool', '-arch', 'arm64', '-L', str(path)).splitlines()[1:]
            # otool includes a dylib's own install name; it is not a dependency.
            if path.suffix in {'.dylib', '.so'}:
                lines = lines[1:]
            for line in lines:
                dependency = line.strip().split(' (', 1)[0]
                if dependency.startswith(('/usr/lib/', '/System/Library/')):
                    continue
                if dependency.startswith(('@loader_path/', '@rpath/')):
                    # The shipped optional MLX libraries resolve adjacent files.
                    # Check the actual loader search path, not just file presence.
                    if dependency.startswith('@rpath/'):
                        commands = capture('otool', '-arch', 'arm64', '-l', str(path))
                        rpaths = [block.split('path ', 1)[1].split(' (offset', 1)[0]
                                  for block in commands.split('cmd LC_RPATH')[1:]]
                        if '@loader_path' not in rpaths:
                            raise ValueError(f'No adjacent loader rpath: {dependency}')
                    target = path.parent / dependency.split('/', 1)[1]
                    if not target.is_file() or not target.resolve().is_relative_to(contents):
                        raise ValueError(f'Missing bundled library: {dependency}')
                    if 'arm64' not in capture('lipo', '-archs', str(target)).split():
                        raise ValueError(f'Library lacks arm64: {dependency}')
                else:
                    raise ValueError(f'Nonportable native dependency: {dependency}')
                dependencies.append(dependency)
        native.append(dict(path=str(path.relative_to(contents)),
                           architectures=architectures, bundled_dependencies=dependencies))
    by_path = {entry['path']: entry for entry in native}
    required = list(REQUIRED_ARM64)
    prefix = ('Resources/computation-service' if verify_unsigned else 'XPCServices')
    required.extend(f'{prefix}/com.flowzed.zeta.computation-service.xpc/Contents/MacOS/{name}'
                    for name in ('zeta-computation-service', 'zeta-computation-runner'))
    worker_prefix='Resources/worker-brokers/services' if verify_unsigned else 'XPCServices'
    required.extend(f'{worker_prefix}/{role.service}.xpc/Contents/MacOS/{name}'
                    for role in WORKER_ROLES for name in (role.executable, role.worker))
    for name in required:
        if 'arm64' not in by_path.get(name, {}).get('architectures', []):
            raise ValueError(f'Required executable lacks arm64: {name}')
    if by_path['MacOS/zeta-desktop']['architectures'] != ['arm64']:
        raise ValueError('Main application must be arm64-only')
    for path in (QWEN4_WORKER, GLIMMER_WORKER):
        worker = by_path[path]
        if worker['architectures'] != ['arm64'] or worker['bundled_dependencies']:
            raise ValueError(f'{path} must be arm64-only with system dynamic libraries')
    if not verify_unsigned and (contents / 'MacOS/zeta-computation-runner').exists():
        raise ValueError('Raw computation runner remains beside the main app')
    return dict(schema='minutus-macos-package-v1', version=package['version'],
                bundle_identifier=info['CFBundleIdentifier'],
                source_commit=source_commit,
                working_tree=capture('git', '-C', str(ROOT), 'status', '--short'),
                target='aarch64-apple-darwin', model_weights_included=False,
                unsigned_payload_digests_verified=verify_unsigned,
                distribution_signed=False, notarized=False, native_files=native,
                qwen4_native_sbom=worker_sbom,
                glimmer_native=glimmer,
                file_count=len(files), bytes=sum(path.stat().st_size for path, _ in files),
                files={str(path.relative_to(contents)): digest(path) for path, _ in files})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('application', type=Path)
    parser.add_argument('--verify-unsigned', action='store_true')
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--dmg', type=Path)
    args = parser.parse_args()
    report = inspect(args.application, args.verify_unsigned)
    if args.dmg:
        verify_dmg_payload(args.dmg, args.application)
        report['inspected_dmg_sha256'] = digest(args.dmg)
    args.report.write_text(json.dumps(report, indent=2) + '\n')
    print(f"Verified {report['file_count']} files; {len(report['native_files'])} native files; no model weights.")


if __name__ == '__main__':
    main()

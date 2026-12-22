"""Negative packaging checks using small independent filesystem fixtures."""

from pathlib import Path
import shutil
import tempfile
import unittest

from inspect_macos_release import (
    GLIMMER_WORKER, QWEN4_WORKER, ROOT, digest, glimmer_runtime, qwen4_sbom, safe_files, verify_dmg_volume,
    verify_manifest,
)


class PackageInspectionTests(unittest.TestCase):
    def test_glimmer_requires_reviewed_notices_and_signed_worker_receipt(self):
        with tempfile.TemporaryDirectory() as directory:
            contents = Path(directory)
            runtime = contents / 'Resources/glimmer-runtime'
            shutil.copytree(ROOT / 'src-tauri/glimmer-runtime', runtime)
            worker = contents / GLIMMER_WORKER
            worker.parent.mkdir()
            worker.write_bytes(b'fixture worker')
            receipt = runtime / 'worker.signed.sha256'
            receipt.write_text(f'{digest(worker)}  {GLIMMER_WORKER}\n')

            self.assertEqual(glimmer_runtime(contents, False)['sha256'], digest(worker))
            worker.write_bytes(b'changed fixture worker')
            with self.assertRaisesRegex(ValueError, 'sealed digest'):
                glimmer_runtime(contents, False)
            (runtime / 'NOTICE').unlink()
            with self.assertRaisesRegex(ValueError, 'NOTICE'):
                glimmer_runtime(contents, True)

    def test_rejects_weights_by_suffix_and_gguf_magic(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = root / 'model.safetensors'
            path.write_bytes(b'fixture')
            with self.assertRaisesRegex(ValueError, 'Model weights'):
                safe_files(root)
            path.unlink()
            (root / 'innocent.dat').write_bytes(b'GGUFfixture')
            with self.assertRaisesRegex(ValueError, 'Model weights'):
                safe_files(root)

    def test_rejects_external_links_and_model_cache_directories(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            bundle = root / 'bundle'
            bundle.mkdir()
            outside = root / 'outside'
            outside.write_bytes(b'fixture')
            link = bundle / 'linked'
            link.symlink_to(outside)
            with self.assertRaisesRegex(ValueError, 'Unsafe bundle link'):
                safe_files(bundle)
            link.unlink()
            (bundle / 'blobs').mkdir()
            with self.assertRaisesRegex(ValueError, 'Model storage directory'):
                safe_files(bundle)

    def test_manifest_rejects_tampering_and_extra_files(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            payload = root / 'runtime'
            payload.mkdir()
            executable = payload / 'llama-server'
            executable.write_bytes(b'independent fixture')
            manifest = root / 'trusted.sha256'
            manifest.write_text(f'{digest(executable)}  ./llama-server\n')
            (payload / 'payload.sha256').write_bytes(manifest.read_bytes())
            verify_manifest(payload, manifest)
            (payload / 'extra').write_bytes(b'extra')
            with self.assertRaisesRegex(ValueError, 'file set'):
                verify_manifest(payload, manifest)
            (payload / 'extra').unlink()
            executable.write_bytes(b'tampered')
            with self.assertRaisesRegex(ValueError, 'digest mismatch'):
                verify_manifest(payload, manifest)

    def test_manifest_rejects_parent_path_escape(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            manifest = root / 'trusted.sha256'
            manifest.write_text(f'{"0" * 64}  ../outside\n')
            with self.assertRaisesRegex(ValueError, 'manifest path'):
                verify_manifest(root, manifest)

    def test_qwen4_sbom_covers_embedded_libraries_and_verifies_the_signed_worker(self):
        with tempfile.TemporaryDirectory() as directory:
            contents = Path(directory)
            worker = contents / QWEN4_WORKER
            worker.parent.mkdir()
            worker.write_bytes(b'worker fixture')
            runtime = contents / 'Resources/qwen4-runtime'
            shutil.copytree(ROOT / 'src-tauri/qwen4-runtime', runtime)
            (runtime / 'worker.signed.sha256').write_text(f'{digest(worker)}  {QWEN4_WORKER}\n')
            bom = qwen4_sbom(contents, '0.1.0-beta.2', 'a' * 40, False)
            components = {row['name']: row for row in bom['components']}
            self.assertEqual(bom['metadata']['component']['hashes'][0]['content'], digest(worker))
            self.assertEqual(components['stb_image']['licenses'], [{'license': {'id': 'MIT'}}])
            self.assertEqual(components['miniaudio']['licenses'], [{'license': {'id': 'MIT-0'}}])
            self.assertEqual(set(bom['dependencies'][0]['dependsOn']),
                             {item['bom-ref'] for item in components.values()})
            worker.write_bytes(b'changed worker fixture')
            with self.assertRaisesRegex(ValueError, 'sealed digest'):
                qwen4_sbom(contents, '0.1.0-beta.2', 'a' * 40, False)
            (runtime / 'LICENSE.stb-image').write_text('changed notice')
            with self.assertRaisesRegex(ValueError, 'LICENSE.stb-image'):
                qwen4_sbom(contents, '0.1.0-beta.2', 'a' * 40, True)

    def test_disk_image_checks_its_layout_and_the_whole_application(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            app = root / 'Minutus.app'
            volume = root / 'volume'
            volume.mkdir()
            (app / 'Contents').mkdir(parents=True)
            (app / 'Contents/fixture').write_bytes(b'original app')
            mounted = volume / app.name
            shutil.copytree(app, mounted)
            (volume / 'Applications').symlink_to('/Applications')
            verify_dmg_volume(volume, app)
            (mounted / 'Contents/fixture').write_bytes(b'modified app')
            with self.assertRaisesRegex(ValueError, 'differs from the inspected application'):
                verify_dmg_volume(volume, app)
            (mounted / 'Contents/fixture').write_bytes(b'original app')
            (volume / 'weights.gguf').write_bytes(b'GGUF fixture')
            with self.assertRaisesRegex(ValueError, 'Unexpected content'):
                verify_dmg_volume(volume, app)


if __name__ == '__main__':
    unittest.main()

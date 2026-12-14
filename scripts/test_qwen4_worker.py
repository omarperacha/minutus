"""Verify that source patching also works in the bootstrap cache inside Git."""

import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from bootstrap import digest
import qwen4_worker


class Qwen4WorkerTests(unittest.TestCase):
    def test_stage_rejects_the_pre_cache_protocol(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = Path(tmp)
            lock = checkout / "runtime.lock.json"
            lock.write_text(json.dumps({"protocol": 6}))
            worker = checkout / "worker"
            worker.write_text("#!/bin/sh\nprintf '5\\n'\n")
            worker.chmod(0o755)
            destination = checkout / "src-tauri/binaries/minutus-qwen4-worker-aarch64-apple-darwin"
            destination.parent.mkdir(parents=True)
            destination.write_bytes(b"previously staged worker")
            with (patch.object(qwen4_worker, "ROOT", checkout),
                  patch.object(qwen4_worker, "LOCK", lock)):
                with self.assertRaisesRegex(ValueError, "protocol differs"):
                    qwen4_worker.stage(worker)
                self.assertEqual(destination.read_bytes(), b"previously staged worker")
                worker.write_text("#!/bin/sh\nprintf '6\\n'\n")
                qwen4_worker.stage(worker)
                self.assertEqual(destination.read_bytes(), worker.read_bytes())

    def test_applies_pinned_patch_when_build_cache_is_inside_checkout(self):
        class ReachedConfigure(Exception):
            pass

        with tempfile.TemporaryDirectory() as tmp:
            checkout = Path(tmp).resolve()
            subprocess.run(["git", "init", "--quiet", checkout], check=True)
            archive = checkout / "llama.tar.gz"
            original = b"struct llama_model_params {};\n"
            patched = b"struct llama_model_params { bool strict_splits; };\n"
            with tarfile.open(archive, "w:gz") as bundle:
                header = tarfile.TarInfo("llama/include/llama.h")
                header.size = len(original)
                bundle.addfile(header, io.BytesIO(original))
            patch_file = checkout / "strict-split-paths.patch"
            patch_file.write_bytes(
                b"diff --git a/include/llama.h b/include/llama.h\n"
                b"--- a/include/llama.h\n+++ b/include/llama.h\n@@ -1 +1 @@\n"
                b"-" + original + b"+" + patched
            )
            lock = checkout / "runtime.lock.json"
            lock.write_text(json.dumps({
                "archive_sha256": digest(archive),
                "patches": {patch_file.name: digest(patch_file)},
                "deployment_target": "13.3",
            }))
            run = qwen4_worker.run

            def stop_at_configure(*command, env):
                if command[0] == "cmake":
                    source = Path(env["QWEN4_LLAMA_SOURCE"])
                    self.assertEqual((source / "include/llama.h").read_bytes(), patched)
                    raise ReachedConfigure
                run(*command, env=env)

            with (patch.object(qwen4_worker, "ROOT", checkout),
                  patch.object(qwen4_worker, "LOCK", lock),
                  patch.object(qwen4_worker, "run", stop_at_configure),
                  self.assertRaises(ReachedConfigure)):
                qwen4_worker.build(archive, checkout / ".cache/qwen4-worker", 1)

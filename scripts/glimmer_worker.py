"""Build and stage the pinned Glimmer worker for signed Minutus bundles."""

import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile

from bootstrap import CACHE, ROOT, digest, extract, fetch, run

LOCK = ROOT / "src-tauri/glimmer-runtime/runtime.lock.json"
NAME = "minutus-glimmer-worker"
SOURCES = ROOT / "scripts/glimmer"


def stage(application: Path) -> None:
    if (platform.system(), platform.machine()) != ("Darwin", "arm64"):
        raise ValueError("The Glimmer worker requires Apple Silicon")
    pins = json.loads(LOCK.read_text())
    for relative, expected in pins["patches"].items():
        if digest(ROOT / relative) != expected:
            raise ValueError(f"Glimmer patch differs from its pin: {relative}")
    archive = fetch(pins["archive_url"], CACHE / f"glimmer-llama-{pins['archive_sha256']}.tar.gz",
                    pins["archive_sha256"])
    sources = [SOURCES / "CMakeLists.txt", SOURCES / "worker.cpp", LOCK]
    identity = "-".join(digest(path)[:16] for path in sources)
    output = CACHE / "glimmer-worker" / identity
    worker = output / NAME
    receipt = output / "worker.sha256"
    if not worker.is_file() or not receipt.is_file() or digest(worker) != receipt.read_text().strip():
        output.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="glm-build-", dir=output) as scratch:
            attempt = Path(scratch)
            source = extract(archive, attempt / "source")
            env = dict(os.environ, GLIMMER_LLAMA_SOURCE=str(source), GIT_CEILING_DIRECTORIES=str(attempt))
            for relative in pins["patches"]:
                patch = ROOT / relative
                run("git", "-C", source, "apply", "--whitespace=error", patch, env=env)
            build = attempt / "build"
            run("cmake", "-S", SOURCES, "-B", build, "-G", "Ninja", "-DCMAKE_BUILD_TYPE=Release",
                "-DCMAKE_OSX_ARCHITECTURES=arm64", f"-DCMAKE_OSX_DEPLOYMENT_TARGET={pins['deployment_target']}",
                env=env)
            run("cmake", "--build", build, "--target", NAME, "--parallel", min(os.cpu_count() or 4, 8), env=env)
            (build / NAME).replace(worker)
            receipt.write_text(digest(worker) + "\n")
    if subprocess.check_output(["lipo", "-archs", worker], text=True).strip() != "arm64":
        raise ValueError("Glimmer worker is not arm64")
    if subprocess.check_output([worker, "--protocol-version"], text=True).strip() != str(pins["protocol"]):
        raise ValueError("Glimmer worker protocol differs from the runtime pin")
    libraries = subprocess.check_output(["otool", "-L", worker], text=True).splitlines()[1:]
    if any(not item.strip().startswith(("/usr/lib/", "/System/Library/")) for item in libraries):
        raise ValueError("Glimmer worker has a non-system dynamic dependency")
    contents = application / "Contents"
    shutil.copy2(worker, contents / "MacOS" / NAME)
    shutil.copytree(LOCK.parent, contents / "Resources" / "glimmer-runtime", dirs_exist_ok=True)

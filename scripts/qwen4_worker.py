"""Build the private pipe-based native inference worker from its exact source."""

import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import shlex
import subprocess
import tempfile

from bootstrap import CACHE, ROOT, digest, extract, fetch, run

LOCK = ROOT / "src-tauri/qwen4-runtime/runtime.lock.json"
NAME = "minutus-qwen4-worker"


def build(archive: Path | None, output: Path, jobs: int) -> Path:
    pins = json.loads(LOCK.read_text())
    if archive is None:
        archive = fetch(pins["archive_url"], CACHE / f"qwen4-llama-{pins['archive_sha256']}.tar.gz",
                        pins["archive_sha256"])
    if not archive.is_file() or archive.is_symlink() or digest(archive) != pins["archive_sha256"]:
        raise ValueError("the Qwen4 source archive differs from its pin")
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="qw4-build-", dir=output) as scratch:
        attempt = Path(scratch)
        source = extract(archive, attempt / "source")
        # The bootstrap cache can live under Minutus's checkout. Stop Git from
        # discovering it or git apply can silently skip the llama.cpp paths.
        env = dict(os.environ, QWEN4_LLAMA_SOURCE=str(source),
                   GIT_CEILING_DIRECTORIES=str(attempt), ZERO_AR_DATE="1",
                   SOURCE_DATE_EPOCH="1")
        for relative, expected in pins["patches"].items():
            patch = ROOT / relative
            if digest(patch) != expected:
                raise ValueError(f"the Qwen4 patch differs from its pin: {relative}")
            run("git", "-C", source, "apply", "--whitespace=error", patch, env=env)
        build_dir = attempt / "build"
        # Clang's assertion strings otherwise contain the fresh CMake scratch root.
        roots = [str(attempt)]
        if str(attempt).startswith("/private/tmp/"):
            roots.append(str(attempt).removeprefix("/private"))
        mapped = [f"-ffile-prefix-map={root}=/minutus/qwen4-build" for root in roots]
        mapped.append(f"-ffile-prefix-map={ROOT}=/minutus/source")
        flags = shlex.join(mapped)
        run("cmake", "-S", ROOT / "scripts/qwen4", "-B", build_dir, "-DCMAKE_BUILD_TYPE=Release",
            "-DCMAKE_OSX_ARCHITECTURES=arm64",
            f"-DCMAKE_C_FLAGS={flags}", f"-DCMAKE_CXX_FLAGS={flags}",
            f"-DCMAKE_OSX_DEPLOYMENT_TARGET={pins['deployment_target']}", env=env)
        run("cmake", "--build", build_dir, "--target", NAME, "--parallel", jobs, env=env)
        binary = build_dir / NAME
        if subprocess.check_output(["lipo", "-archs", binary], text=True).strip() != "arm64":
            raise ValueError("the Qwen4 worker is not arm64")
        libraries = subprocess.check_output(["otool", "-L", binary], text=True).splitlines()[1:]
        if any(not line.strip().startswith(("/usr/lib/", "/System/Library/")) for line in libraries):
            raise ValueError("the Qwen4 worker has a non-system dynamic dependency")
        target = output / NAME
        shutil.copyfile(binary, attempt / NAME)
        (attempt / NAME).chmod(0o755)
        (attempt / NAME).replace(target)
        print(f"{digest(target)}  {target}")
        return target


def stage(binary: Path) -> None:
    destination = ROOT / "src-tauri/binaries" / f"{NAME}-aarch64-apple-darwin"
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="qwen4-stage-", dir=destination.parent) as scratch:
        checked = Path(scratch) / NAME
        shutil.copy2(binary, checked)
        expected = str(json.loads(LOCK.read_text())["protocol"])
        result = subprocess.run([checked, "--protocol-version"], capture_output=True, text=True)
        if result.returncode or result.stdout.strip() != expected:
            raise ValueError("the staged Qwen4 worker protocol differs from the runtime lock")
        checksum = digest(checked)
        checked.replace(destination)
    destination.with_suffix(".sha256").write_text(f"{checksum}  {destination.name}\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--stage", action="store_true", help="stage the verified build for Tauri")
    args = parser.parse_args()
    if (platform.system(), platform.machine()) != ("Darwin", "arm64") or not 1 <= args.jobs <= 16:
        parser.error("requires Apple Silicon macOS and 1–16 jobs")
    binary = build(args.archive, args.output.resolve(), args.jobs)
    if args.stage:
        stage(binary)

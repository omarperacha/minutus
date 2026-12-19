#!/usr/bin/env python3
"""Stage the signed local Python worker and bind it to the Minutus main image."""

import argparse
import os
from pathlib import Path
import re
import shutil
import tempfile

from qualification.python_skill_pdf import ROOT, build_service, run, sign_service, write_toolchain
from stage_evm_workers import embedded_manifest, identity

SERVICE_ID = "ai.minutus.worker.python"
SERVICE_NAME = f"{SERVICE_ID}.xpc"
STAGE = Path(os.environ.get("MINUTUS_PYTHON_WORKER_STAGE", ROOT / "src-tauri/python-worker"))
PROTOCOL = ROOT / "crates/worker-transport/python-qualification/protocol-version"


def verify_protocol(service):
    version = service / "Contents/Resources/protocol-version"
    if not version.is_file() or version.is_symlink() or version.read_bytes() != PROTOCOL.read_bytes():
        raise ValueError("The Python worker uses an outdated transport. Stage a fresh worker before building.")


def stage(python, poppler_bin, signing_identity, *, release=False):
    if STAGE.exists():
        raise ValueError("Choose a clean Python worker staging directory")
    if signing_identity != "-" and re.fullmatch(r"[a-fA-F0-9]{40}", signing_identity) is None:
        raise ValueError("Expected the exact signing certificate hash or ad-hoc signing")
    with tempfile.TemporaryDirectory(prefix="minutus-stage-python-") as temporary:
        work = Path(temporary)
        executable = python.parent.resolve(strict=True) / python.name
        write_toolchain(executable, poppler_bin.resolve(strict=True), work, release=release)
        service = work / SERVICE_NAME
        build_service(work, service, SERVICE_ID, "zeta-desktop")
        service_pin = sign_service(service, signing_identity)
        STAGE.mkdir()
        shutil.copytree(service, STAGE / SERVICE_NAME)
        (STAGE / "cdhash").write_text(service_pin, encoding="ascii")


def prepare(application):
    contents = application / "Contents"
    binary = contents / "MacOS/zeta-desktop"
    built_pin = embedded_manifest(binary, b"__python_worker")
    if built_pin == ["disabled"]:
        return
    if not (STAGE / "cdhash").exists():
        raise ValueError("Minutus was built with a Python service that is missing from staging")
    expected = (STAGE / "cdhash").read_text(encoding="ascii")
    service = STAGE / SERVICE_NAME
    verify_protocol(service)
    run("codesign", "--verify", "--deep", "--strict", service)
    if built_pin != [expected] or identity(service / "Contents/MacOS/service")[1] != expected:
        raise ValueError("Python worker signature differs from the Minutus main image pin")
    destination = contents / "XPCServices" / SERVICE_NAME
    shutil.copytree(service, destination)
    run("codesign", "--verify", "--deep", "--strict", destination)


def verify(application, require_worker=False):
    contents = application / "Contents"
    pin = embedded_manifest(contents / "MacOS/zeta-desktop", b"__python_worker")
    service = contents / "XPCServices" / SERVICE_NAME
    if not require_worker and pin == ["disabled"] and not service.exists():
        return
    if (service.is_symlink() or not service.is_dir() or len(pin) != 1 or
            not re.fullmatch(r"[a-f0-9]{40}", pin[0]) or
            identity(service / "Contents/MacOS/service")[1] != pin[0]):
        raise ValueError("The packaged Python worker does not match the main image pin")
    verify_protocol(service)
    run("codesign", "--verify", "--deep", "--strict", service)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prepare-bundle", type=Path)
    parser.add_argument("--verify-bundle", type=Path)
    parser.add_argument("--require-worker", action="store_true")
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--python", type=Path)
    parser.add_argument("--poppler-bin", type=Path)
    parser.add_argument("--identity", default="-")
    args = parser.parse_args()
    if args.prepare_bundle:
        prepare(args.prepare_bundle)
    elif args.verify_bundle:
        verify(args.verify_bundle, args.require_worker)
    elif args.python and args.poppler_bin:
        stage(args.python, args.poppler_bin, args.identity, release=args.release)
    else:
        parser.error("provide both --python and --poppler-bin")


if __name__ == "__main__":
    main()

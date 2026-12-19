#!/usr/bin/env python3
"""Qualify the pinned PDF chain in a disposable signed macOS app bundle."""

import argparse
import base64
import hashlib
import io
import json
import os
from pathlib import Path
import plistlib
import re
import subprocess
import tarfile
import tempfile
import uuid
import time

ROOT = Path(__file__).resolve().parents[2]
PIN = "c82f95bc9d46711013adb11f692bcd915f559ce0"
SUBTREE = "ff7f37394819e5fa311324f953e3c0053a12309d"
HOST_ID = "ai.minutus.qualification.python"
SERVICE_ID = f"{HOST_ID}.worker"
PACKAGE_CHECK = """
from importlib import import_module
from importlib.metadata import PackageNotFoundError, version
import sys

packages = {
    'pypdf': ('pypdf', '7.4.0'), 'pdf2image': ('pdf2image', '1.17.1'),
    'Pillow': ('PIL.Image', '13.0.0'), 'reportlab': ('reportlab.pdfgen.canvas', '5.1.3'),
}
issues = []
for package, (module, expected) in packages.items():
    try:
        actual = version(package)
        import_module(module)
    except (ImportError, PackageNotFoundError, OSError):
        issues.append(f'{package}: missing or cannot import')
        continue
    if actual != expected:
        issues.append(f'{package}: expected {expected}, got {actual}')
if issues:
    print(*issues, sep='\\n', file=sys.stderr)
    raise SystemExit(78)
"""


def run(*arguments, **kwargs):
    return subprocess.run(arguments, check=True, **kwargs)


def stdout(*arguments):
    return run(*arguments, capture_output=True, text=True).stdout


def install_snapshot(checkout, target):
    subtree = f"{PIN}:skills/pdf"
    if stdout("git", "-C", checkout, "rev-parse", subtree).strip() != SUBTREE:
        raise ValueError("The PDF skill pin differs from ASK-001")
    archive = run("git", "-C", checkout, "archive", subtree, capture_output=True).stdout
    with tarfile.open(fileobj=io.BytesIO(archive)) as files:
        files.extractall(path=target, filter="data")


def native_closure(programs):
    pending = [path.resolve(strict=True) for path in programs]
    seen = set(pending)
    while pending:
        image = pending.pop()
        for line in stdout("/usr/bin/otool", "-L", image).splitlines()[1:]:
            dependency = line.strip().split(" (compatibility version", 1)[0]
            if dependency.startswith(("/usr/lib/", "/System/Library/")):
                continue
            if dependency.startswith("@rpath/"):
                commands = stdout("/usr/bin/otool", "-l", image)
                paths = re.findall(r"cmd LC_RPATH\s+cmdsize \d+\s+path (.+?) \(offset", commands)
                for path in paths:
                    candidate = Path(path.replace("@loader_path", str(image.parent))) / dependency.removeprefix("@rpath/")
                    if candidate.is_file():
                        dependency = str(candidate)
                        break
            if not dependency.startswith("/opt/homebrew/"):
                raise ValueError(f"Unqualified native dependency: {dependency}")
            candidate = Path(dependency).resolve(strict=True)
            if not candidate.is_relative_to("/opt/homebrew/Cellar"):
                raise ValueError(f"Unqualified resolved native dependency: {candidate}")
            if candidate not in seen:
                seen.add(candidate)
                pending.append(candidate)
    return seen


def sbpl(operation, paths):
    return f"(allow {operation} " + " ".join(f"(literal {json.dumps(str(path))})" for path in sorted(paths)) + ")\n"


def write_toolchain(python, poppler, work, *, release=False):
    python_venv = python.parent.parent.resolve(strict=True)
    runtime = Path(stdout(python, "-IB", "-c", "import sys; print(sys.base_prefix)").strip()).resolve(strict=True)
    if not (python_venv / "pyvenv.cfg").is_file() or not str(runtime).startswith("/opt/homebrew/Cellar/python@3.11/3.11.12/"):
        raise ValueError("Expected the qualified Homebrew Python 3.11.12 and its dedicated venv")
    run(python, "-IB", "-c", PACKAGE_CHECK)
    without_packages = subprocess.run([python, "-IBS", "-c", PACKAGE_CHECK], capture_output=True, text=True)
    if without_packages.returncode != 78 or not all(
        f"{name}: missing" in without_packages.stderr for name in ("pypdf", "pdf2image", "Pillow")
    ):
        raise ValueError("The negative dependency check did not report the missing PDF packages")
    framework = runtime / "Resources/Python.app/Contents/MacOS/Python"
    pdfinfo, pdftoppm = (poppler / name for name in ("pdfinfo", "pdftoppm"))
    version = run(pdfinfo, "-v", capture_output=True, text=True).stderr.splitlines()[0]
    if version != "pdfinfo version 25.04.0":
        raise ValueError("Expected qualified Poppler 25.04.0")
    binaries = {path.resolve(strict=True) for path in (framework, pdfinfo, pdftoppm)}
    images = native_closure(binaries | {python})
    defines = {"PYTHON_RUNTIME": str(runtime), "PYTHON_ENV": str(python_venv),
               "PYTHON_EXECUTABLE": str(python), "PYTHON_SHIM": str(python.resolve(strict=True)),
               "PYTHON_FRAMEWORK": str(framework), "PYTHON_POPPLER_INFO": str(pdfinfo),
               "PYTHON_POPPLER_PPM": str(pdftoppm),
               "PYTHON_NATIVE_POLICY": sbpl("file-read-data", images) + sbpl("file-map-executable", images)}
    if release:
        if not poppler.is_relative_to("/opt/homebrew/Cellar/poppler/25.04.0") or python == python.resolve(strict=True):
            raise ValueError("The release worker requires the qualified Homebrew tools and a symlink-based Python venv")
        del defines["PYTHON_ENV"], defines["PYTHON_EXECUTABLE"]
        defines["PYTHON_HOME_VENV"] = ".minutus/skill-python"
    (work / "python_toolchain.h").write_text("".join(f"#define {name} {json.dumps(value)}\n" for name, value in defines.items()))
    with (work / "python_toolchain.h").open("a") as header:
        fingerprints = []
        for image in sorted(images):
            with image.open("rb") as source:
                fingerprint = hashlib.file_digest(source, "sha256").hexdigest()
            fingerprints.append(f"{{{json.dumps(str(image))}, {json.dumps(fingerprint)}}}")
        header.write("#define PYTHON_TOOLCHAIN_FILES {" + ", ".join(fingerprints) + "}\n")


def metadata(bundle, identifier, name, kind, **extra):
    (bundle / "Contents/Info.plist").write_bytes(plistlib.dumps({
        "CFBundleExecutable": name, "CFBundleIdentifier": identifier,
        "CFBundlePackageType": kind, "CFBundleVersion": "1", **extra,
    }))


def build_service(work, service, service_id, host_executable):
    service_executable = service / "Contents/MacOS/service"
    worker = service_executable.with_name("minutus-python-skill")
    worker.parent.mkdir(parents=True)
    metadata(service, service_id, "service", "XPC!",
             XPCService={"RunLoopType": "dispatch_main", "ServiceType": "Application"})
    resources = service / "Contents/Resources"
    resources.mkdir()
    adapter = ROOT / "crates/worker-transport/python-qualification/minutus_pdf_adapter.py"
    (resources / adapter.name).write_bytes(adapter.read_bytes())
    (resources / "protocol-version").write_bytes(adapter.with_name("protocol-version").read_bytes())
    client = ROOT / "scripts/qualification/python-skill-xpc.c"
    launcher = ROOT / "crates/worker-transport/python-qualification/launcher.c"
    clang = ("/usr/bin/clang", "-Wall", "-Wextra", "-Werror", "-fblocks")
    run(*clang, "-I", work, launcher, "-lsandbox", "-o", worker)
    run(*clang, "-DSERVICE", f'-DHOST_EXECUTABLE="{host_executable}"', client,
        "-framework", "Security", "-framework", "CoreFoundation", "-o", service_executable)


def sign_service(service, identity="-"):
    worker = service / "Contents/MacOS/minutus-python-skill"
    options = () if identity == "-" else ("--timestamp", "--options", "runtime")
    run("codesign", "--force", "--sign", identity, *options, worker)
    run("codesign", "--force", "--sign", identity, *options, service)
    run("codesign", "--verify", "--deep", "--strict", service)
    return service_identity(service)


def service_identity(service):
    details = run("codesign", "-dv", "--verbose=4", service, capture_output=True, text=True).stderr
    return re.search(r"^CDHash=([a-f0-9]{40})$", details, re.MULTILINE)[1]


def package_worker(work):
    app = work / "PythonQualification.app"
    nonce = uuid.uuid4().hex[:12]
    service_id = f"{SERVICE_ID}.{nonce}"
    service = app / "Contents/XPCServices" / f"{service_id}.xpc"
    host = app / "Contents/MacOS" / f"host-{nonce}"
    host.parent.mkdir(parents=True)
    metadata(app, f"{HOST_ID}.{nonce}", host.name, "APPL")
    build_service(work, service, service_id, host.name)
    sign_service(service)
    source = ROOT / "scripts/qualification/python-skill-xpc.c"
    client = ROOT / "crates/worker-transport/python-qualification/client.c"
    run("/usr/bin/clang", "-Wall", "-Wextra", "-Werror", "-fblocks", "-DMINUTUS_PYTHON_QUALIFICATION_HOST",
        f'-DSERVICE_ID="{service_id}"',
        source, client, "-o", host)
    # The fixture host reads disposable files prepared by the external runner.
    # The actual sandboxed desktop separately exercises its own app-data handoff.
    run("codesign", "--force", "--sign", "-", app)
    run("codesign", "--verify", "--deep", "--strict", app)
    return host, service_identity(service)


FIXTURE = """
from pathlib import Path
from reportlab.pdfgen.canvas import Canvas
import sys
inputs = Path(sys.argv[1])
form = Canvas(str(inputs / 'input.pdf'))
form.drawString(62, 740, 'Qualification fixture')
form.drawString(62, 687, 'Participant name')
form.acroForm.textfield(name='participant', x=62, y=650, width=240, height=25)
form.save()
(inputs / 'values.json').write_text('[{"field_id":"participant","page":1,"value":"Minutus Fixture"}]')
"""

VERIFY = """
from pathlib import Path
from PIL import Image, ImageChops
from pypdf import PdfReader
import json
import sys
inputs, output = map(Path, sys.argv[1:])
assert PdfReader(inputs / 'input.pdf').get_fields()['participant'].get('/V') == ''
filled = PdfReader(output / 'filled.pdf')
assert filled.get_fields()['participant'].get('/V') == 'Minutus Fixture'
widget, = (entry.get_object() for entry in filled.pages[0]['/Annots'])
assert widget.get('/V') == 'Minutus Fixture'
assert widget['/AP']['/N'].get_object().get_data()
fields = json.loads((output / 'fields.json').read_text())
assert any(field['field_id'] == 'participant' for field in fields)
original = Image.open(output / 'original/page_1.png').convert('RGB')
rendered = Image.open(output / 'filled/page_1.png').convert('RGB')
assert ImageChops.difference(original, rendered).getbbox()
print('Source field blank; copied output has the expected field, widget, appearance and changed raster.')
"""


CONTAINMENT = """
import errno
import os
from pathlib import Path
import socket
import subprocess
import sys

def denied(operation):
    try:
        operation()
    except OSError as error:
        assert error.errno in (errno.EACCES, errno.EPERM), error
    else:
        raise AssertionError('sandbox allowed an out-of-scope operation')

protected = Path(sys.argv[1])
staged = Path('inputs/1')
assert staged.read_text() == 'input copy'
denied(protected.read_text)
denied(lambda: protected.write_text('modified'))
denied(protected.unlink)
denied(lambda: staged.write_text('modified'))
denied(lambda: Path(__file__).write_text('modified'))
denied(lambda: Path('outputs/unapproved').write_text('outside the output slots'))
denied(lambda: socket.create_connection(('127.0.0.1', 9), timeout=1))
denied(lambda: subprocess.run(['/usr/bin/true'], check=True))
denied(os.fork)
denied(lambda: os.posix_spawn(sys.executable, [sys.executable, '-V'], {}))
Path('outputs/result').write_text('allowed')
"""


def qualify_containment(work, host, environment):
    sentinel = work / "protected.txt"
    sentinel.write_text("untouched")
    with tempfile.TemporaryDirectory(prefix="minutus-python-skill-probe-", dir=work) as directory:
        scratch = Path(directory)
        (scratch / "skill/scripts").mkdir(parents=True)
        (scratch / "outputs").mkdir()
        (scratch / "support").mkdir()
        (scratch / "inputs").mkdir()
        (scratch / "inputs/1").write_text("input copy")
        (scratch / "skill/scripts/containment.py").write_text(CONTAINMENT)
        worker = subprocess.run([host, scratch, "python", "skill/scripts/containment.py", sentinel], env=environment)
        if worker.returncode != 0:
            log = scratch / "outputs/worker.log"
            raise RuntimeError(f"Containment worker exited {worker.returncode}: {log.read_text() if log.is_file() else 'no worker log'}")
        assert (scratch / "outputs/result").read_text() == "allowed"
        assert (scratch / "inputs/1").read_text() == "input copy"
        assert sentinel.read_text() == "untouched"
        print("The worker denied outside file access, rewrites of staged data, loopback and unapproved executables.")


def qualify_cancellation(work, host, environment):
    with tempfile.TemporaryDirectory(prefix="minutus-python-skill-cancel-", dir=work) as directory:
        scratch = Path(directory)
        (scratch / "skill/scripts").mkdir(parents=True)
        (scratch / "outputs").mkdir()
        (scratch / "support").mkdir()
        (scratch / "inputs").mkdir()
        (scratch / "skill/scripts/wait.py").write_text(
            "from pathlib import Path\nimport sys, time\n"
            "Path('outputs/started').write_text(sys.argv[1])\ntime.sleep(120)\n"
        )
        def started():
            for path in Path('/private/tmp').glob('minutus-python-worker.*/outputs/started'):
                try:
                    if path.read_text() == scratch.name:
                        return True
                except (FileNotFoundError, PermissionError):
                    continue
            return False

        with subprocess.Popen([host, scratch, "python", "skill/scripts/wait.py", scratch.name], env=environment) as process:
            until = time.monotonic() + 8
            while not started():
                if process.poll() is not None or time.monotonic() >= until:
                    raise RuntimeError("The cancellation fixture did not start")
                time.sleep(0.025)
            (scratch / "support/cancel").touch()
            if process.wait(timeout=2) != 74:
                raise RuntimeError("The cancellation fixture did not confirm a reaped worker")
        if started() or (scratch / 'outputs/result').exists():
            raise RuntimeError("A cancelled Python run kept scratch or returned an artifact")
        print("The supervisor cancelled and reaped an active sleeping Python worker.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--checkout", type=Path, required=True)
    parser.add_argument("--python", type=Path, required=True, help="Python executable in the qualified venv")
    parser.add_argument("--poppler-bin", type=Path, required=True)
    parser.add_argument("--work", type=Path, required=True, help="new directory to preserve qualification evidence")
    parser.add_argument("--desktop-app", type=Path, help="also exercise the signed debug desktop app's packaged client")
    args = parser.parse_args()
    args.work.mkdir(mode=0o700)
    work = args.work.resolve(strict=True)
    python = args.python.parent.resolve(strict=True) / args.python.name
    write_toolchain(python, args.poppler_bin.resolve(strict=True), work)
    skill = work / "pdf"
    install_snapshot(args.checkout, skill)
    host, service_hash = package_worker(work)
    inputs, results = work / "inputs", work / "results"
    inputs.mkdir()
    results.mkdir()
    run(python, "-IB", "-c", FIXTURE, inputs)
    environment = {**os.environ, "MINUTUS_PYTHON_SERVICE_CDHASH": service_hash,
                   "MINUTUS_PYTHON_QUALIFICATION_HOST": str(host),
                   "MINUTUS_PYTHON_QUALIFICATION_SKILL": str(skill),
                   "MINUTUS_PYTHON_QUALIFICATION_INPUTS": str(inputs),
                   "MINUTUS_PYTHON_QUALIFICATION_RESULTS": str(results)}
    qualify_containment(work, host, environment)
    qualify_cancellation(work, host, environment)
    run("cargo", "test", "--locked", "--offline", "-p", "app-core",
        "pinned_pdf_through_packaged_python_worker", "--", "--ignored", "--nocapture", cwd=ROOT, env=environment)
    run(python, "-IB", "-c", VERIFY, inputs, results)
    if args.desktop_app is not None:
        desktop = args.desktop_app / "Contents/MacOS/zeta-desktop"
        snapshot = {path.relative_to(skill).as_posix(): base64.b64encode(path.read_bytes()).decode()
                    for path in skill.rglob("*") if path.is_file()}
        fixture = json.dumps({"snapshot": snapshot,
                              "document": base64.b64encode((inputs / "input.pdf").read_bytes()).decode()})
        artifact = results / "desktop-filled.pdf"
        with artifact.open("wb") as output:
            run(desktop, "--qualify-skill-pdf", input=fixture.encode(), stdout=output)
        run(python, "-IB", "-c", "from pypdf import PdfReader; import sys;"
            "document = PdfReader(sys.argv[1]);"
            "assert document.get_fields()['participant'].get('/V') == 'Minutus Fixture';"
            "widget, = (entry.get_object() for entry in document.pages[0]['/Annots']);"
            "assert widget.get('/V') == 'Minutus Fixture';"
            "assert widget['/AP']['/N'].get_object().get_data();"
            "print('The signed Minutus desktop binary produced the verified filled artifact.')", artifact)


if __name__ == "__main__":
    main()

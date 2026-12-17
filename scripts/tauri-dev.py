#!/usr/bin/env python3
"""Launch Tauri development with checkout-local runtime configuration."""

from pathlib import Path
import shutil
import subprocess
import sys

from x402_debug_env import environment


REPOSITORY = Path(__file__).resolve().parent.parent
QWEN4_WORKER = REPOSITORY / "src-tauri/binaries/minutus-qwen4-worker-aarch64-apple-darwin"


def configure_qwen4(env: dict[str, str]) -> None:
    path_key = "ZETA_DEV_QW4_WORKER"
    digest_key = "ZETA_DEV_QW4_WORKER_SHA256"
    if path_key in env or digest_key in env or not QWEN4_WORKER.is_file():
        return
    try:
        pin = QWEN4_WORKER.with_suffix(".sha256").read_text(encoding="ascii")
    except FileNotFoundError:
        return
    except (OSError, UnicodeError):
        print("Ignoring the staged Qwen4 worker because its checksum file is unreadable.", file=sys.stderr)
        return
    digest, _, name = pin.strip().partition("  ")
    if name != QWEN4_WORKER.name or len(digest) != 64 or any(
        digit not in "0123456789abcdef" for digit in digest
    ):
        print("Ignoring the staged Qwen4 worker because its checksum file is invalid.", file=sys.stderr)
        return
    env.update({path_key: str(QWEN4_WORKER), digest_key: digest})


def main() -> int:
    pnpm = shutil.which("pnpm")
    if pnpm is None:
        print("pnpm is unavailable on PATH.", file=sys.stderr)
        return 1
    try:
        env = environment(REPOSITORY)
        configure_qwen4(env)
        subprocess.run(
            [
                pnpm, "tauri", "dev", "--config", "src-tauri/tauri.dev.conf.json",
                "--runner", str(REPOSITORY / "scripts/cargo-dev"),
                *sys.argv[1:],
            ],
            cwd=REPOSITORY,
            env=env,
            check=True,
        )
    except (OSError, UnicodeError, ValueError) as error:
        print(f"Tauri development stopped: {error}", file=sys.stderr)
        return 1
    except subprocess.CalledProcessError as error:
        return error.returncode
    return 0


if __name__ == "__main__":
    sys.exit(main())

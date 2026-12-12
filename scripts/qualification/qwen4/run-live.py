#!/usr/bin/env python3
"""Verify the pinned bundle and measure the isolated QW4-001 live worker."""

import argparse
import asyncio
from hashlib import file_digest
import json
from pathlib import Path
import re
import stat
import subprocess
import time


ARTIFACTS = (
    (10948032, "3541f3a49fa532033534566924d059f408365636fb0bb7e43743e3a1868e972c"),
    (27989660224, "5adee87dac6970b651dae0221d822f8ffbe99f3dbd49b9f654c750ae091a0634"),
    (4897230240, "70d8ede707bb6c36bdd91c3d728b76378e61a991177cdcc7b65bee70dde5f5e7"),
    (614194208, "a9a7a9f782a7865bf7df063814d0c7914d4c726979c397f9bcad7bd8a79cc491"),
)
READY_DEADLINE = 360
READ_IDLE_DEADLINE = 120
TERM_GRACE = 2
REAP_DEADLINE = 3
CANCEL_DEADLINE = 0.1
FRAME_LIMIT = 256 * 1024


def identity(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode):
        raise ValueError(f"expected regular file at {path}")
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_nlink


def verify_bundle(paths):
    verified = {}
    for path, (size, digest) in zip(paths, ARTIFACTS, strict=True):
        before = identity(path)
        canonical = path.resolve(strict=True)
        if before[2] != size:
            raise ValueError(f"pinned size mismatch for {path}")
        with canonical.open("rb") as reader:
            observed = file_digest(reader, "sha256").hexdigest()
        if observed != digest or identity(canonical) != before:
            raise ValueError(f"pinned digest or identity mismatch for {path}")
        if canonical in verified:
            raise ValueError("duplicate member in live bundle")
        verified[canonical] = before
        print(f"verified {canonical.name} {size} bytes {observed}", flush=True)
    return verified


def host_sample():
    return {name: subprocess.check_output(cmd, text=True) for name, cmd in (
        ("memory_pressure", ["/usr/bin/memory_pressure", "-Q"]),
        ("vm_stat", ["/usr/bin/vm_stat"]),
    )}


class Worker:
    def __init__(self, binary, members, directory, n_ctx):
        self.directory = directory
        self.command = [binary, str(n_ctx), members[3], *members[:3]]
        self.silent_entered = asyncio.Event()
        self.process = None

    async def read_stderr(self):
        with (self.directory / "native.log").open("wb") as log:
            while line := await self.process.stderr.readline():
                log.write(line)
                log.flush()
                if line.strip() == b"QW4_SILENT_PREFILL_ENTERED":
                    self.silent_entered.set()

    async def read(self, seconds=READ_IDLE_DEADLINE):
        line = await asyncio.wait_for(self.process.stdout.readline(), seconds)
        if not line or len(line) > FRAME_LIMIT:
            raise RuntimeError(f"invalid or empty native frame; see {self.directory}")
        self.events.write(line)
        self.events.flush()
        return json.loads(line)

    async def __aenter__(self):
        self.directory.mkdir()
        self.events = (self.directory / "events.jsonl").open("wb")
        self.process = await asyncio.create_subprocess_exec(
            *self.command, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE, limit=FRAME_LIMIT,
        )
        self.logs = asyncio.create_task(self.read_stderr())
        return self

    async def __aexit__(self, _type, _value, _traceback):
        if self.process.returncode is None:
            self.process.kill()
            await self.process.wait()
        await self.logs
        self.events.close()

    async def send(self, request):
        self.process.stdin.write(request.encode() + b"\n")
        await self.process.stdin.drain()

    async def request(self, name):
        started = time.monotonic()
        await self.send(name)
        admission = await self.read()
        prefill = await self.read()
        if admission["type"] != "admitted" or prefill["type"] != "prefill":
            raise RuntimeError("admission or prefill did not precede native decode")
        channels = {"reasoning": bytearray(), "content": bytearray()}
        first_visible_ms = None
        sampled = 0
        while True:
            frame = await self.read()
            if frame["request"] != name:
                raise RuntimeError("worker emitted a frame for another request")
            if frame["type"] == "terminal":
                break
            if frame["type"] != "token":
                raise RuntimeError("unexpected native stream frame")
            sample = bytes.fromhex(frame["hex"])
            channels[frame["channel"]].extend(sample)
            sampled += 1
            if frame["channel"] == "content" and sample.strip() and first_visible_ms is None:
                first_visible_ms = 1000 * (time.monotonic() - started)
        if frame["finish"] not in ("stop", "length") or frame["tokens"] < sampled:
            raise RuntimeError("native worker reported contradictory completion")
        result = {
            "text": channels["content"].decode("utf-8"),
            "reasoning": channels["reasoning"].decode("utf-8"),
            "admitted": admission["tokens"],
            "image_tokens": sum(chunk["tokens"] for chunk in admission["chunks"] if chunk["kind"] == "image"),
            "image_positions": sum(chunk["positions"] for chunk in admission["chunks"] if chunk["kind"] == "image"),
            "first_visible_ms": first_visible_ms,
            "prefill_ms": prefill["ms"],
            "decoded": frame["tokens"],
            "decode_ms": frame["decode_ms"],
            "finish": frame["finish"],
            "start_resources": admission["resource"],
            "prefill_resources": prefill["resource"],
            "terminal_resources": frame["resource"],
        }
        print(name, json.dumps(result, ensure_ascii=False), flush=True)
        return result

    async def close(self):
        self.process.stdin.close()
        if await asyncio.wait_for(self.process.wait(), READY_DEADLINE) != 0:
            raise RuntimeError(f"native worker failed; see {self.directory}")
        if await self.process.stdout.read():
            raise RuntimeError("late stdout after the last terminal")

    async def cancel_silent(self):
        pending = asyncio.create_task(self.process.stdout.readline())
        try:
            await self.send("silent")
            await asyncio.wait_for(self.silent_entered.wait(), READ_IDLE_DEADLINE)
            if pending.done():
                raise RuntimeError("silent worker emitted a frame before cancellation")
            started = time.monotonic()
            pending.cancel()
            try:
                await pending
            except asyncio.CancelledError:
                pass
            observed = time.monotonic() - started
            self.process.terminate()
            escalated = False
            try:
                await asyncio.wait_for(self.process.wait(), TERM_GRACE)
            except asyncio.TimeoutError:
                escalated = True
                self.process.kill()
                await asyncio.wait_for(self.process.wait(), REAP_DEADLINE - TERM_GRACE)
            reaped = time.monotonic() - started
            if await self.process.stdout.read():
                raise RuntimeError("late native frame after cancellation")
            result = {
                "cancel_to_reader_ms": observed * 1000,
                "cancel_to_reap_ms": reaped * 1000,
                "escalated": escalated,
                "exit": self.process.returncode,
            }
            print("silent", json.dumps(result), flush=True)
            if observed > CANCEL_DEADLINE or reaped > REAP_DEADLINE or self.process.returncode not in (-15, -9):
                raise RuntimeError("silent cancellation missed its acceptance deadline")
            return result
        finally:
            if not pending.done():
                pending.cancel()


async def qualify(args):
    paths = args.members
    if args.reopened:
        paths = [Path(item) for item in json.loads(args.reopened.read_text())]
        if paths != [path.resolve(strict=True) for path in args.members]:
            raise ValueError("reopened member order or identity differs from the requested bundle")
    members = verify_bundle(paths)
    args.evidence.mkdir(parents=True, exist_ok=False)
    results = {"host_before": host_sample(), "context": args.context, "reopened": bool(args.reopened)}
    async with Worker(args.binary, list(members), args.evidence / "first", args.context) as worker:
        results["first_ready"] = await worker.read(READY_DEADLINE)
        print("first_ready", json.dumps(results["first_ready"]), flush=True)
        for request in ("text", "red", "blue", "reasoning"):
            results[request] = await worker.request(request)
        await worker.close()

    async with Worker(args.binary, list(members), args.evidence / "warm", args.context) as worker:
        results["warm_ready"] = await worker.read(READY_DEADLINE)
        print("warm_ready", json.dumps(results["warm_ready"]), flush=True)
        results["warm_text"] = await worker.request("text")
        results["silent_cancel"] = await worker.cancel_silent()

    results["host_after"] = host_sample()
    results["files_stable"] = all(identity(path) == before for path, before in members.items())
    (args.evidence / "summary.json").write_text(json.dumps(results, indent=2) + "\n")
    for stage in ("first", "warm"):
        log = (args.evidence / stage / "native.log").read_text()
        if "per_layer_token_embd.weight" not in log or "lazy read enabled" not in log or "MTL0" not in log:
            raise RuntimeError(f"missing Metal or lazy PLE evidence in {stage} native log")
    for name in ("red", "blue"):
        if not re.fullmatch(rf"\s*{name}\s*[.!]?\s*", results[name]["text"], re.IGNORECASE):
            raise RuntimeError(f"vision fixture did not identify {name}")
        if results[name]["image_tokens"] == 0:
            raise RuntimeError(f"vision fixture did not contain a native image chunk for {name}")
    if not results["files_stable"]:
        raise RuntimeError("live qualification changed a verified model member")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("evidence", type=Path)
    parser.add_argument("members", type=Path, nargs=4, metavar="SHARD_OR_PROJECTOR")
    parser.add_argument("--context", type=int, default=32768)
    parser.add_argument("--reopened", type=Path, help="ordered paths from the separate bookmark resolver")
    args = parser.parse_args()
    asyncio.run(qualify(args))


if __name__ == "__main__":
    main()

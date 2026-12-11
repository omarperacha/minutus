#!/usr/bin/env python3
"""Run QW4-001 against the existing reference IDs and synthetic split weights."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import stat
import struct
import subprocess


HERE = Path(__file__).resolve().parent
HEADER_SHA256 = "3541f3a49fa532033534566924d059f408365636fb0bb7e43743e3a1868e972c"


def regular_path(path):
    if not stat.S_ISREG(path.lstat().st_mode):
        raise ValueError(f"expected a regular file, got {path}")
    return path.resolve(strict=True)


def snapshot(paths):
    result = {}
    for path in paths:
        info = path.stat()
        with path.open("rb") as reader:
            digest = hashlib.file_digest(reader, "sha256").hexdigest()
        result[path] = (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_nlink, digest)
    return result


class Suite:
    def __init__(self, binary, auditor, work):
        self.binary = binary
        self.auditor = auditor
        self.logs = work / "logs"
        self.logs.mkdir()
        self.requests = HERE / "requests.json"
        self.reference = json.loads((HERE / "reference-ids.json").read_text())

    def run(self, label, args, *, audited=False, code=0):
        # Minimal environment, with the observer restricted to this process.
        env = {"PATH": "/usr/bin:/bin"}
        if audited:
            env["DYLD_INSERT_LIBRARIES"] = str(self.auditor)
        output = self.logs / f"{label}.json"
        log = self.logs / f"{label}.log"
        with output.open("wb") as stdout, log.open("wb") as stderr:
            result = subprocess.run([self.binary, *args], env=env, stdout=stdout, stderr=stderr,
                                    timeout=45, check=False)
        if result.returncode != code:
            raise RuntimeError(f"{label}: exit {result.returncode}, expected {code}; see {log}")
        attempts = []
        for line in log.read_text().splitlines():
            if line.startswith("QW4_OPEN\t"):
                _, mode, path = line.split("\t", 2)
                assert mode == "rb", (label, mode, path)
                attempts.append(Path(path))
        return output, attempts

    def validate_ids(self, output, *, prefill=False):
        actual = json.loads(output.read_text())
        assert actual.keys() == self.reference.keys(), output
        for name, expected in self.reference.items():
            row = actual[name]
            assert row["ids"] == expected, (output, name, "token IDs differ")
            assert row["admitted"] == len(expected), (output, name, "admission count differs")
            if prefill:
                assert row["prefill_ids"] == expected, (output, name, "prefill IDs differ")

    def load(self, label, paths, *, expected_opens=None, legacy=False, failure=None):
        code = 1 if failure else 0
        output, attempts = self.run(
            label, ["legacy" if legacy else "strict", self.requests, *paths],
            audited=True, code=code,
        )
        if expected_opens is None:
            expected_opens = paths
        unique = list(dict.fromkeys(attempts))
        if legacy:
            assert set(unique) == set(expected_opens), (label, attempts, expected_opens)
        else:
            assert unique == expected_opens, (label, attempts, expected_opens)
        if failure:
            assert failure in (self.logs / f"{label}.log").read_text(), (label, failure)
        else:
            self.validate_ids(output, prefill=True)
        print(f"{label}: exit {code}; observed {len(attempts)} read opens of {len(set(attempts))} paths")


def make_split(suite, header, root, names):
    paths = [root / name for name in names]
    for path in paths:
        path.parent.mkdir(parents=True, exist_ok=True)
    suite.run(f"create-{root.name}", ["make", header, *paths])
    return [regular_path(path) for path in paths]


def run_suite(binary, auditor, original, work):
    header = regular_path(original)
    original_stamp = snapshot([header])
    assert original_stamp[header][-1] == HEADER_SHA256, "first shard SHA-256 mismatch"
    work.mkdir(exist_ok=False, parents=True)
    suite = Suite(regular_path(binary), regular_path(auditor), work)

    encoded, _ = suite.run("published-vocabulary", ["encode", header, suite.requests])
    suite.validate_ids(encoded)
    print("published vocabulary: all five complete ID vectors matched")

    adapted, _ = suite.run("adapter-vocabulary", ["encode", header, HERE / "adapter-requests.json"])
    actual = json.loads(adapted.read_text())
    reference = json.loads((HERE / "adapter-reference-ids.json").read_text())
    assert actual.keys() == reference.keys()
    for name, expected in reference.items():
        row = actual[name]
        assert row["ids"] == expected["ids"], (name, "adapter token IDs differ")
        assert row["admitted"] == len(expected["ids"]), (name, "adapter count differs")
        assert row["image_order"] == expected["image_order"], (name, "image order differs")
    print("adapter corpus: all three complete ID vectors and image orders matched")

    colocated = make_split(suite, header, work / "colocated", [
        f"model-{i:05}-of-00003.gguf" for i in range(1, 4)
    ])
    mixed = make_split(suite, header, work / "mixed", [
        "import-a/model-00001-of-00003.gguf", "managed/by-digest.gguf", "import-b/custom-name.gguf",
    ])
    renamed = make_split(suite, header, work / "renamed", [
        "import-a/metadata.gguf", "import-b/blocks.gguf", "import-c/norm.gguf",
    ])

    decoy = mixed[0].with_name("model-00002-of-00003.gguf")
    decoy.write_text("unregistered sibling fixture\n")
    wrong_count = mixed[2].with_name("wrong-count.gguf")
    count_key = b"split.count" + struct.pack("<I", 2)  # GGUF uint16
    third_bytes = mixed[2].read_bytes()
    assert third_bytes.count(count_key + struct.pack("<H", 3)) == 1
    wrong_count.write_bytes(third_bytes.replace(count_key + struct.pack("<H", 3),
                                               count_key + struct.pack("<H", 2)))
    indirect = mixed[0].with_name("indirect.gguf")
    indirect.symlink_to(mixed[0])
    try:
        regular_path(indirect)
    except ValueError:
        print("final symlink rejected before canonicalisation")
    else:
        raise AssertionError("final symlink accepted")

    files = colocated + mixed + renamed + [decoy, wrong_count]
    original_layout = snapshot(files)
    # The control run must see the decoy. This also tests that tracing can see
    # an upstream-opened sibling whose path was absent from the arguments.
    suite.load("legacy-canonical-decoy", mixed, expected_opens=[*mixed, decoy], legacy=True,
               failure="invalid magic characters")
    suite.load("strict-colocated", colocated)
    suite.load("strict-renamed", renamed)
    suite.load("strict-mixed-canonical-with-decoy", mixed)
    suite.load("strict-published-header-with-synthetic-companions", [header, *mixed[1:]],
               failure="882 tensors expected but 11 found")
    suite.load("strict-omitted-member", mixed[:2], expected_opens=[mixed[0]],
               failure="invalid strict split count: got 2, expected 3")
    suite.load("strict-extra-member", [*mixed, decoy], expected_opens=[mixed[0]],
               failure="invalid strict split count: got 4, expected 3")
    suite.load("strict-wrong-order", [mixed[0], mixed[2], mixed[1]],
               expected_opens=[mixed[0], mixed[2]], failure="invalid split file idx: 2")
    suite.load("strict-duplicate-member", [mixed[0], mixed[1], mixed[1]],
               expected_opens=[mixed[0], mixed[1]], failure="invalid split file idx: 1")
    missing = mixed[2].with_name("missing.gguf")
    suite.load("strict-missing-member", [mixed[0], mixed[1], missing], failure="failed to open GGUF file")
    suite.load("strict-wrong-declared-count", [mixed[0], mixed[1], wrong_count],
               failure="invalid declared split count")

    assert snapshot(files) == original_layout, "fixture identity or bytes changed"
    assert snapshot([header]) == original_stamp, "published first shard changed"
    assert set(work.glob("**/*.gguf")) == set(files) | {indirect}
    print("all admitted and prefilled IDs matched; source file identity and contents stable")


def main():
    if not __debug__:
        raise RuntimeError("the qualification runner requires Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("auditor", type=Path)
    parser.add_argument("first_shard", type=Path)
    parser.add_argument("new_work_directory", type=Path)
    args = parser.parse_args()
    run_suite(args.binary, args.auditor, args.first_shard, args.new_work_directory.resolve())


if __name__ == "__main__":
    main()

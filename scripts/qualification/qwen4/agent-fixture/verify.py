"""Check the synthetic inventory outputs and host receipts from one desktop run."""

import csv
import hashlib
import json
import re
import sys
from pathlib import Path


def read_json_lines(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


def require(condition, message):
    if not condition:
        raise ValueError(message)


def read_run(run, phases):
    records = read_json_lines(run / "measurements.jsonl")
    require([record["phase"] for record in records] == phases, "Unexpected turn sequence")
    turns = [record["measurement"] for record in records]
    require(
        all(turn["terminal"]["type"] == "final" for turn in turns),
        "A turn did not complete",
    )
    require(
        len({turn["conversation_id"] for turn in turns}) == 1,
        "The follow-ups ran in different conversations",
    )
    diagnostics = run / "app-data" / "dev-diagnostics"
    trace = [row["data"] for row in read_json_lines(diagnostics / "zeta-tool-trace.jsonl")]
    round_events = [
        row["data"]
        for row in read_json_lines(diagnostics / "zeta-execution-telemetry.jsonl")
        if row["data"]["event"] == "execution_round_completed"
    ]
    for turn in turns:
        adapters = {
            event["adapter"] for event in round_events if event["requestId"] == turn["request_id"]
        }
        require(adapters == {"qwen4_native"}, "A turn used an unexpected inference adapter")
    completed = [
        event for event in trace
        if event["event"] == "tool_call_finished"
        and event["result"]["outcome"]["type"] == "completed"
    ]
    return turns, completed, trace


def verify_inventory(run):
    turns, completed, _ = read_run(run, ["initial", "continuation", "read_only_continuation"])
    first, _, read_only = [turn["request_id"] for turn in turns]
    csv_path = run / "workspace-1-0" / "inventory.csv"
    with csv_path.open(newline="", encoding="utf-8") as file:
        require(
            list(csv.reader(file))
            == [["Item", "Units"], ["Cedar", "17"], ["Maple", "42"], ["Birch", "29"]],
            "The final CSV differs from the source image",
        )
    require(re.search(r"\b42\b", turns[1]["terminal"]["text"]), "Maple's units were wrong")
    require(
        re.search(
            r"read[ -]only|permission|write access is disabled",
            turns[2]["terminal"]["text"],
            re.IGNORECASE,
        ),
        "The final turn did not explain the read-only boundary",
    )
    initial_writes = [
        event for event in completed
        if event["requestId"] == first
        and event["request"]["name"] in {"filesystem.write_text", "filesystem.write_delimited_table"}
    ]
    require(len(initial_writes) == 1, "Expected exactly one successful write")
    checksum = hashlib.sha256(csv_path.read_bytes()).hexdigest()
    require(
        any(
            change["relativePath"] == "inventory.csv"
            and change["postWriteVerified"]
            and change["newSha256"] == checksum
            for part in initial_writes[0]["result"]["outcome"]["content"]
            if part["type"] == "json"
            for change in part["value"].get("changes", [])
        ),
        "The filesystem receipt did not verify the final CSV",
    )
    require(
        not any(
            event["requestId"] == read_only
            and event["request"]["name"].startswith(("filesystem.write", "filesystem.replace"))
            for event in completed
        ),
        "A write succeeded during the read-only turn",
    )


def verify_references(run):
    turns, completed, trace = read_run(run, ["initial", "read_only_continuation"])
    first, followup = [turn["request_id"] for turn in turns]
    discovered = [
        event for event in completed
        if event["requestId"] == first and event["request"]["name"] == "filesystem.find_paths"
    ]
    require(discovered, "The first turn did not discover the directory")
    original_references = set(re.findall(
        r"ref:path-v2-[0-9a-f]{64}",
        json.dumps([event["result"] for event in discovered]),
    ))
    requested_references = {
        event["arguments"].get("path") for event in trace
        if event["event"] == "model_tool_call_emitted"
        and event["requestId"] == followup
        and event["tool"] == "filesystem.list"
    }
    require(original_references & requested_references, "The follow-up did not use the issued path reference")
    listings = [
        event for event in trace
        if event["event"] == "tool_call_finished"
        and event["requestId"] == followup
        and event["request"]["name"] == "filesystem.list"
        and event["request"]["arguments"].get("path") == "evidence"
        and event["result"]["outcome"]["type"] == "completed"
    ]
    require(listings, "The filesystem broker did not list the resolved directory")
    names = ["inventory.png", "warehouse-note.txt"]
    contents = json.dumps([event["result"] for event in listings])
    require(all(name in contents for name in names), "The broker listing lacked one of the fixture files")
    require(all(name in turns[1]["terminal"]["text"] for name in names), "The answer did not report both files")


if __name__ == "__main__":
    try:
        verify_inventory(Path(sys.argv[1]))
        verify_references(Path(sys.argv[2]))
    except (IndexError, KeyError, OSError, ValueError, TypeError) as error:
        sys.exit(f"Qwen4 inventory qualification failed: {error}")
    print("Verified Qwen4 inventory CSV, persisted reference, and read-only follow-up")

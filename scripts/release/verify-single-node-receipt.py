#!/usr/bin/env python3
"""Check a single-node acceptance receipt before a single-node promotion.

The receipt must hold the schema, the run id, the attempt, the candidate
commit, an immutable image digest and gates G1 to G3 that all pass. The
script refuses (non-zero exit, message names the cause) a receipt with a
wrong commit or digest, a failed or missing gate, or a null or zero
measurement. With --candidate-manifest it also compares the image digest
with the candidate manifest.

This script reads files only. It never reads credentials and never uses the
network.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

SCHEMA = "sift.single-node-receipt/v1"
COMMIT_RE = r"[0-9a-f]{40}"
DIGEST_RE = r"sha256:[0-9a-f]{64}"
GATES = ("G1", "G2", "G3")
MAX_BYTES = 32768
RECEIPT_KEYS = {"schema", "run_id", "attempt", "commit", "image_digest", "gates"}
GATE_KEYS = {"gate", "phase", "result", "selected", "accepted", "proves", "does_not_prove"}


def fail(message: str) -> None:
    raise SystemExit(f"single-node receipt refused: {message}")


def check_gate(gate: str, record: object) -> None:
    if not isinstance(record, dict) or set(record.keys()) != GATE_KEYS:
        fail(f"{gate}: gate record keys are not exact")
    if record["gate"] != gate:
        fail(f"{gate}: record is not the evidence of {gate}")
    if record["result"] != "pass":
        fail(f"{gate}: result is not pass")
    selected = record["selected"]
    accepted = record["accepted"]
    for field, value in (("selected", selected), ("accepted", accepted)):
        if type(value) is not int or value <= 0:
            fail(f"{gate}: {field} must be a positive integer")
    if accepted != selected:
        fail(f"{gate}: accepted {accepted} differs from selected {selected}")
    for field in ("proves", "does_not_prove"):
        text = record[field]
        if not isinstance(text, str) or not text.strip():
            fail(f"{gate}: {field} must be a non-empty text")


def verify_receipt(receipt: object, commit: str, root_digest: str | None) -> None:
    if not isinstance(receipt, dict) or set(receipt.keys()) != RECEIPT_KEYS:
        fail("receipt keys are not exact")
    if receipt["schema"] != SCHEMA:
        fail(f"schema must be {SCHEMA}")
    run_id = receipt["run_id"]
    if not isinstance(run_id, str) or not re.fullmatch(r"[1-9][0-9]*", run_id):
        fail("run_id must be a positive integer")
    attempt = receipt["attempt"]
    if not isinstance(attempt, str) or not re.fullmatch(r"[1-9][0-9]*", attempt):
        fail("attempt must be a positive integer")
    receipt_commit = receipt["commit"]
    if not isinstance(receipt_commit, str) or not re.fullmatch(COMMIT_RE, receipt_commit):
        fail("commit must be 40 lowercase hex characters")
    if receipt_commit != commit:
        fail(f"commit {receipt_commit} differs from the candidate commit {commit}")
    digest = receipt["image_digest"]
    if not isinstance(digest, str) or not re.fullmatch(DIGEST_RE, digest):
        fail("image digest must be sha256 with 64 lowercase hex characters")
    if root_digest is not None and digest != root_digest:
        fail(f"image digest differs from the candidate manifest: {digest} != {root_digest}")
    gates = receipt["gates"]
    if not isinstance(gates, dict) or set(gates.keys()) != set(GATES):
        fail("gates must be exactly G1, G2 and G3")
    for gate in GATES:
        check_gate(gate, gates[gate])


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--receipt", type=Path, required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--candidate-manifest", type=Path)
    args = parser.parse_args()

    if not re.fullmatch(COMMIT_RE, args.commit):
        fail("commit must be 40 lowercase hex characters")
    if args.receipt.is_symlink() or not args.receipt.is_file():
        fail("receipt must be a regular file")
    size = args.receipt.stat().st_size
    if size == 0 or size > MAX_BYTES:
        fail("receipt size is invalid")
    try:
        receipt = json.loads(args.receipt.read_text())
    except (OSError, ValueError):
        fail("receipt is not valid JSON")

    root_digest = None
    if args.candidate_manifest is not None:
        if args.candidate_manifest.is_symlink() or not args.candidate_manifest.is_file():
            fail("candidate manifest is not readable")
        try:
            manifest = json.loads(args.candidate_manifest.read_text())
            root_digest = manifest["image"]["root_digest"]
        except (OSError, ValueError, KeyError, TypeError):
            fail("candidate manifest is not readable")

    verify_receipt(receipt, args.commit, root_digest)
    sys.stdout.write(f"single-node receipt verified: {args.receipt}\n")


if __name__ == "__main__":
    main()

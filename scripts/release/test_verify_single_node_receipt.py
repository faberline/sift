#!/usr/bin/env python3
"""Unit tests for scripts/release/verify-single-node-receipt.py."""

from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("verify-single-node-receipt.py")
_spec = importlib.util.spec_from_file_location("verify_single_node_receipt", SCRIPT)
verify = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(verify)

MAKER = Path(__file__).with_name("make-single-node-receipt.py")
_maker_spec = importlib.util.spec_from_file_location("make_single_node_receipt", MAKER)
maker = importlib.util.module_from_spec(_maker_spec)
_maker_spec.loader.exec_module(maker)

COMMIT = "a" * 40
DIGEST = "sha256:" + "b" * 64
GATE_PHASES = {
    "G1": "install_one_namespace",
    "G2": "retention",
    "G3": "deleted_pod_logs",
}


def gate_record(gate: str) -> dict:
    return {
        "gate": gate,
        "phase": GATE_PHASES[gate],
        "result": "pass",
        "selected": 5,
        "accepted": 5,
        "proves": "x",
        "does_not_prove": "y",
    }


def valid_receipt() -> dict:
    return {
        "schema": "sift.single-node-receipt/v1",
        "run_id": "123",
        "attempt": "1",
        "commit": COMMIT,
        "image_digest": DIGEST,
        "gates": {gate: gate_record(gate) for gate in ("G1", "G2", "G3")},
    }


class VerifySingleNodeReceiptTest(unittest.TestCase):
    def assert_refused(self, receipt: dict, text: str, commit: str = COMMIT, digest: str | None = DIGEST) -> None:
        with self.assertRaises(SystemExit) as caught:
            verify.verify_receipt(receipt, commit, digest)
        message = str(caught.exception)
        self.assertTrue(message.startswith("single-node receipt refused: "), message)
        self.assertIn(text, message)

    def test_valid_receipt_passes(self) -> None:
        self.assertIsNone(verify.verify_receipt(valid_receipt(), COMMIT, DIGEST))

    def test_wrong_commit_is_refused(self) -> None:
        receipt = valid_receipt()
        receipt["commit"] = "c" * 40
        self.assert_refused(receipt, "commit")

    def test_wrong_image_digest_is_refused(self) -> None:
        receipt = valid_receipt()
        receipt["image_digest"] = "sha256:" + "c" * 64
        self.assert_refused(receipt, "image digest differs from the candidate")

    def test_digest_is_not_compared_without_a_manifest(self) -> None:
        receipt = valid_receipt()
        receipt["image_digest"] = "sha256:" + "c" * 64
        self.assertIsNone(verify.verify_receipt(receipt, COMMIT, None))

    def test_missing_gate_is_refused(self) -> None:
        receipt = valid_receipt()
        del receipt["gates"]["G2"]
        self.assert_refused(receipt, "gates must be exactly G1, G2 and G3")

    def test_failed_gate_is_refused(self) -> None:
        receipt = valid_receipt()
        receipt["gates"]["G3"]["result"] = "fail"
        self.assert_refused(receipt, "G3")

    def test_zero_measurement_is_refused(self) -> None:
        receipt = valid_receipt()
        receipt["gates"]["G1"]["selected"] = 0
        receipt["gates"]["G1"]["accepted"] = 0
        self.assert_refused(receipt, "G1")

    def test_null_measurement_is_refused(self) -> None:
        receipt = valid_receipt()
        receipt["gates"]["G2"]["accepted"] = None
        self.assert_refused(receipt, "G2")

    def test_bool_measurement_is_refused(self) -> None:
        receipt = valid_receipt()
        receipt["gates"]["G1"]["selected"] = True
        receipt["gates"]["G1"]["accepted"] = True
        self.assert_refused(receipt, "G1")

    def test_accepted_differs_from_selected_is_refused(self) -> None:
        receipt = valid_receipt()
        receipt["gates"]["G3"]["accepted"] = 4
        self.assert_refused(receipt, "G3")

    def test_extra_key_is_refused(self) -> None:
        receipt = valid_receipt()
        receipt["extra"] = 1
        self.assert_refused(receipt, "receipt keys are not exact")

    def test_wrong_schema_is_refused(self) -> None:
        receipt = valid_receipt()
        receipt["schema"] = "sift.single-node-receipt/v2"
        self.assert_refused(receipt, "schema")

    def test_bad_run_id_is_refused(self) -> None:
        receipt = valid_receipt()
        receipt["run_id"] = "0"
        self.assert_refused(receipt, "run_id must be a positive integer")

    def test_cli_accepts_a_good_receipt_and_refuses_a_bad_one(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            receipt_path = directory / "receipt.json"
            manifest_path = directory / "manifest.json"
            receipt_path.write_text(json.dumps(valid_receipt()))
            manifest_path.write_text(json.dumps({"image": {"root_digest": DIGEST}}))

            def run(*args: str) -> subprocess.CompletedProcess:
                return subprocess.run(
                    [sys.executable, "-B", str(SCRIPT), *args],
                    capture_output=True,
                    text=True,
                )

            good = run("--receipt", str(receipt_path), "--candidate-manifest", str(manifest_path), "--commit", COMMIT)
            self.assertEqual(good.returncode, 0, good.stderr)
            self.assertIn("single-node receipt verified", good.stdout)

            manifest_path.write_text(json.dumps({"image": {"root_digest": "sha256:" + "c" * 64}}))
            digest_bad = run("--receipt", str(receipt_path), "--candidate-manifest", str(manifest_path), "--commit", COMMIT)
            self.assertNotEqual(digest_bad.returncode, 0)
            self.assertIn("image digest differs", digest_bad.stderr)

            commit_bad = run("--receipt", str(receipt_path), "--commit", "c" * 40)
            self.assertNotEqual(commit_bad.returncode, 0)
            self.assertIn("commit", commit_bad.stderr)

    def test_receipt_of_the_maker_is_accepted(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            (directory / "setup.json").write_text(
                json.dumps({"phase": "setup", "image": "ghcr.io/faberline/sift@" + DIGEST})
            )
            names = {
                "G1": "install_one_namespace.json",
                "G2": "retention.json",
                "G3": "deleted_pod_logs.json",
            }
            for gate, name in names.items():
                (directory / name).write_text(json.dumps(gate_record(gate)))
            made = maker.make_receipt(directory, "123", "1", COMMIT, COMMIT)
        self.assertIsNone(verify.verify_receipt(made, COMMIT, DIGEST))


if __name__ == "__main__":
    unittest.main()

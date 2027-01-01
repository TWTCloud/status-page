#!/usr/bin/env python3
"""Check the platform contract of the Test channel with OCI index descriptors."""

import json
from pathlib import Path
import subprocess
import unittest

CHANNELS = Path(__file__).with_name("image-channels.sh").resolve()


def manifest(os, architecture, digest):
    return {"platform": {"os": os, "architecture": architecture}, "digest": digest}


AMD64 = manifest("linux", "amd64", "sha256:" + "a" * 64)
ARM64 = manifest("linux", "arm64", "sha256:" + "b" * 64)
ATTESTATION = manifest("unknown", "unknown", "sha256:" + "c" * 64)


class TestPlatforms(unittest.TestCase):
    def verify(self, *manifests):
        return subprocess.run(
            ["bash", "-c", 'source "$1"; verify_test_platforms "$(cat)"', "bash", str(CHANNELS)],
            input=json.dumps({"manifests": manifests}),
            capture_output=True,
            text=True,
            check=False,
        )

    def test_accepts_both_runtime_platforms_with_an_attestation(self):
        result = self.verify(AMD64, ATTESTATION, ARM64)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_requires_one_manifest_per_runtime_platform(self):
        for manifests in ((AMD64, ATTESTATION), (AMD64, ARM64, ARM64)):
            with self.subTest(manifests=manifests):
                result = self.verify(*manifests)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Expected one linux/arm64 manifest", result.stderr)

    def test_requires_a_valid_digest_for_each_runtime_manifest(self):
        result = self.verify(manifest("linux", "amd64", "pending"), ARM64)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Invalid linux/amd64 manifest digest", result.stderr)


if __name__ == "__main__":
    unittest.main()

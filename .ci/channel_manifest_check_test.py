#!/usr/bin/env python3
"""Offline tests for channel_manifest_check.py: a fixture channel pointing
at a local file, with a matching and a mismatching digest. No network."""

import hashlib
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / ".ci" / "channel_manifest_check.py"
REVISION = "a" * 40


def fake_ccid(reply="true"):
    return (
        "#!/bin/sh\n"
        'case "$1" in\n'
        f'  source-revision) printf "%s\\n" "{REVISION}" ;;\n'
        f'  render) [ "$6" = "--check" ] && {reply} ;;\n'
        "  *) exit 2 ;;\n"
        "esac\n"
    )


class ChannelManifestCheckTests(unittest.TestCase):
    def world(self, directory, *, render_reply="true"):
        root = Path(directory)
        repo = root / "repo"
        (repo / ".ci").mkdir(parents=True)
        (repo / ".ci" / "ccid.toml").write_text("[checks.x]\n")
        binary = root / "ccid"
        binary.write_text(fake_ccid(render_reply))
        binary.chmod(binary.stat().st_mode | stat.S_IXUSR)
        digest = hashlib.sha256(binary.read_bytes()).hexdigest()
        channel = {
            "default": {"revision": "b" * 40, "sha256": "0" * 64},
            "classes": {
                "linux": {"revision": REVISION, "sha256": digest}
            },
        }
        import json

        channel_path = root / "channel.json"
        channel_path.write_text(json.dumps(channel))
        return repo, binary, channel_path, channel

    def run_check(self, repo, binary, channel_path, *, digest=None, extra=None):
        overrides = {
            "CCID_CHANNEL_CHECK_REPO": str(repo),
            "CCID_CHANNEL_CHECK_CHANNEL": str(channel_path),
            "CCID_CHANNEL_CHECK_BINARY": str(binary),
            "CCID_BIN": "/nonexistent/ccid",
        }
        if digest is not None:
            import json

            channel = json.loads(Path(channel_path).read_text())
            channel["classes"]["linux"]["sha256"] = digest
            Path(channel_path).write_text(json.dumps(channel))
        env = {k: v for k, v in os.environ.items() if not k.startswith("CCID_")}
        env.update(overrides)
        env.update(extra or {})
        return subprocess.run(
            [sys.executable, str(SCRIPT)],
            capture_output=True,
            text=True,
            env=env,
        )

    def test_matching_digest_verifies_and_renders(self):
        with tempfile.TemporaryDirectory() as directory:
            repo, binary, channel_path, _ = self.world(directory)
            result = self.run_check(repo, binary, channel_path)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("classes.linux", result.stdout)
            self.assertIn(REVISION, result.stdout)

    def test_mismatching_digest_fails_naming_the_row(self):
        with tempfile.TemporaryDirectory() as directory:
            repo, binary, channel_path, _ = self.world(directory)
            result = self.run_check(repo, binary, channel_path, digest="0" * 64)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("classes.linux", result.stderr)
            self.assertIn(REVISION, result.stderr)
            self.assertIn("sha256", result.stderr)

    def test_a_binary_that_cannot_render_this_checkout_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            repo, binary, channel_path, _ = self.world(
                directory, render_reply="exit 2"
            )
            result = self.run_check(repo, binary, channel_path)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("classes.linux", result.stderr)
            self.assertIn("render --check", result.stderr)

    def test_the_running_binary_is_a_noop_when_it_is_the_channel_release(self):
        with tempfile.TemporaryDirectory() as directory:
            repo, binary, channel_path, _ = self.world(directory)
            result = self.run_check(
                repo,
                binary,
                channel_path,
                extra={"CCID_BIN": str(binary)},
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("no-op", result.stdout)


if __name__ == "__main__":
    unittest.main()

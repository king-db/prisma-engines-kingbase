#!/usr/bin/env python3
"""Run publication checks against a disposable local Git remote."""

import gzip
import hashlib
from pathlib import Path
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("publishKingbaseArtifacts.sh").resolve()
REVISION = "a" * 40
FILES = {
    "debian-openssl-3.0.x": ["schema-engine", "query-engine", "libquery_engine.so.node"],
    "windows": ["schema-engine.exe", "query-engine.exe", "query_engine.dll.node"],
}


class PublicationTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="prisma5-publish-test-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.remote = self.root / "remote.git"
        self.mirror = self.root / "mirror"
        self.artifacts = self.root / "artifacts"
        self.git("init", "--bare", "--initial-branch=main", str(self.remote))
        self.git("clone", str(self.remote), str(self.mirror))
        self.git("-C", str(self.mirror), "config", "user.name", "Publication test")
        self.git("-C", str(self.mirror), "config", "user.email", "test@example.invalid")
        (self.mirror / "README.md").write_text("Existing mirror\n")
        self.git("-C", str(self.mirror), "add", "README.md")
        self.git("-C", str(self.mirror), "commit", "-m", "Initialize mirror")
        self.git("-C", str(self.mirror), "push", "origin", "main")
        for platform, names in FILES.items():
            for name in names:
                self.write_artifact(platform, name, f"{platform}/{name}".encode())

    def git(self, *args):
        return subprocess.check_output(["git", *args], stderr=subprocess.STDOUT, text=True).strip()

    def write_artifact(self, platform, name, contents):
        directory = self.artifacts / platform
        directory.mkdir(parents=True, exist_ok=True)
        archive = gzip.compress(contents, mtime=0)
        (directory / (name + ".gz")).write_bytes(archive)
        (directory / (name + ".sha256")).write_text(f"{hashlib.sha256(contents).hexdigest()}  {name}\n")
        (directory / (name + ".gz.sha256")).write_text(f"{hashlib.sha256(archive).hexdigest()}  {name}.gz\n")

    def publish(self, success=True, revision=REVISION, mirror=None):
        result = subprocess.run(["bash", str(SCRIPT), str(self.artifacts), str(mirror or self.mirror), revision],
                                capture_output=True, text=True)
        self.assertEqual(result.returncode == 0, success, result.stdout + result.stderr)
        return result

    def test_publish_both_platforms_and_repeat_without_new_commit(self):
        self.publish()
        published = self.mirror / "all_commits" / REVISION
        self.assertEqual(len(list(published.rglob("*.gz"))), 6)
        head = self.git("-C", str(self.mirror), "rev-parse", "HEAD")
        self.assertEqual(head, self.git("--git-dir", str(self.remote), "rev-parse", "refs/heads/main"))
        self.publish()
        self.assertEqual(head, self.git("-C", str(self.mirror), "rev-parse", "HEAD"))

    def test_bad_archive_is_rejected_before_mirror_changes(self):
        (self.artifacts / "windows/query-engine.exe.gz").write_bytes(b"damaged")
        self.publish(success=False)
        self.assertEqual(self.git("-C", str(self.mirror), "status", "--porcelain"), "")

    def test_bad_uncompressed_hash_is_rejected(self):
        (self.artifacts / "windows/query_engine.dll.node.sha256").write_text("0" * 64 + "  query_engine.dll.node\n")
        self.publish(success=False)
        self.assertFalse((self.mirror / "all_commits").exists())

    def test_missing_platform_is_rejected(self):
        (self.artifacts / "windows/schema-engine.exe.gz").unlink()
        self.publish(success=False)
        self.assertFalse((self.mirror / "all_commits").exists())

    def test_published_revision_cannot_be_replaced(self):
        self.publish()
        head = self.git("-C", str(self.mirror), "rev-parse", "HEAD")
        self.write_artifact("windows", "schema-engine.exe", b"different build")
        self.publish(success=False)
        self.assertEqual(head, self.git("-C", str(self.mirror), "rev-parse", "HEAD"))

    def test_rebase_preserves_concurrent_v7_publication(self):
        other = self.root / "other"
        self.git("clone", str(self.remote), str(other))
        (other / "all_commits").mkdir()
        (other / "all_commits/v7-marker").write_text("Keep v7 artifacts\n")
        self.git("-C", str(other), "add", "all_commits")
        self.git("-C", str(other), "-c", "user.name=Concurrent test", "-c", "user.email=test@example.invalid",
                 "commit", "-m", "Concurrent v7 publication")
        self.git("-C", str(other), "push", "origin", "main")
        self.publish()
        self.assertTrue((self.mirror / "all_commits/v7-marker").exists())

    def test_windows_crlf_checksums_are_accepted(self):
        for path in (self.artifacts / "windows").glob("*.sha256"):
            path.write_bytes(path.read_bytes().replace(b"\n", b"\r\n"))
        self.publish()

    def test_invalid_revision_and_nested_mirror_are_rejected(self):
        head = self.git("-C", str(self.mirror), "rev-parse", "HEAD")
        self.publish(success=False, revision="invalid")
        nested = self.mirror / "nested"
        nested.mkdir()
        result = self.publish(success=False, mirror=nested)
        self.assertIn("root of its own Git repository", result.stderr)
        self.assertEqual(head, self.git("-C", str(self.mirror), "rev-parse", "HEAD"))


if __name__ == "__main__":
    unittest.main(verbosity=2)

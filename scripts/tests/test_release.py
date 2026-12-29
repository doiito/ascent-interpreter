"""Exercise publication without credentials or a remote repository."""
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import release


class ReleaseTests(unittest.TestCase):
    tag = "v1.2.3-rc.1"
    commit = "1" * 40
    repo = "owner/repo"

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.folder = Path(directory.name)

    def test_tag_and_lock_must_match(self):
        for v in ("1.2.3", "0.2.1-alpha.1", "1.0.0-0"):
            pkg = {"name": release.NAME, "version": v}
            cargo, lock = {"package": pkg}, {"package": [pkg]}
            self.assertEqual(release.version(cargo, lock, "refs/tags/v" + v), "v" + v)
            for ref in ("refs/heads/master", "refs/tags/v9.9.9", "refs/tags/" + v):
                with self.assertRaises(ValueError):
                    release.version(cargo, lock, ref)
            with self.assertRaises(ValueError):
                release.version(cargo, {"package": []})
        for v in ("01.0.0", "1.0.0-", "1.0.0-rc.01", "1.0.0/other", "1.0.0+extra"):
            pkg = {"name": release.NAME, "version": v}
            with self.assertRaises(ValueError):
                release.version({"package": pkg}, {"package": [pkg]})

    def archives(self, tag=None):
        for target, machine in release.TARGETS.items():
            binary = b"\x7fELF\x02\x01" + bytes(12) + machine.to_bytes(2, "little")
            version = tag or self.tag
            path = self.folder / (release.base(version, target) + ".tar.gz")
            path.write_bytes(release.archive(version, self.commit, target, binary))
            self.assertEqual(release.read_archive(path, version, self.commit, target), binary)
        return release.verify(version, self.commit, self.folder, create=True)

    def test_archives_ship_both_license_texts(self):
        for path in self.archives()[:2]:
            with tarfile.open(path) as archive:
                root = path.name.removesuffix(".tar.gz")
                for name, marker in [("examples/macros.dl", b"macro emit"),
                                     ("examples/shared.dl", b"pair(x, 0)"),
                                     ("LICENSE-MIT", b"Permission is hereby granted"),
                                     ("LICENSE-APACHE", b"END OF TERMS AND CONDITIONS")]:
                    content = archive.extractfile(f"{root}/{name}").read()
                    self.assertIn(marker, content)
                    self.assertEqual(content, Path(name).read_bytes())

    def test_complete_archives_and_checksums(self):
        first, second, sums = self.archives()
        release.verify(self.tag, self.commit, self.folder)
        with self.assertRaises(ValueError):
            release.verify(self.tag, "2" * 40, self.folder)
        original = sums.read_bytes()
        sums.write_bytes(original[::-1])
        with self.assertRaises(ValueError):
            release.verify(self.tag, self.commit, self.folder)
        sums.write_bytes(original)
        first.write_bytes(second.read_bytes())
        with self.assertRaises(ValueError):
            release.verify(self.tag, self.commit, self.folder)
        first.unlink()
        with self.assertRaises(ValueError):
            release.verify(self.tag, self.commit, self.folder)

    @staticmethod
    def published(files, immutable=False):
        return json.dumps(dict(assets=[dict(name=p.name, state="uploaded", digest="sha256:" + release.digest(p))
                                       for p in files], immutable=immutable, html_url="verified"))

    def ref(self):
        return json.dumps(dict(object=dict(type="commit", sha=self.commit)))

    def test_tag_creates_verified_prerelease(self):
        for tag in (self.tag, "v1.2.3"):
            files = self.archives(tag)
            responses = [json.dumps(dict(object=dict(type="tag", sha="2" * 40))),
                         self.ref(), None, "", self.published(files, immutable=True)]
            with patch.object(release, "gh", side_effect=responses) as gh:
                release.publish(tag, self.commit, "push", "refs/tags/" + tag, self.repo, files)
                args = gh.call_args_list[3].args
                self.assertEqual(args[:3], ("release", "create", tag))
                self.assertIn("--verify-tag", args)
                self.assertEqual("--prerelease" in args, "-" in tag)
                self.assertEqual("--latest=false" in args, "-" in tag)
                self.assertEqual(set(args[-3:]), set(map(str, files)))
            for item in files:
                item.unlink()

    def test_existing_release_only_fills_missing_assets(self):
        files = self.archives()
        found = '{"isDraft":false}'
        complete = self.published(files)
        for previous in [self.published(files[:1]), complete]:
            responses = [self.ref(), found, previous]
            if previous != complete:
                responses.append("")
            with patch.object(release, "gh", side_effect=responses + [complete]) as gh:
                release.publish(self.tag, self.commit, "release", "refs/tags/" + self.tag, self.repo, files)
                writes = [c.args for c in gh.call_args_list if c.args[:2] == ("release", "upload")]
                self.assertEqual(len(writes), int(previous != complete))
                if writes:
                    self.assertNotIn("--clobber", writes[0])
                    self.assertEqual(writes[0][-2:], tuple(map(str, files[1:])))

    def test_refuse_unsafe_or_incomplete_publication(self):
        files = self.archives()
        damaged = json.loads(self.published(files))
        damaged["assets"][0]["digest"] = None
        found = '{"isDraft":false}'
        for event, responses in [
            ("workflow_dispatch", []),
            ("push", [self.ref().replace(self.commit, "2" * 40)]),
            ("push", [self.ref(), '{"isDraft":true}']),
            ("release", [self.ref(), None]),
            ("release", [self.ref(), found, self.published([], immutable=True)]),
            ("release", [self.ref(), found, json.dumps(damaged)]),
        ]:
            with patch.object(release, "gh", side_effect=responses), self.assertRaises(ValueError):
                release.publish(self.tag, self.commit, event, "refs/tags/" + self.tag, self.repo, files)

    def test_network_error_does_not_mean_missing_release(self):
        failure = subprocess.CompletedProcess(["gh"], 1, "", "HTTP 403")
        with patch("subprocess.run", return_value=failure), self.assertRaises(RuntimeError):
            release.gh("release", "view", "v1.2.3", allow_missing=True)

    def test_ci_builds_both_archives_without_a_release_event(self):
        ci = Path(".github/workflows/ci.yml").read_text()
        self.assertIn("branches: [master]", ci)
        self.assertIn("pull_request:", ci)
        self.assertIn("workflow_dispatch:", ci)
        self.assertIn("workflow_call:", ci)
        self.assertNotIn("inputs.build_packages", ci)
        build, assemble = ci.split("\n  assemble:\n")
        for target in release.TARGETS:
            self.assertIn("scripts/release.py package " + target, build)
            self.assertIn("name: package-" + target, build)
        self.assertIn("needs: [check, arm64-qemu, sanitizer]", assemble)
        self.assertIn("scripts/release.py assemble", assemble)
        self.assertIn("name: release-assets", assemble)
        self.assertIn("GITHUB_STEP_SUMMARY", assemble)
        self.assertNotIn("scripts/release.py publish", ci)

    def test_non_tag_builds_cannot_publish(self):
        for event, ref in [
            ("push", "refs/heads/master"),
            ("pull_request", "refs/pull/17/merge"),
            ("workflow_dispatch", "refs/heads/master"),
            ("workflow_dispatch", "refs/tags/" + self.tag),
        ]:
            self.assertIsNone(release.tag_ref(event, ref))
            with patch.object(release, "gh") as gh, self.assertRaises(ValueError):
                release.publish(self.tag, self.commit, event, ref, self.repo, [])
            gh.assert_not_called()
        for event, ref in [("release", "refs/heads/master"), ("push", "refs/tags/v0.0.0"),
                           ("pull_request", "refs/tags/" + self.tag), ("push", "")]:
            with patch.object(release, "gh") as gh, self.assertRaises(ValueError):
                release.publish(self.tag, self.commit, event, ref, self.repo, [])
            gh.assert_not_called()

    def test_workflow_limits_write_access(self):
        workflow = Path(".github/workflows/release.yml").read_text()
        read, publish = workflow.split("\n  publish:\n")
        self.assertNotIn("contents: write", read)
        self.assertIn("uses: ./.github/workflows/ci.yml", read)
        self.assertIn("needs: quality", publish)
        self.assertIn("startsWith(github.ref, 'refs/tags/v')", publish)
        self.assertIn("github.event_name == 'release' || github.event_name == 'push'", publish)
        self.assertEqual(publish.count("contents: write"), 1)
        self.assertNotIn("contents: write", Path(".github/workflows/ci.yml").read_text())

#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests of release-image-reuse.sh: a release builds a model's image only where
the files its build reads changed since the release that last shipped it, and
only under a version that release did not ship it as (2026-12-09: body part's
image was built twice more under 0.6.0, and a site that had installed the
first refused every run of the later ones). A throwaway repository stands in
for the tree and a stand-in `gh` for the releases' IMAGES files. Standard
library only: python3 scripts/test_release_image_reuse.py"""

import os
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "release-image-reuse.sh"
DIGEST = "sha256:" + "a" * 64


class Reuse(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.repo = self.root / "repo"
        self.bin = self.root / "bin"
        self.bin.mkdir()
        # a release's IMAGES as `gh release download <tag> -p IMAGES -O -` gives
        # it; a tag with no file under releases/ shipped no image
        self.releases = self.root / "releases"
        self.releases.mkdir()
        gh = self.bin / "gh"
        gh.write_text(textwrap.dedent(f"""\
            #!/bin/sh
            [ "$1 $2" = "release download" ] || exit 2
            f="{self.releases}/$3"
            [ -f "$f" ] || exit 1
            cat "$f"
            """))
        gh.chmod(0o755)
        self.repo.mkdir()
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "test@example.org")
        self.git("config", "user.name", "test")
        package = self.repo / "pipelines" / "nils-x"
        (package / "src" / "nils_x").mkdir(parents=True)
        (package / "Dockerfile").write_text("FROM scratch\n")
        (package / "src" / "nils_x" / "__init__.py").write_text('__version__ = "0.1.0"\n')
        self.version("0.1.0")
        (self.repo / "README.md").write_text("x\n")
        self.commit("the package")

    def tearDown(self):
        self.tmp.cleanup()

    def git(self, *args: str) -> str:
        return subprocess.run(["git", *args], cwd=self.repo, check=True, capture_output=True, text=True).stdout

    def commit(self, words: str) -> None:
        self.git("add", "-A")
        self.git("commit", "-q", "-m", words)

    def version(self, v: str) -> None:
        (self.repo / "pipelines" / "nils-x" / "pyproject.toml").write_text(f'[project]\nname = "nils-x"\nversion = "{v}"\n')

    def release(self, tag: str, shipped: bool = True) -> None:
        self.git("tag", tag)
        if shipped:
            (self.releases / tag).write_text(f"x-score\tghcr.io/kineuro/nils-x@{DIGEST}\n")

    def run_script(self, *args: str) -> subprocess.CompletedProcess:
        env = dict(os.environ, PATH=f"{self.bin}:{os.environ['PATH']}", GITHUB_REPOSITORY="kineuro/nils", GH_TOKEN="none")
        return subprocess.run(["bash", str(SCRIPT), "--check", "nils-x", "HEAD", *args], cwd=self.repo, env=env,
                              capture_output=True, text=True)

    def test_unchanged_files_take_the_image_the_release_before_shipped(self):
        self.release("v1.0.0-test.1")
        (self.repo / "README.md").write_text("y\n")
        self.commit("not an input")
        r = self.run_script()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout, f"reuse\tghcr.io/kineuro/nils-x@{DIGEST}\tv1.0.0-test.1\n")

    def test_changed_files_under_the_same_version_are_refused(self):
        self.release("v1.0.0-test.1")
        (self.repo / "pipelines" / "nils-x" / "src" / "nils_x" / "progress.py").write_text("DONE = 0\n")
        self.commit("progress, the version left")
        r = self.run_script()
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertEqual(r.stdout, "refuse\t0.1.0\tv1.0.0-test.1\n")
        self.assertIn("raise the version", r.stderr)

    def test_changed_files_under_a_new_version_are_built(self):
        self.release("v1.0.0-test.1")
        (self.repo / "pipelines" / "nils-x" / "src" / "nils_x" / "progress.py").write_text("DONE = 0\n")
        self.version("0.1.1")
        self.commit("progress, as 0.1.1")
        r = self.run_script()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout, "build\n")
        # and a later change before the next release needs no second raise:
        # the release that last shipped the image shipped it as 0.1.0
        (self.repo / "pipelines" / "nils-x" / "src" / "nils_x" / "progress.py").write_text("DONE = 1\n")
        self.commit("progress again")
        r = self.run_script()
        self.assertEqual((r.returncode, r.stdout), (0, "build\n"), r.stderr)

    def test_the_version_is_read_from_the_release_that_last_shipped_the_image(self):
        # 1 shipped the image as 0.1.0; 2's image job failed, so it shipped none,
        # and the version raised after 1 is still new against 1
        self.release("v1.0.0-test.1")
        self.version("0.1.1")
        (self.repo / "pipelines" / "nils-x" / "Dockerfile").write_text("FROM scratch\nLABEL a=b\n")
        self.commit("a label, as 0.1.1")
        self.release("v1.0.0-test.2", shipped=False)
        (self.repo / "README.md").write_text("z\n")
        self.commit("after 2")
        r = self.run_script()
        self.assertEqual((r.returncode, r.stdout), (0, "build\n"), r.stderr)
        self.assertIn("v1.0.0-test.2 shipped no nils-x image", r.stderr)

    def test_an_image_no_release_shipped_is_built(self):
        (self.repo / "README.md").write_text("y\n")
        self.commit("no release yet")
        r = self.run_script()
        self.assertEqual((r.returncode, r.stdout), (0, "build\n"), r.stderr)


if __name__ == "__main__":
    unittest.main()

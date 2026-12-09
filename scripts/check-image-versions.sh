#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# A model image is published once under its package's version (2026-12-09). A site keeps a
# pipeline's image in its software place under the tool's version its descriptors state, and
# refuses another image under a version it holds already, so:
#
# - each package states one version, in its pyproject.toml, its __version__ and its
#   descriptors' tool-version (release-descriptors.py versions);
# - an image whose files changed since the release that last shipped it carries a version that
#   release did not ship it as (release-image-reuse.sh --check), else the release would
#   refuse to build it.
#
# ci runs it on every change, so a forgotten version is met before a tag.
#
#   scripts/check-image-versions.sh [<sha>]    HEAD by default
#
# Needs GH_TOKEN and GITHUB_REPOSITORY, and a checkout that holds the release tags.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
sha=${1:-HEAD}
python3 scripts/release-descriptors.py versions
failed=0
# the images release.yml's model-images job builds
for image in nils-bodypart nils-postcontrast nils-system1; do
  out=""
  if ! out=$(scripts/release-image-reuse.sh --check "$image" "$sha"); then failed=1; fi
  echo "$image: ${out:-nothing said}"
done
exit "$failed"

#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Whether a release builds a model's image, or takes the one a release before it shipped
# (a release builds only what changed).
#
#   scripts/release-image-reuse.sh <image> <sha>    prints "build", "reuse<TAB><ref><TAB><tag>",
#                                                   or "refuse<TAB><version><TAB><tag>" and exits 1
#   scripts/release-image-reuse.sh --check <image> <sha>
#                                                   the same without asking the registry whether
#                                                   the image can be pulled: what ci runs on every
#                                                   change, so a refusal is met before the tag
#
# The image's inputs are the files its build reads, nothing more: pipelines/<image>'s
# Dockerfile, .dockerignore, requirements.txt, pyproject.toml and src (what its Dockerfile
# COPYs), and for nils-bodypart the descriptor bodypart-embed/nils.job.yml, whose encoder pins
# are its ENCODER_DIGESTS build argument. A change to another descriptor, a README, a test or
# the other Dockerfile (Dockerfile.full is built apart) does not rebuild it. Nothing outside the
# package goes into the image, so nothing outside it decides; a change to how the workflow
# builds (the platforms, the build action) rebuilds nothing by itself, and a build that is
# wanted anyway changes one of these files (the package's version).
# The release that last shipped the image is the newest release tag among <sha>'s ancestors whose IMAGES names ghcr.io/kineuro/<image> by digest; a release
# whose image job failed names it nowhere, so the one before it is read (twelve tags back at
# most). Where those files at <sha> are the same as at that tag, and the registry says
# anyone may pull that digest, the release takes it. Where they differ, where no release before
# shipped the image, or where the digest cannot be pulled without credentials, the release
# builds. The reasons go to stderr. Needs GH_TOKEN and GITHUB_REPOSITORY, and a checkout that
# holds the release tags.
#
# A version names one image (2026-12-09). A site keeps a pipeline's image in its software place
# under the tool's version its descriptors state, and refuses another image under a version it
# holds already, so an image built again under the version the release before shipped it as
# cannot be installed where that one is: body part's image was built twice more under 0.6.0,
# and a site that had installed the first refused every run of the later ones. So where the
# files changed and the package's version (pyproject.toml) is still the one it had at the
# release that last shipped the image, nothing is built: the script says refuse and exits 1.
# Raise the version in pyproject.toml, the package's __version__ and its descriptors'
# tool-version together (release-descriptors.py versions checks that the three agree).
set -euo pipefail
check=0
if [ "${1:-}" = --check ]; then check=1; shift; fi
image=$1 sha=$2
repo=${GITHUB_REPOSITORY:?}
here=$(cd "$(dirname "$0")" && pwd)
cd "$(git rev-parse --show-toplevel)"

say() { echo "release-image-reuse: $*" >&2; }

# the package's version at a commit, as its pyproject.toml states it; empty where it states none
version_at() {
  git show "$1:pipelines/$image/pyproject.toml" 2>/dev/null | sed -n 's/^version = "\(.*\)"$/\1/p' | head -n 1 || true
}

inputs=("pipelines/$image/Dockerfile" "pipelines/$image/.dockerignore" "pipelines/$image/requirements.txt"
        "pipelines/$image/pyproject.toml" "pipelines/$image/src")
# bodypart's build checks the encoder pins its embed descriptor carries (ENCODER_DIGESTS)
if [ "$image" = nils-bodypart ]; then inputs+=("pipelines/nils-bodypart/bodypart-embed/nils.job.yml"); fi

# the release tags among the ancestors, newest first, as the history orders them
tags() {
  git rev-list --first-parent --max-count=400 "$sha^" \
    | while read -r c; do git tag --points-at "$c" --list 'v*'; done \
    | head -n 12
}

base="" ref=""
while read -r tag; do
  [ -n "$tag" ] || continue
  found=$(gh release download "$tag" --repo "$repo" -p IMAGES -O - 2>/dev/null \
    | cut -f2 | grep -m1 -E "^ghcr\.io/kineuro/$image@sha256:[0-9a-f]{64}$" || true)
  if [ -n "$found" ]; then base=$tag ref=$found; break; fi
  say "$tag shipped no $image image"
done < <(tags)

if [ -z "$base" ]; then
  say "no release before this one shipped $image, so it is built"
  echo build
  exit 0
fi
if ! git diff --quiet "$base" "$sha" -- "${inputs[@]}"; then
  was=$(version_at "$base")
  now=$(version_at "$sha")
  if [ -n "$now" ] && [ "$now" = "$was" ]; then
    say "$image's files changed since $base, which shipped its image as $now, and its version is still $now:"
    git diff --stat "$base" "$sha" -- "${inputs[@]}" | tail -20 >&2
    say "a site that installed $base's image refuses another one under $now, so nothing is built: raise the version in pipelines/$image/pyproject.toml, its __version__ and its descriptors' tool-version"
    printf 'refuse\t%s\t%s\n' "$now" "$base"
    exit 1
  fi
  say "$image's files changed since $base, so it is built as ${now:-its version}:"
  git diff --stat "$base" "$sha" -- "${inputs[@]}" | tail -20 >&2
  echo build
  exit 0
fi
if [ "$check" = 1 ]; then
  say "$image's files are $base's: its image $ref would be taken, not built"
  printf 'reuse\t%s\t%s\n' "$ref" "$base"
  exit 0
fi
if ! python3 "$here/release-descriptors.py" pullable "$ref"; then
  say "$ref, which $base shipped, cannot be pulled without credentials, so $image is built"
  echo build
  exit 0
fi
say "$image's files are $base's: its image $ref is taken, not built"
printf 'reuse\t%s\t%s\n' "$ref" "$base"

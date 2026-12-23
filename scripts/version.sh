#!/bin/bash
# Prints the version a build of this checkout carries (`SUPERGIT_VERSION`,
# which the in-app update check compares with the latest release). The
# release workflow and the build scripts use it alike, so a local build of a
# commit says what that commit's release says:
#
# - a release (a `vX.Y.Z` tag on HEAD): that version;
# - otherwise the next patch after the newest release below HEAD, or the
#   version in Cargo.toml when that is higher (a minor or major bump);
# - no release tags in reach (a shallow checkout): Cargo.toml's version.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
stable='^v[0-9]+\.[0-9]+\.[0-9]+$'

exact=$(git tag --points-at HEAD --list 'v*' 2>/dev/null | grep -E "$stable" | sort -V | tail -1 || true)
if [[ -n $exact ]]; then
  echo "${exact#v}"
  exit 0
fi

last=$(git describe --tags --abbrev=0 --match 'v[0-9]*' --exclude '*-*' HEAD 2>/dev/null || true)
if [[ ! $last =~ $stable ]]; then
  echo "$cargo"
  exit 0
fi
IFS=. read -r major minor patch <<<"${last#v}"
printf '%s\n%s\n' "$major.$minor.$((patch + 1))" "$cargo" | sort -V | tail -1

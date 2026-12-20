#!/bin/bash
# Which version a main run releases, read from the repository's tags at the
# moment it is asked: what changed since the newest release (v*) is released
# as that release's patch version plus one; when Cargo.toml's version has a
# higher major.minor (a minor release's pull request), as exactly
# Cargo.toml's version. changed=false when nothing a release carries changed:
# the build key (packaging/build-key.sh, without the docs, the changelog and
# the version) is the newest release's. The plan asks it to say what a run
# would release; the publish job asks it again, one run at a time, so two
# runs never take the same version.
# Prints version=, previous= (the newest release's tag, or nothing) and
# changed= lines, for $GITHUB_OUTPUT.
#   packaging/next-version.sh REPO_URL    a URL or path git can list tags from
set -euo pipefail
cd "$(dirname "$0")/.."
repo=${1:?usage: next-version.sh REPO_URL}
bounded() { local secs=$1; shift; if command -v timeout >/dev/null; then timeout "$secs" "$@"; else "$@"; fi; }
minor=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[[ "$minor" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "next-version.sh: unexpected workspace version '$minor'" >&2; exit 1; }
tags=$(bounded 60 git ls-remote --tags --refs "$repo" 'v*') || { echo 'next-version.sh: could not list the tags' >&2; exit 1; }
newest=$(awk '{ sub(/.*refs\/tags\/v/, "") } /^[0-9]+\.[0-9]+\.[0-9]+$/' <<< "$tags" | sort -V | tail -1)
changed=true
if [[ -z "$newest" ]]; then
  version=$minor
else
  IFS=. read -r nx ny nz <<< "$newest"
  IFS=. read -r cx cy _ <<< "$minor"
  if (( cx > nx || (cx == nx && cy > ny) )); then
    version=$minor
  else
    version=$nx.$ny.$((nz + 1))
    # The newest release's sources, to compare their build key.
    bounded 120 git fetch --quiet --no-tags --depth=1 "$repo" "+refs/tags/v$newest:refs/tags/v$newest"
    [[ "$(packaging/build-key.sh "v$newest")" == "$(packaging/build-key.sh)" ]] && changed=false
  fi
fi
printf '%s\n' "version=$version" "previous=${newest:+v$newest}" "changed=$changed"

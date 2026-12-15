#!/bin/bash
# The dev build as one fixed set of files, read once: a run that takes the
# dev build's files (to publish its programs again, or to promote it) takes
# exactly the files its plan saw, never a dev build that is being published
# again in between or was left half-published by a failed run.
#
# GitHub gives every uploaded file an id and a SHA-256 digest; replacing a
# file (gh release upload --clobber) makes a new id. The plan lists the dev
# build's files once (`list`), takes the dev build only when that list is
# complete and consistent (`check`), and hands it on; the later jobs
# download those same ids and check each file against its digest (`fetch`).
# A file replaced since is gone: the download fails instead of mixing builds.
#
#   packaging/dev-build.sh list                     the dev build's files, as JSON ([] if none)
#   packaging/dev-build.sh read LIST NAME           print a small file of LIST
#   packaging/dev-build.sh check LIST NAME...       complete: BUILD-KEY, each NAME and SHA256SUMS
#                                                   there, and each NAME's digest in SHA256SUMS
#   packaging/dev-build.sh fetch LIST DIR [NAME...] download the files (all of LIST without NAMEs)
# GH_REPO names the repository; gh needs GH_TOKEN.
set -euo pipefail
: "${GH_REPO:?GH_REPO names the repository}"

# macOS (the promote job) has no timeout(1): its step bounds it there.
bounded() { local secs=$1; shift; if command -v timeout >/dev/null; then timeout "$secs" "$@"; else "$@"; fi; }
sha256() { { sha256sum "$1" 2>/dev/null || shasum -a 256 "$1"; } | cut -d' ' -f1; }

# A file's id and digest in LIST: "ID SHA256", or nothing.
entry() {
  jq -r --arg name "$2" '.[] | select(.name == $name and .digest != null)
    | "\(.id) \(.digest | ltrimstr("sha256:"))"' <<< "$1"
}

# Download one file by its id, twice at most (a passing server error), and
# check it against its digest.
download() { # ID SHA256 PATH
  local try
  for try in 1 2; do
    if bounded 300 gh api -H 'Accept: application/octet-stream' "repos/$GH_REPO/releases/assets/$1" > "$3" 2>/dev/null \
      && [[ "$(sha256 "$3")" == "$2" ]]; then
      return 0
    fi
    [[ $try == 2 ]] || sleep 10
  done
  echo "dev-build.sh: could not take $(basename "$3") (file $1) as the plan saw it: the dev build changed since" >&2
  return 1
}

case ${1:-} in
  list)
    bounded 60 gh api "repos/$GH_REPO/releases/tags/dev" --jq '[.assets[] | {name, id, digest}]' 2>/dev/null || echo '[]'
    ;;
  read)
    list=${2:?read needs LIST} name=${3:?read needs NAME}
    read -r id digest <<< "$(entry "$list" "$name")"
    [[ -n "${id:-}" ]] || exit 0
    tmp=$(mktemp)
    trap 'rm -f "$tmp"' EXIT
    download "$id" "$digest" "$tmp" && cat "$tmp"
    ;;
  check)
    list=${2:?check needs LIST}
    shift 2
    # BUILD-KEY is published last: without it the dev build is incomplete.
    [[ -n "$(entry "$list" BUILD-KEY)" ]] || { echo "dev-build.sh: the dev build has no BUILD-KEY: incomplete" >&2; exit 1; }
    sums=$("$0" read "$list" SHA256SUMS)
    [[ -n "$sums" ]] || { echo "dev-build.sh: the dev build has no SHA256SUMS" >&2; exit 1; }
    for name in "$@"; do
      read -r _ digest <<< "$(entry "$list" "$name")"
      expected=$(awk -v name="$name" '$2 == name {print $1}' <<< "$sums")
      if [[ -z "${digest:-}" || "$digest" != "$expected" ]]; then
        echo "dev-build.sh: the dev build's $name doesn't match its SHA256SUMS: a mix of builds" >&2
        exit 1
      fi
    done
    ;;
  fetch)
    list=${2:?fetch needs LIST} dir=${3:?fetch needs DIR}
    shift 3
    names=("$@")
    if [[ ${#names[@]} -eq 0 ]]; then
      # bash 3 on macOS: no mapfile.
      while IFS= read -r name; do names+=("$name"); done < <(jq -r '.[].name' <<< "$list")
    fi
    [[ ${#names[@]} -gt 0 ]] || { echo "dev-build.sh: no files to take" >&2; exit 1; }
    mkdir -p "$dir"
    for name in "${names[@]}"; do
      read -r id digest <<< "$(entry "$list" "$name")"
      [[ -n "${id:-}" ]] || { echo "dev-build.sh: the dev build the plan saw has no $name" >&2; exit 1; }
      download "$id" "$digest" "$dir/$name"
    done
    ;;
  *)
    echo "usage: dev-build.sh list | read LIST NAME | check LIST NAME... | fetch LIST DIR [NAME...]" >&2
    exit 2
    ;;
esac

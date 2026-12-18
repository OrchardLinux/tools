#!/bin/sh
# Prints a release's notes: the entries of CHANGELOG.md's [Unreleased]
# section (or of a section named for the version, when a pull request gave
# it one) that the previous release's [Unreleased] didn't have yet, under
# their headings (### Installer and launcher, ...). Nothing is renamed after
# a release (main takes no direct pushes), so [Unreleased] gathers the
# changes since the last minor release, and each release names only what
# is new in it. An entry is a "- " line with the lines that continue it; one
# whose words changed since counts as new. When nothing is new, says so.
#   packaging/release-notes.sh VERSION CHANGELOG [PREVIOUS_CHANGELOG]
set -eu
version=${1:?usage: release-notes.sh VERSION CHANGELOG [PREVIOUS_CHANGELOG]}
current=${2:?usage: release-notes.sh VERSION CHANGELOG [PREVIOUS_CHANGELOG]}
previous=${3:-/dev/null}
[ -r "$current" ] || { echo "release-notes.sh: no $current" >&2; exit 1; }
[ -r "$previous" ] || { echo "release-notes.sh: no $previous" >&2; exit 1; }

# A file's section under "## [NAME]", without its heading.
section() {
  awk -v heading="## [$2]" 'index($0, heading) == 1 { found = 1; next } found && /^## / { exit } found' "$1"
}
if grep -q "^## \[$version\]" "$current"; then
  name=$version
else
  name=Unreleased
fi

notes=$( { section "$previous" Unreleased; echo '@@ current'; section "$current" "$name"; } | awk '
  function flush(  key) {
    if (entry == "") return
    key = heading "\n" entry
    gsub(/[ \t\n]+/, " ", key)
    if (!current) seen[key] = 1
    else if (!(key in seen)) {
      if (!(heading in shown)) { shown[heading] = 1; if (heading != "") out = out heading "\n\n" }
      out = out text "\n"
    }
    entry = ""; text = ""
  }
  $0 == "@@ current" { flush(); current = 1; heading = ""; next }
  /^### / { flush(); heading = $0; next }
  /^[-*] / { flush(); entry = $0; text = $0; next }
  /^[ \t]*$/ { flush(); next }
  { entry = entry " " $0; text = (text == "") ? $0 : text "\n" $0 }
  END { flush(); printf "%s", out }
' | awk '
  # One blank line between a heading and its entries, and before the next heading.
  /^### / && NR > 1 { print "" }
  { print }
')

if [ -z "$(printf '%s' "$notes" | tr -d '[:space:]')" ]; then
  echo 'Nothing new in CHANGELOG.md since the previous release.'
else
  printf '%s\n' "$notes"
fi

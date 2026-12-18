# Agent instructions

## Read orchard's AGENTS.md first

Every agent working in any OrchardLinux repository reads OrchardLinux/orchard's
AGENTS.md before it starts, every session, whatever the task:
https://github.com/OrchardLinux/orchard/blob/main/AGENTS.md
(raw: https://raw.githubusercontent.com/OrchardLinux/orchard/main/AGENTS.md).
Fetch it even without a local orchard checkout. Its rules apply here too,
above all: every build goes through `orchard build`, never a producer or a
build script run by hand. Where this file says more, both apply.

## Releasing

Every merge to main is released, by its run
(`.github/workflows/release.yml`); there are no version pull requests. The
run releases `vX.Y.(Z+1)`, vX.Y.Z being the newest release; when Cargo.toml's
version has a higher X.Y (a minor release: its pull request raises it, e.g.
to 0.5.0, with Cargo.lock), exactly that version. A merge whose build key
(BUILD-KEY: `packaging/build-key.sh`, a hash of what the files are built
from, without the version, the docs and the changelog) is the newest
release's releases nothing. The notes are CHANGELOG.md's `[Unreleased]`
entries the previous release didn't have (`packaging/release-notes.sh`).
Nothing is written back to main (it takes no direct pushes): Cargo.toml
keeps the minor version and `[Unreleased]` gathers every entry since the
last minor release, which renames it to `[X.Y.0] - date`. A main run runs
no tests (its pull request did) and builds both kinds of Mac side by side;
main runs build at the same time, and only their `publish` job runs one at
a time. It chooses the version then (`packaging/next-version.sh`), and
publishes nothing when a newer commit's run already published the dev build
or the release: an older commit is never released after a newer one, and the
newer one carries its changes. A failed job cancels the whole run at once.
A failed run is fixed and the next merge releases (or run the workflow on
main by hand).

The release is the run's `dev` build promoted: the same files, checked
against their checksums, with only the version written in
(`packaging/promote.sh`). `dev` is the workflow's own: the next run takes
what didn't change from it instead of building it again. Point nobody at
it. A distribution's install.sh (packaging/distribution-install.sh) takes the
latest release by itself.

The version is never compiled in: read it with `orchard_version::get()`, not
`CARGO_PKG_VERSION`. A build carries an empty version slot that promotion
fills (`packaging/set-version.sh`). Anything new a build reads goes into the
build key's paths, and into the programs' paths (`build-key.sh --part
programs`) when it reaches a program or app bundle: a main run whose
programs' key is the dev build's compiles nothing and publishes the dev build's
programs again. The iPad companion is not built in: a programs' slot holds
the pin of its published file (`packaging/set-companion.sh`,
`crates/runtime/src/companion_asset.rs`), built only when its sources change. The ramdisk route's programs
(`ramdisk/`) are published and pinned the same way, apart from it
(`packaging/set-ramdisk.sh`, `crates/runtime/src/ramdisk_asset.rs`). The macOS
programs build in `mac-build` (one job per kind of Mac) and are packaged in
`mac-package`; what else needs a Mac runs in one job (`mac`), each part only
when the plan job asks for it: a Mac runner is the slowest thing to get. Rehearse a release without publishing it: run the
workflow by hand with `rehearse` set to a version.

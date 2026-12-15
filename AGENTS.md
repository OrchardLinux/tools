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

A release is a promoted dev build. Every merge to main builds everything a
release carries and publishes it as `dev`, with its commit (BUILD) and
build key (BUILD-KEY: `packaging/build-key.sh`, a hash of what the files are
built from, without the version and the changelog). Test it with the preview
install (docs/install.md, "A preview of the next release").

Releasing is then one pull request that only raises `version` in Cargo.toml
(and with it Cargo.lock) and renames `[Unreleased]` in CHANGELOG.md to that
version and date. Its checks fail if the section is missing or the version
isn't newer than the last release, and say whether merging it promotes the
dev build. Once it is merged, the main run (`.github/workflows/release.yml`)
sees the dev build's build key is its own, builds nothing, writes the version
into the dev build's files (`packaging/promote.sh`), tags its commit
`v<version>` and publishes the release with that section as its notes, in
minutes. A version pull request that changes anything else has no matching
dev build: its run builds everything first, untested by anyone, so keep fixes
out of it. A distribution's install.sh (packaging/distribution-install.sh)
takes the latest release by itself.
No tag, draft or manual step; every other main run only updates `dev`.
A tag pushed by hand still releases the same way.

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
(`packaging/set-ramdisk.sh`, `crates/runtime/src/ramdisk_asset.rs`). Whatever needs a Mac
runs in one job (`mac`), each part only when the plan job asks for it: a Mac
runner is the slowest thing to get. Rehearse a release without publishing it: run the
workflow by hand with `rehearse` set to a version.

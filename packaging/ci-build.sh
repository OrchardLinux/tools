#!/bin/bash
# The release build of the programs for one target, as the release workflow
# builds them: the app's program (orchard-app) and the command line on its
# own (orchard), copied to out/build/TARGET/. Their version and companion
# slots are empty: packaging writes them (packaging/set-version.sh,
# packaging/set-companion.sh). ORCHARD_BUILD names the commit in the
# installer's run log and `orchard --version`.
# In the programs' build key (packaging/build-key.sh --part programs): how
# they are built lives here, not in the workflow.
#   packaging/ci-build.sh TARGET    e.g. aarch64-apple-darwin, x86_64-unknown-linux-gnu
set -euo pipefail
cd "$(dirname "$0")/.."
target=${1:?usage: ci-build.sh TARGET}
case $target in
  *-apple-darwin) export MACOSX_DEPLOYMENT_TARGET=11.0 ;;
esac
cargo build --release -p orchard-installer-app --target "$target"
cargo build --release -p orchard-cli --target "$target"
mkdir -p "out/build/$target"
cp "target/$target/release/orchard-app" "target/$target/release/orchard" "out/build/$target/"

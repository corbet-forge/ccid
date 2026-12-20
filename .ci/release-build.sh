#!/usr/bin/env bash
# The file of a ccid release, made by the release run (`cidr release build`; the tests ran on the commit): the
# ccid binary as a dynamically linked x86_64 Linux executable (glibc, like the channel binary), named
# ccid-v<version>-x86_64-unknown-linux-gnu. Built in the runner's check shell (Wild linker, runner home,
# rustc stable) so the bytes are the channel's; `cargo build --release --locked --bin ccid` at the root.
# The full commit is embedded as CCID_SOURCE_REVISION and checked before anything is published: the binary
# must print it via `ccid source-revision` (a build without it prints "unversioned" and is refused).
# The version and the output directory come from the release run; promotion adds SHA256SUMS.
set -euo pipefail
: "${CIDR_RELEASE_DIR:?run by cidr release build}"
: "${CIDR_RELEASE_VERSION:?run by cidr release build}"
root=$(git rev-parse --show-toplevel)
commit=$(git rev-parse HEAD)
out="$CIDR_RELEASE_DIR/ccid-v${CIDR_RELEASE_VERSION}-x86_64-unknown-linux-gnu"
mkdir -p "$CIDR_RELEASE_DIR"
# Keep the job's target dir so the build reuses the verify job's release build instead of compiling
# again. Drop variables that would move the target elsewhere or change the build; the runner's
# CARGO_INCREMENTAL=1 differs from a local shell's, so pin it off — the two give different bytes.
unset CARGO_BUILD_TARGET CARGO_BUILD_TARGET_DIR CARGO_ENCODED_RUSTFLAGS
export CCID_SOURCE_REVISION="$commit"
export CARGO_INCREMENTAL=0
cd "$root"
cargo build --release --locked --bin ccid
install -m 0755 "${CARGO_TARGET_DIR:-target}/release/ccid" "$out"
# The revision the channel shim checks must be the commit being released, never "unversioned".
[ "$("$out" source-revision)" = "$commit" ] || {
  echo "ccid source-revision does not print $commit: refusing to publish an unstamped binary" >&2
  exit 1
}
[ "$("$out" --version)" = "ccid $CIDR_RELEASE_VERSION" ] || {
  echo "ccid --version does not name $CIDR_RELEASE_VERSION" >&2
  exit 1
}

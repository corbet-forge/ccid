#!/usr/bin/env bash
# The file of a ccid release, made by the release run (`cidr release build`; the tests ran on the commit): the
# ccid binary as a dynamically linked x86_64 Linux executable (glibc, like the channel binary), named
# ccid-v<version>-x86_64-unknown-linux-gnu. Built in the runner's check shell (Wild linker, rustc stable) with
# `cargo build --release --locked --bin ccid` at the root.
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
# The same commit must give the same file on any machine, and the public file names none: the build has its own
# target directory, takes no compiler cache or wrapper of the job, and maps every local path prefix to a neutral one.
# The runner's CARGO_INCREMENTAL=1 differs from a local shell's, so pin it off; the two give different bytes.
unset CARGO_BUILD_TARGET CARGO_BUILD_TARGET_DIR CARGO_ENCODED_RUSTFLAGS CARGO_BUILD_RUSTFLAGS RUSTFLAGS
export RUSTC_WRAPPER='' RUSTC_WORKSPACE_WRAPPER='' CARGO_BUILD_RUSTC_WRAPPER='' CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER=''
export CCID_SOURCE_REVISION="$commit"
export CARGO_INCREMENTAL=0
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export CARGO_TARGET_DIR="$work/target"
cd "$root"
# The locked sources are fetched first, so that every directory the build reads from exists when the prefixes are listed.
cargo fetch --locked --target x86_64-unknown-linux-gnu
sysroot=$(rustc --print sysroot)
cargo_home=${CARGO_HOME:-$HOME/.cargo}
remap=(--remap-path-prefix="$root=/src" --remap-path-prefix="$work=/build" --remap-path-prefix="$sysroot=/rustc")
for src in "$cargo_home"/registry/src/*/ "$cargo_home"/git/checkouts/; do
  [ -d "$src" ] && remap+=(--remap-path-prefix="${src%/}=/cargo")
done
# With the rust-src component installed rustc names the standard library by its local path, without it by
# /rustc/<commit>: map the one to the other, so both machines write the same bytes (the last matching prefix wins).
remap+=(--remap-path-prefix="$sysroot/lib/rustlib/src/rust=/rustc/$(rustc -vV | sed -n 's/^commit-hash: //p')")
# Added to the check shell's target flags, which stay: RUSTFLAGS would replace them.
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS:-} ${remap[*]}"
# The toolchain is part of what the checksum means: say which one made this file.
rustc -vV >&2
cargo build --release --locked --bin ccid
install -m 0755 "$CARGO_TARGET_DIR/release/ccid" "$out"
# A build path left in the file is refused, never published.
if grep -a -q -F -e "$root/" -e "$work/" -e "$cargo_home/" -e "$sysroot/" -e "$HOME/" "$out"; then
  echo "a build path is left in $out" >&2
  exit 1
fi
# The revision the channel shim checks must be the commit being released, never "unversioned".
[ "$("$out" source-revision)" = "$commit" ] || {
  echo "ccid source-revision does not print $commit: refusing to publish an unstamped binary" >&2
  exit 1
}
[ "$("$out" --version)" = "ccid $CIDR_RELEASE_VERSION" ] || {
  echo "ccid --version does not name $CIDR_RELEASE_VERSION" >&2
  exit 1
}

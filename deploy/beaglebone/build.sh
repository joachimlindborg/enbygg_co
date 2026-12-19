#!/bin/sh
# Cross-compile enbygg for the BeagleBone Black (ARMv7, hard float, Debian trixie)
# from any machine with Docker. The result is dist/bbb/enbygg.
#
# Building on the board itself is not practical: 512 MB RAM and the release
# profile's full LTO with one codegen unit.
set -eu
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
TARGET=armv7-unknown-linux-gnueabihf
# Link against glibc 2.36 so the binary runs on bookworm and trixie (2.41) alike.
GLIBC=2.36

docker run --rm \
  -v "$ROOT":/io -w /io \
  -v enbygg-cargo-registry:/usr/local/cargo/registry \
  -v enbygg-cargo-git:/usr/local/cargo/git \
  ghcr.io/rust-cross/cargo-zigbuild:latest \
  sh -c "rustup target add $TARGET && cargo zigbuild --release -p enbygg --target $TARGET.$GLIBC"

mkdir -p "$ROOT/dist/bbb"
cp "$ROOT/target/$TARGET/release/enbygg" "$ROOT/dist/bbb/enbygg"
ls -l "$ROOT/dist/bbb/enbygg"

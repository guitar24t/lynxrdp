#!/bin/sh
# Build the app's Rust core and hand it to Xcode.
#
# For the iPhone or the iOS Simulator (both when run by hand): builds
# crates/mobile as a static library, generates its Swift bindings with the
# UniFFI version it was built with, and leaves in Generated/ the Swift
# (LynxRDPCore.swift), the C module (headers/) and a link to the library
# (liblynxrdp_mobile.a) that the app links.
#
# Run it once before opening the project; the app runs it as its first
# build phase, where cargo finds nothing to do unless the Rust changed. The Rust is built to match the Xcode configuration -- debug
# for Run, release for Archive -- or as LYNXRDP_RUST_PROFILE says; run by
# hand it defaults to release.
set -eu

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
out="$here/Generated"
case "${CONFIGURATION:-}" in
    Debug) default=debug ;;
    *) default=release ;;
esac
profile="${LYNXRDP_RUST_PROFILE:-$default}"

# Xcode runs build phases with a short PATH and with its own SDK variables
# set for the app's target. Cargo has to find rustup's toolchain, and must
# not inherit SDKROOT and friends, which would point the host-side build
# scripts of the C dependencies at the iOS SDK. So it runs in a clean
# environment of its own, told only what it needs: where it is, and the
# iOS version the app supports, which the C code is compiled for.
path="$HOME/.cargo/bin:/opt/homebrew/opt/rustup/bin:/usr/local/opt/rustup/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
clean() {
    env -i HOME="$HOME" USER="${USER:-}" TMPDIR="${TMPDIR:-/tmp}" PATH="$path" \
        IPHONEOS_DEPLOYMENT_TARGET=18.0 "$@"
}

cd "$root"
case "$profile" in
    release) flag=--release ;;
    debug) flag= ;;
    *) echo "LYNXRDP_RUST_PROFILE must be release or debug" >&2; exit 1 ;;
esac
# Run by Xcode, the platform it is building; by hand, both.
case "${PLATFORM_NAME:-}" in
    iphoneos) targets=aarch64-apple-ios ;;
    iphonesimulator) targets=aarch64-apple-ios-sim ;;
    *) targets="aarch64-apple-ios aarch64-apple-ios-sim" ;;
esac
for target in $targets; do
    clean cargo build $flag -p lynxrdp-mobile --target "$target"
done
library="target/$target/$profile/liblynxrdp_mobile.a"

# The app links Generated/liblynxrdp_mobile.a, a link to the library just
# built, and finds the C module in Generated/headers. Not an XCFramework:
# Xcode copies an XCFramework's library and headers for the target before
# this script has run, even when it runs in a target of its own that the
# app depends on, so the app linked the previous build's Rust, against the
# previous build's headers. A plain library in the app's link phase is
# read when the app is linked, after this, and relinked when it changes.
mkdir -p "$out"
ln -sfn "$root/$library" "$out/liblynxrdp_mobile.a"
rm -rf "$out/LynxRDPCore.xcframework"

# The bindings, from the library built. Written only when they change, so
# Swift is not compiled again, nor its view of the C module rebuilt, for a
# change to the Rust that leaves its API as it was.
bindings="$out/bindings"
rm -rf "$bindings"
mkdir -p "$bindings"
clean cargo run -q -p lynxrdp-mobile --features bindgen --bin uniffi-bindgen-swift -- \
    "$library" "$bindings" --swift-sources --headers --modulemap \
    --module-name lynxrdp_mobileFFI --modulemap-filename module.modulemap
update() {
    cmp -s "$1" "$2" || cp "$1" "$2"
}
# The C module is named what the generated Swift imports, which is not what
# UniFFI names the modulemap's module unless told: its two defaults differ
# (`lynxrdp_mobile` and `lynxrdp_mobileFFI`). It is in a directory of that
# name, where the compiler looks for a module of that name.
module="$out/headers/lynxrdp_mobileFFI"
mkdir -p "$module"
for f in "$bindings"/*.h "$bindings/module.modulemap"; do
    update "$f" "$module/$(basename "$f")"
done
update "$bindings/lynxrdp_mobile.swift" "$out/LynxRDPCore.swift"
echo "LynxRDPCore.swift, the C module and liblynxrdp_mobile.a ($target, $profile) are in $out"

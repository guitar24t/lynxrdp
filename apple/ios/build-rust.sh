#!/bin/sh
# Build the app's Rust core and hand it to Xcode.
#
# For the iPhone and the iOS Simulator: builds crates/mobile as a static
# library for each, generates its Swift bindings with the UniFFI version it
# was built with, and packages the two libraries and the C header as
# Generated/LynxRDPCore.xcframework beside Generated/LynxRDPCore.swift.
#
# Run it once before opening the project; the LynxRDPCore target also runs
# it, before the app is built, where cargo finds nothing to do unless the
# Rust changed. The Rust is built to match the Xcode configuration -- debug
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
for target in aarch64-apple-ios aarch64-apple-ios-sim; do
    clean cargo build $flag -p lynxrdp-mobile --target "$target"
done
device="target/aarch64-apple-ios/$profile/liblynxrdp_mobile.a"
simulator="target/aarch64-apple-ios-sim/$profile/liblynxrdp_mobile.a"

bindings="$out/bindings"
headers="$out/headers"
rm -rf "$bindings" "$headers"
mkdir -p "$bindings" "$headers"
clean cargo run -q -p lynxrdp-mobile --features bindgen --bin uniffi-bindgen-swift -- \
    "$device" "$bindings" --swift-sources --headers --modulemap \
    --module-name lynxrdp_mobileFFI --modulemap-filename module.modulemap
# The C module is named what the generated Swift imports, which is not what
# UniFFI names the modulemap's module unless told: its two defaults differ
# (`lynxrdp_mobile` and `lynxrdp_mobileFFI`). It goes in a directory of that name, because Xcode copies every
# XCFramework's headers into one include directory, where two libraries'
# bare module.modulemap files would collide.
mkdir -p "$headers/lynxrdp_mobileFFI"
cp "$bindings"/*.h "$bindings/module.modulemap" "$headers/lynxrdp_mobileFFI/"
cp "$bindings/lynxrdp_mobile.swift" "$out/LynxRDPCore.swift"

rm -rf "$out/LynxRDPCore.xcframework"
xcodebuild -create-xcframework \
    -library "$device" -headers "$headers" \
    -library "$simulator" -headers "$headers" \
    -output "$out/LynxRDPCore.xcframework" >/dev/null
echo "LynxRDPCore.xcframework and LynxRDPCore.swift are in $out"

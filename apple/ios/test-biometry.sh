#!/bin/sh
# Test Touch ID or Face ID unlocking the app, in the iOS Simulator.
#
#   ./test-biometry.sh [simulator id]
#
# A test inside the simulator cannot enrol a face or finger, or put one to
# the sensor; the Mac can, by posting the notifications the simulator's
# Features menu posts. This enrols the simulator's biometrics, runs
# BiometricUnlockTests, answers with a match each time the test asks (by
# putting a word on the simulator's pasteboard), and puts the enrolment
# back as it was. An iPhone with a home button, or an iPad with Touch ID,
# tests Touch ID; any other iPhone, Face ID.
set -eu

here="$(cd "$(dirname "$0")" && pwd)"
device="${1:-$(xcrun simctl list devices available -j | python3 -c '
import json, sys
for runtime, devices in json.load(sys.stdin)["devices"].items():
    if "iOS" in runtime:
        for d in devices:
            if d["name"].startswith("iPhone"):
                print(d["udid"]); sys.exit()
sys.exit("no iPhone simulator")')}"

xcrun simctl boot "$device" 2>/dev/null || true
notify() { xcrun simctl spawn "$device" notifyutil "$@"; }
was=$(notify -g com.apple.BiometricKit.enrollmentChanged | awk '{print $2}')
enrol() {
    notify -s com.apple.BiometricKit.enrollmentChanged "$1"
    notify -p com.apple.BiometricKit.enrollmentChanged
}
enrol 1

# When the test asks, a match for whichever sensor this simulator has.
(
    while :; do
        if [ "$(xcrun simctl pbpaste "$device" 2>/dev/null)" = lynxrdp-biometry-match ]; then
            printf '' | xcrun simctl pbcopy "$device"
            notify -p com.apple.BiometricKit_Sim.pearl.match
            notify -p com.apple.BiometricKit_Sim.fingerTouch.match
        fi
        sleep 0.5
    done
) &
answering=$!
trap 'kill $answering 2>/dev/null; enrol "${was:-0}"' EXIT

# Screenshots and the result bundle go to the system's temporary folder:
# the simulator's test runner, and xcodebuild collecting logs into the
# bundle, stall writing to an external volume -- where this repository may
# be -- waiting on macOS's permission for removable volumes. One of each,
# replaced every run.
out="${TMPDIR:-/tmp}/lynxrdp-ui-tests"
mkdir -p "$out"
rm -rf "$out/biometry.xcresult"

cd "$here"
[ -d Generated/LynxRDPCore.xcframework ] || ./build-rust.sh
xcodegen generate --quiet
TEST_RUNNER_LYNXRDP_TEST_BIOMETRY=1 \
    xcodebuild test -project LynxRDP.xcodeproj -scheme LynxRDP -skipPackagePluginValidation \
        -destination "id=$device" -derivedDataPath build/dd -resultBundlePath "$out/biometry.xcresult" \
        CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY=- DEVELOPMENT_TEAM= \
        -only-testing:LynxRDPUITests/BiometricUnlockTests

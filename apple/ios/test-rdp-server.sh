#!/bin/sh
# Test the iOS app against a Remote Desktop server, in the Simulator.
#
#   ./test-rdp-server.sh [simulator id]
#
# Starts IronRDP's test server on this Mac (crates/rdp-testserver: a test
# pattern, the left half red and the right half blue, at the size the app
# connects with, as Windows' desktop is, and with NLA as user/pass),
# runs ConnectToWindowsTests against it, and then checks the server's log:
# the desktop must have been asked for at the phone's portrait size on
# connecting and then, after the test turns it, at its landscape size, and at
# no other for the keyboard, which the test brings up each way round. Where
# the screenshots of each step are is printed at the end.
set -eu

here="$(cd "$(dirname "$0")" && pwd)"
# Cargo where rustup puts it, as build-rust.sh finds it.
PATH="$HOME/.cargo/bin:/opt/homebrew/opt/rustup/bin:/usr/local/opt/rustup/bin:$PATH"
root="$(cd "$here/../.." && pwd)"
device="${1:-$(xcrun simctl list devices available -j | python3 -c '
import json, sys
for runtime, devices in json.load(sys.stdin)["devices"].items():
    if "iOS" in runtime:
        for d in devices:
            if d["name"].startswith("iPhone"):
                print(d["udid"]); sys.exit()
sys.exit("no iPhone simulator")')}"
# Screenshots and the result bundle go to the system's temporary folder:
# the simulator's test runner, and xcodebuild collecting logs into the
# bundle, stall writing to an external volume -- where this repository may
# be -- waiting on macOS's permission for removable volumes. One of each,
# replaced every run.
out="${TMPDIR:-/tmp}/lynxrdp-ui-tests"
mkdir -p "$out"
shots="$out/rdp-screenshots"
result="$out/rdp.xcresult"
log="$here/build/rdp-test-server.log"
rm -rf "$shots" "$result" && mkdir -p "$shots"

port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
(cd "$root" && cargo build -q -p lynxrdp-rdp-testserver)
"$root/target/debug/lynxrdp-rdp-testserver" --bind "127.0.0.1:$port" --client-size --no-sound > "$log" 2>&1 &
server=$!
trap 'kill $server 2>/dev/null' EXIT
for _ in $(seq 50); do grep -q '^listening' "$log" && break; sleep 0.2; done

cd "$here"
[ -e Generated/liblynxrdp_mobile.a ] || ./build-rust.sh
xcodegen generate --quiet
TEST_RUNNER_LYNXRDP_TEST_RDP_PORT="$port" \
TEST_RUNNER_LYNXRDP_TEST_SCREENSHOTS="$shots" \
    xcodebuild test -project LynxRDP.xcodeproj -scheme LynxRDP -skipPackagePluginValidation \
        -destination "id=$device" -derivedDataPath build/dd -resultBundlePath "$result" \
        CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY=- DEVELOPMENT_TEAM= \
        -only-testing:LynxRDPUITests/ConnectToWindowsTests

echo "sizes asked for:"
grep -E 'InitialSize|Layout' "$log" || true
python3 - "$log" <<'EOF'
import re, sys
log = open(sys.argv[1]).read()
first = re.search(r"InitialSize \{ width: (\d+), height: (\d+) \}", log)
if not first:
    sys.exit("no size was asked for on connecting")
first = tuple(map(int, first.groups()))
if first[1] <= first[0]:
    sys.exit(f"the phone was upright: connected asking for {first}")
layouts = [tuple(map(int, m)) for m in re.findall(
    r"Layout \{ width: (\d+), height: (\d+), scale: (\d+) \}", log)]
portrait = {s[:2] for s in layouts if s[1] > s[0]}
landscape = {s for s in layouts if s[0] > s[1]}
if not landscape:
    sys.exit(f"the desktop should follow the phone round: asked for {layouts}")
# One size each way up: the keyboard, brought up in both, goes over the
# desktop rather than making it smaller.
if portrait - {first} or len(landscape) != 1:
    sys.exit(f"the keyboard should not change the desktop's size: connected at {first}, then asked for {layouts}")
(w, h, scale), = landscape
print(f"portrait {first[0]}x{first[1]}, then landscape {w}x{h} at {scale}%, whether or not the keyboard was up")
EOF
echo "screenshots: $shots"

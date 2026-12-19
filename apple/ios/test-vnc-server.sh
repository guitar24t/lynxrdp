#!/bin/sh
# Test the iOS app against a VNC server that is a Mac, in the Simulator.
#
#   ./test-vnc-server.sh [simulator id]
#
# Starts LynxRDP's VNC test server on this Mac as a Mac would answer
# (crates/vnc-testserver: Apple's sign-in as rob/pass, a test pattern, a
# green pointer, a screen that does not resize), runs ConnectToVncTests
# against it, and then checks the server's log: the app must have signed in
# with Apple's sign-in as rob, never asked a Mac's screen to change size,
# and dragged with the button held both ways: tap, then touch again and
# move; and, chosen in Settings, press and hold then move.
# A second server sends no pointer shape, as a Mac does not, and the app
# must show its own arrow. Screenshots of each step are left in
# build/vnc-test-screenshots.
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
shots="$out/vnc-screenshots"
result="$out/vnc.xcresult"
log="$here/build/vnc-test-server.log"
rm -rf "$shots" "$result" && mkdir -p "$shots"

port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
(cd "$root" && cargo build -q -p lynxrdp-vnc-testserver)
"$root/target/debug/lynxrdp-vnc-testserver" --bind "127.0.0.1:$port" --auth apple --user rob --pass pass > "$log" 2>&1 &
server=$!
# A second, as a Mac that sends no pointer shape.
bare_port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
"$root/target/debug/lynxrdp-vnc-testserver" --bind "127.0.0.1:$bare_port" --auth apple --user rob --pass pass --no-cursor > "$log.bare" 2>&1 &
bare=$!
trap 'kill $server $bare 2>/dev/null' EXIT
for _ in $(seq 50); do grep -q '^listening' "$log" && grep -q '^listening' "$log.bare" && break; sleep 0.2; done

cd "$here"
[ -e Generated/liblynxrdp_mobile.a ] || ./build-rust.sh
xcodegen generate --quiet
TEST_RUNNER_LYNXRDP_TEST_VNC_PORT="$port" \
TEST_RUNNER_LYNXRDP_TEST_VNC_NO_POINTER_PORT="$bare_port" \
TEST_RUNNER_LYNXRDP_TEST_SCREENSHOTS="$shots" \
    xcodebuild test -project LynxRDP.xcodeproj -scheme LynxRDP -skipPackagePluginValidation \
        -destination "id=$device" -derivedDataPath build/dd -resultBundlePath "$result" \
        CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY=- DEVELOPMENT_TEAM= \
        -only-testing:LynxRDPUITests/ConnectToVncTests

grep -q 'SignedIn { method: "apple", user: "rob" }' "$log" \
    || { echo "the app did not sign in with a Mac's account:"; cat "$log"; exit 1; }
if grep -q 'Layout' "$log"; then
    echo "a Mac's screen was asked to change size:"; grep 'Layout' "$log"; exit 1
fi
python3 - "$log" <<'PY'
import re, sys
events = [(float(t), int(x), int(b)) for t, x, b in re.findall(
    r"([\d.]+) Pointer \{ x: (\d+), y: \d+, buttons: (\d+) \}", open(sys.argv[1]).read())]
# Runs of events with the button held: a drag if across more than one place,
# a click if in one.
drags, clicks, run = [], [], []
for t, x, b in events:
    if b & 1:
        run.append((t, x))
    elif run:
        start, end = run[0][0], t
        if len({x for _, x in run}) > 1:
            drags.append((start, end, run[0][1], run[-1][1]))
        else:
            clicks.append((start, end))
        run = []
if events and events[-1][2] & 1:
    sys.exit("the button was never released")
if len(drags) < 2:
    sys.exit(f"wanted a double-tap drag and a press-and-hold drag, saw {drags}: {events[-30:]}")
# No click just before a drag: with one, the drag starts as a double-click.
for start, _, a, b in drags:
    before = [c for c in clicks if 0 <= start - c[1] < 2.0]
    if before:
        sys.exit(f"a click {start - before[-1][1]:.2f} s before the drag from x={a}: a double-click, not a drag")
# Two taps: two clicks together, a double-click. One tap: a click on its own.
pairs = [(c, d) for c, d in zip(clicks, clicks[1:]) if d[0] - c[1] < 0.5]
alone = [c for c in clicks if not any(c in p for p in pairs)]
if len(pairs) != 1 or len(alone) != 1:
    sys.exit(f"wanted a double-click and a click, saw clicks at {[round(c[0], 2) for c in clicks]}")
print("dragged with the button held, then released, with no click before: "
      + ", ".join(f"x={a} to x={b}" for _, _, a, b in drags))
print(f"two taps were a double-click, {pairs[0][1][0] - pairs[0][0][1]:.2f} s apart; one tap a click")
PY
echo "signed in to the Mac as rob; its screen was left its own size"
echo "screenshots: $shots"

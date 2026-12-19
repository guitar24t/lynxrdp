#!/bin/sh
# A LynxRDP server to test the iOS app against, in a VM on this Mac.
#
#   ./test-server-vm.sh up      make and set up the VM (once; minutes)
#   ./test-server-vm.sh test    run the app's UI test against it
#   ./test-server-vm.sh info    how to connect to it by hand
#   ./test-server-vm.sh down    delete the VM
#
# Lima runs Ubuntu 24.04 under macOS's own virtualization, with Xfce and the
# LynxRDP server installed from the project's package repository by its own
# installer -- the same thing a user installs -- and Rob Terminal (rterm),
# from its release, for the terminal test's rterm sessions. The VM's sshd
# is forwarded to 127.0.0.1 on this Mac, which the iOS Simulator shares, and
# nothing of this Mac is mounted into it.
#
# The test logs in as `lynxtest`, an ordinary user with a password: the
# daemon refuses accounts below uid 1000 by design, and Lima's own user has
# this Mac's uid, which on macOS is 501. The password is random, kept in
# the VM's Lima directory (private to you), and good only on the forwarded
# loopback port.
set -eu

vm=lynxrdp-test
# rterm's release to install, checked against the release's own SHA256SUMS.
rterm_version=0.3.4
here="$(cd "$(dirname "$0")" && pwd)"
secret="$HOME/.lima/$vm/lynxtest-password"
# Screenshots and the result bundle go to the system's temporary folder:
# the simulator's test runner, and xcodebuild collecting logs into the
# bundle, stall writing to an external volume -- where this repository may
# be -- waiting on macOS's permission for removable volumes. One of each,
# replaced every run.
out="${TMPDIR:-/tmp}/lynxrdp-ui-tests"
mkdir -p "$out"

need() {
    command -v "$1" >/dev/null || { echo "$1 is needed: brew install $2" >&2; exit 1; }
}

port() {
    limactl list --format '{{.SSHLocalPort}}' "$vm"
}

fingerprint() {
    limactl shell "$vm" -- ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub | awk '{print $2}'
}

case "${1:-}" in
up)
    need limactl lima
    if ! limactl list --quiet | grep -qx "$vm"; then
        limactl start --name="$vm" --vm-type=vz --cpus=4 --memory=4 --disk=20 \
            --mount-none --tty=false template:ubuntu-24.04
    else
        limactl start --tty=false "$vm" 2>/dev/null || true
    fi
    if [ ! -s "$secret" ]; then
        (umask 077; head -c 24 /dev/urandom | base64 | tr -d '/+=\n' > "$secret")
    fi
    limactl shell "$vm" -- sudo env PW="$(cat "$secret")" RV="$rterm_version" sh -euc '
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -q >/dev/null
        apt-get install -y -q --no-install-recommends \
            xfce4 xfce4-terminal dbus-x11 fonts-dejavu-core >/dev/null
        dpkg-query -W lynxrdp-server >/dev/null 2>&1 ||
            curl -fsSL https://guitar24t.github.io/lynxrdp/install.sh | sh
        id lynxtest >/dev/null 2>&1 || useradd -m -s /bin/bash lynxtest
        echo "lynxtest:$PW" | chpasswd
        printf "PasswordAuthentication yes\n" > /etc/ssh/sshd_config.d/10-lynxrdp-test.conf
        systemctl restart ssh
        systemctl is-active --quiet lynxrdpd
        if [ "$(dpkg-query -W -f "\${Version}" rterm 2>/dev/null)" != "$RV-1" ]; then
            d=$(mktemp -d)
            deb="rterm_${RV}-1_$(dpkg --print-architecture).deb"
            base="https://github.com/guitar24t/rterm/releases/download/v$RV"
            curl -fsSL -o "$d/$deb" "$base/$deb"
            curl -fsSL -o "$d/SHA256SUMS" "$base/SHA256SUMS"
            (cd "$d" && sha256sum -c --ignore-missing SHA256SUMS)
            apt-get install -y -q "$d/$deb" >/dev/null
            rm -rf "$d"
        fi
        rterm --version
    '
    "$0" info
    ;;
test)
    need xcodegen xcodegen
    p="$(port)"
    device="${LYNXRDP_TEST_DEVICE:-$(xcrun simctl list devices available -j | python3 -c '
import json, sys
for runtime, devices in json.load(sys.stdin)["devices"].items():
    if "iOS" in runtime:
        for d in devices:
            if d["name"].startswith("iPhone"):
                print(d["udid"]); sys.exit()
sys.exit("no iPhone simulator")')}"
    shots="${LYNXRDP_TEST_SCREENSHOTS:-$out/server-vm-screenshots}"
    result="$out/server-vm.xcresult"
    rm -rf "$shots" "$result" && mkdir -p "$shots"
    # A fresh desktop each run, so the test sees a session start.
    limactl shell "$vm" -- sudo loginctl terminate-user lynxtest 2>/dev/null || true
    cd "$here"
    [ -d Generated/LynxRDPCore.xcframework ] || ./build-rust.sh
    xcodegen generate --quiet
    TEST_RUNNER_LYNXRDP_TEST_HOST=127.0.0.1 \
    TEST_RUNNER_LYNXRDP_TEST_PORT="$p" \
    TEST_RUNNER_LYNXRDP_TEST_USER=lynxtest \
    TEST_RUNNER_LYNXRDP_TEST_PASSWORD="$(cat "$secret")" \
    TEST_RUNNER_LYNXRDP_TEST_FINGERPRINT="$(fingerprint)" \
    TEST_RUNNER_LYNXRDP_TEST_SCREENSHOTS="$shots" \
        xcodebuild test -project LynxRDP.xcodeproj -scheme LynxRDP -skipPackagePluginValidation \
            -destination "id=$device" -derivedDataPath build/dd -resultBundlePath "$result" \
            CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY=- DEVELOPMENT_TEAM= \
            -only-testing:LynxRDPUITests/ConnectToServerTests \
            -only-testing:LynxRDPUITests/ConnectToTerminalTests
    echo "screenshots: $shots"
    ;;
info)
    echo "host:        127.0.0.1"
    echo "SSH port:    $(port)"
    echo "user:        lynxtest"
    echo "password:    in $secret"
    echo "fingerprint: $(fingerprint)"
    ;;
down)
    limactl delete --force "$vm"
    ;;
*)
    sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac

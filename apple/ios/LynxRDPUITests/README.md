# UI tests against a real server

`ConnectToServerTests` drives the app through a whole session -- add a
connection, trust the new host, type the password, see the desktop, move the
pointer, disconnect -- against a LynxRDP server it is told about. Without one
it skips, which is what CI does. `ConnectToTerminalTests` uses the same
server for terminals: a shell that runs a command and ends, and an rterm
session started, left and attached to again, which needs rterm installed
there (`test-server-vm.sh up` installs it in the VM).

The values reach the test runner through `xcodebuild`, which passes on any
variable prefixed `TEST_RUNNER_`:

```sh
TEST_RUNNER_LYNXRDP_TEST_HOST=127.0.0.1 \
TEST_RUNNER_LYNXRDP_TEST_PORT=60022 \
TEST_RUNNER_LYNXRDP_TEST_USER=me \
TEST_RUNNER_LYNXRDP_TEST_PASSWORD=... \
TEST_RUNNER_LYNXRDP_TEST_SCREENSHOTS=/tmp/shots \
TEST_RUNNER_LYNXRDP_TEST_FINGERPRINT=SHA256:... \
xcodebuild test -project LynxRDP.xcodeproj -scheme LynxRDP -skipPackagePluginValidation \
  -destination 'platform=iOS Simulator,name=<an iPhone>' \
  -only-testing:LynxRDPUITests
```

The server must allow password logins for that user, and be reachable from
the simulator, which shares the Mac's network: a VM on this Mac with its SSH
port forwarded to `127.0.0.1` will do. The app runs with an empty data
directory of its own each time (`LYNXRDP_DATA_DIR`), so the test never sees
or changes the connections, keys or known hosts the app keeps.

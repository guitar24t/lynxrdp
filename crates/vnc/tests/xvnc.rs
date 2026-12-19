//! The VNC client against a real VNC server: TigerVNC's Xvnc, an X server
//! with a VNC password.
//!
//! Skipped unless Xvnc and its tools are installed -- unless
//! `LYNXRDP_REQUIRE_E2E` is set, which makes them missing a failure. CI's
//! Linux job installs them.
#![cfg(unix)]

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lynxrdp_vnc::{
    PasswordAnswer, PasswordQuestionAnswer, Questions, VncClient, VncEvent, VncTarget,
};
use zeroize::Zeroizing;

fn find(program: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .chain(["/usr/bin", "/usr/local/bin"].iter().map(PathBuf::from))
        .map(|d| d.join(program))
        .find(|p| p.is_file())
}

/// An Xvnc on a display of its own, gone when dropped.
struct Xvnc {
    child: Child,
    display: String,
    port: u16,
    _dir: tempfile::TempDir,
}

impl Drop for Xvnc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Xvnc {
    fn start() -> Result<Self, String> {
        for tool in ["xsetroot", "xdpyinfo", "xclip"] {
            find(tool).ok_or(format!("{tool} is not installed"))?;
        }
        let xvnc = find("Xvnc").ok_or("Xvnc is not installed")?;
        let vncpasswd = find("vncpasswd")
            .or_else(|| find("tigervncpasswd"))
            .ok_or("vncpasswd is not installed")?;
        let dir = tempfile::tempdir().unwrap();
        let passwd = dir.path().join("passwd");
        let out = Command::new(vncpasswd)
            .arg("-f")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                child.stdin.take().unwrap().write_all(b"pass\npass\n")?;
                child.wait_with_output()
            })
            .map_err(|e| format!("vncpasswd: {e}"))?;
        std::fs::write(&passwd, out.stdout).unwrap();
        let display = (40..100)
            .find(|n| !std::path::Path::new(&format!("/tmp/.X11-unix/X{n}")).exists())
            .ok_or("no free X display")?;
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let child = Command::new(xvnc)
            .arg(format!(":{display}"))
            .args(["-rfbport", &port.to_string(), "-rfbauth"])
            .arg(&passwd)
            .args([
                "-SecurityTypes",
                "VncAuth",
                "-localhost",
                "-geometry",
                "1024x768",
                "-depth",
                "24",
                "-AlwaysShared",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Xvnc would not start: {e}"))?;
        let xvnc = Self {
            child,
            display: format!(":{display}"),
            port,
            _dir: dir,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            if Instant::now() > deadline {
                return Err("Xvnc did not start listening".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(xvnc)
    }

    fn x(&self, program: &str, args: &[&str]) -> String {
        let out = Command::new(program)
            .args(args)
            .env("DISPLAY", &self.display)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|e| panic!("{program}: {e}"));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

struct Password;

impl Questions for Password {
    fn password(&self, _: &str, account: Option<&str>, _: bool) -> Option<PasswordQuestionAnswer> {
        assert!(account.is_none(), "Xvnc is not a Mac");
        Some(PasswordQuestionAnswer {
            account: None,
            answer: PasswordAnswer {
                password: Zeroizing::new("pass".into()),
                remember: false,
            },
        })
    }
}

fn wait(mut done: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn signs_in_to_xvnc_draws_resizes_and_shares_the_clipboard() {
    let xvnc = match Xvnc::start() {
        Ok(xvnc) => xvnc,
        Err(why) if std::env::var_os("LYNXRDP_REQUIRE_E2E").is_some() => {
            panic!("LYNXRDP_REQUIRE_E2E is set, but {why}")
        }
        Err(why) => return eprintln!("SKIP: {why}"),
    };
    xvnc.x("xsetroot", &["-solid", "#c81e1e"]);
    let mut target = VncTarget::new("127.0.0.1");
    target.port = xvnc.port;
    target.timeout = Duration::from_secs(20);
    let mut client = VncClient::connect(target, Arc::new(Password), None).expect("connect");
    assert!(!client.is_mac());
    assert_eq!(client.size(), (1024, 768));

    // The root window, as xsetroot painted it.
    wait(
        || {
            client.poll_event(Duration::from_millis(50));
            client.framebuffer().get(500, 400) & 0xffffff == 0xc81e1e
        },
        "the red root window",
    );

    // TigerVNC resizes on request.
    wait(
        || {
            client.poll_event(Duration::from_millis(50));
            client.can_resize()
        },
        "Xvnc to say it resizes",
    );
    client.resize(1280, 720).unwrap();
    wait(
        || {
            client.poll_event(Duration::from_millis(50));
            client.size() == (1280, 720)
        },
        "the resize",
    );
    assert!(
        xvnc.x("xdpyinfo", &[]).contains("1280x720 pixels"),
        "the X screen is the new size"
    );

    // The clipboard, both ways.
    client.set_clipboard("copied in LynxRDP").unwrap();
    wait(
        || xvnc.x("xclip", &["-o", "-selection", "clipboard"]) == "copied in LynxRDP",
        "the X clipboard",
    );
    let mut copy = Command::new("xclip")
        .args(["-i", "-selection", "clipboard"])
        .env("DISPLAY", &xvnc.display)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        copy.stdin
            .take()
            .unwrap()
            .write_all(b"copied in X")
            .unwrap();
    }
    let mut copied = None;
    wait(
        || {
            if let Some(VncEvent::Clipboard(text)) = client.poll_event(Duration::from_millis(50)) {
                copied = Some(text);
            }
            copied.as_deref() == Some("copied in X")
        },
        "the copy in X",
    );
    let _ = copy.kill();
    let _ = copy.wait();
    client.disconnect();
}

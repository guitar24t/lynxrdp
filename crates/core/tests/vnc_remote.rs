//! A VNC session through `Remote` and `Dialer`, the way the session window
//! and the mobile core use it, against the VNC test server: LynxRDP's
//! messages go in, VNC's input comes out at the server, and VNC's events
//! come back as the window's.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lynxrdp_core::connection::ClientEvent;
use lynxrdp_core::remote::Dialer;
use lynxrdp_proto::message::{button, features};
use lynxrdp_proto::{keysym, Message};
use lynxrdp_vnc::{PasswordAnswer, PasswordQuestionAnswer, Questions, VncTarget};
use lynxrdp_vnc_testserver::{Auth, Observed, Options, Server};
use zeroize::Zeroizing;

struct Mac;

impl Questions for Mac {
    fn password(&self, _: &str, account: Option<&str>, _: bool) -> Option<PasswordQuestionAnswer> {
        Some(PasswordQuestionAnswer {
            account: account.map(|_| String::from("rob")),
            answer: PasswordAnswer {
                password: Zeroizing::new("pass".into()),
                remember: false,
            },
        })
    }
}

fn keys(server: &Server, n: usize) -> Vec<(u32, bool)> {
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while seen.len() < n && Instant::now() < deadline {
        if let Some(Observed::Key { keysym, down }) = server
            .wait_for(Duration::from_millis(200), |o| {
                matches!(o, Observed::Key { .. })
            })
        {
            seen.push((keysym, down));
        }
    }
    seen
}

#[test]
fn a_vnc_session_speaks_keysyms_and_redials_without_asking() {
    let server = Server::start(Options {
        auth: Auth::Apple,
        user: "rob".into(),
        password: "pass".into(),
        ..Options::default()
    })
    .unwrap();
    let mut target = VncTarget::new("127.0.0.1");
    target.port = server.addr().port();
    let mut dialer = Dialer::Vnc {
        target: Box::new(target),
        questions: Arc::new(Mac),
    };
    let mut remote = dialer.dial(None).expect("connect");
    assert!(remote.is_vnc() && dialer.is_vnc());
    assert_eq!(remote.info().username, "rob");
    assert_eq!(remote.size(), (1024, 768));
    assert_eq!(
        remote.info().features & features::RESIZE,
        0,
        "a Mac's screen does not follow the window"
    );
    assert_ne!(remote.info().features & features::CLIPBOARD, 0);

    // A key goes as its keysym, whatever physical key typed it.
    remote.key(Some("KeyA"), u32::from('a'), true).unwrap();
    remote.key(Some("KeyA"), u32::from('a'), false).unwrap();
    assert_eq!(keys(&server, 2), [(0x61, true), (0x61, false)]);
    // Text is typed a key at a time.
    remote.type_text("Hi").unwrap();
    assert_eq!(
        keys(&server, 4),
        [(0x48, true), (0x48, false), (0x69, true), (0x69, false)]
    );
    remote.ctrl_alt_del().unwrap();
    assert_eq!(
        keys(&server, 6),
        [
            (keysym::CONTROL_L, true),
            (keysym::ALT_L, true),
            (keysym::DELETE, true),
            (keysym::DELETE, false),
            (keysym::ALT_L, false),
            (keysym::CONTROL_L, false),
        ]
    );
    remote
        .send(&Message::PointerMotion { x: 10, y: 20 })
        .unwrap();
    remote
        .send(&Message::PointerButton {
            button: button::RIGHT,
            down: true,
        })
        .unwrap();
    assert!(server
        .wait_for(Duration::from_secs(5), |o| {
            *o == Observed::Pointer {
                x: 10,
                y: 20,
                buttons: 4,
            }
        })
        .is_some());

    // Frames arrive as the window's events.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut frames = 0;
    while frames < 3 && Instant::now() < deadline {
        if let Ok(Some(ClientEvent::Frame { .. })) = remote.poll_event(Duration::from_millis(100)) {
            frames += 1;
        }
    }
    assert!(frames >= 3);

    // The dialer kept the account and password: redialling asks nothing.
    remote.disconnect("bye");
    struct Never;
    impl Questions for Never {
        fn password(&self, _: &str, _: Option<&str>, _: bool) -> Option<PasswordQuestionAnswer> {
            panic!("a redial must not ask again");
        }
    }
    if let Dialer::Vnc { questions, .. } = &mut dialer {
        *questions = Arc::new(Never);
    }
    let again = dialer.dial(None).expect("redial");
    assert_eq!(again.info().username, "rob");
}

#[test]
fn a_server_that_resizes_says_so_in_its_features() {
    let server = Server::start(Options {
        auth: Auth::None,
        resizable: true,
        ..Options::default()
    })
    .unwrap();
    let mut target = VncTarget::new("127.0.0.1");
    target.port = server.addr().port();
    let mut dialer = Dialer::Vnc {
        target: Box::new(target),
        questions: Arc::new(Mac),
    };
    let remote = dialer.dial(None).expect("connect");
    assert_ne!(
        remote.info().features & features::RESIZE,
        0,
        "known before the window opens"
    );
    remote
        .send(&Message::ResizeRequest {
            width: 1280,
            height: 720,
        })
        .unwrap();
    assert_eq!(
        server.wait_for(Duration::from_secs(10), |o| matches!(
            o,
            Observed::Layout { .. }
        )),
        Some(Observed::Layout {
            width: 1280,
            height: 720
        })
    );
}

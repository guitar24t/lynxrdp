//! A Remote Desktop session through `Remote` and `Dialer`, the way the
//! session window and the mobile core use it, against IronRDP's own server
//! (`lynxrdp-rdp-testserver`): LynxRDP's messages go in, RDP's input comes
//! out at the server, and RDP's events come back as the window's.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lynxrdp_core::connection::ClientEvent;
use lynxrdp_core::remote::Dialer;
use lynxrdp_proto::message::button;
use lynxrdp_proto::{keysym, Message};
use lynxrdp_rdp::{
    CertificateDetails, PasswordAnswer, PasswordQuestionAnswer, Questions, RdpTarget,
};
use lynxrdp_rdp_testserver::{Observed, Options, Server};
use zeroize::Zeroizing;

struct Answers {
    passwords: Mutex<usize>,
}

impl Questions for Answers {
    fn password(&self, _: &str, _: &str, _: bool) -> Option<PasswordQuestionAnswer> {
        *self.passwords.lock().unwrap() += 1;
        Some(PasswordQuestionAnswer {
            user: None,
            answer: PasswordAnswer {
                password: Zeroizing::new("pass".into()),
                remember: false,
            },
        })
    }

    fn confirm_certificate(&self, _: &CertificateDetails) -> bool {
        true
    }
}

#[test]
fn a_remote_desktop_session_speaks_the_windows_vocabulary() {
    let dir = tempfile::tempdir().unwrap();
    let (cert, key) = lynxrdp_rdp_testserver::self_signed(dir.path(), "server").unwrap();
    let server = Server::start(Options::default(), &cert, &key).unwrap();
    let mut target = RdpTarget::new("127.0.0.1", dir.path().join("rdp_hosts"));
    target.port = server.addr().port();
    target.user = "user".into();
    target.width = 1024;
    target.height = 768;
    target.sound = false;
    let answers = Arc::new(Answers {
        passwords: Mutex::new(0),
    });
    let mut dialer = Dialer::Rdp {
        target: Box::new(target),
        questions: answers.clone(),
    };
    let mut remote = dialer.dial(None).expect("connect");
    assert!(remote.is_rdp());
    assert_eq!(remote.info().username, "user");
    let features = remote.info().features;
    assert_ne!(features & lynxrdp_proto::message::features::RESIZE, 0);
    assert_eq!(
        features & lynxrdp_proto::message::features::FILE_TRANSFER,
        0,
        "no file transfer offered: the window hides it"
    );

    // Frames arrive as the window's own events, with growing ids.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut frames = Vec::new();
    while frames.len() < 3 && Instant::now() < deadline {
        if let Ok(Some(ClientEvent::Frame { frame_id, .. })) =
            remote.poll_event(Duration::from_millis(200))
        {
            frames.push(frame_id);
        }
    }
    assert!(
        frames.len() >= 3 && frames.windows(2).all(|w| w[0] < w[1]),
        "{frames:?}"
    );
    assert_eq!(remote.size(), (1024, 768));
    assert_eq!(remote.framebuffer().width(), 1024);

    // LynxRDP's messages, translated.
    server.drain();
    remote
        .send(&Message::PointerMotion { x: 40, y: 50 })
        .unwrap();
    remote
        .send(&Message::PointerButton {
            button: button::RIGHT,
            down: true,
        })
        .unwrap();
    remote.send(&Message::Scroll { dx: 0, dy: 2 }).unwrap();
    remote.key(Some("KeyQ"), u32::from('q'), true).unwrap();
    remote.key(None, keysym::RETURN, true).unwrap();
    remote
        .send(&Message::ClipboardText {
            text: "hello".into(),
        })
        .unwrap();
    let wait = Duration::from_secs(10);
    assert!(server
        .wait_for(wait, |o| *o == Observed::Pointer { x: 40, y: 50 })
        .is_some());
    assert!(server
        .wait_for(
            wait,
            |o| matches!(o, Observed::Button { button, down: true } if button == "right")
        )
        .is_some());
    assert!(
        server
            .wait_for(
                wait,
                |o| matches!(o, Observed::Wheel { vertical: true, units } if *units < 0)
            )
            .is_some(),
        "two notches down is a negative wheel in Windows' terms"
    );
    assert!(
        server
            .wait_for(wait, |o| *o
                == Observed::Key {
                    scancode: 0x10,
                    down: true
                })
            .is_some(),
        "the physical Q key"
    );
    assert!(
        server
            .wait_for(wait, |o| *o
                == Observed::Key {
                    scancode: 0x1c,
                    down: true
                })
            .is_some(),
        "Return by keysym, with no physical key"
    );
    assert_eq!(
        server.wait_for(wait, |o| matches!(o, Observed::Clipboard(_))),
        Some(Observed::Clipboard("hello".into()))
    );

    // A reconnection dials again with the password it signed in with.
    remote.disconnect("test");
    let mut again = dialer.dial(None).expect("reconnect");
    assert_eq!(*answers.passwords.lock().unwrap(), 1, "not asked again");
    assert!(again.poll_event(Duration::from_secs(10)).unwrap().is_some());
}

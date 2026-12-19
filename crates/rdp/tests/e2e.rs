//! The RDP client against an RDP server: IronRDP's own, streaming a test
//! pattern (`lynxrdp-rdp-testserver`), over real TCP, TLS and NLA.
//!
//! The pattern is the left half red, the right half blue, with a white
//! square moving along the top; the tests look for those colours in the
//! client's framebuffer, so a picture that is merely *there* is not enough.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lynxrdp_rdp::{
    Button, CertificateDetails, Input, PasswordAnswer, PasswordQuestionAnswer, Questions,
    RdpClient, RdpEvent, RdpTarget,
};
use lynxrdp_rdp_testserver::{Observed, Options, Server};
use zeroize::Zeroizing;

/// Answers a test gives, and what it was asked.
#[derive(Default)]
struct Answers {
    trust: bool,
    /// Passwords to give, in turn.
    passwords: Mutex<Vec<&'static str>>,
    certificates: Mutex<Vec<CertificateDetails>>,
    password_questions: AtomicUsize,
    retries: AtomicUsize,
}

impl Answers {
    fn new(trust: bool, passwords: &[&'static str]) -> Arc<Self> {
        Arc::new(Self {
            trust,
            passwords: Mutex::new(passwords.to_vec()),
            ..Self::default()
        })
    }
}

impl Questions for Answers {
    fn password(
        &self,
        _endpoint: &str,
        _user: &str,
        retry: bool,
    ) -> Option<PasswordQuestionAnswer> {
        self.password_questions.fetch_add(1, Ordering::SeqCst);
        if retry {
            self.retries.fetch_add(1, Ordering::SeqCst);
        }
        let mut passwords = self.passwords.lock().unwrap();
        if passwords.is_empty() {
            return None;
        }
        let password = passwords.remove(0);
        Some(PasswordQuestionAnswer {
            user: None,
            answer: PasswordAnswer {
                password: Zeroizing::new(password.to_string()),
                remember: false,
            },
        })
    }

    fn confirm_certificate(&self, details: &CertificateDetails) -> bool {
        self.certificates.lock().unwrap().push(details.clone());
        self.trust
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    server: Server,
}

impl Fixture {
    fn start(options: Options) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (cert, key) = lynxrdp_rdp_testserver::self_signed(dir.path(), "server").unwrap();
        let server = Server::start(options, &cert, &key).unwrap();
        Self { dir, server }
    }

    fn pins(&self) -> PathBuf {
        self.dir.path().join("rdp_hosts")
    }

    fn target(&self) -> RdpTarget {
        let mut target = RdpTarget::new("127.0.0.1", self.pins());
        target.port = self.server.addr().port();
        target.user = String::from("user");
        target.width = 1024;
        target.height = 768;
        target.sound = false;
        target.timeout = Duration::from_secs(20);
        target
    }
}

fn close(a: u32, b: [u8; 3]) -> bool {
    let (r, g, bl) = ((a >> 16) as u8, (a >> 8) as u8, a as u8);
    // H.264 is lossy, and 4:2:0 at that: allow a little.
    r.abs_diff(b[0]) <= 40 && g.abs_diff(b[1]) <= 40 && bl.abs_diff(b[2]) <= 40
}

/// Poll the client until the framebuffer shows the test pattern, or time out.
fn wait_for_pattern(client: &mut RdpClient, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let mut frames = 0;
    while Instant::now() < deadline {
        if let Some(event) = client.poll_event(Duration::from_millis(100)) {
            match event {
                RdpEvent::Frame { .. } => frames += 1,
                RdpEvent::Disconnected(reason) => return Err(format!("disconnected: {reason}")),
                _ => {}
            }
        }
        let fb = client.framebuffer();
        if fb.width() == 1024 && fb.height() == 768 {
            let (left, right) = (fb.get(100, 400), fb.get(900, 400));
            if close(left, lynxrdp_rdp_testserver::RED)
                && close(right, lynxrdp_rdp_testserver::BLUE)
            {
                return Ok(());
            }
        }
    }
    let fb = client.framebuffer();
    Err(format!(
        "no pattern after {frames} frames: {}x{}, left {:06x}, right {:06x}",
        fb.width(),
        fb.height(),
        fb.get(100.min(fb.width() - 1), 400.min(fb.height() - 1)),
        fb.get(900.min(fb.width() - 1), 400.min(fb.height() - 1)),
    ))
}

/// Where the white square is along the top, if visible.
fn square_x(client: &RdpClient) -> Option<u32> {
    let fb = client.framebuffer();
    let y = lynxrdp_rdp_testserver::SQUARE_TOP + lynxrdp_rdp_testserver::SQUARE_SIZE / 2;
    (0..fb.width()).find(|&x| close(fb.get(x, y), lynxrdp_rdp_testserver::WHITE))
}

#[test]
fn nla_signs_in_after_trusting_the_certificate_and_the_desktop_draws() {
    let fixture = Fixture::start(Options::default());
    let answers = Answers::new(true, &["pass"]);
    let mut client = RdpClient::connect(fixture.target(), answers.clone(), None).expect("connect");
    assert_eq!(
        client.size(),
        (1024, 768),
        "the desktop's size as soon as connect returns"
    );
    wait_for_pattern(&mut client, Duration::from_secs(30)).unwrap();

    // The pipeline uses H.264 exactly when this machine can decode it -- and
    // once it has, the server sends nothing else, so the colours above came
    // through the decoder. VideoToolbox and OpenH264 always can; Windows
    // can when Media Foundation is installed.
    let h264 = lynxrdp_rdp::h264_available();
    assert!(
        h264 || cfg!(windows),
        "VideoToolbox or OpenH264 should always start"
    );
    assert_eq!(
        fixture
            .server
            .wait_for(Duration::from_secs(5), |o| matches!(
                o,
                Observed::GraphicsPipeline { .. }
            )),
        Some(Observed::GraphicsPipeline { h264 }),
        "the graphics pipeline, with H.264 if this machine decodes it"
    );

    let certificates = answers.certificates.lock().unwrap().clone();
    assert_eq!(certificates.len(), 1, "asked about the certificate once");
    let details = &certificates[0];
    assert!(details.fingerprint.starts_with("SHA256:"), "{details:?}");
    assert_eq!(details.thumbprint.len(), 40, "{details:?}");
    assert!(details.not_after.ends_with("UTC"), "{details:?}");
    assert_eq!(
        answers.password_questions.load(Ordering::SeqCst),
        1,
        "asked for the password once"
    );
    let pins = std::fs::read_to_string(fixture.pins()).unwrap();
    assert!(pins.contains(&details.fingerprint), "pinned: {pins}");
    // The password is asked for after the certificate is checked.
    assert_eq!(client.credentials().0, "user");

    // The picture moves.
    let first = square_x(&client);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut moved = false;
    while Instant::now() < deadline {
        let _ = client.poll_event(Duration::from_millis(100));
        if square_x(&client) != first && square_x(&client).is_some() {
            moved = true;
            break;
        }
    }
    assert!(moved, "the square should move (it was at {first:?})");
    client.disconnect();
}

#[test]
fn a_pinned_computer_is_not_asked_about_and_a_changed_certificate_is_refused_without_asking() {
    let fixture = Fixture::start(Options::default());
    let answers = Answers::new(true, &["pass", "pass"]);
    let mut first = RdpClient::connect(fixture.target(), answers.clone(), None).expect("connect");
    wait_for_pattern(&mut first, Duration::from_secs(30)).unwrap();
    first.disconnect();
    drop(first);
    let mut second =
        RdpClient::connect(fixture.target(), answers.clone(), None).expect("reconnect");
    wait_for_pattern(&mut second, Duration::from_secs(30)).unwrap();
    assert_eq!(
        answers.certificates.lock().unwrap().len(),
        1,
        "not asked again"
    );
    second.disconnect();

    // The same address, another certificate.
    let endpoint = format!("127.0.0.1:{}", fixture.server.addr().port());
    let pins = lynxrdp_rdp::CertificatePins::new(fixture.pins());
    assert!(pins.forget(&endpoint).unwrap());
    pins.pin(&endpoint, "SHA256:somebodyelse").unwrap();
    let wary = Answers::new(true, &["pass"]);
    let error = RdpClient::connect(fixture.target(), wary.clone(), None).expect_err("refused");
    let message = format!("{error:#}");
    assert!(message.contains("different certificate"), "{message}");
    assert!(message.contains("SHA256:somebodyelse"), "{message}");
    assert!(wary.certificates.lock().unwrap().is_empty(), "never asked");
    assert_eq!(
        wary.password_questions.load(Ordering::SeqCst),
        0,
        "no password sent"
    );
}

#[test]
fn declining_the_certificate_cancels_before_any_password() {
    let fixture = Fixture::start(Options::default());
    let answers = Answers::new(false, &["pass"]);
    let error = RdpClient::connect(fixture.target(), answers.clone(), None).expect_err("cancelled");
    assert!(error.is::<lynxrdp_rdp::Cancelled>(), "{error:#}");
    assert_eq!(answers.password_questions.load(Ordering::SeqCst), 0);
    assert!(
        !fixture.pins().exists() || std::fs::read_to_string(fixture.pins()).unwrap().is_empty()
    );
}

#[test]
fn a_refused_password_is_asked_for_again() {
    let fixture = Fixture::start(Options::default());
    let answers = Answers::new(true, &["wrong", "pass"]);
    let mut client = RdpClient::connect(fixture.target(), answers.clone(), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(30)).unwrap();
    assert_eq!(answers.password_questions.load(Ordering::SeqCst), 2);
    assert_eq!(
        answers.retries.load(Ordering::SeqCst),
        1,
        "the second time says the first was refused"
    );
    assert_eq!(client.credentials().1.as_str(), "pass");
}

#[test]
fn a_given_password_is_used_without_asking() {
    let fixture = Fixture::start(Options::default());
    let answers = Answers::new(true, &[]);
    let mut target = fixture.target();
    target.password = Some(Zeroizing::new(String::from("pass")));
    let mut client = RdpClient::connect(target, answers.clone(), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(30)).unwrap();
    assert_eq!(answers.password_questions.load(Ordering::SeqCst), 0);
}

#[test]
fn the_desktop_draws_without_the_graphics_pipeline() {
    let fixture = Fixture::start(Options {
        gfx: false,
        ..Options::default()
    });
    let mut client =
        RdpClient::connect(fixture.target(), Answers::new(true, &["pass"]), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(30)).unwrap();
}

#[test]
fn keys_text_pointer_and_wheel_reach_the_computer() {
    let fixture = Fixture::start(Options::default());
    let mut client =
        RdpClient::connect(fixture.target(), Answers::new(true, &["pass"]), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(30)).unwrap();
    fixture.server.drain();
    let a = lynxrdp_rdp::scancode_for_code("KeyA").unwrap();
    let up = lynxrdp_rdp::scancode_for_code("ArrowUp").unwrap();
    client
        .input(vec![
            Input::Key {
                scancode: a,
                down: true,
            },
            Input::Key {
                scancode: a,
                down: false,
            },
            Input::Key {
                scancode: up,
                down: true,
            },
            Input::Key {
                scancode: up,
                down: false,
            },
            Input::Text(String::from("é")),
            Input::PointerMove { x: 300, y: 200 },
            Input::Button {
                button: Button::Left,
                down: true,
            },
            Input::Button {
                button: Button::Left,
                down: false,
            },
            Input::Wheel {
                vertical: 120,
                horizontal: 0,
            },
        ])
        .unwrap();
    let wait = Duration::from_secs(10);
    let server = &fixture.server;
    assert!(
        server
            .wait_for(wait, |o| *o
                == Observed::Key {
                    scancode: 0x1e,
                    down: true
                })
            .is_some(),
        "A down"
    );
    assert!(
        server
            .wait_for(wait, |o| *o
                == Observed::Key {
                    scancode: 0x1e,
                    down: false
                })
            .is_some(),
        "A up"
    );
    assert!(
        server
            .wait_for(wait, |o| *o
                == Observed::Key {
                    scancode: 0xe048,
                    down: true
                })
            .is_some(),
        "an extended key keeps its prefix"
    );
    assert!(
        server
            .wait_for(wait, |o| *o
                == Observed::Character {
                    unit: 0xe9,
                    down: true
                })
            .is_some(),
        "text goes as Unicode"
    );
    assert!(
        server
            .wait_for(wait, |o| *o == Observed::Pointer { x: 300, y: 200 })
            .is_some(),
        "pointer"
    );
    assert!(
        server
            .wait_for(
                wait,
                |o| matches!(o, Observed::Button { button, down: true } if button == "left")
            )
            .is_some(),
        "left button"
    );
    assert!(
        server
            .wait_for(
                wait,
                |o| matches!(o, Observed::Wheel { vertical: true, units } if *units > 0)
            )
            .is_some(),
        "wheel"
    );
}

#[test]
fn clipboard_text_goes_both_ways() {
    let fixture = Fixture::start(Options::default());
    let mut client =
        RdpClient::connect(fixture.target(), Answers::new(true, &["pass"]), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(30)).unwrap();

    client.set_clipboard("from lynx\nline two").unwrap();
    let copied = fixture
        .server
        .wait_for(Duration::from_secs(10), |o| {
            matches!(o, Observed::Clipboard(_))
        })
        .expect("the computer got the text");
    assert_eq!(
        copied,
        Observed::Clipboard(String::from("from lynx\r\nline two")),
        "Windows line ends"
    );

    fixture.server.copy("from windows\r\nsecond");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut got = None;
    while Instant::now() < deadline && got.is_none() {
        if let Some(RdpEvent::Clipboard(text)) = client.poll_event(Duration::from_millis(100)) {
            got = Some(text);
        }
    }
    assert_eq!(
        got.as_deref(),
        Some("from windows\nsecond"),
        "local line ends"
    );
}

#[test]
fn the_computers_sound_arrives_and_decodes() {
    let fixture = Fixture::start(Options::default());
    let samples = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut target = fixture.target();
    target.sound = true;
    target.sound_probe = Some(Arc::clone(&samples));
    let mut client =
        RdpClient::connect(target, Answers::new(true, &["pass"]), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(30)).unwrap();
    // Windows sends AAC when the client takes it, and this client takes it
    // everywhere: decoded here (always, under the probe), or by Media
    // Foundation in Windows' own player.
    let started = fixture
        .server
        .wait_for(Duration::from_secs(10), |o| {
            matches!(o, Observed::Sound { .. })
        })
        .expect("sound started");
    assert!(
        matches!(&started, Observed::Sound { format, rate: 44_100 } if format == "aac"),
        "{started:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while samples.load(Ordering::Relaxed) < 44_100 * 2 && Instant::now() < deadline {
        let _ = client.poll_event(Duration::from_millis(100));
    }
    assert!(
        samples.load(Ordering::Relaxed) >= 44_100 * 2,
        "a second of stereo sound decoded"
    );
}

#[test]
fn a_resize_asked_for_at_once_reaches_the_computer_when_it_can_take_it() {
    // A window asks for its size the moment it opens, before Windows has
    // opened Display Control: the request waits for it, rather than going
    // nowhere.
    let fixture = Fixture::start(Options::default());
    let client =
        RdpClient::connect(fixture.target(), Answers::new(true, &["pass"]), None).expect("connect");
    client.resize(1281, 720, 200).unwrap();
    assert_eq!(
        fixture
            .server
            .wait_for(Duration::from_secs(10), |o| matches!(
                o,
                Observed::Layout { .. }
            )),
        Some(Observed::Layout {
            width: 1280,
            height: 720,
            scale: 200
        }),
        "an even width, at the scale asked for"
    );
    // A rotation asks again, the other way round.
    client.resize(720, 1280, 200).unwrap();
    assert_eq!(
        fixture
            .server
            .wait_for(Duration::from_secs(10), |o| matches!(
                o,
                Observed::Layout { .. }
            )),
        Some(Observed::Layout {
            width: 720,
            height: 1280,
            scale: 200
        })
    );
}

#[test]
fn a_microsoft_account_signs_in_by_its_e_mail_address() {
    // Windows knows a Microsoft account as MicrosoftAccount\address; the
    // user types the address. Refused as typed, it is tried in that form
    // with the same password, without asking again.
    let fixture = Fixture::start(Options {
        user: "robert.a.hilton.jr@gmail.com".into(),
        domain: Some("MicrosoftAccount".into()),
        ..Options::default()
    });
    let answers = Answers::new(true, &["pass"]);
    let mut target = fixture.target();
    target.user = "robert.a.hilton.jr@gmail.com".into();
    let mut client = RdpClient::connect(target, answers.clone(), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(30)).unwrap();
    assert_eq!(
        answers.password_questions.load(Ordering::SeqCst),
        1,
        "asked once"
    );
    assert_eq!(
        answers.retries.load(Ordering::SeqCst),
        0,
        "never told it was refused"
    );
    assert_eq!(
        client.credentials().0,
        "MicrosoftAccount\\robert.a.hilton.jr@gmail.com",
        "the form that worked, for reconnecting"
    );
}

#[test]
fn a_company_address_that_works_as_typed_is_not_rewritten() {
    let fixture = Fixture::start(Options {
        user: "rob@corp.example.com".into(),
        ..Options::default()
    });
    let answers = Answers::new(true, &["wrong", "pass"]);
    let mut target = fixture.target();
    target.user = "rob@corp.example.com".into();
    let client = RdpClient::connect(target, answers.clone(), None).expect("connect");
    assert_eq!(client.credentials().0, "rob@corp.example.com");
    assert_eq!(answers.password_questions.load(Ordering::SeqCst), 2);
    assert_eq!(
        answers.retries.load(Ordering::SeqCst),
        1,
        "the wrong one, refused in both forms, asked again"
    );
}

#[test]
fn the_computers_pointer_arrives_at_the_size_it_was_sent() {
    // At 200% Windows sends 64-pixel pointers, which the client must keep
    // as they are: how large to draw them is the screen's business.
    let fixture = Fixture::start(Options::default());
    let answers = Answers::new(true, &["pass"]);
    let mut client = RdpClient::connect(fixture.target(), answers, None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(30)).unwrap();
    let cursor = client.cursor().expect("a pointer");
    let side = lynxrdp_rdp_testserver::POINTER_SIZE;
    assert_eq!(
        (cursor.width, cursor.height, cursor.hot_x, cursor.hot_y),
        (side, side, 0, 0)
    );
    assert!(
        cursor.argb.iter().all(|&p| p == 0xff00_ff00),
        "solid green, opaque"
    );
}

//! The VNC client against the VNC test server: signing in as a Mac, with a
//! VNC password and with none, the picture in each encoding, input, the
//! clipboard, the pointer, and resizing.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lynxrdp_vnc::{
    Button, Input, PasswordAnswer, PasswordQuestionAnswer, Questions, VncClient, VncEvent,
    VncTarget,
};
use lynxrdp_vnc_testserver::{Auth, Encoding, Observed, Options, Server};
use zeroize::Zeroizing;

/// Answers the password question from a script of answers, and counts.
struct Answers {
    /// (account, password) in turn; the account is used only for a Mac.
    script: Mutex<Vec<(&'static str, &'static str)>>,
    asked: AtomicUsize,
    retries: AtomicUsize,
    /// What each question's `account` was.
    accounts: Mutex<Vec<Option<String>>>,
}

impl Answers {
    fn new(script: &[(&'static str, &'static str)]) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(script.iter().rev().copied().collect()),
            asked: AtomicUsize::new(0),
            retries: AtomicUsize::new(0),
            accounts: Mutex::new(Vec::new()),
        })
    }
}

impl Questions for Answers {
    fn password(
        &self,
        _endpoint: &str,
        account: Option<&str>,
        retry: bool,
    ) -> Option<PasswordQuestionAnswer> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if retry {
            self.retries.fetch_add(1, Ordering::SeqCst);
        }
        self.accounts
            .lock()
            .unwrap()
            .push(account.map(str::to_string));
        let (user, password) = self.script.lock().unwrap().pop()?;
        Some(PasswordQuestionAnswer {
            account: account.map(|_| user.to_string()),
            answer: PasswordAnswer {
                password: Zeroizing::new(password.to_string()),
                remember: false,
            },
        })
    }
}

struct Fixture {
    server: Server,
}

impl Fixture {
    fn start(options: Options) -> Self {
        Self {
            server: Server::start(options).unwrap(),
        }
    }

    fn target(&self) -> VncTarget {
        let mut target = VncTarget::new("127.0.0.1");
        target.port = self.server.addr().port();
        target.timeout = Duration::from_secs(20);
        target
    }
}

fn close(a: u32, b: [u8; 3]) -> bool {
    let c = a.to_be_bytes();
    c[1..]
        .iter()
        .zip(b)
        .all(|(&x, y)| (i32::from(x) - i32::from(y)).abs() <= 12)
}

fn wait_for_pattern(client: &mut VncClient, timeout: Duration) -> Result<(), String> {
    wait_for_pattern_at(client, (1024, 768), timeout)
}

/// The pattern, filling a desktop of `size`: red near its left edge, blue
/// near its right.
fn wait_for_pattern_at(
    client: &mut VncClient,
    size: (u32, u32),
    timeout: Duration,
) -> Result<(), String> {
    let (left_x, right_x, y) = (100, size.0 - 124, size.1 - 100);
    let deadline = Instant::now() + timeout;
    let mut frames = 0;
    while Instant::now() < deadline {
        if let Some(event) = client.poll_event(Duration::from_millis(100)) {
            match event {
                VncEvent::Frame { .. } => frames += 1,
                VncEvent::Disconnected(reason) => return Err(format!("disconnected: {reason}")),
                _ => {}
            }
        }
        let fb = client.framebuffer();
        if (fb.width(), fb.height()) == size {
            let (left, right) = (fb.get(left_x, y), fb.get(right_x, y));
            if close(left, lynxrdp_vnc_testserver::RED)
                && close(right, lynxrdp_vnc_testserver::BLUE)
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
        fb.get(left_x.min(fb.width() - 1), y.min(fb.height() - 1)),
        fb.get(right_x.min(fb.width() - 1), y.min(fb.height() - 1)),
    ))
}

/// Where the white square is along the top, if it is there.
fn square_x(client: &VncClient) -> Option<u32> {
    let fb = client.framebuffer();
    let y = u32::from(lynxrdp_vnc_testserver::SQUARE_TOP) + 10;
    (0..fb.width()).find(|&x| close(fb.get(x, y), lynxrdp_vnc_testserver::WHITE))
}

/// The pattern's square moves: the picture is live, not one frame.
fn moves(client: &mut VncClient) -> bool {
    let first = square_x(client);
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        client.poll_event(Duration::from_millis(100));
        if square_x(client).is_some() && square_x(client) != first {
            return true;
        }
    }
    false
}

fn apple() -> Options {
    Options {
        auth: Auth::Apple,
        user: "rob".into(),
        password: "pass".into(),
        ..Options::default()
    }
}

#[test]
fn a_mac_signs_in_with_its_account_and_password_and_the_desktop_draws() {
    let fixture = Fixture::start(apple());
    let answers = Answers::new(&[("rob", "pass")]);
    let mut client = VncClient::connect(fixture.target(), answers.clone(), None).expect("connect");
    assert_eq!(
        client.size(),
        (1024, 768),
        "the size as soon as connect returns"
    );
    wait_for_pattern(&mut client, Duration::from_secs(20)).unwrap();
    assert!(moves(&mut client), "the picture is live");
    assert!(client.is_mac());
    assert_eq!(client.credentials().0, "rob");
    assert_eq!(client.credentials().1.as_str(), "pass");
    assert_eq!(client.server_name(), "LynxRDP test Mac");
    assert_eq!(
        *answers.accounts.lock().unwrap(),
        [Some(String::new())],
        "asked once, for an account and a password"
    );
    let signed_in = fixture.server.wait_for(Duration::from_secs(5), |o| {
        matches!(o, Observed::SignedIn { .. })
    });
    assert_eq!(
        signed_in,
        Some(Observed::SignedIn {
            method: "apple".into(),
            user: "rob".into()
        })
    );
}

#[test]
fn a_known_mac_account_is_offered_for_the_password() {
    let fixture = Fixture::start(apple());
    let answers = Answers::new(&[("rob", "pass")]);
    let mut target = fixture.target();
    target.account = "rob".into();
    let client = VncClient::connect(target, answers.clone(), None).expect("connect");
    assert_eq!(
        *answers.accounts.lock().unwrap(),
        [Some(String::from("rob"))]
    );
    assert!(client.is_mac());
}

#[test]
fn a_wrong_mac_password_is_asked_again_with_the_account() {
    let fixture = Fixture::start(apple());
    let answers = Answers::new(&[("rob", "nope"), ("rob", "pass")]);
    let client = VncClient::connect(fixture.target(), answers.clone(), None).expect("connect");
    assert_eq!(answers.asked.load(Ordering::SeqCst), 2);
    assert_eq!(answers.retries.load(Ordering::SeqCst), 1);
    assert_eq!(
        answers.accounts.lock().unwrap()[1],
        Some(String::from("rob")),
        "the account as last given"
    );
    assert_eq!(client.credentials().1.as_str(), "pass");
    assert!(fixture
        .server
        .wait_for(
            Duration::from_secs(5),
            |o| matches!(o, Observed::Refused { method } if method == "apple")
        )
        .is_some());
}

#[test]
fn a_vnc_password_is_asked_for_without_an_account() {
    let fixture = Fixture::start(Options::default());
    let answers = Answers::new(&[("", "pass")]);
    let mut client = VncClient::connect(fixture.target(), answers.clone(), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(20)).unwrap();
    assert!(!client.is_mac());
    assert_eq!(client.credentials().0, "");
    assert_eq!(
        *answers.accounts.lock().unwrap(),
        [None],
        "no account field"
    );
}

#[test]
fn a_server_with_no_password_asks_nothing() {
    let fixture = Fixture::start(Options {
        auth: Auth::None,
        ..Options::default()
    });
    let answers = Answers::new(&[]);
    let mut client = VncClient::connect(fixture.target(), answers.clone(), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(20)).unwrap();
    assert_eq!(answers.asked.load(Ordering::SeqCst), 0);
}

#[test]
fn a_given_password_is_used_without_asking_and_a_wrong_one_is_asked_for() {
    let fixture = Fixture::start(Options::default());
    let answers = Answers::new(&[]);
    let mut target = fixture.target();
    target.password = Some(Zeroizing::new("pass".into()));
    VncClient::connect(target.clone(), answers.clone(), None).expect("connect");
    assert_eq!(answers.asked.load(Ordering::SeqCst), 0);

    let answers = Answers::new(&[("", "pass")]);
    target.password = Some(Zeroizing::new("stale".into()));
    VncClient::connect(target, answers.clone(), None).expect("connect");
    assert_eq!(answers.asked.load(Ordering::SeqCst), 1);
    assert_eq!(
        answers.retries.load(Ordering::SeqCst),
        1,
        "told the last was refused"
    );
}

#[test]
fn three_refused_passwords_give_up_and_a_cancel_cancels() {
    let fixture = Fixture::start(Options::default());
    let answers = Answers::new(&[("", "a"), ("", "b"), ("", "c"), ("", "pass")]);
    let error = VncClient::connect(fixture.target(), answers.clone(), None).unwrap_err();
    assert!(error.to_string().contains("three times"), "{error:#}");
    assert_eq!(answers.asked.load(Ordering::SeqCst), 3);

    let error = VncClient::connect(fixture.target(), Answers::new(&[]), None).unwrap_err();
    assert!(error.is::<lynxrdp_vnc::Cancelled>(), "{error:#}");
}

#[test]
fn the_picture_draws_in_each_encoding() {
    for encoding in [Encoding::Raw, Encoding::Zrle, Encoding::Tight] {
        let fixture = Fixture::start(Options {
            auth: Auth::None,
            encoding: Some(encoding),
            ..Options::default()
        });
        let mut client =
            VncClient::connect(fixture.target(), Answers::new(&[]), None).expect("connect");
        wait_for_pattern(&mut client, Duration::from_secs(20))
            .unwrap_or_else(|e| panic!("{encoding:?}: {e}"));
        assert!(moves(&mut client), "{encoding:?}: the picture is live");
        assert_eq!(
            fixture
                .server
                .wait_for(Duration::from_secs(5), |o| matches!(
                    o,
                    Observed::Picture(_)
                )),
            Some(Observed::Picture(encoding)),
        );
    }
}

/// Three monitors side by side, as a TightVNC server on Windows serves them,
/// and a 6K display: more pixels than one 4K screen, which vnc-rs refuses as
/// published.
#[test]
fn a_desktop_bigger_than_a_4k_screen_draws_to_its_edges() {
    for (size, encoding) in [
        ((7280, 1440), Encoding::Tight),
        ((7280, 1440), Encoding::Zrle),
        ((7280, 1440), Encoding::Raw),
        ((6016, 3384), Encoding::Tight),
    ] {
        let fixture = Fixture::start(Options {
            auth: Auth::Password,
            password: "pass".into(),
            width: size.0,
            height: size.1,
            fps: 2,
            encoding: Some(encoding),
            ..Options::default()
        });
        let mut client = VncClient::connect(fixture.target(), Answers::new(&[("", "pass")]), None)
            .unwrap_or_else(|e| panic!("{size:?} {encoding:?}: {e:#}"));
        let size = (u32::from(size.0), u32::from(size.1));
        assert_eq!(client.size(), size);
        wait_for_pattern_at(&mut client, size, Duration::from_secs(60))
            .unwrap_or_else(|e| panic!("{size:?} {encoding:?}: {e}"));
    }
}

#[test]
fn a_desktop_too_big_to_show_is_refused_with_its_size() {
    let fixture = Fixture::start(Options {
        auth: Auth::None,
        width: 20_000,
        height: 1_000,
        fps: 1,
        ..Options::default()
    });
    let error = VncClient::connect(fixture.target(), Answers::new(&[]), None).unwrap_err();
    assert!(format!("{error:#}").contains("20000x1000"), "{error:#}");
}

#[test]
fn keys_the_pointer_buttons_and_wheel_reach_the_server() {
    let fixture = Fixture::start(Options {
        auth: Auth::None,
        ..Options::default()
    });
    let mut client =
        VncClient::connect(fixture.target(), Answers::new(&[]), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(20)).unwrap();
    client
        .input(vec![
            Input::Key {
                keysym: 0x61,
                down: true,
            },
            Input::Key {
                keysym: 0x61,
                down: false,
            },
            Input::Key {
                keysym: 0xffe9,
                down: true,
            },
            Input::Pointer { x: 300, y: 200 },
            Input::Button {
                button: Button::Left,
                down: true,
            },
            Input::Button {
                button: Button::Left,
                down: false,
            },
            Input::Wheel {
                vertical: 1,
                horizontal: 0,
            },
            Input::Wheel {
                vertical: 0,
                horizontal: -1,
            },
        ])
        .unwrap();
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while seen.len() < 10 && Instant::now() < deadline {
        if let Some(o) = fixture.server.wait_for(Duration::from_millis(200), |o| {
            matches!(o, Observed::Key { .. } | Observed::Pointer { .. })
        }) {
            seen.push(o);
        }
    }
    let pointer = |buttons| Observed::Pointer {
        x: 300,
        y: 200,
        buttons,
    };
    assert_eq!(
        seen,
        [
            Observed::Key {
                keysym: 0x61,
                down: true
            },
            Observed::Key {
                keysym: 0x61,
                down: false
            },
            Observed::Key {
                keysym: 0xffe9,
                down: true
            },
            pointer(0),
            pointer(1),
            pointer(0),
            pointer(16),
            pointer(0),
            pointer(32),
            pointer(0),
        ],
        "keys as keysyms, left as 1, a notch down as button 5 and left as 6"
    );
}

#[test]
fn clipboard_text_goes_both_ways_in_ascii() {
    let fixture = Fixture::start(Options {
        auth: Auth::None,
        ..Options::default()
    });
    let mut client =
        VncClient::connect(fixture.target(), Answers::new(&[]), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(20)).unwrap();

    fixture.server.copy("copied on the server");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut copied = None;
    while copied.is_none() && Instant::now() < deadline {
        if let Some(VncEvent::Clipboard(text)) = client.poll_event(Duration::from_millis(100)) {
            copied = Some(text);
        }
    }
    assert_eq!(copied.as_deref(), Some("copied on the server"));

    client.set_clipboard("copied here").unwrap();
    assert_eq!(
        fixture
            .server
            .wait_for(Duration::from_secs(5), |o| matches!(
                o,
                Observed::Clipboard(_)
            )),
        Some(Observed::Clipboard("copied here".into()))
    );
    client.set_clipboard("naïve 5 €").unwrap();
    assert_eq!(
        fixture
            .server
            .wait_for(Duration::from_secs(5), |o| matches!(
                o,
                Observed::Clipboard(_)
            )),
        Some(Observed::Clipboard("na?ve 5 ?".into()))
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut told = false;
    while !told && Instant::now() < deadline {
        told = matches!(
            client.poll_event(Duration::from_millis(100)),
            Some(VncEvent::Notice(_))
        );
    }
    assert!(told, "the user is told what could not be copied");
}

#[test]
fn the_pointers_shape_arrives() {
    let fixture = Fixture::start(Options {
        auth: Auth::None,
        ..Options::default()
    });
    let mut client =
        VncClient::connect(fixture.target(), Answers::new(&[]), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(20)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while client.cursor().is_none() && Instant::now() < deadline {
        client.poll_event(Duration::from_millis(100));
    }
    let cursor = client.cursor().expect("a pointer").clone();
    let side = lynxrdp_vnc_testserver::CURSOR_SIZE;
    let (hx, hy) = lynxrdp_vnc_testserver::CURSOR_HOTSPOT;
    assert_eq!(
        (cursor.width, cursor.height, cursor.hot_x, cursor.hot_y),
        (side, side, hx, hy)
    );
    assert!(
        cursor.argb.iter().all(|&p| p == 0xff00_ff00),
        "opaque green"
    );
}

#[test]
fn a_server_that_resizes_follows_and_a_mac_keeps_its_size() {
    let fixture = Fixture::start(Options {
        auth: Auth::None,
        resizable: true,
        ..Options::default()
    });
    let mut client =
        VncClient::connect(fixture.target(), Answers::new(&[]), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(20)).unwrap();
    assert!(client.can_resize());
    client.resize(1280, 720).unwrap();
    assert_eq!(
        fixture
            .server
            .wait_for(Duration::from_secs(10), |o| matches!(
                o,
                Observed::Layout { .. }
            )),
        Some(Observed::Layout {
            width: 1280,
            height: 720
        })
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut resized = false;
    while !resized && Instant::now() < deadline {
        resized = matches!(
            client.poll_event(Duration::from_millis(100)),
            Some(VncEvent::Resized {
                width: 1280,
                height: 720
            })
        );
    }
    assert!(resized);
    assert_eq!(client.size(), (1280, 720));

    let mac = Fixture::start(apple());
    let mut client =
        VncClient::connect(mac.target(), Answers::new(&[("rob", "pass")]), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(20)).unwrap();
    assert!(!client.can_resize(), "a Mac's screen is its own size");
    client.resize(1280, 720).unwrap();
    assert!(mac
        .server
        .wait_for(Duration::from_secs(2), |o| matches!(
            o,
            Observed::Layout { .. }
        ))
        .is_none());
    assert_eq!(client.size(), (1024, 768));
}

#[test]
fn a_size_asked_for_at_the_start_is_asked_of_a_server_that_resizes() {
    let fixture = Fixture::start(Options {
        auth: Auth::None,
        resizable: true,
        ..Options::default()
    });
    let mut target = fixture.target();
    target.width = 1600;
    target.height = 900;
    let _client = VncClient::connect(target, Answers::new(&[]), None).expect("connect");
    assert_eq!(
        fixture
            .server
            .wait_for(Duration::from_secs(10), |o| matches!(
                o,
                Observed::Layout { .. }
            )),
        Some(Observed::Layout {
            width: 1600,
            height: 900
        })
    );
}

#[test]
fn disconnecting_ends_the_session() {
    let fixture = Fixture::start(Options {
        auth: Auth::None,
        ..Options::default()
    });
    let mut client =
        VncClient::connect(fixture.target(), Answers::new(&[]), None).expect("connect");
    wait_for_pattern(&mut client, Duration::from_secs(20)).unwrap();
    client.disconnect();
    assert_eq!(client.closed(), Some("Disconnected."));
    assert!(client.input(vec![Input::Pointer { x: 1, y: 1 }]).is_err());
}

#[test]
fn a_server_that_is_not_vnc_is_said_to_be_so() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            use std::io::Write;
            let mut stream = stream;
            let _ = stream.write_all(b"SSH-2.0-OpenSSH_9.9\r\n");
        }
    });
    let mut target = VncTarget::new("127.0.0.1");
    target.port = port;
    target.timeout = Duration::from_secs(5);
    let error = VncClient::connect(target, Answers::new(&[]), None).unwrap_err();
    assert!(
        format!("{error:#}").contains("not a VNC server"),
        "{error:#}"
    );
}

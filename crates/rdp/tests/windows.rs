//! The RDP client against a real Windows: this computer's own Remote
//! Desktop, signed in to with NLA as a local account.
//!
//! CI's `windows-rdp` job makes the account, turns Remote Desktop on with
//! NLA, and runs this with the account in `LYNXRDP_TEST_RDP_USER` and
//! `LYNXRDP_TEST_RDP_PASSWORD` -- WRHS's recipe. Anywhere else it is
//! ignored, and skips without those.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lynxrdp_rdp::{
    CertificateDetails, PasswordAnswer, PasswordQuestionAnswer, Questions, RdpClient, RdpEvent,
    RdpTarget,
};
use zeroize::Zeroizing;

struct Answers {
    password: String,
    certificates: Mutex<Vec<CertificateDetails>>,
}

impl Questions for Answers {
    fn password(
        &self,
        _endpoint: &str,
        _user: &str,
        retry: bool,
    ) -> Option<PasswordQuestionAnswer> {
        assert!(!retry, "Windows refused the password");
        Some(PasswordQuestionAnswer {
            user: None,
            answer: PasswordAnswer {
                password: Zeroizing::new(self.password.clone()),
                remember: false,
            },
        })
    }

    fn confirm_certificate(&self, details: &CertificateDetails) -> bool {
        self.certificates.lock().unwrap().push(details.clone());
        true
    }
}

/// Distinct colours in a sample of the framebuffer: a black or one-colour
/// screen is not a desktop.
fn colours(client: &RdpClient) -> usize {
    let fb = client.framebuffer();
    let mut seen = std::collections::HashSet::new();
    for y in (0..fb.height()).step_by(16) {
        for x in (0..fb.width()).step_by(16) {
            seen.insert(fb.get(x, y) & 0x00f0_f0f0);
        }
    }
    seen.len()
}

fn sessions() -> String {
    let out = std::process::Command::new("qwinsta")
        .output()
        .expect("qwinsta");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
#[ignore = "needs this computer's Remote Desktop and an account: CI's windows-rdp job"]
fn signs_in_to_windows_draws_the_desktop_and_resizes() {
    let (Ok(user), Ok(password)) = (
        std::env::var("LYNXRDP_TEST_RDP_USER"),
        std::env::var("LYNXRDP_TEST_RDP_PASSWORD"),
    ) else {
        eprintln!("skipped: LYNXRDP_TEST_RDP_USER and LYNXRDP_TEST_RDP_PASSWORD are not set");
        return;
    };
    let pins = tempfile::tempdir().unwrap();
    let mut target = RdpTarget::new("127.0.0.1", pins.path().join("rdp_hosts"));
    target.user = user.clone();
    target.width = 1280;
    target.height = 800;
    target.sound = false;
    target.timeout = Duration::from_secs(60);
    let answers = Arc::new(Answers {
        password,
        certificates: Mutex::new(Vec::new()),
    });
    let mut client = RdpClient::connect(target, answers.clone(), None).expect("NLA sign-in");
    let details = answers
        .certificates
        .lock()
        .unwrap()
        .first()
        .cloned()
        .expect("asked about the certificate");
    println!(
        "certificate: {} ({}), expires {}",
        details.subject, details.thumbprint, details.not_after
    );

    // The first sign-in of a new account makes its profile, which takes a
    // while on a CI machine.
    let started = Instant::now();
    let mut frames = 0;
    while colours(&client) <= 8 {
        assert!(
            started.elapsed() < Duration::from_secs(240),
            "no desktop after 4 minutes ({frames} frames)"
        );
        if let Some(event) = client.poll_event(Duration::from_millis(250)) {
            match event {
                RdpEvent::Frame { .. } => frames += 1,
                RdpEvent::Disconnected(reason) => panic!("disconnected: {reason}"),
                _ => {}
            }
        }
    }
    println!(
        "desktop drawn after {:?}, {frames} frames, {} colours",
        started.elapsed(),
        colours(&client)
    );
    let listed = sessions();
    let mine = listed
        .lines()
        .find(|line| line.to_lowercase().contains(&user.to_lowercase()));
    assert!(
        mine.is_some_and(|line| line.to_lowercase().contains("rdp-tcp") && line.contains("Active")),
        "an active Remote Desktop session for {user}:\n{listed}"
    );

    // Resizing follows the window, through Display Control.
    client.resize(1024, 768, 100).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut resized = false;
    while Instant::now() < deadline && !resized {
        if let Some(RdpEvent::Resized {
            width: 1024,
            height: 768,
        }) = client.poll_event(Duration::from_millis(250))
        {
            resized = true;
        }
    }
    assert!(resized, "Windows resized the session to 1024x768");

    client.disconnect();
    assert!(client.closed().is_some());
}

//! The VNC client against a real Mac's Screen Sharing, signed in to with an
//! account and its password (Apple's security type 30).
//!
//! Ignored unless asked for, since it needs a Mac with Screen Sharing on:
//!
//! ```text
//! LYNXRDP_TEST_MAC_ACCOUNT=you LYNXRDP_TEST_MAC_PASSWORD=... \
//!     [LYNXRDP_TEST_MAC_HOST=127.0.0.1] cargo test -p lynxrdp-vnc --test mac -- --ignored --nocapture
//! ```
//!
//! CI's `mac-vnc` job runs it against the runner's own Screen Sharing,
//! whose screen is blank: `LYNXRDP_TEST_MAC_BLANK_SCREEN` says so.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lynxrdp_vnc::{
    PasswordAnswer, PasswordQuestionAnswer, Questions, VncClient, VncEvent, VncTarget,
};
use zeroize::Zeroizing;

struct Account {
    password: String,
}

impl Questions for Account {
    fn password(
        &self,
        _: &str,
        account: Option<&str>,
        retry: bool,
    ) -> Option<PasswordQuestionAnswer> {
        assert!(!retry, "the Mac refused the account and password");
        Some(PasswordQuestionAnswer {
            account: account.map(str::to_string),
            answer: PasswordAnswer {
                password: Zeroizing::new(self.password.clone()),
                remember: false,
            },
        })
    }
}

#[test]
#[ignore = "needs a Mac with Screen Sharing on, and an account: see the module's documentation"]
fn signs_in_to_a_macs_screen_sharing_with_an_account() {
    let account = std::env::var("LYNXRDP_TEST_MAC_ACCOUNT").expect("LYNXRDP_TEST_MAC_ACCOUNT");
    let password = std::env::var("LYNXRDP_TEST_MAC_PASSWORD").expect("LYNXRDP_TEST_MAC_PASSWORD");
    let host = std::env::var("LYNXRDP_TEST_MAC_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let mut target = VncTarget::new(host);
    target.account = account.clone();
    target.timeout = Duration::from_secs(30);
    let started = Instant::now();
    let mut client = VncClient::connect(target, Arc::new(Account { password }), None)
        .expect("signing in to Screen Sharing");
    let (width, height) = client.size();
    println!(
        "signed in as {account} after {:?}: {width}x{height}, \"{}\"",
        started.elapsed(),
        client.server_name()
    );
    assert!(client.is_mac(), "a Mac, signed in to with an account");
    assert!(width >= 640 && height >= 480, "{width}x{height}");

    // The screen arrives: more than a handful of colours, as a desktop has.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut colours = 0;
    while colours < 8 && Instant::now() < deadline {
        if let Some(VncEvent::Disconnected(reason)) = client.poll_event(Duration::from_millis(200))
        {
            panic!("disconnected: {reason}");
        }
        let fb = client.framebuffer();
        let mut seen = HashSet::new();
        for y in (0..fb.height()).step_by(16) {
            for x in (0..fb.width()).step_by(16) {
                seen.insert(fb.get(x, y) & 0xffffff);
            }
        }
        colours = seen.len();
    }
    println!(
        "{colours} colours on the screen; resizes: {}",
        client.can_resize()
    );
    // A CI runner's Mac has no display of its own, and shows a blank
    // screen: there the sign-in and the screen's size are what is checked.
    if std::env::var_os("LYNXRDP_TEST_MAC_BLANK_SCREEN").is_none() {
        assert!(colours >= 8, "the screen arrived ({colours} colours)");
    }
    client.disconnect();
}

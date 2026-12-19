//! LynxRDP's Microsoft Remote Desktop client.
//!
//! It connects to a Windows computer's own Remote Desktop -- TCP, TLS with
//! the computer's certificate trusted on first use, then NLA -- and runs the
//! session: the desktop composited into a [`lynxrdp_proto::Framebuffer`]
//! the views already draw, the graphics pipeline with H.264 where the
//! platform can decode it, the pointer, keyboard and mouse input, resizing
//! with the window, clipboard text, and sound. It has no user interface:
//! the desktop client and the mobile core put its questions to the user.
//! See `SECURITY.md`, "Windows Remote Desktop".

mod certs;
mod clipboard;
mod h264;
mod input;
mod prompt;
mod session;
mod sound;
mod target;
mod tls;
#[cfg(target_vendor = "apple")]
mod vt;

pub use certs::{fingerprint, thumbprint, CertificatePins, PinCheck};
pub use h264::available as h264_available;
pub use input::{
    code_for_hid_usage, ctrl_alt_del, scancode, scancode_for_code, scancode_for_hid_usage, Button,
    Input,
};
pub use prompt::{CertificateDetails, PasswordAnswer, PasswordQuestionAnswer, Questions};
pub use session::{RdpClient, RdpEvent, Waker};
pub use target::{
    account_forms, endpoint, parse_destination, split_account, RdpTarget, DEFAULT_PORT,
};

/// The user declined a question: a certificate, or the password prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

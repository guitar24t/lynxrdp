//! LynxRDP's VNC client.
//!
//! It connects to a VNC server -- a Mac's Screen Sharing, signed in to with
//! the Mac account's name and password, or any other server with its VNC
//! password, or none -- directly or through an SSH connection, and runs the
//! session: the desktop in a [`lynxrdp_proto::Framebuffer`] the views
//! already draw, the pointer, keys as X keysyms, the mouse and wheel,
//! clipboard text, and resizing on servers that can. The RFB protocol is
//! vnc-rs's. It has no user interface: the desktop client and the mobile
//! core put its questions to the user. See `SECURITY.md`, "VNC".

mod prompt;
mod session;
mod target;

pub use prompt::{PasswordAnswer, PasswordQuestionAnswer, Questions};
pub use session::{Button, Input, VncClient, VncEvent, Waker};
pub use target::{endpoint, parse_destination, Via, VncTarget, DEFAULT_PORT};

/// The user declined a question: the password prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

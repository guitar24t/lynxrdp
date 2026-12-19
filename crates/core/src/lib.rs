//! The part of the LynxRDP client with no user interface: the protocol client
//! ([`connection`]), the way to the server ([`tunnel`]), and a remote
//! desktop of either kind, LynxRDP or Windows Remote Desktop ([`remote`]).
//!
//! It lives apart from the desktop client so the mobile apps can link it.
//! Nothing here may depend on a window system, a GUI toolkit or a desktop
//! clipboard: the desktop client re-exports these modules under their old
//! paths (`lynxrdp_client::connection`, `lynxrdp_client::tunnel`), and the
//! mobile core (`crates/mobile`) builds on them for iOS and Android.

/// Name reported to the server, unless the caller names itself (the mobile
/// apps do, so the server's log says which kind of client attached).
pub const CLIENT_NAME: &str = concat!("LynxRDP client/", env!("CARGO_PKG_VERSION"));

pub mod connection;
mod outbound;
pub mod remote;
pub mod terminal;
pub mod tunnel;

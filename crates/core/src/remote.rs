//! A remote desktop of any kind: a LynxRDP session, over SSH, a Windows
//! computer's own Remote Desktop, or a VNC server -- a Mac's Screen Sharing
//! or any other.
//!
//! The session window and the mobile core hold a [`Remote`] and call the
//! same methods on it whichever it is. What only a LynxRDP session can do --
//! file transfer, clipboard images and files, dropping files onto the
//! desktop -- does nothing, or says it cannot, on the others; the window
//! never offers it there, because they report only the features they have
//! in [`ServerInfo::features`], as a LynxRDP server does.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, MutexGuard};
use std::time::Duration;

use anyhow::{bail, Result};
use lynxrdp_proto::message::{button, features, CursorImage};
use lynxrdp_proto::{keysym, Framebuffer, Message};
use lynxrdp_rdp::{Button, Input, RdpClient, RdpEvent, RdpTarget, Waker};
use lynxrdp_vnc::{VncClient, VncEvent, VncTarget};

use crate::connection::{Client, ClientEvent, ConnectOptions, ServerInfo, Transfer};
use crate::terminal::{TerminalDialer, TerminalFramebuffer, TerminalRemote};
use crate::tunnel::{Endpoint, KillHandle};

/// A connected remote desktop.
// One per window, moved only when it is adopted: boxing the LynxRDP client
// to even the variants out would put a pointer in front of every call for
// nothing.
#[allow(clippy::large_enum_variant)]
pub enum Remote {
    Lynx(Client),
    Rdp(Box<RdpRemote>),
    Vnc(Box<VncRemote>),
    /// A terminal over SSH: a shell, or an rterm session.
    Terminal(Box<TerminalRemote>),
}

/// A VNC session, with what the window asks of every session.
pub struct VncRemote {
    client: VncClient,
    info: ServerInfo,
    frame_id: u64,
}

/// A Remote Desktop session, with what the window asks of every session.
pub struct RdpRemote {
    client: RdpClient,
    info: ServerInfo,
    frame_id: u64,
    /// Windows' display scaling, in percent, sent with every resize.
    scale: u32,
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lynx(client) => client.fmt(f),
            Self::Rdp(remote) => remote.client.fmt(f),
            Self::Vnc(remote) => remote.client.fmt(f),
            Self::Terminal(remote) => f.write_str(&remote.info().server_name),
        }
    }
}

/// The framebuffer, borrowed: a LynxRDP client owns its own, a Remote
/// Desktop session shares one with its session thread.
pub enum FramebufferRef<'a> {
    Borrowed(&'a Framebuffer),
    Locked(MutexGuard<'a, Framebuffer>),
    /// A terminal's picture, held with the terminal it belongs to.
    Terminal(TerminalFramebuffer<'a>),
}

impl Deref for FramebufferRef<'_> {
    type Target = Framebuffer;
    fn deref(&self) -> &Framebuffer {
        match self {
            Self::Borrowed(fb) => fb,
            Self::Locked(fb) => fb,
            Self::Terminal(fb) => fb,
        }
    }
}

impl From<Client> for Remote {
    fn from(client: Client) -> Self {
        Self::Lynx(client)
    }
}

impl Remote {
    /// A Remote Desktop session, resized at `scale` percent.
    pub fn rdp(client: RdpClient, scale: u32) -> Self {
        let info = ServerInfo {
            server_name: format!("Windows Remote Desktop at {}", client.endpoint()),
            features: features::LOCAL_CURSOR | features::CLIPBOARD | features::RESIZE,
            session_id: 0,
            username: client.credentials().0.to_string(),
        };
        Self::Rdp(Box::new(RdpRemote {
            client,
            info,
            frame_id: 0,
            scale,
        }))
    }

    /// A VNC session. Its features gain [`features::RESIZE`] once the
    /// server says it resizes on request; a Mac's never does.
    pub fn vnc(client: VncClient) -> Self {
        let kind = if client.is_mac() {
            "Screen Sharing"
        } else {
            "VNC"
        };
        let mut info = ServerInfo {
            server_name: format!("{kind} at {}", client.endpoint()),
            features: features::LOCAL_CURSOR | features::CLIPBOARD,
            session_id: 0,
            username: client.credentials().0.to_string(),
        };
        if client.can_resize() {
            info.features |= features::RESIZE;
        }
        Self::Vnc(Box::new(VncRemote {
            client,
            info,
            frame_id: 0,
        }))
    }

    pub fn is_rdp(&self) -> bool {
        matches!(self, Self::Rdp(_))
    }

    pub fn is_vnc(&self) -> bool {
        matches!(self, Self::Vnc(_))
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Terminal(_))
    }

    pub fn terminal(&self) -> Option<&TerminalRemote> {
        match self {
            Self::Terminal(remote) => Some(remote),
            _ => None,
        }
    }

    pub fn vnc_client(&self) -> Option<&VncClient> {
        match self {
            Self::Vnc(remote) => Some(&remote.client),
            _ => None,
        }
    }

    /// The LynxRDP client, for what only it does.
    pub fn lynx(&self) -> Option<&Client> {
        match self {
            Self::Lynx(client) => Some(client),
            Self::Rdp(_) | Self::Vnc(_) | Self::Terminal(_) => None,
        }
    }

    pub fn lynx_mut(&mut self) -> Option<&mut Client> {
        match self {
            Self::Lynx(client) => Some(client),
            Self::Rdp(_) | Self::Vnc(_) | Self::Terminal(_) => None,
        }
    }

    /// The Remote Desktop session, for what only it does.
    pub fn rdp_client(&self) -> Option<&RdpClient> {
        match self {
            Self::Lynx(_) | Self::Vnc(_) | Self::Terminal(_) => None,
            Self::Rdp(remote) => Some(&remote.client),
        }
    }

    pub fn info(&self) -> &ServerInfo {
        match self {
            Self::Lynx(client) => client.info(),
            Self::Rdp(remote) => &remote.info,
            Self::Vnc(remote) => &remote.info,
            Self::Terminal(remote) => remote.info(),
        }
    }

    pub fn framebuffer(&self) -> FramebufferRef<'_> {
        match self {
            Self::Lynx(client) => FramebufferRef::Borrowed(client.framebuffer()),
            Self::Rdp(remote) => FramebufferRef::Locked(remote.client.framebuffer()),
            Self::Vnc(remote) => FramebufferRef::Locked(remote.client.framebuffer()),
            Self::Terminal(remote) => FramebufferRef::Terminal(remote.framebuffer()),
        }
    }

    pub fn size(&self) -> (u32, u32) {
        match self {
            Self::Lynx(client) => client.size(),
            Self::Rdp(remote) => remote.client.size(),
            Self::Vnc(remote) => remote.client.size(),
            Self::Terminal(remote) => remote.size(),
        }
    }

    pub fn cursor(&self) -> Option<&CursorImage> {
        match self {
            Self::Lynx(client) => client.cursor(),
            Self::Rdp(remote) => remote.client.cursor(),
            Self::Vnc(remote) => remote.client.cursor(),
            // The system's own pointer, over text.
            Self::Terminal(_) => None,
        }
    }

    pub fn closed(&self) -> Option<&str> {
        match self {
            Self::Lynx(client) => client.closed(),
            Self::Rdp(remote) => remote.client.closed(),
            Self::Vnc(remote) => remote.client.closed(),
            Self::Terminal(remote) => remote.closed(),
        }
    }

    /// How long the server has been silent. Windows sends nothing while the
    /// desktop is still, and there is no ping to ask it, so a Remote Desktop
    /// session never reports silence: a lost connection shows up as an
    /// error instead.
    pub fn quiet_for(&self) -> Duration {
        match self {
            Self::Lynx(client) => client.quiet_for(),
            Self::Rdp(_) | Self::Vnc(_) | Self::Terminal(_) => Duration::ZERO,
        }
    }

    /// Send a message, in LynxRDP's vocabulary. A Remote Desktop session
    /// takes the input, resize and clipboard messages and ignores the rest.
    pub fn send(&self, msg: &Message) -> Result<()> {
        match self {
            Self::Lynx(client) => client.send(msg),
            Self::Rdp(remote) => remote.send(msg),
            Self::Vnc(remote) => remote.send(msg),
            Self::Terminal(remote) => remote.send(msg),
        }
    }

    /// A key, by the physical key pressed (its W3C code name, as winit's
    /// `KeyCode` prints) and the keysym it typed. LynxRDP and VNC send the
    /// keysym; Remote Desktop sends the physical key's scancode, so Windows
    /// applies its own keyboard layout, and falls back to the keysym for a
    /// key it cannot place.
    pub fn key(&self, physical: Option<&str>, keysym: u32, down: bool) -> Result<()> {
        match self {
            Self::Lynx(client) => client.send(&Message::KeyEvent { keysym, down }),
            Self::Vnc(remote) => remote
                .client
                .input(vec![lynxrdp_vnc::Input::Key { keysym, down }]),
            Self::Terminal(remote) => remote.key(keysym, down),
            Self::Rdp(remote) => {
                match physical
                    .and_then(lynxrdp_rdp::scancode_for_code)
                    .or_else(|| scancode_for_keysym(keysym))
                    .or_else(|| {
                        physical
                            .is_none()
                            .then(|| scancode_for_letter(keysym))
                            .flatten()
                    }) {
                    Some(scancode) => remote.client.input(vec![Input::Key { scancode, down }]),
                    // A character with no key to send it by: type it.
                    None if down => match keysym::char_from_keysym(keysym) {
                        Some(c) => remote.client.input(vec![Input::Text(c.to_string())]),
                        None => Ok(()),
                    },
                    None => Ok(()),
                }
            }
        }
    }

    /// Text from a software keyboard or an input method: characters, not
    /// keys.
    pub fn type_text(&self, text: &str) -> Result<()> {
        match self {
            Self::Lynx(client) => client.type_text(text),
            Self::Rdp(remote) => remote.client.input(vec![Input::Text(text.to_string())]),
            // VNC has no text, only keys: each character is pressed and
            // released as its keysym, as LynxRDP's client types.
            Self::Vnc(remote) => remote.client.input(
                text.chars()
                    .flat_map(|c| {
                        let keysym = keysym::keysym_from_char(c);
                        [true, false].map(|down| lynxrdp_vnc::Input::Key { keysym, down })
                    })
                    .collect(),
            ),
            Self::Terminal(remote) => remote.type_text(text),
        }
    }

    /// Ask for the whole screen again. Remote Desktop repaints on its own
    /// after a resize or reconnection, and a VNC session asks for changes
    /// all the time, so there it asks nothing.
    pub fn request_refresh(&self) -> Result<()> {
        match self {
            Self::Lynx(client) => client.request_refresh(),
            Self::Rdp(_) | Self::Vnc(_) => Ok(()),
            Self::Terminal(remote) => {
                remote.request_refresh();
                Ok(())
            }
        }
    }

    /// Ctrl+Alt+Del, which Windows answers with its security screen.
    pub fn ctrl_alt_del(&self) -> Result<()> {
        match self {
            Self::Rdp(remote) => remote.client.input(lynxrdp_rdp::ctrl_alt_del()),
            // The three keys, for a Windows or Linux machine behind VNC.
            Self::Vnc(remote) => {
                let keys = [keysym::CONTROL_L, keysym::ALT_L, keysym::DELETE];
                let press = keys.map(|keysym| lynxrdp_vnc::Input::Key { keysym, down: true });
                let release = keys.map(|keysym| lynxrdp_vnc::Input::Key {
                    keysym,
                    down: false,
                });
                remote
                    .client
                    .input(press.into_iter().chain(release.into_iter().rev()).collect())
            }
            Self::Lynx(_) => bail!("Ctrl+Alt+Del is sent as keys to a LynxRDP session"),
            Self::Terminal(_) => bail!("a terminal has no Ctrl+Alt+Del"),
        }
    }

    /// Windows' display scaling for later resizes, in percent.
    pub fn set_scale(&mut self, scale: u32) {
        match self {
            Self::Rdp(remote) => remote.scale = scale,
            // A terminal draws its text at the display's size.
            Self::Terminal(remote) => remote.set_scale(scale),
            _ => {}
        }
    }

    pub fn poll_event(&mut self, timeout: Duration) -> Result<Option<ClientEvent>> {
        match self {
            Self::Lynx(client) => client.poll_event(timeout),
            Self::Rdp(remote) => Ok(remote.client.poll_event(timeout).map(|e| remote.event(e))),
            Self::Vnc(remote) => Ok(remote.client.poll_event(timeout).map(|e| remote.event(e))),
            Self::Terminal(remote) => Ok(remote.poll_event(timeout)),
        }
    }

    pub fn try_event(&mut self) -> Result<Option<ClientEvent>> {
        match self {
            Self::Lynx(client) => client.try_event(),
            Self::Rdp(remote) => Ok(remote.client.try_event().map(|e| remote.event(e))),
            Self::Vnc(remote) => Ok(remote.client.try_event().map(|e| remote.event(e))),
            Self::Terminal(remote) => Ok(remote.try_event()),
        }
    }

    pub fn has_pending_events(&self) -> bool {
        match self {
            Self::Lynx(client) => client.has_pending_events(),
            Self::Rdp(remote) => remote.client.has_pending_events(),
            Self::Vnc(remote) => remote.client.has_pending_events(),
            Self::Terminal(remote) => remote.has_pending_events(),
        }
    }

    /// Measure the round trip; nothing to do for Remote Desktop or VNC.
    pub fn ping(&mut self) -> Result<()> {
        match self {
            Self::Lynx(client) => client.ping(),
            Self::Rdp(_) | Self::Vnc(_) | Self::Terminal(_) => Ok(()),
        }
    }

    /// End the connection, saying goodbye. The desktop stays running.
    pub fn disconnect(&mut self, reason: &str) {
        match self {
            Self::Lynx(client) => client.disconnect(reason),
            Self::Rdp(remote) => remote.client.disconnect(),
            Self::Vnc(remote) => remote.client.disconnect(),
            Self::Terminal(remote) => remote.disconnect(),
        }
    }

    /// Give up on a connection already lost, without writing to it.
    pub fn abandon(&mut self, reason: &str) {
        match self {
            Self::Lynx(client) => client.abandon(reason),
            Self::Rdp(remote) => remote.client.disconnect(),
            Self::Vnc(remote) => remote.client.disconnect(),
            Self::Terminal(remote) => remote.disconnect(),
        }
    }

    // What only a LynxRDP session does. On Remote Desktop these do nothing,
    // or say they cannot; the window does not offer them there.

    pub fn cancel_transfer(&mut self, id: u64) {
        if let Self::Lynx(client) = self {
            client.cancel_transfer(id);
        }
    }

    pub fn transfer_details(&self) -> Vec<Transfer> {
        self.lynx()
            .map(Client::transfer_details)
            .unwrap_or_default()
    }

    pub fn transfer_rows(&self) -> Vec<(u64, String)> {
        self.lynx().map(Client::transfer_rows).unwrap_or_default()
    }

    pub fn transfer_progress(&self, id: u64) -> Option<(u64, u64)> {
        self.lynx()?.transfer_progress(id)
    }

    pub fn is_clipboard_transfer(&self, id: u64) -> bool {
        self.lynx()
            .is_some_and(|client| client.is_clipboard_transfer(id))
    }

    pub fn request_file(&mut self, remote: &str, local: PathBuf) -> Result<u64> {
        self.request_file_with_overwrite(remote, local, false)
    }

    pub fn request_file_with_overwrite(
        &mut self,
        remote: &str,
        local: PathBuf,
        replace: bool,
    ) -> Result<u64> {
        match self {
            Self::Lynx(client) => client.request_file_with_overwrite(remote, local, replace),
            Self::Rdp(_) => bail!("files cannot be copied over Remote Desktop yet"),
            Self::Vnc(_) => bail!("files cannot be copied over VNC"),
            Self::Terminal(_) => bail!("files cannot be copied to a terminal yet"),
        }
    }

    pub fn send_file_with_overwrite(
        &mut self,
        local: &Path,
        dest: &str,
        replace: bool,
    ) -> Result<u64> {
        match self {
            Self::Lynx(client) => client.send_file_with_overwrite(local, dest, replace),
            Self::Rdp(_) => bail!("files cannot be copied over Remote Desktop yet"),
            Self::Vnc(_) => bail!("files cannot be copied over VNC"),
            Self::Terminal(_) => bail!("files cannot be copied to a terminal yet"),
        }
    }

    pub fn offer_clipboard_image(&mut self, png: Vec<u8>) -> Result<()> {
        match self {
            Self::Lynx(client) => client.offer_clipboard_image(png),
            Self::Rdp(_) | Self::Vnc(_) | Self::Terminal(_) => Ok(()),
        }
    }

    pub fn offer_clipboard_files(&mut self, paths: &[PathBuf]) -> Result<()> {
        match self {
            Self::Lynx(client) => client.offer_clipboard_files(paths),
            Self::Rdp(_) | Self::Vnc(_) | Self::Terminal(_) => Ok(()),
        }
    }

    pub fn clear_clipboard_files(&mut self) {
        if let Self::Lynx(client) = self {
            client.clear_clipboard_files();
        }
    }

    pub fn drop_files(&mut self, files: &[(PathBuf, String)], x: u16, y: u16) -> Result<u64> {
        match self {
            Self::Lynx(client) => client.drop_files(files, x, y),
            Self::Rdp(_) => bail!("files cannot be dropped onto a Remote Desktop yet"),
            Self::Vnc(_) => bail!("files cannot be dropped onto a VNC desktop"),
            Self::Terminal(_) => bail!("files cannot be dropped onto a terminal"),
        }
    }

    pub fn clear_drop_files(&mut self) {
        if let Self::Lynx(client) = self {
            client.clear_drop_files();
        }
    }
}

impl RdpRemote {
    fn send(&self, msg: &Message) -> Result<()> {
        let input = match msg {
            Message::PointerMotion { x, y } => Input::PointerMove { x: *x, y: *y },
            Message::PointerButton { button: b, down } => {
                let button = match *b {
                    button::LEFT => Button::Left,
                    button::MIDDLE => Button::Middle,
                    button::RIGHT => Button::Right,
                    button::BACK => Button::X1,
                    button::FORWARD => Button::X2,
                    _ => return Ok(()),
                };
                Input::Button {
                    button,
                    down: *down,
                }
            }
            // LynxRDP counts notches, down positive; Windows counts 120 to a
            // notch, up positive.
            Message::Scroll { dx, dy } => Input::Wheel {
                vertical: dy.saturating_mul(-120),
                horizontal: dx.saturating_mul(120),
            },
            Message::KeyEvent { keysym, down } => {
                return match scancode_for_keysym(*keysym) {
                    Some(scancode) => self.client.input(vec![Input::Key {
                        scancode,
                        down: *down,
                    }]),
                    None => Ok(()),
                }
            }
            Message::ResizeRequest { width, height } => {
                return self
                    .client
                    .resize(u32::from(*width), u32::from(*height), self.scale);
            }
            Message::ClipboardText { text } => return self.client.set_clipboard(text),
            _ => return Ok(()),
        };
        self.client.input(vec![input])
    }

    fn event(&mut self, event: RdpEvent) -> ClientEvent {
        match event {
            RdpEvent::Frame { dirty } => {
                self.frame_id += 1;
                ClientEvent::Frame {
                    frame_id: self.frame_id,
                    dirty,
                }
            }
            RdpEvent::Resized { width, height } => ClientEvent::Resized { width, height },
            RdpEvent::Cursor(cursor) => ClientEvent::Cursor(cursor),
            RdpEvent::CursorPosition { x, y } => ClientEvent::CursorPosition(x, y),
            RdpEvent::Clipboard(text) => ClientEvent::Clipboard(text),
            RdpEvent::Notice(text) => ClientEvent::Notice(text),
            RdpEvent::Disconnected(reason) => ClientEvent::Disconnected(reason),
        }
    }
}

/// The scancode of a key named by keysym, for the keys a keysym names
/// without ambiguity: modifiers, editing and navigation keys, F-keys. A
/// character's keysym has none, because which key types it depends on the
/// layout.
fn scancode_for_keysym(ks: u32) -> Option<u16> {
    let code = match ks {
        keysym::BACKSPACE => "Backspace",
        keysym::TAB | keysym::ISO_LEFT_TAB => "Tab",
        keysym::RETURN => "Enter",
        keysym::PAUSE => "Pause",
        keysym::SCROLL_LOCK => "ScrollLock",
        keysym::ESCAPE => "Escape",
        keysym::DELETE => "Delete",
        keysym::HOME => "Home",
        keysym::LEFT => "ArrowLeft",
        keysym::UP => "ArrowUp",
        keysym::RIGHT => "ArrowRight",
        keysym::DOWN => "ArrowDown",
        keysym::PAGE_UP => "PageUp",
        keysym::PAGE_DOWN => "PageDown",
        keysym::END => "End",
        keysym::PRINT => "PrintScreen",
        keysym::INSERT => "Insert",
        keysym::MENU => "ContextMenu",
        keysym::NUM_LOCK => "NumLock",
        keysym::KP_ENTER => "NumpadEnter",
        keysym::SHIFT_L => "ShiftLeft",
        keysym::SHIFT_R => "ShiftRight",
        keysym::CONTROL_L => "ControlLeft",
        keysym::CONTROL_R => "ControlRight",
        keysym::CAPS_LOCK => "CapsLock",
        keysym::ALT_L => "AltLeft",
        keysym::ALT_R | keysym::ISO_LEVEL3_SHIFT => "AltRight",
        keysym::SUPER_L => "MetaLeft",
        keysym::SUPER_R => "MetaRight",
        keysym::SPACE => "Space",
        f if (keysym::F1..keysym::F1 + 24).contains(&f) => {
            const F: [&str; 24] = [
                "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13",
                "F14", "F15", "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24",
            ];
            F[(f - keysym::F1) as usize]
        }
        _ => return None,
    };
    lynxrdp_rdp::scancode_for_code(code)
}

/// The key that types a letter, digit or space on a US keyboard, for a
/// character sent with no physical key behind it -- an on-screen keyboard's
/// character under a latched Ctrl, above all. Sent as text, Windows would
/// type it and ignore the Ctrl; sent as its key, Ctrl then "c" copies.
/// Letters sit on the same keys in most layouts, which is why only they,
/// the digits and space are placed.
fn scancode_for_letter(ks: u32) -> Option<u16> {
    let c = char::from_u32(ks)?.to_ascii_lowercase();
    let code = match c {
        'a'..='z' => format!("Key{}", c.to_ascii_uppercase()),
        '0'..='9' => format!("Digit{c}"),
        ' ' => String::from("Space"),
        _ => return None,
    };
    lynxrdp_rdp::scancode_for_code(&code)
}

impl VncRemote {
    fn send(&self, msg: &Message) -> Result<()> {
        use lynxrdp_vnc::{Button as VncButton, Input as VncInput};
        let input = match msg {
            Message::PointerMotion { x, y } => VncInput::Pointer { x: *x, y: *y },
            Message::PointerButton { button: b, down } => {
                let button = match *b {
                    button::LEFT => VncButton::Left,
                    button::MIDDLE => VncButton::Middle,
                    button::RIGHT => VncButton::Right,
                    _ => return Ok(()),
                };
                VncInput::Button {
                    button,
                    down: *down,
                }
            }
            // Both count notches, down and right positive.
            Message::Scroll { dx, dy } => VncInput::Wheel {
                vertical: i32::from(*dy),
                horizontal: i32::from(*dx),
            },
            Message::KeyEvent { keysym, down } => VncInput::Key {
                keysym: *keysym,
                down: *down,
            },
            Message::ResizeRequest { width, height } => {
                return self.client.resize(u32::from(*width), u32::from(*height));
            }
            Message::ClipboardText { text } => return self.client.set_clipboard(text),
            _ => return Ok(()),
        };
        self.client.input(vec![input])
    }

    fn event(&mut self, event: VncEvent) -> ClientEvent {
        // The server may say it resizes only after the session started.
        if self.client.can_resize() {
            self.info.features |= features::RESIZE;
        }
        match event {
            VncEvent::Frame { dirty } => {
                self.frame_id += 1;
                ClientEvent::Frame {
                    frame_id: self.frame_id,
                    dirty,
                }
            }
            VncEvent::Resized { width, height } => ClientEvent::Resized { width, height },
            VncEvent::Cursor(cursor) => ClientEvent::Cursor(cursor),
            VncEvent::Clipboard(text) => ClientEvent::Clipboard(text),
            VncEvent::Notice(text) => ClientEvent::Notice(text),
            VncEvent::Disconnected(reason) => ClientEvent::Disconnected(reason),
        }
    }
}

/// How to reach a remote desktop again: for the first connection, and for
/// each reconnection after the link fails.
pub enum Dialer {
    /// A LynxRDP session, through its endpoint.
    Lynx {
        endpoint: Endpoint,
        options: ConnectOptions,
    },
    /// A Windows computer, with the password the user gave kept in memory
    /// so a reconnection need not ask again.
    Rdp {
        target: Box<RdpTarget>,
        questions: Arc<dyn lynxrdp_rdp::Questions>,
    },
    /// A VNC server, likewise with the password kept in memory -- and for a
    /// Mac, the account.
    Vnc {
        target: Box<VncTarget>,
        questions: Arc<dyn lynxrdp_vnc::Questions>,
    },
    /// A terminal over SSH, reattaching the rterm session chosen the first
    /// time.
    Terminal(Box<TerminalDialer>),
}

impl Dialer {
    /// Connect. Blocks; run it on a worker.
    pub fn dial(&mut self, waker: Option<Waker>) -> Result<Remote> {
        match self {
            Self::Lynx { endpoint, options } => {
                let stream = endpoint.connect()?;
                let waker = waker.map(|wake| Box::new(move || wake()) as Box<dyn Fn() + Send>);
                Ok(Remote::Lynx(Client::from_stream(stream, options, waker)?))
            }
            Self::Rdp { target, questions } => {
                let client = RdpClient::connect((**target).clone(), Arc::clone(questions), waker)?;
                // Reconnecting reuses what signed in this time.
                target.password = Some(client.credentials().1.clone());
                target.user = client.credentials().0.to_string();
                let scale = target.scale;
                Ok(Remote::rdp(client, scale))
            }
            Self::Vnc { target, questions } => {
                let client = VncClient::connect((**target).clone(), Arc::clone(questions), waker)?;
                target.password = Some(client.credentials().1.clone());
                if client.is_mac() {
                    target.account = client.credentials().0.to_string();
                }
                Ok(Remote::vnc(client))
            }
            Self::Terminal(dialer) => Ok(Remote::Terminal(Box::new(dialer.dial(waker)?))),
        }
    }

    /// What stops a dial in progress. Remote Desktop's connect gives up on
    /// its own timeouts.
    pub fn kill_handle(&self) -> KillHandle {
        match self {
            Self::Lynx { endpoint, .. } => endpoint.kill_handle(),
            Self::Rdp { .. } | Self::Vnc { .. } | Self::Terminal(_) => KillHandle::default(),
        }
    }

    pub fn is_rdp(&self) -> bool {
        matches!(self, Self::Rdp { .. })
    }

    pub fn is_vnc(&self) -> bool {
        matches!(self, Self::Vnc { .. })
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Terminal(_))
    }

    /// Close what the dialer holds open between connections: a LynxRDP
    /// session's SSH connection.
    pub fn close(&mut self) {
        if let Self::Lynx { endpoint, .. } = self {
            endpoint.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_keysyms_find_their_keys_and_characters_do_not() {
        assert_eq!(scancode_for_keysym(keysym::RETURN), Some(0x1c));
        assert_eq!(scancode_for_keysym(keysym::CONTROL_L), Some(0x1d));
        assert_eq!(scancode_for_keysym(keysym::SUPER_L), Some(0xe05b));
        assert_eq!(scancode_for_keysym(keysym::F1 + 11), Some(0x58), "F12");
        assert_eq!(scancode_for_keysym(keysym::DELETE), Some(0xe053));
        assert_eq!(
            scancode_for_keysym(u32::from('a')),
            None,
            "which key types 'a' is the layout's business"
        );
        // ...except for a letter with no key behind it, which goes as its
        // US key so a modifier latched on an on-screen keyboard applies.
        assert_eq!(scancode_for_letter(u32::from('c')), Some(0x2e));
        assert_eq!(scancode_for_letter(u32::from('C')), Some(0x2e));
        assert_eq!(scancode_for_letter(u32::from('7')), Some(0x08));
        assert_eq!(scancode_for_letter(u32::from('é')), None);
    }
}

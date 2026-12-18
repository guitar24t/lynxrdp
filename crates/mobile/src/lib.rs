//! The shared core of the LynxRDP mobile apps, exported to Swift (and later
//! Kotlin) with UniFFI.
//!
//! Everything that decides anything lives here, in Rust, where the desktop
//! client's protocol code and SSH client already are: the app is a view over a
//! [`RemoteDesktop`], feeding it touches and keys and drawing the pixels it
//! says changed. The app supplies two things in return, as traits it
//! implements: [`Questions`], which puts SSH's prompts to the user, and
//! [`SessionEvents`], which hears what the session does.
//!
//! Threads. Connecting blocks, prompts included, so the app calls
//! [`RemoteDesktop::connect`] off its main thread. Afterwards one thread of
//! this crate's own delivers every [`SessionEvents`] call, never while
//! holding the session's lock, so an event handler may call straight back in
//! -- [`RemoteDesktop::pixels`] from `frame`, typically. The app hops to its
//! main thread itself. Input methods may be called from any thread.
//!
//! Pixels. The framebuffer stays here. A `frame` event names the rectangle
//! that changed and the app copies just that out with
//! [`RemoteDesktop::pixels`], as BGRX bytes: exactly Metal's `bgra8Unorm` and
//! Core Graphics' 32-bit little-endian "no alpha, skip first", so the copy is
//! the only work the app does on them.

uniffi::setup_scaffolding!();

mod keys;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use lynxrdp_core::connection::{Client, ClientEvent, ConnectOptions};
use lynxrdp_core::tunnel::{RemoteTarget, Tunnel};
use lynxrdp_proto::message::{features, CursorImage};
use lynxrdp_ssh::known_hosts::KnownHosts;
use lynxrdp_ssh::{Cancel, HostKeyQuestion, Options, Prompter, Session, Target, Zeroizing};

/// How often the link is probed, and how long a silent one is given before
/// the session says so: the desktop client's figures.
const PING_INTERVAL: Duration = Duration::from_secs(3);
const STALL_AFTER: Duration = Duration::from_secs(6);

/// The longest the network side of connecting may take. Prompts do not count.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How much one pass of the event thread takes from the client before it
/// lets go of its lock. Input from the app waits for that lock, so a busy
/// desktop streaming frames must not hold it; what is left is taken on the
/// next pass, at once.
const DRAIN_EVENTS: usize = 256;
const DRAIN_TIME: Duration = Duration::from_millis(15);

/// What the mobile apps ask the server for: the local cursor, the text
/// clipboard and resizing. Not files, clipboard images or drops, which they
/// cannot yet take; asking for them would have the server offer them.
const FEATURES: u32 = features::LOCAL_CURSOR | features::CLIPBOARD | features::RESIZE;

// ---- errors ------------------------------------------------------------

/// What went wrong, for the app to show -- or, for `Cancelled`, not to.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum MobileError {
    /// The user declined a host key or cancelled a prompt.
    #[error("cancelled")]
    Cancelled,
    /// Anything else, with a message meant for the user.
    #[error("{message}")]
    Failed { message: String },
}

impl From<anyhow::Error> for MobileError {
    fn from(e: anyhow::Error) -> Self {
        if e.is::<lynxrdp_ssh::Cancelled>() {
            Self::Cancelled
        } else {
            Self::Failed {
                message: format!("{e:#}"),
            }
        }
    }
}

type Result<T, E = MobileError> = std::result::Result<T, E>;

// ---- what the app supplies --------------------------------------------

/// SSH's questions, put to the user by the app. Each call blocks a
/// connecting thread until the user answers, so the app shows its sheet on
/// the main thread and waits for it here.
#[uniffi::export(with_foreign)]
pub trait Questions: Send + Sync {
    /// A passphrase, password or code. `echo` says whether what is typed may
    /// be shown. `None` cancels.
    fn secret(&self, prompt: String, echo: bool) -> Option<String>;
    /// A host seen for the first time; `true` trusts and records it.
    fn confirm_host_key(&self, question: HostKey) -> bool;
    /// Text the server wants shown; ignoring it is allowed.
    fn show(&self, text: String);
}

/// A host key the user is asked to trust.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct HostKey {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
    /// The whole question in OpenSSH's words, for an app that just shows it.
    pub question: String,
}

/// What the session does, delivered on this crate's event thread.
#[uniffi::export(with_foreign)]
pub trait SessionEvents: Send + Sync {
    /// These pixels changed; copy them with [`RemoteDesktop::pixels`].
    fn frame(&self, x: u32, y: u32, width: u32, height: u32);
    /// The remote screen is now this size, and wholly to be redrawn.
    fn resized(&self, width: u32, height: u32);
    /// The pointer's shape. A zero-sized cursor means "hidden".
    fn cursor(&self, cursor: Cursor);
    /// The session's clipboard text changed.
    fn clipboard(&self, text: String);
    /// A measured round trip.
    fn round_trip(&self, millis: u32);
    /// The link has been silent this long (seconds); `0` when it speaks again.
    fn stalled(&self, seconds: u32);
    /// Something to tell the user, from the server.
    fn notice(&self, text: String);
    /// The session is over, for this reason. Nothing follows.
    fn ended(&self, reason: String);
}

/// A pointer image: premultiplied BGRA bytes, row by row.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Cursor {
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub bgra: Vec<u8>,
}

impl From<&CursorImage> for Cursor {
    fn from(c: &CursorImage) -> Self {
        // 0xAARRGGBB as little-endian bytes is B, G, R, A.
        Self {
            width: u32::from(c.width),
            height: u32::from(c.height),
            hot_x: u32::from(c.hot_x),
            hot_y: u32::from(c.hot_y),
            bgra: c.argb.iter().flat_map(|p| p.to_le_bytes()).collect(),
        }
    }
}

/// Where to connect.
#[derive(Clone, Debug, uniffi::Record)]
pub struct ConnectionSettings {
    pub host: String,
    pub user: String,
    pub ssh_port: Option<u16>,
    /// The LynxRDP port on the server's loopback interface.
    pub remote_port: Option<u16>,
    /// `Keyword=value` SSH options, as the desktop's saved connections take.
    pub ssh_options: Vec<String>,
    /// The desktop size to ask for; `None` takes the server's default.
    pub width: Option<u16>,
    pub height: Option<u16>,
    /// The app's own known_hosts file, in its container.
    pub known_hosts_path: String,
}

/// A private key the app holds, in OpenSSH format.
#[derive(Clone, uniffi::Record)]
pub struct Identity {
    pub private_key: String,
    pub passphrase: Option<String>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Identity(..)")
    }
}

/// The remote screen's size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ScreenSize {
    pub width: u32,
    pub height: u32,
}

// ---- the prompter the SSH client sees ---------------------------------

struct AppQuestions(Arc<dyn Questions>);

impl Prompter for AppQuestions {
    fn secret(&self, prompt: &str, echo: bool) -> Option<Zeroizing<String>> {
        self.0.secret(prompt.to_string(), echo).map(Zeroizing::new)
    }

    fn confirm_host_key(&self, q: &HostKeyQuestion) -> bool {
        self.0.confirm_host_key(HostKey {
            host: q.host.clone(),
            port: q.port,
            algorithm: q.algorithm.clone(),
            fingerprint: q.fingerprint.clone(),
            question: q.text(),
        })
    }

    fn show(&self, text: &str) {
        self.0.show(text.to_string());
    }
}

// ---- the session -------------------------------------------------------

/// A connected remote desktop.
#[derive(uniffi::Object)]
pub struct RemoteDesktop {
    client: Arc<Mutex<Client>>,
    /// Held so `disconnect` can end the SSH connection, not just the channel.
    session: Arc<Mutex<Option<Tunnel>>>,
    stop: Arc<AtomicBool>,
    pump: Mutex<Option<JoinHandle<()>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The SSH target a mobile connection makes: no `~/.ssh`, no agent, the
/// app's own known_hosts, and the app's key.
fn target(settings: &ConnectionSettings, identity: Option<&Identity>) -> anyhow::Result<Target> {
    if settings.user.trim().is_empty() {
        anyhow::bail!("a user name is needed");
    }
    let mut options = Options::default();
    for option in &settings.ssh_options {
        options.add(option)?;
    }
    let mut target = Target::new(settings.host.trim());
    target.user = Some(settings.user.trim().to_string());
    target.port = settings.ssh_port;
    target.options = options;
    target.read_config = false;
    target.use_agent = false;
    target.home = None;
    target.known_hosts = Some(KnownHosts {
        user_files: vec![settings.known_hosts_path.clone().into()],
        global_files: Vec::new(),
    });
    if let Some(identity) = identity {
        let key = lynxrdp_ssh::keys::decode_private_key(
            &identity.private_key,
            identity.passphrase.as_deref(),
        )?;
        target.keys.push(Arc::new(key));
    }
    Ok(target)
}

#[uniffi::export]
impl RemoteDesktop {
    /// Connect, authenticate and attach to the user's desktop. Blocks,
    /// asking `questions` whatever SSH needs to; call it off the main thread.
    #[uniffi::constructor]
    pub fn connect(
        settings: ConnectionSettings,
        identity: Option<Identity>,
        questions: Arc<dyn Questions>,
        events: Arc<dyn SessionEvents>,
    ) -> Result<Arc<Self>> {
        init_logging();
        let target = target(&settings, identity.as_ref())?;
        let prompter: Arc<dyn Prompter> = Arc::new(AppQuestions(questions));
        let session = Session::connect(&target, prompter, &Cancel::new(), CONNECT_TIMEOUT)?;
        let port = settings.remote_port.unwrap_or(lynxrdp_proto::DEFAULT_PORT);
        let tunnel = Tunnel::from_session(session, RemoteTarget::Port(port));
        let stream = tunnel.connect()?;
        let size = match (settings.width, settings.height) {
            (Some(w), Some(h)) => Some((w, h)),
            _ => None,
        };
        let opts = ConnectOptions {
            size,
            features: FEATURES,
            client_name: format!("LynxRDP mobile/{}", env!("CARGO_PKG_VERSION")),
            ..Default::default()
        };
        let (wake_tx, wake_rx) = crossbeam_channel::bounded(1);
        let wake = Box::new(move || {
            let _ = wake_tx.try_send(());
        });
        let client = Client::from_stream(stream, &opts, Some(wake)).map_err(MobileError::from)?;
        let (w, h) = client.size();
        let cursor = client.cursor().map(Cursor::from);
        let desktop = Arc::new(Self {
            client: Arc::new(Mutex::new(client)),
            session: Arc::new(Mutex::new(Some(tunnel))),
            stop: Arc::new(AtomicBool::new(false)),
            pump: Mutex::new(None),
        });
        // The first picture is in the framebuffer already; say so before
        // anything else arrives.
        events.resized(w, h);
        if let Some(c) = cursor {
            events.cursor(c);
        }
        events.frame(0, 0, w, h);
        let pump = {
            let client = desktop.client.clone();
            let session = desktop.session.clone();
            let stop = desktop.stop.clone();
            std::thread::Builder::new()
                .name("lynxrdp-events".into())
                .spawn(move || pump(client, session, stop, wake_rx, events))
                .map_err(|e| MobileError::Failed {
                    message: format!("could not start the event thread: {e}"),
                })?
        };
        *lock(&desktop.pump) = Some(pump);
        Ok(desktop)
    }

    /// The remote screen's size now.
    pub fn size(&self) -> ScreenSize {
        let (width, height) = lock(&self.client).size();
        ScreenSize { width, height }
    }

    /// The pixels of a rectangle, clipped to the screen, as BGRX bytes, rows
    /// packed. Empty if the rectangle is off the screen.
    pub fn pixels(&self, x: u32, y: u32, width: u32, height: u32) -> Vec<u8> {
        let client = lock(&self.client);
        let fb = client.framebuffer();
        let (fw, fh) = (fb.width(), fb.height());
        if x >= fw || y >= fh {
            return Vec::new();
        }
        let w = width.min(fw - x);
        let h = height.min(fh - y);
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for row in y..y + h {
            for p in fb.row(row, x, w) {
                // 0x00RRGGBB little-endian is B, G, R, X.
                out.extend_from_slice(&p.to_le_bytes());
            }
        }
        out
    }

    /// Move the pointer to a screen position.
    pub fn pointer_move(&self, x: u16, y: u16) {
        let _ = lock(&self.client).pointer_move(x, y);
    }

    /// Press or release an X button: 1 left, 2 middle, 3 right.
    pub fn pointer_button(&self, button: u8, down: bool) {
        let _ = lock(&self.client).pointer_button(button, down);
    }

    /// Scroll by whole wheel detents; positive `dy` is down.
    pub fn scroll(&self, dx: i16, dy: i16) {
        let _ = lock(&self.client).send(&lynxrdp_proto::Message::Scroll { dx, dy });
    }

    /// Press or release the key with X keysym `keysym`.
    pub fn key(&self, keysym: u32, down: bool) {
        let _ = lock(&self.client).key(keysym, down);
    }

    /// Type text, as from the software keyboard.
    pub fn type_text(&self, text: String) {
        let _ = lock(&self.client).type_text(&text);
    }

    /// Ask the server for a different desktop size.
    pub fn request_resize(&self, width: u16, height: u16) {
        let _ = lock(&self.client).request_resize(width, height);
    }

    /// Put text on the session's clipboard.
    pub fn set_clipboard(&self, text: String) {
        let _ = lock(&self.client).set_clipboard(&text);
    }

    /// Ask for the whole screen again, as after the app was in the background.
    pub fn refresh(&self) {
        let _ = lock(&self.client).request_refresh();
    }

    /// Leave the desktop running and close the connection. `ended` follows.
    pub fn disconnect(&self) {
        self.stop.store(true, Ordering::SeqCst);
        lock(&self.client).disconnect("closed by the user");
        if let Some(t) = lock(&self.session).take() {
            t.session().close();
        }
        if let Some(p) = lock(&self.pump).take() {
            // Not joined from the event thread itself, which a handler that
            // disconnects from inside an event would be.
            if p.thread().id() != std::thread::current().id() {
                let _ = p.join();
            }
        }
    }
}

impl Drop for RemoteDesktop {
    fn drop(&mut self) {
        if !self.stop.load(Ordering::SeqCst) {
            self.disconnect();
        }
    }
}

/// Deliver events until the session ends or is stopped.
fn pump(
    client: Arc<Mutex<Client>>,
    session: Arc<Mutex<Option<Tunnel>>>,
    stop: Arc<AtomicBool>,
    wake: Receiver<()>,
    events: Arc<dyn SessionEvents>,
) {
    let mut last_ping = Instant::now();
    let mut stalled = false;
    let mut more = false;
    let end = |reason: String| {
        if let Some(t) = lock(&session).take() {
            t.session().close();
        }
        events.ended(reason);
    };
    loop {
        if stop.load(Ordering::SeqCst) {
            end("closed".into());
            return;
        }
        if !more {
            let _ = wake.recv_timeout(Duration::from_millis(500));
        }
        more = false;
        let mut batch = Vec::new();
        let mut failure = None;
        let quiet;
        {
            let mut c = lock(&client);
            let started = Instant::now();
            loop {
                match c.try_event() {
                    // The last thing a session says: a closed client answers
                    // every poll with it again, so taking "until there is
                    // nothing left" would never end.
                    Ok(Some(ev @ ClientEvent::Disconnected(_))) => {
                        batch.push(ev);
                        break;
                    }
                    Ok(Some(ev)) => {
                        batch.push(ev);
                        if batch.len() >= DRAIN_EVENTS || started.elapsed() >= DRAIN_TIME {
                            more = true;
                            break;
                        }
                    }
                    Ok(None) if c.has_pending_events() => {
                        if started.elapsed() >= DRAIN_TIME {
                            more = true;
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        failure = Some(format!("{e:#}"));
                        break;
                    }
                }
            }
            if failure.is_none() && last_ping.elapsed() >= PING_INTERVAL {
                last_ping = Instant::now();
                let _ = c.ping();
            }
            if let Some(reason) = c.closed() {
                failure.get_or_insert_with(|| reason.to_string());
            }
            quiet = c.quiet_for();
        }
        // Delivered with the lock released, so a handler may call back in.
        for ev in batch {
            match ev {
                ClientEvent::Frame { dirty, .. } => {
                    events.frame(dirty.x, dirty.y, dirty.width, dirty.height)
                }
                ClientEvent::Resized { width, height } => events.resized(width, height),
                ClientEvent::Cursor(c) => events.cursor(Cursor::from(&c)),
                ClientEvent::Clipboard(text) => events.clipboard(text),
                ClientEvent::Rtt(rtt) => {
                    events.round_trip(rtt.as_millis().min(u32::MAX as u128) as u32)
                }
                ClientEvent::Notice(text) => events.notice(text),
                ClientEvent::Disconnected(reason) => {
                    end(reason);
                    return;
                }
                _ => {}
            }
        }
        if let Some(reason) = failure {
            end(reason);
            return;
        }
        if quiet > STALL_AFTER {
            stalled = true;
            events.stalled(quiet.as_secs().min(u32::MAX as u64) as u32);
        } else if stalled {
            stalled = false;
            events.stalled(0);
        }
    }
}

fn init_logging() {
    let _ = env_logger::Builder::new()
        .filter_level(log::LevelFilter::Info)
        .format_timestamp_millis()
        .try_init();
}

// ---- helpers the app calls directly --------------------------------------

/// The keysym for a hardware key with no character (arrows, function keys,
/// modifiers), by its HID usage.
#[uniffi::export]
pub fn keysym_for_hid_usage(usage: u32) -> Option<u32> {
    keys::keysym_for_hid_usage(usage)
}

/// The keysym for a typed character, following whatever layout produced it.
#[uniffi::export]
pub fn keysym_for_character(text: String) -> Option<u32> {
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(lynxrdp_proto::keysym::keysym_from_char(c))
}

/// A new key pair for the app to keep.
#[derive(Clone, uniffi::Record)]
pub struct GeneratedKey {
    /// OpenSSH format, unencrypted: for the Keychain, nowhere else.
    pub private_key: String,
    /// The `authorized_keys` line to put on the server.
    pub public_key: String,
    pub fingerprint: String,
}

impl std::fmt::Debug for GeneratedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratedKey")
            .field("public_key", &self.public_key)
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

/// Make an Ed25519 key.
#[uniffi::export]
pub fn generate_key(comment: String) -> Result<GeneratedKey> {
    let k = lynxrdp_ssh::keys::generate_ed25519(&comment)?;
    Ok(GeneratedKey {
        private_key: k.private_openssh.to_string(),
        public_key: k.public_line,
        fingerprint: k.fingerprint,
    })
}

/// What can be told about a private key before it is imported.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct KeyFacts {
    /// It needs its passphrase to be imported.
    pub encrypted: bool,
    pub algorithm: Option<String>,
    /// Often `user@host`: a good default name for it.
    pub comment: Option<String>,
    pub fingerprint: Option<String>,
}

/// Look at key text before importing it: whether it is a private key at
/// all (a pasted `.pub` is named as such), whether it needs a passphrase,
/// and what it is.
#[uniffi::export]
pub fn inspect_key(private_key: String) -> Result<KeyFacts> {
    let f = lynxrdp_ssh::keys::inspect(&private_key)?;
    Ok(KeyFacts {
        encrypted: f.encrypted,
        algorithm: f.algorithm,
        comment: f.comment,
        fingerprint: f.fingerprint,
    })
}

/// Read an imported private key, decrypting it with `passphrase` if it needs
/// one, and describe it. The app stores what this returns, unencrypted, in
/// the Keychain: the passphrase is not kept.
#[uniffi::export]
pub fn import_key(private_key: String, passphrase: Option<String>) -> Result<GeneratedKey> {
    let key = lynxrdp_ssh::keys::decode_private_key(&private_key, passphrase.as_deref())?;
    let k = lynxrdp_ssh::keys::describe(&key)?;
    Ok(GeneratedKey {
        private_key: k.private_openssh.to_string(),
        public_key: k.public_line,
        fingerprint: k.fingerprint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_character_becomes_its_keysym() {
        assert_eq!(keysym_for_character("a".into()), Some('a' as u32));
        assert_eq!(keysym_for_character("é".into()), Some(0xe9));
        assert_eq!(keysym_for_character("".into()), None);
        assert_eq!(keysym_for_character("ab".into()), None);
    }

    #[test]
    fn a_cursor_becomes_bgra_bytes() {
        let c = Cursor::from(&CursorImage {
            width: 1,
            height: 1,
            hot_x: 0,
            hot_y: 0,
            argb: vec![0x80_11_22_33],
        });
        assert_eq!(c.bgra, [0x33, 0x22, 0x11, 0x80]);
    }

    #[test]
    fn a_mobile_target_reads_nothing_of_the_device_and_uses_the_apps_key() {
        let key = generate_key("phone".into()).unwrap();
        let settings = ConnectionSettings {
            host: " desk.example.com ".into(),
            user: "alice".into(),
            ssh_port: Some(2222),
            remote_port: None,
            ssh_options: vec!["ProxyJump=bastion".into()],
            width: None,
            height: None,
            known_hosts_path: "/app/known_hosts".into(),
        };
        let t = target(
            &settings,
            Some(&Identity {
                private_key: key.private_key,
                passphrase: None,
            }),
        )
        .unwrap();
        assert_eq!(t.host, "desk.example.com");
        assert!(!t.read_config && !t.use_agent && t.home.is_none());
        assert_eq!(t.keys.len(), 1);
        assert_eq!(
            t.known_hosts.unwrap().user_files,
            [std::path::PathBuf::from("/app/known_hosts")]
        );
        let mut bad = settings.clone();
        bad.ssh_options = vec!["ForwardAgent=yes".into()];
        assert!(target(&bad, None).is_err());
        bad.ssh_options.clear();
        bad.user = " ".into();
        assert!(target(&bad, None).is_err());
    }

    #[test]
    fn a_key_is_inspected_before_import() {
        let made = generate_key("phone".into()).unwrap();
        let facts = inspect_key(made.private_key.clone()).unwrap();
        assert!(!facts.encrypted);
        assert_eq!(facts.comment.as_deref(), Some("phone"));
        assert_eq!(
            facts.fingerprint.as_deref(),
            Some(made.fingerprint.as_str())
        );
        assert!(matches!(
            inspect_key(made.public_key),
            Err(MobileError::Failed { message }) if message.contains("public key")
        ));
    }

    #[test]
    fn an_imported_key_comes_back_decrypted() {
        let made = generate_key("x".into()).unwrap();
        let again = import_key(made.private_key.clone(), None).unwrap();
        assert_eq!(again.fingerprint, made.fingerprint);
        assert!(matches!(
            import_key("junk".into(), None),
            Err(MobileError::Failed { .. })
        ));
    }
}

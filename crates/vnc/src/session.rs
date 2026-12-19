//! A connection to a VNC server, and its session.
//!
//! vnc-rs is async; the rest of LynxRDP is threads. Each [`VncClient`] has
//! one thread of its own running a single-threaded tokio runtime: it makes
//! the SSH connection first, if there is one (blocking, as lynxrdp-ssh
//! does), then connects and runs the session there.
//!
//! Connecting looks first, on a connection of its own, at what the server
//! offers: Apple's sign-in with an account (security type 30) is a Mac's,
//! a VNC password (type 2) any other server's, and type 1 none at all. So
//! the user is asked for exactly what the server wants -- an account and a
//! password, a password, or nothing -- before the connection that signs in,
//! whose every step is then bounded by the timeout, and a refused password
//! is asked for again on a new one.
//!
//! The session asks the server for changes on a steady clock (VNC sends a
//! picture only when asked) and copies each rectangle into a
//! [`Framebuffer`] the client shares with its user interface, which is told
//! a frame is ready, coalesced, as an RDP session's is.

use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _, Result};
use crossbeam_channel::{Receiver, Sender};
use lynxrdp_proto::message::CursorImage;
use lynxrdp_proto::{Framebuffer, Rect};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use vnc as rfb;
use zeroize::Zeroizing;

use crate::prompt::Questions;
use crate::target::{Via, VncTarget};
use crate::Cancelled;

/// Something the session has to tell the user interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VncEvent {
    /// The framebuffer changed in `dirty`.
    Frame { dirty: Rect },
    /// The desktop is a new size; the framebuffer already is.
    Resized { width: u32, height: u32 },
    /// The pointer's shape. A zero-sized image hides it.
    Cursor(CursorImage),
    /// Text copied on the server.
    Clipboard(String),
    /// Something to tell the user.
    Notice(String),
    /// The session is over, and why.
    Disconnected(String),
}

/// A mouse button. VNC has three, and the wheel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

/// Input to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// A key, by X keysym, as VNC sends keys: the server's own layout is not
    /// consulted.
    Key {
        keysym: u32,
        down: bool,
    },
    Pointer {
        x: u16,
        y: u16,
    },
    Button {
        button: Button,
        down: bool,
    },
    /// Wheel notches: down and right positive.
    Wheel {
        vertical: i32,
        horizontal: i32,
    },
}

/// The most notches of one wheel event sent, so a runaway trackpad cannot
/// queue thousands of clicks.
const MAX_NOTCHES: i32 = 20;

/// How long connecting waits for the first picture.
const FIRST_PICTURE: Duration = Duration::from_secs(3);

/// How often the server is asked for what changed: its pictures' rate at
/// most.
const REFRESH: Duration = Duration::from_millis(25);

#[derive(Debug)]
enum Report {
    FrameReady,
    Event(VncEvent),
}

enum Command {
    Input(Vec<Input>),
    Resize { width: u32, height: u32 },
    Clipboard(String),
    Disconnect,
}

/// What the client and its session share.
struct Shared {
    framebuffer: Mutex<Framebuffer>,
    /// The area changed since the client last took it.
    dirty: Mutex<Option<Rect>>,
    /// The server has said it resizes on request (ExtendedDesktopSize).
    can_resize: AtomicBool,
    waker: Option<Waker>,
}

impl Shared {
    fn framebuffer(&self) -> MutexGuard<'_, Framebuffer> {
        self.framebuffer.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Wakes the user interface when there is something to poll.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// A connected session with a VNC server.
pub struct VncClient {
    shared: Arc<Shared>,
    reports: Receiver<Report>,
    commands: mpsc::UnboundedSender<Command>,
    /// Signalled when the session's thread has finished.
    done: Receiver<()>,
    cursor: Option<CursorImage>,
    closed: Option<String>,
    endpoint: String,
    signed_in: SignedIn,
}

impl std::fmt::Debug for VncClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VncClient")
            .field("endpoint", &self.endpoint)
            .field("mac", &self.signed_in.mac)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

/// How the session signed in.
struct SignedIn {
    /// The Mac account; empty for any other server.
    account: String,
    password: Zeroizing<String>,
    remember: bool,
    mac: bool,
    name: String,
}

impl VncClient {
    /// Connect and sign in, asking `questions` for the password -- and for
    /// a Mac, the account -- unless `target` has it, and again if it is
    /// refused, up to three times. Blocks until the desktop is up or
    /// connecting failed.
    pub fn connect(
        target: VncTarget,
        questions: Arc<dyn Questions>,
        waker: Option<Waker>,
    ) -> Result<Self> {
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let (commands, command_rx) = mpsc::unbounded_channel();
        let (report_tx, reports) = crossbeam_channel::unbounded();
        let (done_tx, done) = crossbeam_channel::bounded(1);
        let shared = Arc::new(Shared {
            framebuffer: Mutex::new(Framebuffer::new(1, 1)),
            dirty: Mutex::new(None),
            can_resize: AtomicBool::new(false),
            waker,
        });
        let task_shared = Arc::clone(&shared);
        let endpoint = target.endpoint();
        std::thread::Builder::new()
            .name(String::from("lynxrdp-vnc"))
            .spawn(move || {
                let fail = |error: anyhow::Error| {
                    let _ = ready_tx.send(Err(error));
                };
                // SSH first: lynxrdp-ssh blocks its caller, which must not
                // be inside a runtime.
                let transport = match Transport::new(&target) {
                    Ok(transport) => transport,
                    Err(error) => return fail(error),
                };
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => return fail(anyhow!(error).context("starting the VNC runtime")),
                };
                runtime.block_on(async {
                    match connect(&target, &transport, questions).await {
                        Ok((client, signed_in)) => {
                            let mut session =
                                Session::new(task_shared, report_tx, target.clipboard, &target);
                            // The desktop's size before `connect` returns,
                            // so its caller's first look at it is right.
                            if let Err(error) = session.first_size(&client, target.timeout).await {
                                return fail(error);
                            }
                            let _ = ready_tx.send(Ok(signed_in));
                            session.run(client, command_rx).await;
                        }
                        Err(error) => fail(error),
                    }
                });
                drop(transport);
                let _ = done_tx.send(());
            })
            .context("starting the VNC thread")?;
        let signed_in = ready_rx
            .recv()
            .map_err(|_| anyhow!("the VNC connection stopped before it finished"))??;
        Ok(Self {
            shared,
            reports,
            commands,
            done,
            cursor: None,
            closed: None,
            endpoint,
            signed_in,
        })
    }

    /// `host:port`, and through which SSH server.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// The Mac account (empty for any other server) and the password that
    /// signed in, for a reconnection to reuse and for the caller to keep in
    /// the keychain if the user asked.
    pub fn credentials(&self) -> (&str, &Zeroizing<String>) {
        (&self.signed_in.account, &self.signed_in.password)
    }

    /// Whether the user asked for the password to be remembered.
    pub fn remember_password(&self) -> bool {
        self.signed_in.remember
    }

    /// Whether the server is a Mac, signed in to with an account.
    pub fn is_mac(&self) -> bool {
        self.signed_in.mac
    }

    /// The desktop's name, as the server gives it: a label, not a proof of
    /// which computer this is.
    pub fn server_name(&self) -> &str {
        &self.signed_in.name
    }

    /// Whether the server resizes its desktop on request. A Mac's does not:
    /// its screen is shown at its own size.
    pub fn can_resize(&self) -> bool {
        self.shared.can_resize.load(Ordering::Relaxed)
    }

    /// The desktop as last drawn. Hold the guard briefly: the session waits
    /// for it to write the next picture.
    pub fn framebuffer(&self) -> MutexGuard<'_, Framebuffer> {
        self.shared.framebuffer()
    }

    pub fn size(&self) -> (u32, u32) {
        let fb = self.framebuffer();
        (fb.width(), fb.height())
    }

    /// The pointer's shape, as last told.
    pub fn cursor(&self) -> Option<&CursorImage> {
        self.cursor.as_ref()
    }

    /// Why the session ended, once it has.
    pub fn closed(&self) -> Option<&str> {
        self.closed.as_deref()
    }

    /// The next event, waiting up to `timeout` for one.
    pub fn poll_event(&mut self, timeout: Duration) -> Option<VncEvent> {
        let report = self.reports.recv_timeout(timeout).ok()?;
        self.take(report)
    }

    /// The next event, if one is waiting.
    pub fn try_event(&mut self) -> Option<VncEvent> {
        loop {
            let report = self.reports.try_recv().ok()?;
            if let Some(event) = self.take(report) {
                return Some(event);
            }
        }
    }

    pub fn has_pending_events(&self) -> bool {
        !self.reports.is_empty()
    }

    fn take(&mut self, report: Report) -> Option<VncEvent> {
        let event = match report {
            Report::FrameReady => {
                let dirty = self
                    .shared
                    .dirty
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()?;
                VncEvent::Frame { dirty }
            }
            Report::Event(event) => event,
        };
        match &event {
            VncEvent::Cursor(cursor) => self.cursor = Some(cursor.clone()),
            VncEvent::Disconnected(reason) => self.closed = Some(reason.clone()),
            _ => {}
        }
        Some(event)
    }

    /// Send input. Returns an error once the session is over.
    pub fn input(&self, input: Vec<Input>) -> Result<()> {
        self.command(Command::Input(input))
    }

    /// Ask the server to make its desktop `width` by `height`, as the window
    /// it is shown in changes. Held until the server says whether it can,
    /// and then dropped if it cannot.
    pub fn resize(&self, width: u32, height: u32) -> Result<()> {
        self.command(Command::Resize { width, height })
    }

    /// Text copied here, offered to the server's clipboard.
    pub fn set_clipboard(&self, text: &str) -> Result<()> {
        self.command(Command::Clipboard(text.to_string()))
    }

    /// End the connection, leaving the desktop as it is.
    pub fn disconnect(&mut self) {
        if self.closed.is_none() {
            let _ = self.commands.send(Command::Disconnect);
            let _ = self.done.recv_timeout(Duration::from_secs(2));
        }
        self.closed
            .get_or_insert_with(|| String::from("Disconnected."));
    }

    fn command(&self, command: Command) -> Result<()> {
        if let Some(reason) = &self.closed {
            bail!("the session has ended: {reason}");
        }
        self.commands
            .send(command)
            .map_err(|_| anyhow!("the session has ended"))
    }
}

impl Drop for VncClient {
    fn drop(&mut self) {
        self.disconnect();
    }
}

/// A connection's byte stream, as vnc-rs needs one.
trait Stream: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static> Stream for T {}

/// How connections reach the server.
enum Transport {
    Direct,
    /// The SSH connection, made once; each VNC connection is a channel.
    Ssh(lynxrdp_ssh::Session),
}

impl Transport {
    fn new(target: &VncTarget) -> Result<Self> {
        match &target.via {
            Via::Direct => Ok(Self::Direct),
            Via::Ssh {
                target: ssh,
                prompter,
            } => {
                let session = lynxrdp_ssh::Session::connect(
                    ssh.as_ref(),
                    Arc::clone(prompter),
                    &lynxrdp_ssh::Cancel::new(),
                    target.timeout,
                )?;
                Ok(Self::Ssh(session))
            }
        }
    }

    async fn open(&self, target: &VncTarget) -> Result<Box<dyn Stream>> {
        let endpoint = target.endpoint();
        match self {
            Self::Direct => {
                let tcp = tokio::time::timeout(
                    target.timeout,
                    TcpStream::connect((target.host.as_str(), target.port)),
                )
                .await
                .map_err(|_| anyhow!("{endpoint} did not answer"))?
                .with_context(|| format!("connecting to {endpoint}"))?;
                tcp.set_nodelay(true)?;
                Ok(Box::new(tcp))
            }
            Self::Ssh(session) => {
                let remote = lynxrdp_ssh::Remote::Tcp {
                    host: target.host.clone(),
                    port: target.port,
                };
                let stream = tokio::time::timeout(target.timeout, session.forward_stream(&remote))
                    .await
                    .map_err(|_| anyhow!("{endpoint} did not answer"))??;
                Ok(Box::new(stream))
            }
        }
    }
}

/// What a server offers, from its greeting and its list of sign-ins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Offer {
    /// A Mac's account-and-password sign-in.
    pub apple: bool,
    pub password: bool,
    pub none: bool,
}

/// Read a server's greeting and the sign-ins it offers, then hang up.
async fn probe(stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> Result<Offer> {
    let mut greeting = [0u8; 12];
    stream.read_exact(&mut greeting).await?;
    if &greeting[..8] != b"RFB 003." || greeting[11] != b'\n' {
        bail!("this is not a VNC server");
    }
    let minor: u16 = std::str::from_utf8(&greeting[8..11])
        .ok()
        .and_then(|m| m.parse().ok())
        .context("this is not a VNC server")?;
    let types = if minor >= 7 {
        stream.write_all(b"RFB 003.008\n").await?;
        let n = stream.read_u8().await?;
        if n == 0 {
            bail!("the server refused: {}", reason(stream).await);
        }
        let mut types = vec![0u8; usize::from(n)];
        stream.read_exact(&mut types).await?;
        types
    } else {
        stream.write_all(b"RFB 003.003\n").await?;
        match stream.read_u32().await? {
            0 => bail!("the server refused: {}", reason(stream).await),
            t => vec![u8::try_from(t).unwrap_or(0)],
        }
    };
    Ok(Offer {
        apple: types.contains(&30),
        password: types.contains(&2),
        none: types.contains(&1),
    })
}

/// A refusal's reason, as RFB sends one, or a word for its absence.
async fn reason(stream: &mut (impl AsyncRead + Unpin)) -> String {
    let text = async {
        let len = stream.read_u32().await?.min(4096);
        let mut text = vec![0u8; len as usize];
        stream.read_exact(&mut text).await?;
        Ok::<_, std::io::Error>(String::from_utf8_lossy(&text).into_owned())
    };
    match tokio::time::timeout(Duration::from_secs(2), text).await {
        Ok(Ok(text)) if !text.is_empty() => text,
        _ => String::from("no reason given"),
    }
}

/// The future vnc-rs awaits for a VNC password: here, always one already
/// asked for.
type PasswordFuture = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<String, rfb::VncError>> + Send + Sync>,
>;

/// Look at what the server offers, ask what has to be asked, and sign in.
async fn connect(
    target: &VncTarget,
    transport: &Transport,
    questions: Arc<dyn Questions>,
) -> Result<(rfb::VncClient, SignedIn)> {
    let endpoint = target.endpoint();
    let offer = {
        let mut stream = transport.open(target).await?;
        tokio::time::timeout(target.timeout, probe(&mut stream))
            .await
            .map_err(|_| anyhow!("{endpoint} did not answer"))?
            .with_context(|| endpoint.clone())?
    };
    let mac = offer.apple;
    if !(offer.apple || offer.password || offer.none) {
        bail!(
            "{endpoint} asks for a kind of sign-in LynxRDP does not have; \
             a VNC password or a Mac's account and password is needed"
        );
    }
    let needs_password = mac || (offer.password && !offer.none);
    let mut account = target.account.trim().to_string();
    let mut known = target.password.clone();
    let mut remember = false;
    let mut refused = false;
    let mut asked = 0;
    loop {
        let password = if !needs_password {
            Zeroizing::new(String::new())
        } else if let Some(password) = known.clone() {
            password
        } else {
            if asked == 3 {
                bail!("{endpoint} refused the password three times");
            }
            asked += 1;
            let answer = questions
                .password(&endpoint, mac.then_some(account.as_str()), refused)
                .ok_or(Cancelled)?;
            if let Some(changed) = answer.account.filter(|_| mac) {
                account = changed.trim().to_string();
            }
            remember = answer.answer.remember;
            answer.answer.password
        };

        let stream = transport.open(target).await?;
        let mut connector = rfb::VncConnector::<Box<dyn Stream>, PasswordFuture>::new(stream)
            .set_pixel_format(rfb::PixelFormat::bgra())
            .allow_shared(true)
            .add_encoding(rfb::VncEncoding::Tight)
            .add_encoding(rfb::VncEncoding::Zrle)
            .add_encoding(rfb::VncEncoding::Trle)
            .add_encoding(rfb::VncEncoding::CopyRect)
            .add_encoding(rfb::VncEncoding::Raw)
            .add_encoding(rfb::VncEncoding::CursorPseudo)
            .add_encoding(rfb::VncEncoding::ExtendedDesktopSizePseudo)
            .add_encoding(rfb::VncEncoding::DesktopSizePseudo)
            .add_encoding(rfb::VncEncoding::LastRectPseudo);
        if needs_password {
            let secret = password.to_string();
            connector = connector.set_auth_method(Box::pin(async move { Ok(secret) }));
            if mac {
                connector = connector.set_ard_credentials(account.clone(), password.to_string());
            }
        }
        let started = async { connector.build()?.try_start().await?.finish() };
        let result = tokio::time::timeout(target.timeout, started)
            .await
            .map_err(|_| anyhow!("{endpoint} stopped answering while signing in"))?;
        match result {
            Ok(client) => {
                let name = client.server_name().to_string();
                return Ok((
                    client,
                    SignedIn {
                        account: if mac { account } else { String::new() },
                        password,
                        remember,
                        mac,
                        name,
                    },
                ));
            }
            Err(rfb::VncError::WrongPassword | rfb::VncError::ArdAuthFailed(_)) => {
                log::info!("{endpoint} refused the password");
                refused = true;
                known = None;
            }
            // Under RFB 3.8 vnc-rs gives a refused VNC password as the
            // server's reason, which is all there is to tell it by.
            Err(rfb::VncError::General(reason))
                if needs_password && !mac && reason != "Channel closed" =>
            {
                log::info!("{endpoint} refused the password: {reason}");
                refused = true;
                known = None;
            }
            Err(error) => bail!("signing in to {endpoint} failed: {error}"),
        }
    }
}

/// The session: the server's pictures into the framebuffer, and the
/// user's input out.
struct Session {
    shared: Arc<Shared>,
    reports: Sender<Report>,
    clipboard: bool,
    /// The buttons held, as VNC's pointer events carry them each time.
    buttons: u8,
    pointer: (u16, u16),
    /// A size asked for before the server said whether it resizes.
    pending_resize: Option<(u16, u16)>,
    told_ascii: bool,
}

/// One turn of the session's loop.
enum Step {
    Event(Result<rfb::VncEvent, rfb::VncError>),
    Command(Option<Command>),
    Refresh,
}

impl Session {
    fn new(
        shared: Arc<Shared>,
        reports: Sender<Report>,
        clipboard: bool,
        target: &VncTarget,
    ) -> Self {
        let pending_resize = (target.width > 0 && target.height > 0).then(|| {
            (
                u16::try_from(target.width).unwrap_or(u16::MAX),
                u16::try_from(target.height).unwrap_or(u16::MAX),
            )
        });
        Self {
            shared,
            reports,
            clipboard,
            buttons: 0,
            pointer: (0, 0),
            pending_resize,
            told_ascii: false,
        }
    }

    fn report(&self, event: VncEvent) {
        let _ = self.reports.send(Report::Event(event));
        self.wake();
    }

    fn wake(&self) {
        if let Some(wake) = &self.shared.waker {
            wake();
        }
    }

    /// Take events until the desktop's size is known -- vnc-rs tells it
    /// first -- and then until the first picture, briefly: a server that
    /// resizes says so in the update that brings it, and whether it does
    /// decides how the window is laid out, before the window exists.
    async fn first_size(&mut self, client: &rfb::VncClient, timeout: Duration) -> Result<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        while self.shared.framebuffer().width() <= 1 {
            let event = tokio::time::timeout_at(deadline, client.recv_event())
                .await
                .map_err(|_| anyhow!("the server sent no desktop"))??;
            if let Err(reason) = self.event(client, event) {
                bail!("{reason}");
            }
        }
        let deadline = tokio::time::Instant::now() + FIRST_PICTURE;
        while self
            .shared
            .dirty
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
        {
            let Ok(event) = tokio::time::timeout_at(deadline, client.recv_event()).await else {
                break;
            };
            if let Err(reason) = self.event(client, event?) {
                bail!("{reason}");
            }
        }
        Ok(())
    }

    async fn run(mut self, client: rfb::VncClient, mut commands: mpsc::UnboundedReceiver<Command>) {
        let mut refresh = tokio::time::interval(REFRESH);
        refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let reason = loop {
            // Waiting for the server's next event holds vnc-rs's lock, which
            // sending needs: so the wait ends before anything is sent.
            let step = tokio::select! {
                event = client.recv_event() => Step::Event(event),
                command = commands.recv() => Step::Command(command),
                _ = refresh.tick() => Step::Refresh,
            };
            let outcome = match step {
                Step::Event(Ok(event)) => self.event(&client, event),
                Step::Event(Err(error)) => Err(format!("The connection ended: {error}")),
                Step::Command(Some(Command::Disconnect) | None) => {
                    let _ = client.close().await;
                    Err(String::from("Disconnected."))
                }
                Step::Command(Some(command)) => self.command(&client, command).await,
                Step::Refresh => client
                    .input(rfb::X11Event::Refresh)
                    .await
                    .map_err(|e| format!("The connection ended: {e}")),
            };
            if let Err(reason) = outcome {
                break reason;
            }
        };
        self.report(VncEvent::Disconnected(reason));
    }

    async fn command(&mut self, client: &rfb::VncClient, command: Command) -> Result<(), String> {
        let ended = |e: rfb::VncError| format!("The connection ended: {e}");
        match command {
            Command::Input(inputs) => {
                for input in inputs {
                    for event in self.translate(input) {
                        client.input(event).await.map_err(ended)?;
                    }
                }
            }
            Command::Resize { width, height } => {
                let size = (
                    u16::try_from(width).unwrap_or(u16::MAX),
                    u16::try_from(height).unwrap_or(u16::MAX),
                );
                self.pending_resize = Some(size);
                self.resize_if_ready(client);
            }
            Command::Clipboard(text) => {
                if self.clipboard {
                    let (ascii, lossy) = ascii(&text);
                    if lossy && !self.told_ascii {
                        self.told_ascii = true;
                        self.report(VncEvent::Notice(String::from(
                            "Only plain English text can be copied to a VNC server: \
                             other characters were sent as \"?\".",
                        )));
                    }
                    client
                        .input(rfb::X11Event::CopyText(ascii))
                        .await
                        .map_err(ended)?;
                }
            }
            Command::Disconnect => unreachable!("handled by the loop"),
        }
        Ok(())
    }

    /// Send a held resize once the server has said it resizes, unless the
    /// desktop is that size already. A server that cannot keeps its size.
    fn resize_if_ready(&mut self, client: &rfb::VncClient) {
        if !self.shared.can_resize.load(Ordering::Relaxed) {
            return;
        }
        let Some((width, height)) = self.pending_resize.take() else {
            return;
        };
        let (w, h) = {
            let fb = self.shared.framebuffer();
            (fb.width(), fb.height())
        };
        if (u32::from(width), u32::from(height)) == (w, h) || width < 16 || height < 16 {
            return;
        }
        let client = client.clone();
        // vnc-rs waits for the server's answer, which arrives among the
        // events the loop is taking: so not in the loop.
        tokio::spawn(async move {
            if let Err(error) = client.resize_desktop(width, height).await {
                log::info!("the server did not resize to {width}x{height}: {error}");
            }
        });
    }

    fn translate(&mut self, input: Input) -> Vec<rfb::X11Event> {
        let pointer = |p: (u16, u16), buttons: u8| {
            rfb::X11Event::PointerEvent(rfb::ClientMouseEvent {
                position_x: p.0,
                position_y: p.1,
                bottons: buttons,
            })
        };
        match input {
            Input::Key { keysym, down } => vec![rfb::X11Event::KeyEvent(rfb::ClientKeyEvent {
                keycode: keysym,
                down,
            })],
            Input::Pointer { x, y } => {
                self.pointer = (x, y);
                vec![pointer(self.pointer, self.buttons)]
            }
            Input::Button { button, down } => {
                let bit = match button {
                    Button::Left => 1,
                    Button::Middle => 2,
                    Button::Right => 4,
                };
                if down {
                    self.buttons |= bit;
                } else {
                    self.buttons &= !bit;
                }
                vec![pointer(self.pointer, self.buttons)]
            }
            Input::Wheel {
                vertical,
                horizontal,
            } => {
                // Each notch is a click of a button: 4 up, 5 down, 6 left,
                // 7 right.
                let mut events = Vec::new();
                for (count, negative, positive) in [(vertical, 8, 16), (horizontal, 32, 64)] {
                    let bit = if count < 0 { negative } else { positive };
                    for _ in 0..count.abs().min(MAX_NOTCHES) {
                        events.push(pointer(self.pointer, self.buttons | bit));
                        events.push(pointer(self.pointer, self.buttons));
                    }
                }
                events
            }
        }
    }

    /// One of vnc-rs's events, into the framebuffer or out to the client.
    /// An error ends the session, with its reason.
    fn event(&mut self, client: &rfb::VncClient, event: rfb::VncEvent) -> Result<(), String> {
        match event {
            rfb::VncEvent::SetResolution(screen) => {
                self.resized(u32::from(screen.width), u32::from(screen.height));
            }
            rfb::VncEvent::DesktopUpdate(update) => {
                let supported = client.desktop_layout().is_some();
                self.shared.can_resize.store(supported, Ordering::Relaxed);
                if let Some(layout) = update.layout {
                    self.resized(u32::from(layout.width), u32::from(layout.height));
                }
                self.resize_if_ready(client);
            }
            rfb::VncEvent::RawImage(rect, data) => self.raw(rect, &data),
            rfb::VncEvent::Copy(to, from) => self.copy(to, from),
            rfb::VncEvent::JpegImage(rect, data) => self.jpeg(rect, &data),
            rfb::VncEvent::SetCursor(rect, data) => self.cursor(rect, &data),
            rfb::VncEvent::Text(text) => {
                if self.clipboard {
                    self.report(VncEvent::Clipboard(text));
                }
            }
            rfb::VncEvent::Error(error) => return Err(format!("The connection ended: {error}")),
            _ => {}
        }
        Ok(())
    }

    fn resized(&mut self, width: u32, height: u32) {
        {
            let mut fb = self.shared.framebuffer();
            if (fb.width(), fb.height()) == (width, height) {
                return;
            }
            *fb = Framebuffer::new(width, height);
        }
        // Whatever was waiting to be drawn was of the old size.
        *self.shared.dirty.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.report(VncEvent::Resized { width, height });
    }

    /// The rectangle `rect` is new: tell the client, once until it looks.
    fn damaged(&self, rect: Rect) {
        let mut dirty = self.shared.dirty.lock().unwrap_or_else(|e| e.into_inner());
        let first = dirty.is_none();
        *dirty = Some(dirty.map_or(rect, |d| d.union(&rect)));
        drop(dirty);
        if first {
            let _ = self.reports.send(Report::FrameReady);
            self.wake();
        }
    }

    /// Pixels into the framebuffer, where they fit in it.
    fn draw(&self, rect: rfb::Rect, pixels: impl Fn(usize) -> u32) {
        let rect = Rect::new(
            u32::from(rect.x),
            u32::from(rect.y),
            u32::from(rect.width),
            u32::from(rect.height),
        );
        {
            let mut fb = self.shared.framebuffer();
            let clipped = rect.intersect(&fb.bounds());
            if clipped.is_empty() {
                return;
            }
            for y in clipped.y..clipped.bottom() {
                let row = fb.row_mut(y, clipped.x, clipped.width);
                let start =
                    (y - rect.y) as usize * rect.width as usize + (clipped.x - rect.x) as usize;
                for (i, px) in row.iter_mut().enumerate() {
                    *px = pixels(start + i);
                }
            }
        }
        self.damaged(rect);
    }

    /// `B G R X` bytes, the format asked for.
    fn raw(&self, rect: rfb::Rect, data: &[u8]) {
        if data.len() < usize::from(rect.width) * usize::from(rect.height) * 4 {
            return;
        }
        self.draw(rect, |i| {
            let p = &data[i * 4..i * 4 + 4];
            u32::from_le_bytes([p[0], p[1], p[2], 0])
        });
    }

    fn copy(&self, to: rfb::Rect, from: rfb::Rect) {
        let source = {
            let fb = self.shared.framebuffer();
            let from = Rect::new(
                u32::from(from.x),
                u32::from(from.y),
                u32::from(from.width),
                u32::from(from.height),
            );
            if !fb.bounds().contains(&from) {
                return;
            }
            fb.extract(&from)
        };
        self.draw(to, |i| source.get(i).copied().unwrap_or(0));
    }

    fn jpeg(&self, rect: rfb::Rect, data: &[u8]) {
        let mut decoder = zune_jpeg::JpegDecoder::new(Cursor::new(data));
        let Ok(pixels) = decoder.decode() else {
            log::warn!("a JPEG rectangle would not decode");
            return;
        };
        let area = usize::from(rect.width) * usize::from(rect.height);
        let components = pixels.len().checked_div(area).unwrap_or(0);
        match components {
            3 | 4 => self.draw(rect, |i| {
                let p = &pixels[i * components..];
                u32::from_be_bytes([0, p[0], p[1], p[2]])
            }),
            1 => self.draw(rect, |i| {
                u32::from_be_bytes([0, pixels[i], pixels[i], pixels[i]])
            }),
            _ => log::warn!("a JPEG rectangle was not the size it said"),
        }
    }

    /// The pointer's image: `B G R A` with the alpha its mask gave.
    fn cursor(&self, rect: rfb::Rect, data: &[u8]) {
        let (w, h) = (rect.width, rect.height);
        let cursor = if w == 0 || h == 0 || data.len() < usize::from(w) * usize::from(h) * 4 {
            CursorImage {
                width: 0,
                height: 0,
                hot_x: 0,
                hot_y: 0,
                argb: Vec::new(),
            }
        } else {
            let argb = data
                .as_chunks::<4>()
                .0
                .iter()
                .take(usize::from(w) * usize::from(h))
                .map(|&[b, g, r, a]| {
                    if a == 0 {
                        0
                    } else {
                        u32::from_be_bytes([0xff, r, g, b])
                    }
                })
                .collect();
            CursorImage {
                width: w,
                height: h,
                hot_x: rect.x.min(w - 1),
                hot_y: rect.y.min(h - 1),
                argb,
            }
        };
        self.report(VncEvent::Cursor(cursor));
    }
}

/// `text` as ASCII, and whether anything had to be replaced. VNC's
/// clipboard is Latin-1, but vnc-rs writes it as UTF-8, which agrees with
/// Latin-1 only for ASCII: so ASCII is what is sent.
fn ascii(text: &str) -> (String, bool) {
    let mut lossy = false;
    let out = text
        .chars()
        .map(|c| {
            if c.is_ascii() {
                c
            } else {
                lossy = true;
                '?'
            }
        })
        .collect();
    (out, lossy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ascii_is_copied() {
        assert_eq!(ascii("tab\tline\n"), ("tab\tline\n".into(), false));
        assert_eq!(ascii("naïve €5"), ("na?ve ?5".into(), true));
    }

    #[tokio::test]
    async fn a_probe_reads_what_a_mac_offers() {
        let (mut client, mut server) = tokio::io::duplex(256);
        let serving = tokio::spawn(async move {
            server.write_all(b"RFB 003.889\n").await.unwrap();
            let mut version = [0u8; 12];
            server.read_exact(&mut version).await.unwrap();
            assert_eq!(&version, b"RFB 003.008\n");
            server.write_all(&[4, 30, 33, 36, 35]).await.unwrap();
        });
        let offer = probe(&mut client).await.unwrap();
        serving.await.unwrap();
        assert_eq!(
            offer,
            Offer {
                apple: true,
                password: false,
                none: false
            }
        );
    }

    #[tokio::test]
    async fn a_probe_reads_an_old_servers_one_type() {
        let (mut client, mut server) = tokio::io::duplex(256);
        let serving = tokio::spawn(async move {
            server.write_all(b"RFB 003.003\n").await.unwrap();
            let mut version = [0u8; 12];
            server.read_exact(&mut version).await.unwrap();
            assert_eq!(&version, b"RFB 003.003\n");
            server.write_all(&2u32.to_be_bytes()).await.unwrap();
        });
        let offer = probe(&mut client).await.unwrap();
        serving.await.unwrap();
        assert!(offer.password && !offer.apple && !offer.none);
    }

    #[tokio::test]
    async fn a_refusal_says_why() {
        let (mut client, mut server) = tokio::io::duplex(256);
        tokio::spawn(async move {
            server.write_all(b"RFB 003.008\n").await.unwrap();
            let mut version = [0u8; 12];
            server.read_exact(&mut version).await.unwrap();
            let why = b"Too many authentication failures";
            server.write_all(&[0]).await.unwrap();
            server
                .write_all(&(why.len() as u32).to_be_bytes())
                .await
                .unwrap();
            server.write_all(why).await.unwrap();
        });
        let error = probe(&mut client).await.unwrap_err().to_string();
        assert!(
            error.contains("Too many authentication failures"),
            "{error}"
        );
    }
}

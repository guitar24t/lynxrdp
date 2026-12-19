//! A connection to a Windows computer's Remote Desktop, and its session.
//!
//! IronRDP is async; the rest of LynxRDP is threads. Each [`RdpClient`] has
//! one thread of its own running a single-threaded tokio runtime, and on it
//! one task: the session. That task owns the connection and IronRDP's
//! `ActiveStage`, and selects between the server's messages and commands
//! from the client (input, resizes, clipboard). A thread of its own, not a
//! shared runtime, because connecting asks the user questions from inside
//! the TLS handshake and waits for the answers, and because IronRDP's sign-in
//! is not `Send`. Pictures are composited by IronRDP into an image of its own
//! and copied, a changed rectangle at a time, into a [`Framebuffer`] the
//! client shares with its user interface; the user interface is told a
//! frame is ready, coalesced, rather than sent pixels.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _, Result};
use crossbeam_channel::{Receiver, Sender};
use ironrdp_cliprdr::pdu::{ClipboardFormatId, FormatDataResponse};
use ironrdp_cliprdr::CliprdrClient;
use ironrdp_connector::connection_activation::{
    ConnectionActivationSequence, ConnectionActivationState,
};
use ironrdp_connector::{ClientConnector, ConnectionResult, Credentials, DesktopSize};
use ironrdp_core::WriteBuf;
use ironrdp_displaycontrol::client::DisplayControlClient;
use ironrdp_dvc::DrdynvcClient;
use ironrdp_egfx::client::{GraphicsPipelineClient, GraphicsPipelineHandler};
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_graphics::pointer::DecodedPointer;
use ironrdp_input::{Database, MousePosition, Operation, Scancode, WheelRotations};
use ironrdp_pdu::gcc::KeyboardType;
use ironrdp_pdu::geometry::InclusiveRectangle;
use ironrdp_pdu::input::fast_path::{FastPathInputEvent, KeyboardFlags};
use ironrdp_pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp_pdu::rdp::client_info::{CompressionType, PerformanceFlags, TimezoneInfo};
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_tokio::{FramedWrite as _, TokioFramed};
use lynxrdp_proto::message::CursorImage;
use lynxrdp_proto::{Framebuffer, Rect};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use crate::certs::CertificatePins;
use crate::clipboard::{self, Note};
use crate::input::{Button, Input};
use crate::prompt::Questions;
use crate::target::RdpTarget;
use crate::Cancelled;

/// Something the session has to tell the user interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RdpEvent {
    /// The framebuffer changed in `dirty`.
    Frame { dirty: Rect },
    /// The desktop is a new size; the framebuffer already is.
    Resized { width: u32, height: u32 },
    /// The pointer's shape. A zero-sized image hides it.
    Cursor(CursorImage),
    /// The computer moved the pointer.
    CursorPosition { x: u16, y: u16 },
    /// Text copied on the computer.
    Clipboard(String),
    /// Something to tell the user.
    Notice(String),
    /// The session is over, and why.
    Disconnected(String),
}

/// What the session tells the client; frames arrive as [`RdpEvent::Frame`]
/// once the client takes the accumulated dirty area.
#[derive(Debug)]
enum Report {
    FrameReady,
    Event(RdpEvent),
}

enum Command {
    Input(Vec<Input>),
    Resize { width: u32, height: u32, scale: u32 },
    Clipboard(String),
    Disconnect,
}

/// What the client and its session share.
struct Shared {
    framebuffer: Mutex<Framebuffer>,
    /// The area changed since the client last took it.
    dirty: Mutex<Option<Rect>>,
    waker: Option<Waker>,
}

/// Wakes the user interface when there is something to poll.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// A connected session with a Windows computer.
pub struct RdpClient {
    shared: Arc<Shared>,
    reports: Receiver<Report>,
    commands: mpsc::UnboundedSender<Command>,
    /// Signalled when the session's thread has finished.
    done: Receiver<()>,
    cursor: Option<CursorImage>,
    closed: Option<String>,
    endpoint: String,
    user: String,
    password: Zeroizing<String>,
    remember: bool,
}

impl std::fmt::Debug for RdpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RdpClient")
            .field("endpoint", &self.endpoint)
            .field("user", &self.user)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl RdpClient {
    /// Connect and sign in, asking `questions` what has to be asked: whether
    /// to trust the computer's certificate, the first time, and the
    /// password, unless `target` has it. Blocks until the desktop is up or
    /// connecting failed. A refused password is asked for again, up to three
    /// times.
    pub fn connect(
        target: RdpTarget,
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
            waker,
        });
        let task_shared = Arc::clone(&shared);
        let endpoint = target.endpoint();
        std::thread::Builder::new()
            .name(String::from("lynxrdp-rdp"))
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ =
                            ready_tx.send(Err(anyhow!(error).context("starting the RDP runtime")));
                        return;
                    }
                };
                runtime.block_on(async move {
                    match connect(&target, questions).await {
                        Ok(connected) => {
                            let signed_in = SignedIn {
                                user: connected.user.clone(),
                                password: connected.password.clone(),
                                remember: connected.remember,
                            };
                            // The session sizes the framebuffer: before
                            // `connect` returns, so its caller's first look
                            // at the size is the desktop's.
                            let session = Session::new(
                                connected,
                                task_shared,
                                report_tx,
                                target.clipboard,
                                target.scale,
                            );
                            let _ = ready_tx.send(Ok(signed_in));
                            session.run(command_rx).await;
                        }
                        Err(error) => {
                            let _ = ready_tx.send(Err(error));
                        }
                    }
                });
                let _ = done_tx.send(());
            })
            .context("starting the RDP thread")?;
        let signed_in = ready_rx
            .recv()
            .map_err(|_| anyhow!("the RDP connection stopped before it finished"))??;
        Ok(Self {
            shared,
            reports,
            commands,
            done,
            cursor: None,
            closed: None,
            endpoint,
            user: signed_in.user,
            password: signed_in.password,
            remember: signed_in.remember,
        })
    }

    /// `host:port`.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// The account signed in with, and its password, for a reconnection to
    /// reuse and for the caller to keep in the keychain if the user asked.
    pub fn credentials(&self) -> (&str, &Zeroizing<String>) {
        (&self.user, &self.password)
    }

    /// Whether the user asked for the password to be remembered.
    pub fn remember_password(&self) -> bool {
        self.remember
    }

    /// The desktop as last drawn. Hold the guard briefly: the session waits
    /// for it to write the next picture.
    pub fn framebuffer(&self) -> MutexGuard<'_, Framebuffer> {
        self.shared
            .framebuffer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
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
    pub fn poll_event(&mut self, timeout: Duration) -> Option<RdpEvent> {
        let report = self.reports.recv_timeout(timeout).ok()?;
        self.take(report)
    }

    /// The next event, if one is waiting.
    pub fn try_event(&mut self) -> Option<RdpEvent> {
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

    fn take(&mut self, report: Report) -> Option<RdpEvent> {
        let event = match report {
            Report::FrameReady => {
                let dirty = self
                    .shared
                    .dirty
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()?;
                RdpEvent::Frame { dirty }
            }
            Report::Event(event) => event,
        };
        match &event {
            RdpEvent::Cursor(cursor) => self.cursor = Some(cursor.clone()),
            RdpEvent::Disconnected(reason) => self.closed = Some(reason.clone()),
            _ => {}
        }
        Some(event)
    }

    /// Send input. Returns an error once the session is over.
    pub fn input(&self, input: Vec<Input>) -> Result<()> {
        self.command(Command::Input(input))
    }

    /// Ask Windows to make the desktop `width` by `height` at `scale`
    /// percent, as the window it is shown in changes. Windows that cannot
    /// resize a session keep its size.
    pub fn resize(&self, width: u32, height: u32, scale: u32) -> Result<()> {
        self.command(Command::Resize {
            width,
            height,
            scale,
        })
    }

    /// Text copied here, offered to the computer's clipboard.
    pub fn set_clipboard(&self, text: &str) -> Result<()> {
        self.command(Command::Clipboard(text.to_string()))
    }

    /// Sign out of nothing: end the connection, leaving the user's session
    /// running on the computer, as closing Remote Desktop's window does.
    pub fn disconnect(&mut self) {
        if self.closed.is_none() {
            let _ = self.commands.send(Command::Disconnect);
            // The session says goodbye first, if it can, briefly.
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

impl Drop for RdpClient {
    fn drop(&mut self) {
        self.disconnect();
    }
}

struct SignedIn {
    user: String,
    password: Zeroizing<String>,
    remember: bool,
}

/// The connection, signed in and ready for the session.
struct Connected {
    framed: TokioFramed<Box<dyn AsyncReadWrite>>,
    result: ConnectionResult,
    user: String,
    password: Zeroizing<String>,
    remember: bool,
}

trait AsyncReadWrite: AsyncRead + AsyncWrite + Unpin + Send + Sync {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Sync> AsyncReadWrite for T {}

/// Connect and sign in: TCP, the RDP negotiation, TLS with the certificate
/// checked, then NLA with the password -- asked for only now, after the
/// computer has proved it is the one trusted before, and asked again if
/// Windows refuses it.
async fn connect(target: &RdpTarget, questions: Arc<dyn Questions>) -> Result<Connected> {
    let endpoint = target.endpoint();
    let pins = CertificatePins::new(&target.pins);
    let mut user = target.user.clone();
    let mut secret = target.password.clone();
    // The forms of the account still to try with this password: as typed,
    // then -- for an e-mail address -- as a Microsoft account.
    let mut forms: Option<Vec<String>> = None;
    let mut remember = false;
    let mut refused = false;
    let mut asked = 0;
    loop {
        let tcp = tokio::time::timeout(
            target.timeout,
            TcpStream::connect((target.host.as_str(), target.port)),
        )
        .await
        .map_err(|_| {
            anyhow!(
                "{endpoint} did not answer within {} seconds",
                target.timeout.as_secs()
            )
        })?
        .with_context(|| format!("connecting to {endpoint}"))?;
        tcp.set_nodelay(true).ok();
        let client_addr = tcp
            .local_addr()
            .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
        let mut framed = TokioFramed::new(tcp);
        let mut connector = connector(target, client_addr);
        let should_upgrade = tokio::time::timeout(
            target.timeout,
            ironrdp_tokio::connect_begin(&mut framed, &mut connector),
        )
        .await
        .map_err(|_| anyhow!("{endpoint} stopped answering while connecting"))?
        .map_err(|e| {
            anyhow!(
                "{endpoint} did not accept the connection: {}",
                connector_message(&e)
            )
        })?;
        let (stream, leftover) = framed.into_inner();
        let (tls, certificate) = crate::tls::upgrade(
            stream,
            &target.host,
            &endpoint,
            &pins,
            Arc::clone(&questions),
        )
        .await?;
        let upgraded = ironrdp_tokio::mark_as_upgraded(should_upgrade, &mut connector);
        let server_public_key = ironrdp_tls::extract_tls_server_public_key(&certificate)
            .ok_or_else(|| anyhow!("the server's certificate has no public key"))?
            .to_vec();
        let stream: Box<dyn AsyncReadWrite> = Box::new(tls);
        let mut framed = TokioFramed::new_with_leftover(stream, leftover);

        // Only now, with the computer's identity checked, the password:
        // asked for, or asked for again once every form of the account
        // has been refused with the last one.
        let password = match secret.clone() {
            Some(password) => password,
            None => {
                if asked == 3 {
                    bail!("{endpoint} refused the password three times");
                }
                asked += 1;
                let (account, _) = crate::target::split_account(&user);
                let answer = questions
                    .password(&endpoint, &account, refused)
                    .ok_or(Cancelled)?;
                if let Some(changed) = answer.user {
                    user = changed;
                }
                remember = answer.answer.remember;
                forms = None;
                secret = Some(answer.answer.password.clone());
                answer.answer.password
            }
        };
        let remaining = forms.get_or_insert_with(|| crate::target::account_forms(&user));
        let form = remaining.remove(0);
        let (account, domain) = crate::target::split_account(&form);
        connector.config.credentials = Credentials::UsernamePassword {
            username: account.clone(),
            password: password.to_string(),
        };
        connector.config.domain = domain;

        let finished = tokio::time::timeout(
            target.timeout,
            ironrdp_tokio::connect_finalize(
                upgraded,
                connector,
                &mut framed,
                &mut NoKerberos,
                target.host.clone().into(),
                server_public_key,
                None,
            ),
        )
        .await
        .map_err(|_| anyhow!("{endpoint} stopped answering while signing in"))?;
        match finished {
            Ok(outcome) => {
                let result = outcome.into_connected().map_err(|e| {
                    anyhow!(
                        "{endpoint} redirected the connection, which LynxRDP does not follow: {e}"
                    )
                })?;
                return Ok(Connected {
                    framed,
                    result,
                    // The form that signed in, so a reconnection uses it.
                    user: form,
                    password,
                    remember,
                });
            }
            Err(error) if is_logon_failure(&error) => {
                log::info!("{endpoint} refused the password for {form}");
                if forms.as_ref().is_some_and(|f| f.is_empty()) {
                    // Every form refused it: the password is wrong.
                    refused = true;
                    secret = None;
                    forms = None;
                }
            }
            Err(error) => bail!(
                "signing in to {endpoint} failed: {}",
                connector_message(&error)
            ),
        }
    }
}

// `enable_audio_playback` must still be given; `audio_playback_mode`
// overrides it.
#[allow(deprecated)]
fn connector(target: &RdpTarget, client_addr: SocketAddr) -> ClientConnector {
    let (width, height) = desktop_size(target.width.into(), target.height.into());
    let config = ironrdp_connector::Config {
        credentials: Credentials::UsernamePassword {
            username: String::new(),
            password: String::new(),
        },
        domain: None,
        enable_tls: true,
        enable_credssp: true,
        enable_standard_rdp_security: false,
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_layout: 0,
        keyboard_functional_keys_count: 12,
        connection_type: ironrdp_pdu::gcc::ConnectionType::Lan,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: DesktopSize {
            width: width as u16,
            height: height as u16,
        },
        monitor_layout: None,
        bitmap: None,
        client_build: 0,
        client_name: target.client_name.clone(),
        client_dir: String::from("C:\\Windows\\System32\\mstscax.dll"),
        platform: platform(),
        enable_server_pointer: true,
        request_data: None,
        autologon: false,
        enable_audio_playback: crate::sound::enabled(target),
        enable_audio_capture: false,
        redirect_multiple_audio_devices: false,
        // Sound off means off, not playing in an empty room on the computer.
        audio_playback_mode: Some(if crate::sound::enabled(target) {
            ironrdp_connector::AudioPlaybackMode::Client
        } else {
            ironrdp_connector::AudioPlaybackMode::Disabled
        }),
        compression_type: Some(CompressionType::Rdp61),
        pointer_software_rendering: false,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: true,
        rdp_version: ironrdp_pdu::gcc::RdpVersion::V5_PLUS,
        performance_flags: PerformanceFlags::ENABLE_FONT_SMOOTHING
            | PerformanceFlags::ENABLE_DESKTOP_COMPOSITION,
        desktop_scale_factor: target.scale,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        hardware_id: None,
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        dynamic_time_zone: None,
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: ironrdp_pdu::rdp::capability_sets::RailSupportLevel::empty(),
    };
    let drdynvc = DrdynvcClient::new()
        .with_dynamic_channel(DisplayControlClient::new(|_| Ok(Vec::new())))
        .with_dynamic_channel(graphics_pipeline());
    let mut connector = ClientConnector::new(config, client_addr).with_static_channel(drdynvc);
    if target.clipboard {
        let (backend, _) = clipboard::Backend::new();
        // The notes go nowhere until the session replaces the backend's
        // with its own: the channel is only made here.
        connector = connector.with_static_channel(CliprdrClient::new(Box::new(backend)));
    }
    connector = crate::sound::channels(connector, target);
    connector
}

fn graphics_pipeline() -> GraphicsPipelineClient {
    struct Handler;
    impl GraphicsPipelineHandler for Handler {}
    let factory = crate::h264::factory();
    let first = factory.as_ref().and_then(|make| make());
    let mut pipeline = GraphicsPipelineClient::new(Box::new(Handler), first);
    if let Some(make) = factory {
        pipeline = pipeline.with_h264_decoder_factory(Box::new(move || make()));
    }
    pipeline
}

/// Windows wants an even width, and nothing larger than 8192 either way.
fn desktop_size(width: u32, height: u32) -> (u32, u32) {
    (width.clamp(200, 8192) & !1, height.clamp(200, 8192))
}

fn platform() -> MajorPlatformType {
    if cfg!(target_os = "windows") {
        MajorPlatformType::WINDOWS
    } else if cfg!(target_os = "ios") {
        MajorPlatformType::IOS
    } else if cfg!(target_os = "macos") {
        MajorPlatformType::MACINTOSH
    } else if cfg!(target_os = "android") {
        MajorPlatformType::ANDROID
    } else {
        MajorPlatformType::UNIX
    }
}

/// Kerberos is not offered, so CredSSP never asks for the network.
struct NoKerberos;

impl ironrdp_tokio::NetworkClient for NoKerberos {
    async fn send(
        &mut self,
        _request: &ironrdp_connector::sspi::generator::NetworkRequest,
    ) -> ironrdp_connector::ConnectorResult<Vec<u8>> {
        Err(ironrdp_connector::general_err!("Kerberos is not supported"))
    }
}

/// Whether Windows refused the account or its password.
fn is_logon_failure(error: &ironrdp_connector::ConnectorError) -> bool {
    let text = format!("{error:#} {error:?}").to_ascii_lowercase();
    [
        "logon",
        "logondenied",
        "logon_denied",
        "0xc000006d",
        "wrong password",
        "access is denied",
        "authentication failed",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

fn connector_message(error: &ironrdp_connector::ConnectorError) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// The session task.
struct Session {
    framed: TokioFramed<Box<dyn AsyncReadWrite>>,
    stage: ActiveStage,
    image: DecodedImage,
    activation: ironrdp_connector::connection_activation::ConnectionActivationFactory,
    input: Database,
    notes: Arc<Mutex<Vec<Note>>>,
    clipboard: bool,
    local_text: Option<String>,
    /// The latest size asked for, held until Display Control is up: Windows
    /// opens that channel a moment after sign-in, and a window or screen
    /// asks for its size at once.
    pending_resize: Option<(u32, u32, u32)>,
    /// The scale the desktop was last asked for at.
    scale: u32,
    shared: Arc<Shared>,
    reports: Sender<Report>,
}

impl Session {
    fn new(
        connected: Connected,
        shared: Arc<Shared>,
        reports: Sender<Report>,
        clipboard: bool,
        scale: u32,
    ) -> Self {
        let Connected { framed, result, .. } = connected;
        let size = result.desktop_size;
        let image = DecodedImage::new(PixelFormat::BgrX32, size.width, size.height);
        let activation = result.activation_factory.clone();
        let mut stage = ActiveStageBuilder {
            static_channels: result.static_channels,
            user_channel_id: result.user_channel_id,
            io_channel_id: result.io_channel_id,
            message_channel_id: result.message_channel_id,
            share_id: result.share_id,
            compression_type: Some(CompressionType::Rdp61),
            enable_server_pointer: result.enable_server_pointer,
            pointer_software_rendering: false,
        }
        .build();
        // The clipboard channel's backend was made before there was a
        // session to tell; give it this session's notes.
        let notes = match stage
            .get_svc_processor_mut::<CliprdrClient>()
            .and_then(|channel| channel.downcast_backend_mut::<clipboard::Backend>())
        {
            Some(backend) => {
                let (fresh, notes) = clipboard::Backend::new();
                *backend = fresh;
                notes
            }
            None => Arc::new(Mutex::new(Vec::new())),
        };
        {
            let mut fb = shared.framebuffer.lock().unwrap_or_else(|e| e.into_inner());
            fb.resize(u32::from(size.width), u32::from(size.height));
        }
        let session = Self {
            framed,
            stage,
            image,
            activation,
            input: Database::new(),
            notes,
            clipboard,
            local_text: None,
            pending_resize: None,
            scale,
            shared,
            reports,
        };
        session.report(RdpEvent::Resized {
            width: size.width.into(),
            height: size.height.into(),
        });
        session
    }

    async fn run(mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        let reason = match self.serve(&mut commands).await {
            Ok(reason) => reason,
            Err(error) => format!("The connection was lost: {error:#}"),
        };
        self.report(RdpEvent::Disconnected(reason));
    }

    async fn serve(&mut self, commands: &mut mpsc::UnboundedReceiver<Command>) -> Result<String> {
        loop {
            tokio::select! {
                frame = self.framed.read_pdu() => {
                    let (action, payload) = match frame {
                        Ok(frame) => frame,
                        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                            return Ok(String::from("The computer closed the connection."));
                        }
                        Err(e) => return Err(e.into()),
                    };
                    let outputs = self.stage.process(&mut self.image, action, &payload, None)?;
                    if let Some(reason) = self.handle(outputs).await? {
                        return Ok(reason);
                    }
                    self.clipboard_notes().await?;
                    self.resize_if_ready().await?;
                }
                command = commands.recv() => match command {
                    None | Some(Command::Disconnect) => {
                        if let Ok(goodbye) = self.stage.graceful_shutdown() {
                            let _ = Box::pin(self.handle(goodbye)).await;
                        }
                        return Ok(String::from("Disconnected. The session is still running on the computer."));
                    }
                    Some(Command::Input(input)) => {
                        let events = self.events_for(input);
                        if !events.is_empty() {
                            let outputs = self.stage.process_fastpath_input(&mut self.image, &events)?;
                            if let Some(reason) = self.handle(outputs).await? {
                                return Ok(reason);
                            }
                        }
                    }
                    Some(Command::Resize { width, height, scale }) => {
                        self.pending_resize = Some((width, height, scale));
                        self.resize_if_ready().await?;
                    }
                    Some(Command::Clipboard(text)) => {
                        if self.clipboard {
                            self.local_text = Some(text.replace("\r\n", "\n").replace('\n', "\r\n"));
                            // Before the channel is up, the text waits:
                            // the channel's first question announces it.
                            self.announce_local(false).await?;
                        }
                    }
                },
            }
        }
    }

    /// Ask Windows for the size wanted, once Display Control is up. A size
    /// the desktop already has is not asked for; a server with no Display
    /// Control keeps its size.
    async fn resize_if_ready(&mut self) -> Result<()> {
        let Some((width, height, scale)) = self.pending_resize else {
            return Ok(());
        };
        match self.stage.display_control_ready() {
            Some(true) => {}
            Some(false) => return Ok(()),
            None => {
                self.pending_resize = None;
                return Ok(());
            }
        }
        self.pending_resize = None;
        let (width, height) = desktop_size(width, height);
        let scale = scale.clamp(100, 500);
        if (width, height)
            == (
                u32::from(self.image.width()),
                u32::from(self.image.height()),
            )
            && self.scale == scale
        {
            return Ok(());
        }
        if let Some(frame) = self.stage.encode_resize(width, height, Some(scale), None) {
            self.framed.write_all(&frame?).await?;
            self.scale = scale;
        }
        Ok(())
    }

    /// Act on what processing produced. Returns the reason, when it ends
    /// the session.
    async fn handle(&mut self, outputs: Vec<ActiveStageOutput>) -> Result<Option<String>> {
        for output in outputs {
            match output {
                ActiveStageOutput::ResponseFrame(frame) => {
                    if !frame.is_empty() {
                        self.framed.write_all(&frame).await?;
                    }
                }
                ActiveStageOutput::GraphicsUpdate(region) => self.picture(&region),
                ActiveStageOutput::PointerDefault => self.report(RdpEvent::Cursor(default_arrow())),
                ActiveStageOutput::PointerHidden => self.report(RdpEvent::Cursor(CursorImage {
                    width: 0,
                    height: 0,
                    hot_x: 0,
                    hot_y: 0,
                    argb: Vec::new(),
                })),
                ActiveStageOutput::PointerPosition { x, y } => {
                    self.report(RdpEvent::CursorPosition { x, y })
                }
                ActiveStageOutput::PointerBitmap(pointer) => {
                    self.report(RdpEvent::Cursor(cursor_image(&pointer)))
                }
                ActiveStageOutput::Terminate(reason) => {
                    return Ok(Some(format!("The computer ended the session: {reason}.")));
                }
                ActiveStageOutput::DeactivateAll => self.reactivate().await?,
                _ => {}
            }
        }
        self.follow_size();
        Ok(None)
    }

    /// The Deactivation-Reactivation Sequence ([MS-RDPBCGR] 1.3.1.3): Windows
    /// runs the capability exchange again, as after signing in or when the
    /// desktop's size changes outside the graphics pipeline.
    async fn reactivate(&mut self) -> Result<()> {
        let mut sequence: ConnectionActivationSequence = self.activation.create();
        let mut buffer = WriteBuf::new();
        loop {
            let written = ironrdp_tokio::single_sequence_step_read(
                &mut self.framed,
                &mut sequence,
                &mut buffer,
            )
            .await
            .map_err(|e| anyhow!("reactivating the session: {}", connector_message(&e)))?;
            if written.size().is_some() {
                self.framed.write_all(buffer.filled()).await?;
            }
            if let ConnectionActivationState::Finalized {
                desktop_size,
                share_id,
                enable_server_pointer,
                pointer_software_rendering,
                static_channel_chunk_size,
                ..
            } = sequence.connection_activation_state()
            {
                self.image =
                    DecodedImage::new(PixelFormat::BgrX32, desktop_size.width, desktop_size.height);
                if !self.stage.reactivate(
                    sequence.io_channel_id(),
                    sequence.user_channel_id(),
                    share_id,
                    enable_server_pointer,
                    pointer_software_rendering,
                    static_channel_chunk_size,
                ) {
                    bail!("the computer reactivated the session with an unusable channel size");
                }
                self.follow_size();
                return Ok(());
            }
        }
    }

    /// Keep the framebuffer the size of the desktop, which changes when the
    /// graphics pipeline resets or the session is reactivated.
    fn follow_size(&mut self) {
        let (width, height) = (
            u32::from(self.image.width()),
            u32::from(self.image.height()),
        );
        let changed = {
            let mut fb = self
                .shared
                .framebuffer
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if (fb.width(), fb.height()) == (width, height) {
                false
            } else {
                fb.resize(width, height);
                true
            }
        };
        if changed {
            *self.shared.dirty.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.report(RdpEvent::Resized { width, height });
            self.copy(&InclusiveRectangle {
                left: 0,
                top: 0,
                right: self.image.width().saturating_sub(1),
                bottom: self.image.height().saturating_sub(1),
            });
        }
    }

    /// Copy a changed region of IronRDP's image into the framebuffer, and
    /// say a frame is ready if one was not already waiting.
    fn picture(&mut self, region: &InclusiveRectangle) {
        self.follow_size();
        self.copy(region);
    }

    fn copy(&self, region: &InclusiveRectangle) {
        let (width, height) = (
            u32::from(self.image.width()),
            u32::from(self.image.height()),
        );
        let left = u32::from(region.left).min(width);
        let top = u32::from(region.top).min(height);
        let right = (u32::from(region.right) + 1).min(width);
        let bottom = (u32::from(region.bottom) + 1).min(height);
        if right <= left || bottom <= top {
            return;
        }
        let rect = Rect::new(left, top, right - left, bottom - top);
        {
            let mut fb = self
                .shared
                .framebuffer
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if (fb.width(), fb.height()) != (width, height) {
                return;
            }
            let data = self.image.data();
            let stride = self.image.stride();
            for y in top..bottom {
                let row = &data[y as usize * stride + left as usize * 4
                    ..y as usize * stride + right as usize * 4];
                let out = fb.row_mut(y, left, right - left);
                for (pixel, bgrx) in out.iter_mut().zip(row.as_chunks::<4>().0) {
                    // B, G, R, X in memory, little-endian: 0x00RRGGBB once X
                    // is cleared.
                    *pixel = u32::from_le_bytes(*bgrx) & 0x00ff_ffff;
                }
            }
        }
        let first = {
            let mut dirty = self.shared.dirty.lock().unwrap_or_else(|e| e.into_inner());
            let first = dirty.is_none();
            *dirty = Some(match dirty.take() {
                Some(before) => before.union(&rect),
                None => rect,
            });
            first
        };
        if first {
            self.send(Report::FrameReady);
        }
    }

    fn events_for(&mut self, input: Vec<Input>) -> Vec<FastPathInputEvent> {
        let mut events = Vec::new();
        for item in input {
            match item {
                Input::Key { scancode, down } => {
                    let key = Scancode::from_u16(scancode);
                    let op = if down {
                        Operation::KeyPressed(key)
                    } else {
                        Operation::KeyReleased(key)
                    };
                    events.extend(self.input.apply([op]));
                }
                Input::Text(text) => {
                    for unit in text.encode_utf16() {
                        events.push(FastPathInputEvent::UnicodeKeyboardEvent(
                            KeyboardFlags::empty(),
                            unit,
                        ));
                        events.push(FastPathInputEvent::UnicodeKeyboardEvent(
                            KeyboardFlags::RELEASE,
                            unit,
                        ));
                    }
                }
                Input::PointerMove { x, y } => {
                    events.extend(
                        self.input
                            .apply([Operation::MouseMove(MousePosition { x, y })]),
                    );
                }
                Input::Button { button, down } => {
                    let button = match button {
                        Button::Left => ironrdp_input::MouseButton::Left,
                        Button::Middle => ironrdp_input::MouseButton::Middle,
                        Button::Right => ironrdp_input::MouseButton::Right,
                        Button::X1 => ironrdp_input::MouseButton::X1,
                        Button::X2 => ironrdp_input::MouseButton::X2,
                    };
                    let op = if down {
                        Operation::MouseButtonPressed(button)
                    } else {
                        Operation::MouseButtonReleased(button)
                    };
                    events.extend(self.input.apply([op]));
                }
                Input::Wheel {
                    vertical,
                    horizontal,
                } => {
                    let mut ops = Vec::new();
                    if vertical != 0 {
                        ops.push(Operation::WheelRotations(WheelRotations {
                            is_vertical: true,
                            rotation_units: vertical,
                        }));
                    }
                    if horizontal != 0 {
                        ops.push(Operation::WheelRotations(WheelRotations {
                            is_vertical: false,
                            rotation_units: horizontal,
                        }));
                    }
                    events.extend(self.input.apply(ops));
                }
                Input::Locks { caps, num, scroll } => {
                    events.push(ironrdp_input::synchronize_event(scroll, num, caps, false));
                }
                Input::ReleaseAll => events.extend(self.input.release_all()),
            }
        }
        events
    }

    /// Act on what the clipboard channel noted while a message was
    /// processed.
    async fn clipboard_notes(&mut self) -> Result<()> {
        for note in clipboard::take(&self.notes) {
            match note {
                // The channel asks while it is starting, and does not finish
                // starting until it is answered: always answer.
                Note::AnnounceLocal => self.announce_local(true).await?,
                Note::RemoteCopiedText => {
                    let messages = self
                        .stage
                        .get_svc_processor_mut::<CliprdrClient>()
                        .map(|channel| channel.initiate_paste(ClipboardFormatId::CF_UNICODETEXT));
                    self.send_clipboard(messages).await?;
                }
                Note::RemoteText(text) => {
                    let text = text.trim_end_matches('\0').replace("\r\n", "\n");
                    self.report(RdpEvent::Clipboard(text));
                }
                Note::LocalTextRequested => {
                    let text = self.local_text.clone().unwrap_or_default();
                    let messages =
                        self.stage
                            .get_svc_processor_mut::<CliprdrClient>()
                            .map(|channel| {
                                channel.submit_format_data(FormatDataResponse::new_unicode_string(
                                    &text,
                                ))
                            });
                    self.send_clipboard(messages).await?;
                }
                Note::UnknownFormatRequested => {
                    let messages = self
                        .stage
                        .get_svc_processor_mut::<CliprdrClient>()
                        .map(|channel| channel.submit_format_data(FormatDataResponse::new_error()));
                    self.send_clipboard(messages).await?;
                }
            }
        }
        Ok(())
    }

    /// Tell Windows what the local clipboard holds: text, or nothing.
    /// `starting` when the channel asked, as it does while starting; a copy
    /// the user made is only announced once the channel is up.
    async fn announce_local(&mut self, starting: bool) -> Result<()> {
        let formats = if self.local_text.is_some() {
            clipboard::text_formats().to_vec()
        } else {
            Vec::new()
        };
        let messages = self
            .stage
            .get_svc_processor_mut::<CliprdrClient>()
            .filter(|channel| starting || channel.is_ready())
            .map(|channel| channel.initiate_copy(&formats));
        self.send_clipboard(messages).await
    }

    async fn send_clipboard(
        &mut self,
        messages: Option<
            ironrdp_pdu::PduResult<ironrdp_cliprdr::CliprdrSvcMessages<ironrdp_cliprdr::Client>>,
        >,
    ) -> Result<()> {
        let Some(messages) = messages else {
            return Ok(());
        };
        let messages = messages.map_err(|e| anyhow!("clipboard: {e}"))?;
        let frame = self.stage.process_svc_processor_messages(messages)?;
        self.framed.write_all(&frame).await?;
        Ok(())
    }

    fn report(&self, event: RdpEvent) {
        self.send(Report::Event(event));
    }

    fn send(&self, report: Report) {
        let _ = self.reports.send(report);
        if let Some(wake) = &self.shared.waker {
            wake();
        }
    }
}

/// The server's pointer as our cursor: premultiplied `0xAARRGGBB`.
fn cursor_image(pointer: &DecodedPointer) -> CursorImage {
    let argb = pointer
        .bitmap_data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|rgba| {
            let a = u32::from(rgba[3]);
            let premultiply = |c: u8| (u32::from(c) * a + 127) / 255;
            a << 24 | premultiply(rgba[0]) << 16 | premultiply(rgba[1]) << 8 | premultiply(rgba[2])
        })
        .collect();
    CursorImage {
        width: pointer.width,
        height: pointer.height,
        hot_x: pointer.hotspot_x,
        hot_y: pointer.hotspot_y,
        argb,
    }
}

/// Windows' default pointer, for when the server asks for it by name: a
/// white arrow outlined in black.
fn default_arrow() -> CursorImage {
    const ROWS: [&str; 19] = [
        "X..........",
        "XX.........",
        "XOX........",
        "XOOX.......",
        "XOOOX......",
        "XOOOOX.....",
        "XOOOOOX....",
        "XOOOOOOX...",
        "XOOOOOOOX..",
        "XOOOOOOOOX.",
        "XOOOOOOOOOX",
        "XOOOOOOXXXX",
        "XOOOXOOX...",
        "XOOXXOOX...",
        "XOX..XOOX..",
        "XX...XOOX..",
        "X.....XOOX.",
        "......XOOX.",
        ".......XX..",
    ];
    let argb = ROWS
        .iter()
        .flat_map(|row| {
            row.bytes().map(|c| match c {
                b'X' => 0xff00_0000,
                b'O' => 0xffff_ffff,
                _ => 0,
            })
        })
        .collect();
    CursorImage {
        width: 11,
        height: 19,
        hot_x: 0,
        hot_y: 0,
        argb,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_sizes_are_even_and_bounded() {
        assert_eq!(desktop_size(1281, 801), (1280, 801));
        assert_eq!(desktop_size(10, 10), (200, 200));
        assert_eq!(desktop_size(10_000, 9_000), (8192, 8192));
    }

    #[test]
    fn pointers_become_premultiplied_argb() {
        let pointer = DecodedPointer {
            width: 2,
            height: 1,
            hotspot_x: 1,
            hotspot_y: 0,
            bitmap_data: vec![255, 0, 0, 255, 255, 255, 255, 128],
        };
        let cursor = cursor_image(&pointer);
        assert_eq!(cursor.argb, vec![0xffff_0000, 0x8080_8080]);
        assert_eq!((cursor.hot_x, cursor.hot_y), (1, 0));
        let arrow = default_arrow();
        assert_eq!(arrow.argb.len(), 11 * 19);
    }
}

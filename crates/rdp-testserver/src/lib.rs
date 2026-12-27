//! An RDP server for testing LynxRDP's Remote Desktop client.
//!
//! Ported from WRHS's test server (`guitar24t/IronRDP@wrhs`,
//! `wrhs/test-server`), on the published `ironrdp-server`. It streams a test
//! pattern and a tone, and reports what the client did:
//!
//! - Picture: over the graphics pipeline as H.264 (AVC420) when the client
//!   decodes it, as uncompressed surface updates when it supports the
//!   pipeline without H.264, and as plain bitmap updates without the
//!   pipeline. The pattern is the left half red, the right half blue and a
//!   white square moving to the right along the top, so a test can check the
//!   colours and see the picture move.
//! - Sound: a 440 Hz tone over RDPSND -- AAC, MS ADPCM or PCM, offered as
//!   Windows offers them -- when the client asks for audio.
//! - Clipboard: text the client copies is reported; text set with
//!   [`Server::copy`] is offered to the client as a copy on the server.
//! - Input: every key, character and pointer event is reported.
//! - Pointer: a solid green 64x64 square, hot spot at its top left, which is
//!   the size of Windows' pointers at 200%, so a client's drawing of it can
//!   be measured.
//!
//! Not part of any release: it exists for `crates/rdp/tests` and for the iOS
//! app's tests (`apple/ios/test-rdp-server.sh`).

use core::net::SocketAddr;
use core::num::{NonZeroU16, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context as _};
use ironrdp_cliprdr::backend::{ClipboardMessage, CliprdrBackend, CliprdrBackendFactory};
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest,
    FileContentsResponse, FormatDataRequest, FormatDataResponse, LockDataId,
};
use ironrdp_connector::DesktopSize;
use ironrdp_egfx::pdu::{Avc420Region, CapabilitiesAdvertisePdu, CapabilitySet};
use ironrdp_egfx::server::GraphicsPipelineHandler;
use ironrdp_rdpsnd::pdu::{AudioFormat, WaveFormat};
use ironrdp_rdpsnd::server::{
    NegotiatedFormat, RdpsndError, RdpsndServerHandler, RdpsndServerMessage,
};
use ironrdp_server::{
    BitmapUpdate, CliprdrServerFactory, Credentials, DisplayContext, DisplayUpdate,
    EgfxServerMessage, GfxContext, GfxServerFactory, GfxServerHandle, KeyboardEvent, MouseEvent,
    PixelFormat, RGBAPointer, RdpServer, RdpServerDisplay, RdpServerDisplayUpdates,
    RdpServerInputHandler, ServerEvent, ServerEventSender, ServerResult, SoundServerFactory,
    TlsIdentityCtx,
};
use ironrdp_svc::ChannelFlags;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::{interval, sleep_until, Duration, Instant};

const BOX: usize = 64;

/// The colours of the pattern, for tests to look for.
pub const RED: [u8; 3] = [200, 30, 30];
pub const BLUE: [u8; 3] = [30, 30, 200];
pub const WHITE: [u8; 3] = [255, 255, 255];
/// Where the moving square runs: rows 32 to 96.
pub const SQUARE_TOP: u32 = 32;
pub const SQUARE_SIZE: u32 = BOX as u32;

/// How the server is set up.
#[derive(Clone, Debug)]
pub struct Options {
    pub bind: SocketAddr,
    /// NLA (CredSSP) rather than TLS alone.
    pub nla: bool,
    pub user: String,
    pub password: String,
    /// The account's domain, as Windows holds a Microsoft account:
    /// `MicrosoftAccount`.
    pub domain: Option<String>,
    /// A multiple of 16 wide, even high.
    pub width: u16,
    pub height: u16,
    /// Open the desktop at the size the client connects with, as Windows
    /// does, rather than at `width` by `height`.
    pub client_size: bool,
    pub fps: u64,
    /// Offer the graphics pipeline.
    pub gfx: bool,
    /// Offer sound.
    pub sound: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            nla: true,
            user: String::from("user"),
            password: String::from("pass"),
            domain: None,
            width: 1024,
            height: 768,
            client_size: false,
            fps: 30,
            gfx: true,
            sound: true,
        }
    }
}

/// What the client did, as the server saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observed {
    /// The graphics pipeline is up, with or without H.264.
    GraphicsPipeline {
        h264: bool,
    },
    /// Sound started, in this format: `aac`, `adpcm` or `pcm`.
    Sound {
        format: String,
        rate: u32,
    },
    /// A key, by scancode.
    Key {
        scancode: u16,
        down: bool,
    },
    /// A character typed with no key.
    Character {
        unit: u16,
        down: bool,
    },
    Pointer {
        x: u16,
        y: u16,
    },
    Button {
        button: String,
        down: bool,
    },
    Wheel {
        vertical: bool,
        units: i16,
    },
    /// The lock keys' state, from a synchronize event.
    Locks {
        caps: bool,
        num: bool,
        scroll: bool,
    },
    /// Text the client copied.
    Clipboard(String),
    /// The desktop size the client connected with. With
    /// [`Options::client_size`] only: without it, what the client confirms
    /// is the server's own size, whatever it asked for.
    InitialSize {
        width: u16,
        height: u16,
    },
    /// The client asked for the desktop at this size and scale (Display
    /// Control).
    Layout {
        width: u32,
        height: u32,
        scale: u32,
    },
}

type Events = Arc<Mutex<Option<UnboundedSender<ServerEvent>>>>;
type Observer = Arc<dyn Fn(Observed) + Send + Sync>;

fn send(events: &Events, event: ServerEvent) {
    if let Some(sender) = events.lock().expect("poisoned").as_ref() {
        let _ = sender.send(event);
    }
}

/// A running test server.
pub struct Server {
    addr: SocketAddr,
    events: Events,
    clipboard: Arc<Mutex<Option<String>>>,
    observed: crossbeam_channel::Receiver<Observed>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    /// Start serving on a thread of its own, with the certificate and key
    /// at these paths (PEM).
    pub fn start(options: Options, cert: &Path, key: &Path) -> anyhow::Result<Self> {
        let (observed_tx, observed) = crossbeam_channel::unbounded();
        let observer: Observer = Arc::new(move |event| {
            let _ = observed_tx.send(event);
        });
        let identity = TlsIdentityCtx::init_from_paths(cert, key).context("TLS identity")?;
        // Bound here and served as it is, so the port is listening before
        // `start` returns: releasing it for IronRDP's server to bind again
        // left a moment in which a client was refused.
        let listener = std::net::TcpListener::bind(options.bind).context("binding")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let events: Events = Arc::new(Mutex::new(None));
        let clipboard = Arc::new(Mutex::new(None));
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = {
            let events = Arc::clone(&events);
            let clipboard = Arc::clone(&clipboard);
            std::thread::Builder::new()
                .name(String::from("rdp-test-server"))
                .spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("runtime");
                    runtime.block_on(async move {
                        let result = serve(
                            options, listener, identity, events, clipboard, observer, stopped,
                            ready_tx,
                        )
                        .await;
                        if let Err(error) = result {
                            eprintln!("rdp-test-server: {error:#}");
                        }
                    });
                })?
        };
        ready_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .context("the server did not start")?;
        Ok(Self {
            addr,
            events,
            clipboard,
            observed,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Wait up to `timeout` for something matching `want`, returning it and
    /// dropping what came before.
    pub fn wait_for(
        &self,
        timeout: std::time::Duration,
        want: impl Fn(&Observed) -> bool,
    ) -> Option<Observed> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let left = deadline.checked_duration_since(std::time::Instant::now())?;
            let event = self.observed.recv_timeout(left).ok()?;
            if want(&event) {
                return Some(event);
            }
        }
    }

    /// Everything observed so far, without waiting.
    pub fn drain(&self) -> Vec<Observed> {
        self.observed.try_iter().collect()
    }

    /// Copy `text` on the server: the client is told, and fetches it.
    pub fn copy(&self, text: &str) {
        *self.clipboard.lock().expect("poisoned") = Some(text.to_string());
        send(
            &self.events,
            ServerEvent::Clipboard(ClipboardMessage::SendInitiateCopy(vec![
                ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT),
            ])),
        );
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        send(
            &self.events,
            ServerEvent::Shutdown(String::from("test over")),
        );
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve(
    options: Options,
    listener: std::net::TcpListener,
    identity: TlsIdentityCtx,
    events: Events,
    clipboard: Arc<Mutex<Option<String>>>,
    observer: Observer,
    stopped: tokio::sync::oneshot::Receiver<()>,
    ready: std::sync::mpsc::Sender<()>,
) -> anyhow::Result<()> {
    let acceptor = identity.make_acceptor().context("TLS acceptor")?;
    let addr = listener.local_addr()?;
    let mut source = Source {
        listener: tokio::net::TcpListener::from_std(listener)?,
    };
    let builder = RdpServer::builder().with_addr(addr);
    let builder = if options.nla {
        builder.with_hybrid(acceptor, identity.pub_key.clone())
    } else {
        builder.with_tls(acceptor)
    };
    let picture = Picture {
        width: options.width,
        height: options.height,
        frame_ms: 1000 / options.fps.clamp(1, 120),
    };
    let mut server = builder
        .with_input_handler(Input {
            observer: Arc::clone(&observer),
        })
        .with_display_handler(Display {
            events: Arc::clone(&events),
            picture,
            client_size: options.client_size,
            observer: Arc::clone(&observer),
        })
        .with_honor_client_desktop_size(options.client_size.then_some(DesktopSize {
            width: 8192,
            height: 8192,
        }))
        .with_cliprdr_factory(Some(Box::new(Clipboard {
            events: Arc::clone(&events),
            text: clipboard,
            observer: Arc::clone(&observer),
        })))
        .with_sound_factory(options.sound.then(|| {
            Box::new(Sound {
                events: Arc::clone(&events),
                observer: Arc::clone(&observer),
            }) as Box<dyn SoundServerFactory>
        }))
        .with_gfx_factory(options.gfx.then(|| {
            Box::new(Gfx {
                events: Arc::clone(&events),
            }) as Box<dyn GfxServerFactory>
        }))
        .build();
    server.set_credentials(Some(Credentials {
        username: options.user,
        password: options.password,
        domain: options.domain,
    }));
    let _ = ready.send(());
    tokio::select! {
        result = server.serve(&mut source) => result.context("server"),
        _ = stopped => Ok(()),
    }
}

/// The listener `start` bound, as IronRDP's server takes connections.
struct Source {
    listener: tokio::net::TcpListener,
}

#[async_trait::async_trait]
impl ironrdp_server::ConnectionSource for Source {
    type Stream = tokio::net::TcpStream;

    async fn accept(
        &mut self,
    ) -> std::io::Result<Option<ironrdp_server::IncomingConnection<Self::Stream>>> {
        let (stream, peer) = self.listener.accept().await?;
        stream.set_nodelay(true).ok();
        Ok(Some(ironrdp_server::IncomingConnection::new(
            stream,
            ironrdp_server::TransportTls::Managed,
            Some(peer),
        )))
    }
}

/// A self-signed certificate and key for `localhost`, written as PEM into
/// `dir`. Returns their paths.
pub fn self_signed(dir: &Path, name: &str) -> anyhow::Result<(PathBuf, PathBuf)> {
    let certified = rcgen::generate_simple_self_signed(vec![
        String::from("localhost"),
        String::from("127.0.0.1"),
    ])?;
    let cert = dir.join(format!("{name}.crt"));
    let key = dir.join(format!("{name}.key"));
    std::fs::write(&cert, certified.cert.pem())?;
    std::fs::write(&key, certified.signing_key.serialize_pem())?;
    Ok((cert, key))
}

// ---------------------------------------------------------------- picture

#[derive(Clone, Copy)]
struct Picture {
    width: u16,
    height: u16,
    frame_ms: u64,
}

/// Picture `n` of the test pattern, RGBA.
fn pattern(picture: Picture, n: u64) -> Vec<u8> {
    let (w, h) = (usize::from(picture.width), usize::from(picture.height));
    let box_x = usize::try_from(n * 8).expect("fits") % (w - BOX);
    let top = SQUARE_TOP as usize;
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let px = &mut rgba[(y * w + x) * 4..][..4];
            let in_box = (box_x..box_x + BOX).contains(&x) && (top..top + BOX).contains(&y);
            let color = if in_box {
                WHITE
            } else if x < w / 2 {
                RED
            } else {
                BLUE
            };
            px.copy_from_slice(&[color[0], color[1], color[2], 255]);
        }
    }
    rgba
}

fn clamp(v: i32) -> u8 {
    u8::try_from(v.clamp(0, 255)).expect("clamped")
}

/// RGBA to YUV 4:2:0 planes with the forward transform of MS-RDPEGFX
/// 3.3.8.3.1 ("Color Conversion"), which is what a client converts back with.
fn rgba_to_yuv420(rgba: &[u8], w: usize, h: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let px = |x: usize, y: usize| {
        let p = &rgba[(y * w + x) * 4..][..3];
        (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]))
    };
    let mut luma = vec![0; w * h];
    for y in 0..h {
        for x in 0..w {
            let (r, g, b) = px(x, y);
            luma[y * w + x] = clamp((54 * r + 183 * g + 18 * b) >> 8);
        }
    }
    let (cw, ch) = (w / 2, h / 2);
    let (mut u, mut v) = (vec![0; cw * ch], vec![0; cw * ch]);
    for y in 0..ch {
        for x in 0..cw {
            let (mut su, mut sv) = (0, 0);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let (r, g, b) = px(2 * x + dx, 2 * y + dy);
                su += ((-29 * r - 99 * g + 128 * b) >> 8) + 128;
                sv += ((128 * r - 116 * g - 12 * b) >> 8) + 128;
            }
            u[y * cw + x] = clamp((su + 2) / 4);
            v[y * cw + x] = clamp((sv + 2) / 4);
        }
    }
    (luma, u, v)
}

fn rgba_to_bgra(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[2], p[1], p[0], 255])
        .collect()
}

#[derive(Clone)]
struct Display {
    events: Events,
    picture: Picture,
    client_size: bool,
    observer: Observer,
}

#[async_trait::async_trait]
impl RdpServerDisplay for Display {
    async fn size(&mut self) -> DesktopSize {
        DesktopSize {
            width: self.picture.width,
            height: self.picture.height,
        }
    }

    async fn request_initial_size(&mut self, client_size: DesktopSize) -> DesktopSize {
        if self.client_size {
            (self.picture.width, self.picture.height) = (client_size.width, client_size.height);
            (self.observer)(Observed::InitialSize {
                width: client_size.width,
                height: client_size.height,
            });
        }
        self.size().await
    }

    fn request_layout(&mut self, layout: ironrdp_displaycontrol::pdu::DisplayControlMonitorLayout) {
        if let Some(monitor) = layout.monitors().first() {
            let (width, height) = monitor.dimensions();
            (self.observer)(Observed::Layout {
                width,
                height,
                scale: monitor.desktop_scale_factor().unwrap_or(100),
            });
        }
    }

    async fn updates(
        &mut self,
        ctx: DisplayContext,
    ) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        Ok(Box::new(Updates {
            gfx: ctx.gfx_handle,
            events: Arc::clone(&self.events),
            picture: self.picture,
            observer: Arc::clone(&self.observer),
            frame: 0,
            next_frame: Instant::now(),
            surface: None,
            encoder: None,
            encoded: Vec::new(),
            sent: 0,
            pointer_sent: false,
        }))
    }
}

struct Updates {
    gfx: Option<GfxServerHandle>,
    events: Events,
    picture: Picture,
    observer: Observer,
    frame: u64,
    /// The server drops and re-creates the update future whenever another
    /// event comes first (audio arrives every 20 ms), so the frame clock is a
    /// deadline kept here.
    next_frame: Instant,
    surface: Option<u16>,
    encoder: Option<openh264::encoder::Encoder>,
    /// The H.264 pictures of one loop, encoded on the first pass and sent
    /// again after, so that encoding does not limit the picture rate.
    encoded: Vec<Vec<u8>>,
    /// H.264 pictures sent.
    sent: u64,
    /// Whether the pointer's shape has been sent, which is done first.
    pointer_sent: bool,
}

/// The pointer's side: Windows' pointers are 32 pixels at 100% and grow
/// with its scaling, so this is one at 200%.
pub const POINTER_SIZE: u16 = 64;

/// The pointer: [`POINTER_SIZE`] square, solid green (a colour the pattern
/// never has), its hot spot at the top left.
fn pointer() -> RGBAPointer {
    let pixels = usize::from(POINTER_SIZE) * usize::from(POINTER_SIZE);
    RGBAPointer {
        cache_index: 0,
        width: POINTER_SIZE,
        height: POINTER_SIZE,
        hot_x: 0,
        hot_y: 0,
        data: [0u8, 255, 0, 255].repeat(pixels),
    }
}

/// Pictures in the H.264 loop: two seconds at 30 per second, starting with a
/// key frame.
const LOOP: u64 = 60;

impl Updates {
    /// Sends one picture over the graphics pipeline. Returns false when the
    /// pipeline is not (yet) ready.
    fn send_gfx(&mut self) -> anyhow::Result<bool> {
        let Some(gfx) = &self.gfx else {
            return Ok(false);
        };
        let (width, height) = (self.picture.width, self.picture.height);
        let mut server = gfx.lock().expect("poisoned");
        if !server.is_ready() {
            return Ok(false);
        }
        let surface = match self.surface {
            Some(surface) => surface,
            None => {
                server.set_output_dimensions(width, height);
                let surface = server
                    .create_surface(width, height)
                    .context("create surface")?;
                server.map_surface_to_output(surface, 0, 0);
                if server.supports_avc420() {
                    self.encoder =
                        Some(openh264::encoder::Encoder::new().context("H.264 encoder")?);
                }
                (self.observer)(Observed::GraphicsPipeline {
                    h264: self.encoder.is_some(),
                });
                self.surface = Some(surface);
                surface
            }
        };
        // Skipping a frame after encoding it would break the H.264 reference
        // chain.
        if !server.should_backpressure() {
            let ts = u32::try_from((self.frame * self.picture.frame_ms) % u64::from(u32::MAX))
                .expect("fits");
            if let Some(encoder) = self.encoder.as_mut() {
                let index = usize::try_from(self.sent % LOOP).expect("fits");
                if self.encoded.len() <= index {
                    let (w, h) = (usize::from(width), usize::from(height));
                    let (y, u, v) = rgba_to_yuv420(&pattern(self.picture, self.sent % LOOP), w, h);
                    let yuv =
                        openh264::formats::YUVSlices::new((&y, &u, &v), (w, h), (w, w / 2, w / 2));
                    if index == 0 {
                        encoder.force_intra_frame();
                    }
                    self.encoded
                        .push(encoder.encode(&yuv).context("encode")?.to_vec());
                }
                let data = &self.encoded[index];
                let region = [Avc420Region::full_frame(width, height, 22)];
                if server
                    .send_avc420_frame(surface, data, &region, ts)
                    .is_some()
                {
                    self.sent += 1;
                } else if self.encoded.len() < usize::try_from(LOOP).expect("fits") {
                    // Not sent during the first pass: start the loop over.
                    self.encoded.clear();
                    self.sent = 0;
                } else {
                    // Go on from the next loop's key frame.
                    self.sent = (self.sent / LOOP + 1) * LOOP;
                }
            } else {
                let rgba = pattern(self.picture, self.frame);
                server.send_uncompressed_frame(surface, &rgba_to_bgra(&rgba), width, height, ts);
            }
        }
        let channel_id = server.channel_id();
        let messages = server.drain_output();
        drop(server);
        if let Some(channel_id) = channel_id {
            if !messages.is_empty() {
                let messages = ironrdp_dvc::encode_dvc_messages(
                    channel_id,
                    messages,
                    ChannelFlags::SHOW_PROTOCOL,
                )
                .map_err(|e| anyhow::anyhow!("encode: {e}"))?;
                send(
                    &self.events,
                    ServerEvent::Egfx(EgfxServerMessage::SendMessages { messages }),
                );
            }
        }
        Ok(true)
    }
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Updates {
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        if !self.pointer_sent {
            self.pointer_sent = true;
            return Ok(Some(DisplayUpdate::RGBAPointer(pointer())));
        }
        loop {
            sleep_until(self.next_frame).await;
            self.next_frame = (self.next_frame + Duration::from_millis(self.picture.frame_ms))
                .max(Instant::now());
            self.frame += 1;
            match self.send_gfx() {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    eprintln!("rdp-test-server: graphics pipeline frame failed: {error:#}")
                }
            }
            // Give the pipeline two seconds to come up, then fall back to
            // bitmaps.
            if self.gfx.is_some() && self.frame < 60 || !self.frame.is_multiple_of(3) {
                continue;
            }
            let (width, height) = (self.picture.width, self.picture.height);
            return Ok(Some(DisplayUpdate::Bitmap(BitmapUpdate {
                x: 0,
                y: 0,
                width: NonZeroU16::new(width).expect("non-zero"),
                height: NonZeroU16::new(height).expect("non-zero"),
                format: PixelFormat::BgrA32,
                data: rgba_to_bgra(&pattern(self.picture, self.frame)).into(),
                stride: NonZeroUsize::new(usize::from(width) * 4).expect("non-zero"),
            })));
        }
    }
}

struct Gfx {
    events: Events,
}

struct GfxHandler;

impl GraphicsPipelineHandler for GfxHandler {
    fn capabilities_advertise(&mut self, _pdu: &CapabilitiesAdvertisePdu) {}

    fn on_ready(&mut self, _negotiated: &CapabilitySet) {}
}

impl ServerEventSender for Gfx {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        *self.events.lock().expect("poisoned") = Some(sender);
    }
}

impl GfxServerFactory for Gfx {
    fn build_gfx_handler(&self, _ctx: GfxContext) -> Box<dyn GraphicsPipelineHandler> {
        Box::new(GfxHandler)
    }
}

// ---------------------------------------------------------------- input

struct Input {
    observer: Observer,
}

impl RdpServerInputHandler for Input {
    fn keyboard(&mut self, event: KeyboardEvent) {
        let observed = match event {
            KeyboardEvent::Pressed { code, extended, .. } => Some(Observed::Key {
                scancode: scancode(code, extended),
                down: true,
            }),
            KeyboardEvent::Released { code, extended, .. } => Some(Observed::Key {
                scancode: scancode(code, extended),
                down: false,
            }),
            KeyboardEvent::UnicodePressed(unit) => Some(Observed::Character { unit, down: true }),
            KeyboardEvent::UnicodeReleased(unit) => Some(Observed::Character { unit, down: false }),
            KeyboardEvent::Synchronize(flags) => Some(Observed::Locks {
                caps: flags.contains(ironrdp_pdu::input::fast_path::SynchronizeFlags::CAPS_LOCK),
                num: flags.contains(ironrdp_pdu::input::fast_path::SynchronizeFlags::NUM_LOCK),
                scroll: flags
                    .contains(ironrdp_pdu::input::fast_path::SynchronizeFlags::SCROLL_LOCK),
            }),
            #[allow(unreachable_patterns)]
            _ => None,
        };
        if let Some(observed) = observed {
            (self.observer)(observed);
        }
    }

    fn mouse(&mut self, event: MouseEvent) {
        let observed = match event {
            MouseEvent::Move { x, y } => Observed::Pointer { x, y },
            MouseEvent::Button {
                button, pressed, ..
            } => Observed::Button {
                button: format!("{button:?}").to_lowercase(),
                down: pressed,
            },
            MouseEvent::VerticalScroll { value } => Observed::Wheel {
                vertical: true,
                units: value,
            },
            MouseEvent::HorizontalScroll { value } => Observed::Wheel {
                vertical: false,
                units: value,
            },
            _ => return,
        };
        (self.observer)(observed);
    }
}

fn scancode(code: u8, extended: bool) -> u16 {
    if extended {
        0xe000 | u16::from(code)
    } else {
        u16::from(code)
    }
}

// ---------------------------------------------------------------- clipboard

struct Clipboard {
    events: Events,
    text: Arc<Mutex<Option<String>>>,
    observer: Observer,
}

impl ServerEventSender for Clipboard {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        *self.events.lock().expect("poisoned") = Some(sender);
    }
}

impl CliprdrBackendFactory for Clipboard {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        Box::new(ClipboardBackend {
            events: Arc::clone(&self.events),
            text: Arc::clone(&self.text),
            observer: Arc::clone(&self.observer),
        })
    }
}

impl CliprdrServerFactory for Clipboard {}

struct ClipboardBackend {
    events: Events,
    text: Arc<Mutex<Option<String>>>,
    observer: Observer,
}

impl std::fmt::Debug for ClipboardBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClipboardBackend")
    }
}

impl ironrdp_core::AsAny for ClipboardBackend {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn core::any::Any {
        self
    }
}

impl CliprdrBackend for ClipboardBackend {
    fn temporary_directory(&self) -> &str {
        ""
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
    }

    fn on_ready(&mut self) {}

    fn on_request_format_list(&mut self) {
        send(
            &self.events,
            ServerEvent::Clipboard(ClipboardMessage::SendInitiateCopy(Vec::new())),
        );
    }

    fn on_process_negotiated_capabilities(
        &mut self,
        _capabilities: ClipboardGeneralCapabilityFlags,
    ) {
    }

    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        if available_formats
            .iter()
            .any(|f| f.id() == ClipboardFormatId::CF_UNICODETEXT)
        {
            send(
                &self.events,
                ServerEvent::Clipboard(ClipboardMessage::SendInitiatePaste(
                    ClipboardFormatId::CF_UNICODETEXT,
                )),
            );
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let response = match (&*self.text.lock().expect("poisoned"), request.format) {
            (Some(text), ClipboardFormatId::CF_UNICODETEXT) => {
                FormatDataResponse::new_unicode_string(text)
            }
            _ => FormatDataResponse::new_error(),
        };
        send(
            &self.events,
            ServerEvent::Clipboard(ClipboardMessage::SendFormatData(response)),
        );
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if let Ok(text) = response.to_unicode_string() {
            (self.observer)(Observed::Clipboard(text.trim_end_matches('\0').to_string()));
        }
    }

    fn on_file_contents_request(&mut self, _request: FileContentsRequest) {}

    fn on_file_contents_response(&mut self, _response: FileContentsResponse<'_>) {}

    fn on_lock(&mut self, _data_id: LockDataId) {}

    fn on_unlock(&mut self, _data_id: LockDataId) {}
}

// ---------------------------------------------------------------- sound

struct Sound {
    events: Events,
    observer: Observer,
}

impl ServerEventSender for Sound {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        *self.events.lock().expect("poisoned") = Some(sender);
    }
}

impl SoundServerFactory for Sound {
    fn build_backend(&self) -> Box<dyn RdpsndServerHandler> {
        Box::new(Tone {
            events: Arc::clone(&self.events),
            observer: Arc::clone(&self.observer),
            task: None,
        })
    }
}

struct Tone {
    events: Events,
    observer: Observer,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl std::fmt::Debug for Tone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tone")
    }
}

/// Raw AAC-LC frames of the same tone (44.1 kHz stereo, about 96 kbit/s), as
/// `[u16 big-endian length][frame]`, made with a browser's AAC encoder.
const AAC_FRAMES: &[u8] = include_bytes!("../assets/tone-440hz-44100-stereo.aac");

/// What Windows offers, best first: AAC without extra bytes (as Windows
/// Server 2025 does), MS ADPCM, then PCM. The client advertises the ones it
/// wants, and the first common one wins.
fn formats() -> &'static [AudioFormat] {
    static FORMATS: std::sync::OnceLock<Vec<AudioFormat>> = std::sync::OnceLock::new();
    FORMATS.get_or_init(|| {
        let pcm = |rate: u32| AudioFormat {
            format: WaveFormat::PCM,
            n_channels: 2,
            n_samples_per_sec: rate,
            n_avg_bytes_per_sec: rate * 4,
            n_block_align: 4,
            bits_per_sample: 16,
            data: None,
        };
        vec![
            AudioFormat {
                format: WaveFormat::AAC_MS,
                n_channels: 2,
                n_samples_per_sec: 44_100,
                n_avg_bytes_per_sec: 12_000,
                n_block_align: 4,
                bits_per_sample: 16,
                data: None,
            },
            ironrdp_rdpsnd::codec::ms_adpcm_format(2, 44_100, 2048),
            pcm(48_000),
            pcm(44_100),
        ]
    })
}

/// The AAC frames of the tone.
pub fn aac_frames() -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let mut rest = AAC_FRAMES;
    while let [hi, lo, tail @ ..] = rest {
        let len = usize::from(u16::from_be_bytes([*hi, *lo]));
        let Some((frame, next)) = tail.split_at_checked(len) else {
            break;
        };
        frames.push(frame.to_vec());
        rest = next;
    }
    frames
}

/// One 20 ms block of the tone, interleaved stereo.
fn tone(rate: u32, phase: &mut f64) -> Vec<i16> {
    let step = 2.0 * core::f64::consts::PI * 440.0 / f64::from(rate);
    let mut samples = Vec::new();
    for _ in 0..rate / 50 {
        let sample = (phase.sin() * 0.3 * 32767.0) as i16;
        *phase = (*phase + step) % (2.0 * core::f64::consts::PI);
        samples.extend_from_slice(&[sample, sample]);
    }
    samples
}

impl RdpsndServerHandler for Tone {
    fn get_formats(&self) -> &[AudioFormat] {
        formats()
    }

    fn choose_format<'a>(
        &mut self,
        common: &'a [NegotiatedFormat],
    ) -> Option<&'a NegotiatedFormat> {
        common.first()
    }

    fn start(&mut self, format: &NegotiatedFormat) -> Result<(), Box<dyn RdpsndError>> {
        let format = format.format().clone();
        let rate = format.n_samples_per_sec;
        (self.observer)(Observed::Sound {
            format: match format.format {
                WaveFormat::AAC_MS => "aac",
                WaveFormat::ADPCM => "adpcm",
                _ => "pcm",
            }
            .to_string(),
            rate,
        });
        let events = Arc::clone(&self.events);
        let mut encoder = (format.format == WaveFormat::ADPCM)
            .then(|| ironrdp_rdpsnd::codec::AudioEncoder::new(&format))
            .transpose()
            .map_err(|e| Box::new(std::io::Error::other(e.to_string())) as Box<dyn RdpsndError>)?;
        let aac = (format.format == WaveFormat::AAC_MS).then(aac_frames);
        self.task = Some(tokio::spawn(async move {
            let mut tick = interval(Duration::from_millis(20));
            let started = Instant::now();
            let mut ts: u32 = 0;
            let mut phase = 0.0f64;
            let mut frames_sent = 0u64;
            loop {
                tick.tick().await;
                if let Some(frames) = &aac {
                    // One AAC frame per wave block, each 1024 samples, kept
                    // in step with the clock.
                    let due = started.elapsed().as_secs_f64() * f64::from(rate) / 1024.0;
                    while (frames_sent as f64) < due {
                        let index = usize::try_from(frames_sent).expect("fits") % frames.len();
                        let frame = frames[index].clone();
                        send(
                            &events,
                            ServerEvent::Rdpsnd(RdpsndServerMessage::Wave(frame, ts)),
                        );
                        frames_sent += 1;
                        ts = ts.wrapping_add(23);
                    }
                } else if let Some(encoder) = encoder.as_mut() {
                    let mut data = Vec::new();
                    encoder.encode(&tone(rate, &mut phase), &mut data);
                    if !data.is_empty() {
                        send(
                            &events,
                            ServerEvent::Rdpsnd(RdpsndServerMessage::Wave(data, ts)),
                        );
                    }
                    ts = ts.wrapping_add(20);
                } else {
                    let data = tone(rate, &mut phase)
                        .into_iter()
                        .flat_map(i16::to_le_bytes)
                        .collect();
                    send(
                        &events,
                        ServerEvent::Rdpsnd(RdpsndServerMessage::Wave(data, ts)),
                    );
                    ts = ts.wrapping_add(20);
                }
            }
        }));
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Parse `WxH`, as the command line takes a size.
pub fn parse_size(text: &str) -> anyhow::Result<(u16, u16)> {
    let (w, h) = text.split_once('x').context("a size is WxH")?;
    let (w, h): (u16, u16) = (w.parse()?, h.parse()?);
    if w % 16 != 0 || h % 2 != 0 || w < 128 || h < 128 {
        bail!("the width must be a multiple of 16 and the height even, both at least 128");
    }
    Ok((w, h))
}

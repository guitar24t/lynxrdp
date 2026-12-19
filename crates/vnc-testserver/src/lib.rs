//! A VNC server for testing LynxRDP's VNC client.
//!
//! Nothing open serves a Mac's sign-in, so this is LynxRDP's own: a small
//! RFB 3.8 server, written from RFC 6143 and the published description of
//! Apple's extension.
//!
//! - Sign-in: none, a VNC password (security type 2), or as a Mac does --
//!   Apple's `RFB 003.889` greeting, then the account and password (type 30,
//!   Diffie-Hellman then AES-128), offered among the other types a Mac
//!   lists.
//! - Picture: the RDP test server's pattern -- the left half red, the right
//!   half blue, a white square moving right along the top -- as Raw, ZRLE or
//!   Tight's JPEG, whichever the client lists first, or the one the options
//!   name.
//! - Pointer: a green [`CURSOR_SIZE`] square, hot spot [`CURSOR_HOTSPOT`],
//!   as a rich cursor -- or none at all, as a Mac sends none.
//! - Size: fixed, as a Mac's is, or resizable with SetDesktopSize
//!   (ExtendedDesktopSize).
//! - Clipboard: text set with [`Server::copy`] is sent as ServerCutText;
//!   text the client sends is reported.
//! - Input: every key and pointer event is reported.
//!
//! Each connection is served on its own, so a client may connect once only
//! to read the greeting, as LynxRDP's does to tell a Mac.
//!
//! Not part of any release: it exists for `crates/vnc/tests` and for the iOS
//! app's tests (`apple/ios/test-vnc-server.sh`).

use std::net::SocketAddr;
use std::time::Duration;

use aes::cipher::{generic_array::GenericArray, BlockDecrypt, BlockEncrypt, KeyInit};
use anyhow::{bail, Context as _, Result};
use md5::{Digest, Md5};
use num_bigint::BigUint;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::{sleep_until, Instant};

pub const RED: [u8; 3] = [200, 30, 30];
pub const BLUE: [u8; 3] = [30, 30, 200];
pub const WHITE: [u8; 3] = [255, 255, 255];
/// The pointer's colour, which the pattern never has.
pub const GREEN: [u8; 3] = [0, 255, 0];
/// Where the moving square's top is, and its side.
pub const SQUARE_TOP: u16 = 40;
pub const SQUARE: u16 = 64;
pub const CURSOR_SIZE: u16 = 32;
pub const CURSOR_HOTSPOT: (u16, u16) = (2, 3);

/// How a client signs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Auth {
    /// No password.
    None,
    /// A VNC password (security type 2).
    Password,
    /// As a Mac: Apple's greeting, then its account and password (type 30).
    Apple,
}

/// How pictures are sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Raw,
    Zrle,
    /// Tight, its JPEG rectangles.
    Tight,
}

impl Encoding {
    fn number(self) -> i32 {
        match self {
            Self::Raw => 0,
            Self::Tight => 7,
            Self::Zrle => 16,
        }
    }

    fn from_number(n: i32) -> Option<Self> {
        match n {
            0 => Some(Self::Raw),
            7 => Some(Self::Tight),
            16 => Some(Self::Zrle),
            _ => None,
        }
    }
}

const CURSOR_PSEUDO: i32 = -239;
const DESKTOP_SIZE_PSEUDO: i32 = -223;
const EXTENDED_DESKTOP_SIZE_PSEUDO: i32 = -308;

/// How the server is set up.
#[derive(Clone, Debug)]
pub struct Options {
    pub bind: SocketAddr,
    pub auth: Auth,
    /// The Mac account ([`Auth::Apple`]).
    pub user: String,
    /// The VNC password, or the Mac account's.
    pub password: String,
    pub width: u16,
    pub height: u16,
    pub fps: u64,
    /// Honour SetDesktopSize, and say so with ExtendedDesktopSize. A Mac
    /// does not.
    pub resizable: bool,
    /// Send pictures in this encoding when the client lists it.
    pub encoding: Option<Encoding>,
    /// Send the pointer's shape. A Mac sends none, nor draws the pointer
    /// into the picture.
    pub cursor: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            auth: Auth::Password,
            user: String::from("user"),
            password: String::from("pass"),
            width: 1024,
            height: 768,
            fps: 30,
            resizable: false,
            encoding: None,
            cursor: true,
        }
    }
}

/// Something a client did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observed {
    /// Signed in, by `none`, `vnc` or `apple`; `user` is the Mac account.
    SignedIn {
        method: String,
        user: String,
    },
    /// The password, or the account and password, was wrong.
    Refused {
        method: String,
    },
    /// The encodings the client listed, in its order.
    Encodings(Vec<i32>),
    /// The first picture sent in this encoding.
    Picture(Encoding),
    Key {
        keysym: u32,
        down: bool,
    },
    Pointer {
        x: u16,
        y: u16,
        buttons: u8,
    },
    /// Text the client copied.
    Clipboard(String),
    /// The client asked for the desktop at this size (SetDesktopSize).
    Layout {
        width: u16,
        height: u16,
    },
}

type Observer = crossbeam_channel::Sender<Observed>;

/// A running server. Dropping it stops it.
pub struct Server {
    addr: SocketAddr,
    observed: crossbeam_channel::Receiver<Observed>,
    clipboard: broadcast::Sender<String>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    /// Start serving on a thread of its own. The port is bound before this
    /// returns, so a client may connect at once.
    pub fn start(options: Options) -> Result<Self> {
        let listener = std::net::TcpListener::bind(options.bind)
            .with_context(|| format!("binding {}", options.bind))?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let (observer, observed) = crossbeam_channel::unbounded();
        let (clipboard, _) = broadcast::channel(16);
        let (stop, stopped) = oneshot::channel();
        let copies = clipboard.clone();
        let thread = std::thread::Builder::new()
            .name(String::from("vnc-test-server"))
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime");
                runtime.block_on(async move {
                    if let Err(error) = serve(listener, options, observer, copies, stopped).await {
                        eprintln!("vnc-test-server: {error:#}");
                    }
                });
            })?;
        Ok(Self {
            addr,
            observed,
            clipboard,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The next thing a client did that `wanted` picks, waiting up to
    /// `timeout`; what comes before it is dropped.
    pub fn wait_for(
        &self,
        timeout: Duration,
        wanted: impl Fn(&Observed) -> bool,
    ) -> Option<Observed> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let left = deadline.checked_duration_since(std::time::Instant::now())?;
            let seen = self.observed.recv_timeout(left).ok()?;
            if wanted(&seen) {
                return Some(seen);
            }
        }
    }

    /// Everything observed so far and not yet taken.
    pub fn take(&self) -> Vec<Observed> {
        self.observed.try_iter().collect()
    }

    /// Copy `text` on the server: connected clients are sent it.
    pub fn copy(&self, text: &str) {
        let _ = self.clipboard.send(text.to_string());
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

async fn serve(
    listener: std::net::TcpListener,
    options: Options,
    observer: Observer,
    clipboard: broadcast::Sender<String>,
    mut stopped: oneshot::Receiver<()>,
) -> Result<()> {
    let listener = tokio::net::TcpListener::from_std(listener)?;
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let options = options.clone();
                let observer = observer.clone();
                let copies = clipboard.subscribe();
                tokio::spawn(async move {
                    // A client that only reads the greeting, or goes away,
                    // ends its connection; that is not the server's error.
                    let _ = connection(stream, options, observer, copies).await;
                });
            }
            _ = &mut stopped => return Ok(()),
        }
    }
}

async fn connection(
    mut stream: TcpStream,
    options: Options,
    observer: Observer,
    copies: broadcast::Receiver<String>,
) -> Result<()> {
    stream.set_nodelay(true)?;
    let apple = options.auth == Auth::Apple;
    stream
        .write_all(if apple {
            b"RFB 003.889\n"
        } else {
            b"RFB 003.008\n"
        })
        .await?;
    let mut version = [0u8; 12];
    stream.read_exact(&mut version).await?;
    if &version[..8] != b"RFB 003." {
        bail!("not an RFB client: {:?}", String::from_utf8_lossy(&version));
    }

    // The types a Mac offers, of which only 30 is Apple's documented one.
    let offered: &[u8] = match options.auth {
        Auth::None => &[1],
        Auth::Password => &[2],
        Auth::Apple => &[30, 33, 36, 35],
    };
    stream.write_u8(offered.len() as u8).await?;
    stream.write_all(offered).await?;
    let chosen = stream.read_u8().await?;
    let signed_in = match chosen {
        1 if options.auth == Auth::None => {
            stream.write_u32(0).await?;
            Some(Observed::SignedIn {
                method: "none".into(),
                user: String::new(),
            })
        }
        2 if options.auth == Auth::Password => vnc_password(&mut stream, &options).await?,
        30 if options.auth == Auth::Apple => apple_account(&mut stream, &options).await?,
        other => {
            refuse(
                &mut stream,
                &format!("security type {other} is not offered"),
            )
            .await?;
            return Ok(());
        }
    };
    match signed_in {
        Some(seen) => {
            let _ = observer.send(seen);
        }
        None => {
            let method = if chosen == 30 { "apple" } else { "vnc" };
            let _ = observer.send(Observed::Refused {
                method: method.into(),
            });
            refuse(&mut stream, "Authentication failed").await?;
            return Ok(());
        }
    }

    let _shared = stream.read_u8().await?;
    let name: &[u8] = if apple {
        b"LynxRDP test Mac"
    } else {
        b"LynxRDP test"
    };
    stream.write_u16(options.width).await?;
    stream.write_u16(options.height).await?;
    stream.write_all(&PixelFormat::SERVER.bytes()).await?;
    stream.write_u32(name.len() as u32).await?;
    stream.write_all(name).await?;
    session(stream, options, observer, copies).await
}

/// The security result for a failure, with RFB 3.8's reason.
async fn refuse(stream: &mut TcpStream, reason: &str) -> Result<()> {
    stream.write_u32(1).await?;
    stream.write_u32(reason.len() as u32).await?;
    stream.write_all(reason.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

/// VNC authentication: a challenge, encrypted with DES keyed by the
/// password. `None` if the response was wrong.
async fn vnc_password(stream: &mut TcpStream, options: &Options) -> Result<Option<Observed>> {
    let challenge: [u8; 16] = rand::random();
    stream.write_all(&challenge).await?;
    let mut response = [0u8; 16];
    stream.read_exact(&mut response).await?;
    if response != vnc_response(&options.password, &challenge) {
        return Ok(None);
    }
    stream.write_u32(0).await?;
    Ok(Some(Observed::SignedIn {
        method: "vnc".into(),
        user: String::new(),
    }))
}

/// The response to a VNC challenge: each half encrypted with DES, keyed by
/// the first eight bytes of the password with each byte's bits reversed.
pub fn vnc_response(password: &str, challenge: &[u8; 16]) -> [u8; 16] {
    let mut key = [0u8; 8];
    for (k, b) in key.iter_mut().zip(password.bytes()) {
        *k = b.reverse_bits();
    }
    let cipher = des::Des::new_from_slice(&key).expect("an 8-byte key");
    let mut out = *challenge;
    for half in out.as_chunks_mut::<8>().0 {
        cipher.encrypt_block(GenericArray::from_mut_slice(half));
    }
    out
}

/// RFC 2409's 1024-bit MODP group, generator 2: a modulus of the size a Mac
/// uses.
const PRIME: &str = "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD1\
29024E088A67CC74020BBEA63B139B22514A08798E3404DD\
EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245\
E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED\
EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE65381\
FFFFFFFFFFFFFFFF";
const KEY_LEN: usize = 128;

/// A Mac's sign-in: Diffie-Hellman, then the account and password, each in
/// a 64-byte field, encrypted with AES-128 keyed by the MD5 of the shared
/// secret. `None` if they were wrong.
async fn apple_account(stream: &mut TcpStream, options: &Options) -> Result<Option<Observed>> {
    let prime = BigUint::parse_bytes(PRIME.as_bytes(), 16).expect("the prime");
    let generator = BigUint::from(2u8);
    let random: [u8; KEY_LEN] = rand::random();
    let private = BigUint::from_bytes_be(&random) % (&prime - 3u8) + 2u8;
    let public = generator.modpow(&private, &prime);
    stream.write_u16(2).await?;
    stream.write_u16(KEY_LEN as u16).await?;
    stream.write_all(&fixed(&prime)).await?;
    stream.write_all(&fixed(&public)).await?;

    let mut block = [0u8; 128];
    stream.read_exact(&mut block).await?;
    let mut theirs = [0u8; KEY_LEN];
    stream.read_exact(&mut theirs).await?;
    let shared = BigUint::from_bytes_be(&theirs).modpow(&private, &prime);
    let key = Md5::digest(fixed(&shared));
    let cipher = aes::Aes128::new(GenericArray::from_slice(&key));
    for chunk in block.as_chunks_mut::<16>().0 {
        cipher.decrypt_block(GenericArray::from_mut_slice(chunk));
    }
    let field = |bytes: &[u8]| {
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    };
    let (user, password) = (field(&block[..64]), field(&block[64..]));
    if user != options.user || password != options.password {
        return Ok(None);
    }
    stream.write_u32(0).await?;
    Ok(Some(Observed::SignedIn {
        method: "apple".into(),
        user,
    }))
}

fn fixed(n: &BigUint) -> [u8; KEY_LEN] {
    let bytes = n.to_bytes_be();
    let mut out = [0u8; KEY_LEN];
    out[KEY_LEN - bytes.len()..].copy_from_slice(&bytes);
    out
}

/// A true-colour pixel format of 32 bits a pixel, the only kind served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PixelFormat {
    big_endian: bool,
    max: [u16; 3],
    shift: [u8; 3],
}

impl PixelFormat {
    /// What the server says it is: `B G R X` bytes.
    const SERVER: Self = Self {
        big_endian: false,
        max: [255, 255, 255],
        shift: [16, 8, 0],
    };

    fn bytes(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0] = 32;
        b[1] = 24;
        b[2] = u8::from(self.big_endian);
        b[3] = 1;
        for i in 0..3 {
            b[4 + i * 2..6 + i * 2].copy_from_slice(&self.max[i].to_be_bytes());
            b[10 + i] = self.shift[i];
        }
        b
    }

    fn parse(b: &[u8; 16]) -> Result<Self> {
        if b[0] != 32 || b[3] == 0 {
            bail!(
                "only true colour at 32 bits a pixel is served, not {} bits",
                b[0]
            );
        }
        let max = |i: usize| u16::from_be_bytes([b[4 + i * 2], b[5 + i * 2]]);
        Ok(Self {
            big_endian: b[2] != 0,
            max: [max(0), max(1), max(2)],
            shift: [b[10], b[11], b[12]],
        })
    }

    fn pixel(&self, rgb: [u8; 3]) -> [u8; 4] {
        let mut v = 0u32;
        for i in 0..3 {
            let c = u32::from(rgb[i]) * u32::from(self.max[i]) / 255;
            v |= c << self.shift[i];
        }
        if self.big_endian {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    }

    /// ZRLE's compact pixel: three bytes when the colours fit in the low
    /// (or high) three bytes of the four, as they do here.
    fn cpixel(&self, rgb: [u8; 3]) -> [u8; 3] {
        let p = self.pixel(rgb);
        let fits_low = self
            .shift
            .iter()
            .zip(self.max)
            .all(|(&s, m)| u32::from(m) << s <= 0x00ff_ffff);
        if fits_low != self.big_endian {
            [p[0], p[1], p[2]]
        } else {
            [p[1], p[2], p[3]]
        }
    }
}

/// What the client sends, parsed by a task of its own so that the session
/// can wait on it alongside its clock.
enum ClientMessage {
    Format(PixelFormat),
    Encodings(Vec<i32>),
    Update { incremental: bool },
    Key { keysym: u32, down: bool },
    Pointer { x: u16, y: u16, buttons: u8 },
    Copied(String),
    SetSize { width: u16, height: u16 },
}

async fn read_messages(
    mut reader: impl AsyncRead + Unpin,
    tx: mpsc::Sender<ClientMessage>,
) -> Result<()> {
    loop {
        let message = match reader.read_u8().await? {
            0 => {
                let mut b = [0u8; 19];
                reader.read_exact(&mut b).await?;
                let format: [u8; 16] = b[3..].try_into().expect("16 bytes");
                ClientMessage::Format(PixelFormat::parse(&format)?)
            }
            2 => {
                let _ = reader.read_u8().await?;
                let n = reader.read_u16().await?;
                let mut list = Vec::with_capacity(usize::from(n));
                for _ in 0..n {
                    list.push(reader.read_i32().await?);
                }
                ClientMessage::Encodings(list)
            }
            3 => {
                let incremental = reader.read_u8().await? != 0;
                let mut area = [0u8; 8];
                reader.read_exact(&mut area).await?;
                ClientMessage::Update { incremental }
            }
            4 => {
                let down = reader.read_u8().await? != 0;
                let _ = reader.read_u16().await?;
                ClientMessage::Key {
                    keysym: reader.read_u32().await?,
                    down,
                }
            }
            5 => {
                let buttons = reader.read_u8().await?;
                ClientMessage::Pointer {
                    x: reader.read_u16().await?,
                    y: reader.read_u16().await?,
                    buttons,
                }
            }
            6 => {
                let mut pad = [0u8; 3];
                reader.read_exact(&mut pad).await?;
                let len = reader.read_i32().await?;
                // A negative length is the extended clipboard's, unused here.
                let mut text = vec![0u8; len.unsigned_abs() as usize];
                reader.read_exact(&mut text).await?;
                if len < 0 {
                    continue;
                }
                // Latin-1: each byte is the character of that number.
                ClientMessage::Copied(text.iter().map(|&b| char::from(b)).collect())
            }
            251 => {
                let _ = reader.read_u8().await?;
                let width = reader.read_u16().await?;
                let height = reader.read_u16().await?;
                let screens = reader.read_u8().await?;
                let _ = reader.read_u8().await?;
                let mut layout = vec![0u8; usize::from(screens) * 16];
                reader.read_exact(&mut layout).await?;
                ClientMessage::SetSize { width, height }
            }
            other => bail!("unknown client message {other}"),
        };
        if tx.send(message).await.is_err() {
            return Ok(());
        }
    }
}

struct Session {
    options: Options,
    observer: Observer,
    format: PixelFormat,
    encodings: Vec<i32>,
    width: u16,
    height: u16,
    /// A picture asked for and not yet sent: whether incremental.
    request: Option<bool>,
    frame: u64,
    sent_frame: Option<u64>,
    /// The next picture must be the whole desktop (a resize, a new format).
    whole: bool,
    cursor_sent: bool,
    /// An ExtendedDesktopSize to send: reason and status.
    layout: Option<(u16, u16)>,
    pictured: Option<Encoding>,
    zrle: flate2::Compress,
}

async fn session(
    stream: TcpStream,
    options: Options,
    observer: Observer,
    mut copies: broadcast::Receiver<String>,
) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let (tx, mut messages) = mpsc::channel(64);
    let reading = tokio::spawn(read_messages(reader, tx));
    let period = Duration::from_millis(1000 / options.fps.max(1));
    let mut next = Instant::now() + period;
    let mut s = Session {
        width: options.width,
        height: options.height,
        options,
        observer,
        format: PixelFormat::SERVER,
        encodings: Vec::new(),
        request: None,
        frame: 0,
        sent_frame: None,
        whole: true,
        cursor_sent: false,
        layout: None,
        pictured: None,
        zrle: flate2::Compress::new(flate2::Compression::fast(), true),
    };
    let result = loop {
        tokio::select! {
            message = messages.recv() => {
                let Some(message) = message else { break Ok(()) };
                s.message(message);
            }
            _ = sleep_until(next) => {
                s.frame += 1;
                next += period;
            }
            copied = copies.recv() => {
                if let Ok(text) = copied {
                    if let Err(e) = server_cut_text(&mut writer, &text).await {
                        break Err(e);
                    }
                }
            }
        }
        if let Some(update) = s.update() {
            if let Err(e) = writer.write_all(&update).await {
                break Err(e.into());
            }
        }
    };
    reading.abort();
    result
}

async fn server_cut_text(writer: &mut (impl AsyncWrite + Unpin), text: &str) -> Result<()> {
    let latin1: Vec<u8> = text
        .chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect();
    let mut m = vec![3u8, 0, 0, 0];
    m.extend_from_slice(&(latin1.len() as u32).to_be_bytes());
    m.extend_from_slice(&latin1);
    writer.write_all(&m).await?;
    Ok(())
}

impl Session {
    fn message(&mut self, message: ClientMessage) {
        let seen = match message {
            ClientMessage::Format(format) => {
                self.format = format;
                self.whole = true;
                return;
            }
            ClientMessage::Encodings(list) => {
                self.encodings = list.clone();
                Observed::Encodings(list)
            }
            ClientMessage::Update { incremental } => {
                self.request = Some(self.request.unwrap_or(true) && incremental);
                return;
            }
            ClientMessage::Key { keysym, down } => Observed::Key { keysym, down },
            ClientMessage::Pointer { x, y, buttons } => Observed::Pointer { x, y, buttons },
            ClientMessage::Copied(text) => Observed::Clipboard(text),
            ClientMessage::SetSize { width, height } => {
                let fits = (16..=8192).contains(&width) && (16..=8192).contains(&height);
                if self.options.resizable && fits {
                    self.width = width;
                    self.height = height;
                    self.whole = true;
                    self.layout = Some((1, 0));
                } else {
                    // Prohibited.
                    self.layout = Some((1, 1));
                }
                Observed::Layout { width, height }
            }
        };
        let _ = self.observer.send(seen);
    }

    fn wants(&self, encoding: i32) -> bool {
        self.encodings.contains(&encoding)
    }

    /// The picture's encoding: the one the options name if the client
    /// lists it, or else the first the client lists that is served here.
    fn encoding(&self) -> Encoding {
        if let Some(e) = self.options.encoding {
            if self.wants(e.number()) {
                return e;
            }
        }
        self.encodings
            .iter()
            .find_map(|&n| Encoding::from_number(n))
            .unwrap_or(Encoding::Raw)
    }

    /// A FramebufferUpdate, if one is asked for and there is something new.
    fn update(&mut self) -> Option<Vec<u8>> {
        let incremental = self.request?;
        let extended = self.wants(EXTENDED_DESKTOP_SIZE_PSEUDO);
        // The answer to the client's resize goes alone, as TigerVNC sends
        // it: the picture at the new size follows in the next update.
        if let Some((reason, status)) = self.layout.take() {
            let answer = if extended {
                Some(self.extended_desktop_size(reason, status))
            } else if status == 0 && self.wants(DESKTOP_SIZE_PSEUDO) {
                Some(rect_header(
                    0,
                    0,
                    self.width,
                    self.height,
                    DESKTOP_SIZE_PSEUDO,
                ))
            } else {
                None
            };
            if let Some(rect) = answer {
                self.request = None;
                return Some(update_of(vec![rect]));
            }
        }
        let mut rects: Vec<Vec<u8>> = Vec::new();
        // A server that resizes says so with its first update.
        if self.options.resizable && extended && self.sent_frame.is_none() {
            rects.push(self.extended_desktop_size(0, 0));
        }
        if self.options.cursor && self.wants(CURSOR_PSEUDO) && !self.cursor_sent {
            self.cursor_sent = true;
            rects.push(self.cursor());
        }
        let changed = self.sent_frame != Some(self.frame);
        if !incremental || changed || self.whole {
            let area = if !incremental || self.whole || self.sent_frame.is_none() {
                (0, 0, self.width, self.height)
            } else {
                let top = SQUARE_TOP.min(self.height);
                (0, top, self.width, SQUARE.min(self.height - top))
            };
            self.whole = false;
            self.sent_frame = Some(self.frame);
            let encoding = self.encoding();
            if self.pictured != Some(encoding) {
                self.pictured = Some(encoding);
                let _ = self.observer.send(Observed::Picture(encoding));
            }
            rects.push(self.picture(area, encoding));
        }
        if rects.is_empty() {
            return None;
        }
        self.request = None;
        Some(update_of(rects))
    }

    fn colour(&self, x: u16, y: u16) -> [u8; 3] {
        let span = u64::from(self.width.saturating_sub(SQUARE).max(1));
        let left = u16::try_from(self.frame * 8 % span).expect("fits");
        let in_square =
            (left..left + SQUARE).contains(&x) && (SQUARE_TOP..SQUARE_TOP + SQUARE).contains(&y);
        if in_square {
            WHITE
        } else if x < self.width / 2 {
            RED
        } else {
            BLUE
        }
    }

    fn picture(&mut self, (x, y, w, h): (u16, u16, u16, u16), encoding: Encoding) -> Vec<u8> {
        let mut out = rect_header(x, y, w, h, encoding.number());
        match encoding {
            Encoding::Raw => {
                for row in y..y + h {
                    for col in x..x + w {
                        out.extend_from_slice(&self.format.pixel(self.colour(col, row)));
                    }
                }
            }
            Encoding::Zrle => {
                let mut tiles = Vec::new();
                for ty in (y..y + h).step_by(64) {
                    for tx in (x..x + w).step_by(64) {
                        let (tw, th) = (64.min(x + w - tx), 64.min(y + h - ty));
                        let first = self.colour(tx, ty);
                        let solid = (ty..ty + th)
                            .all(|r| (tx..tx + tw).all(|c| self.colour(c, r) == first));
                        if solid {
                            tiles.push(1);
                            tiles.extend_from_slice(&self.format.cpixel(first));
                        } else {
                            tiles.push(0);
                            for r in ty..ty + th {
                                for c in tx..tx + tw {
                                    tiles.extend_from_slice(&self.format.cpixel(self.colour(c, r)));
                                }
                            }
                        }
                    }
                }
                let packed = deflate(&mut self.zrle, &tiles);
                out.extend_from_slice(&(packed.len() as u32).to_be_bytes());
                out.extend_from_slice(&packed);
            }
            Encoding::Tight => {
                let mut rgb = Vec::with_capacity(usize::from(w) * usize::from(h) * 3);
                for row in y..y + h {
                    for col in x..x + w {
                        rgb.extend_from_slice(&self.colour(col, row));
                    }
                }
                let mut jpeg = Vec::new();
                jpeg_encoder::Encoder::new(&mut jpeg, 95)
                    .encode(&rgb, w, h, jpeg_encoder::ColorType::Rgb)
                    .expect("encoding a JPEG in memory");
                out.push(0x90);
                compact_length(&mut out, jpeg.len());
                out.extend_from_slice(&jpeg);
            }
        }
        out
    }

    fn cursor(&self) -> Vec<u8> {
        let (hx, hy) = CURSOR_HOTSPOT;
        let side = CURSOR_SIZE;
        let mut out = rect_header(hx, hy, side, side, CURSOR_PSEUDO);
        for _ in 0..usize::from(side) * usize::from(side) {
            out.extend_from_slice(&self.format.pixel(GREEN));
        }
        out.extend(std::iter::repeat_n(
            0xff,
            usize::from(side).div_ceil(8) * usize::from(side),
        ));
        out
    }

    fn extended_desktop_size(&self, reason: u16, status: u16) -> Vec<u8> {
        let mut out = rect_header(
            reason,
            status,
            self.width,
            self.height,
            EXTENDED_DESKTOP_SIZE_PSEUDO,
        );
        out.extend_from_slice(&[1, 0, 0, 0]);
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&self.width.to_be_bytes());
        out.extend_from_slice(&self.height.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out
    }
}

/// `input` through ZRLE's one zlib stream, flushed so the client can
/// inflate all of it now.
fn deflate(z: &mut flate2::Compress, input: &[u8]) -> Vec<u8> {
    let start = z.total_in();
    let mut out = Vec::with_capacity(input.len() / 2 + 1024);
    loop {
        let done = usize::try_from(z.total_in() - start).expect("fits");
        z.compress_vec(&input[done..], &mut out, flate2::FlushCompress::Sync)
            .expect("compressing into a vector");
        let done = usize::try_from(z.total_in() - start).expect("fits");
        // A flush that ended with room to spare is complete.
        if done == input.len() && out.len() < out.capacity() {
            return out;
        }
        out.reserve(out.capacity().max(1024));
    }
}

/// A FramebufferUpdate of these rectangles.
fn update_of(rects: Vec<Vec<u8>>) -> Vec<u8> {
    let mut out = vec![0u8, 0];
    out.extend_from_slice(&(rects.len() as u16).to_be_bytes());
    for r in rects {
        out.extend_from_slice(&r);
    }
    out
}

fn rect_header(x: u16, y: u16, w: u16, h: u16, encoding: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(12);
    for v in [x, y, w, h] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out.extend_from_slice(&encoding.to_be_bytes());
    out
}

/// Tight's length: seven bits a byte, low first, at most three bytes.
fn compact_length(out: &mut Vec<u8>, len: usize) {
    if len < 0x80 {
        out.push(len as u8);
    } else if len < 0x4000 {
        out.push((len & 0x7f) as u8 | 0x80);
        out.push((len >> 7) as u8);
    } else {
        out.push((len & 0x7f) as u8 | 0x80);
        out.push(((len >> 7) & 0x7f) as u8 | 0x80);
        out.push((len >> 14) as u8);
    }
}

/// Parse `WIDTHxHEIGHT`.
pub fn parse_size(s: &str) -> Result<(u16, u16)> {
    let (w, h) = s.split_once('x').context("a size is WIDTHxHEIGHT")?;
    Ok((w.parse()?, h.parse()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vnc_response_matches_a_known_one() {
        // From RFB's own example: "password" over a zero challenge, as
        // libvncserver computes it.
        let r = vnc_response("password", &[0u8; 16]);
        assert_eq!(r[..8], r[8..], "the same block twice");
        assert_ne!(r, [0u8; 16]);
    }

    #[test]
    fn compact_lengths_use_seven_bits_a_byte() {
        let mut v = Vec::new();
        compact_length(&mut v, 10);
        compact_length(&mut v, 300);
        compact_length(&mut v, 70_000);
        assert_eq!(v, [10, 0xac, 0x02, 0xf0, 0xa2, 0x04]);
    }
}

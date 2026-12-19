//! An authenticated SSH connection, and what can be done with it.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use russh::client::{self, Handle};
use russh::keys::{HashAlg, PrivateKey, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::auth::{authenticate, AuthContext};
use crate::config::read_user_config;
use crate::known_hosts::{lookup_name, KnownHosts, Lookup, Verdict};
use crate::options::{local_user, Options, StrictHostKeyChecking, Tokens};
use crate::prompt::{HostKeyQuestion, Prompter};
use crate::stream::ChannelStream;
use crate::{runtime, Cancelled};

/// Keepalive defaults, the values the OpenSSH-based tunnel used to pass:
/// a probe after 15 quiet seconds, and the link declared dead after three
/// unanswered ones.
const KEEPALIVE: Duration = Duration::from_secs(15);
const KEEPALIVE_MAX: u32 = 3;

/// The most an `exec` collects from each of stdout and stderr.
const EXEC_OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

/// Where to connect, and as whom.
#[derive(Clone)]
pub struct Target {
    /// The host as the user gave it: a name, an address, or an alias that
    /// `~/.ssh/config` resolves.
    pub host: String,
    /// From `user@host` or the profile; wins over `User` in options.
    pub user: Option<String>,
    /// From the profile; wins over `Port` in options.
    pub port: Option<u16>,
    /// Explicit options (a profile's, or `--ssh-option`). Applied before the
    /// configuration file, so they win over it.
    pub options: Options,
    /// Read `~/.ssh/config`. True on the desktop; a mobile app has none.
    pub read_config: bool,
    /// The SSH agent may be asked for keys.
    pub use_agent: bool,
    /// `None` means OpenSSH's files under the home directory (or the
    /// `UserKnownHostsFile` option's). The mobile app names its own.
    pub known_hosts: Option<KnownHosts>,
    /// Keys handed over in memory, tried before anything else.
    pub keys: Vec<Arc<PrivateKey>>,
    pub home: Option<PathBuf>,
}

/// Written out so that keys held in memory are counted, never printed.
impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("host", &self.host)
            .field("user", &self.user)
            .field("port", &self.port)
            .field("options", &self.options)
            .field("read_config", &self.read_config)
            .field("use_agent", &self.use_agent)
            .field("known_hosts", &self.known_hosts)
            .field("keys", &self.keys.len())
            .field("home", &self.home)
            .finish()
    }
}

impl Target {
    /// A desktop target: the configuration file, the agent, OpenSSH's
    /// `known_hosts`.
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            user: None,
            port: None,
            options: Options::default(),
            read_config: true,
            use_agent: true,
            known_hosts: None,
            keys: Vec::new(),
            home: std::env::home_dir(),
        }
    }
}

/// How much a [`ForwardedStream`] holds in each direction before the
/// channel stops being read (or its writer waits).
const FORWARD_BUFFER: usize = 256 * 1024;

/// A forwarded channel as a tokio stream: see [`Session::forward_stream`].
pub struct ForwardedStream {
    stream: tokio::io::DuplexStream,
    /// The SSH connection the channel belongs to.
    _keep: Arc<Parts>,
}

impl std::fmt::Debug for ForwardedStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForwardedStream").finish_non_exhaustive()
    }
}

impl tokio::io::AsyncRead for ForwardedStream {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for ForwardedStream {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// What a forward connects to on the far side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Remote {
    /// A TCP port, as seen from the server (`127.0.0.1` for LynxRDP).
    Tcp { host: String, port: u16 },
    /// A Unix socket path on the server.
    Socket(String),
}

impl std::fmt::Display for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp { host, port } => write!(f, "{host}:{port}"),
            Self::Socket(path) => f.write_str(path),
        }
    }
}

/// Stops a connection that is still being made. Cloned freely; cancelling
/// any clone cancels them all.
#[derive(Clone, Debug)]
pub struct Cancel(Arc<watch::Sender<bool>>);

impl Default for Cancel {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(false)))
    }
}

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }

    async fn cancelled(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|c| *c).await;
    }
}

/// What a remote command produced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecOutput {
    /// `None` if the server closed the channel without saying.
    pub status: Option<u32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// An authenticated SSH connection.
pub struct Session {
    parts: Arc<Parts>,
    rt: tokio::runtime::Handle,
    description: String,
}

/// The connection and everything it runs through. Shared with every
/// [`ChannelStream`] opened on it, so a stream keeps its connection up.
pub(crate) struct Parts {
    /// Taken only by `drop`.
    handle: Option<Handle<Checker>>,
    /// Jump connections, outermost first.
    jumps: Vec<Handle<Checker>>,
    rt: tokio::runtime::Handle,
}

impl Parts {
    /// A new session channel on this connection.
    pub(crate) async fn open_session(
        &self,
    ) -> Result<russh::Channel<russh::client::Msg>, russh::Error> {
        self.handle().channel_open_session().await
    }

    fn handle(&self) -> &Handle<Checker> {
        self.handle
            .as_ref()
            .expect("the handle is only taken when dropped")
    }
}

impl Drop for Parts {
    /// A russh handle going away does not end its connection, so the last
    /// user of one says goodbye explicitly: the target first, then the jump
    /// hosts from the inside out. Spawned, because a drop must not block.
    fn drop(&mut self) {
        let main = self.handle.take();
        let jumps = std::mem::take(&mut self.jumps);
        self.rt.spawn(async move {
            if let Some(h) = main {
                let _ = h.disconnect(Disconnect::ByApplication, "", "en").await;
            }
            for j in jumps.into_iter().rev() {
                let _ = j.disconnect(Disconnect::ByApplication, "", "en").await;
            }
        });
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("to", &self.description)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Connect, check the host key and authenticate, through any jump hosts
    /// or proxy command the options name.
    ///
    /// `timeout` bounds each hop's TCP connection and SSH handshake, not the
    /// time spent answering prompts: a user reading a fingerprint or fetching
    /// a code is not a stalled server. Blocks the calling thread, which must
    /// not be an async runtime's.
    pub fn connect(
        target: &Target,
        prompter: Arc<dyn Prompter>,
        cancel: &Cancel,
        timeout: Duration,
    ) -> Result<Self> {
        let rt = runtime::handle();
        let target = target.clone();
        let cancel = cancel.clone();
        let (parts, description) = rt.block_on(async {
            tokio::select! {
                r = connect_chain(&target, prompter, timeout) => r,
                _ = cancel.cancelled() => Err(Cancelled.into()),
            }
        })?;
        Ok(Self {
            parts: Arc::new(Parts {
                handle: Some(parts.0),
                jumps: parts.1,
                rt: rt.clone(),
            }),
            rt,
            description,
        })
    }

    /// The connection's parts, for a channel that must keep it alive.
    pub(crate) fn parts(&self) -> Arc<Parts> {
        Arc::clone(&self.parts)
    }

    /// The runtime the connection's tasks run on.
    pub(crate) fn runtime(&self) -> &tokio::runtime::Handle {
        &self.rt
    }

    /// `user@host:port`, for logs and messages.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Whether the connection is still up. Keepalives end it within about a
    /// minute of the network going away.
    pub fn is_alive(&self) -> bool {
        !self.parts.handle().is_closed()
    }

    /// Open a forwarded channel to `remote` on the server's side, as an
    /// async stream, for a protocol client that is async itself (VNC's).
    /// Awaitable from any runtime: this connection's own pumps the channel
    /// into one end of an in-memory pipe and the caller is given the other,
    /// so no local port is opened. Dropping the stream closes the channel;
    /// the connection lives as long as the stream.
    pub async fn forward_stream(&self, remote: &Remote) -> Result<ForwardedStream> {
        let parts = Arc::clone(&self.parts);
        let remote = remote.clone();
        let rt = self.rt.clone();
        self.rt
            .spawn(async move {
                let handle = parts.handle();
                let channel = match &remote {
                    Remote::Tcp { host, port } => {
                        handle
                            .channel_open_direct_tcpip(
                                host.clone(),
                                u32::from(*port),
                                "127.0.0.1",
                                0,
                            )
                            .await
                    }
                    Remote::Socket(path) => {
                        handle.channel_open_direct_streamlocal(path.clone()).await
                    }
                }
                .map_err(|e| forward_error(e, &remote))?;
                let (near, mut far) = tokio::io::duplex(FORWARD_BUFFER);
                let mut channel = channel.into_stream();
                rt.spawn(async move {
                    let _ = tokio::io::copy_bidirectional(&mut channel, &mut far).await;
                });
                Ok(ForwardedStream {
                    stream: near,
                    _keep: parts,
                })
            })
            .await
            .map_err(|e| anyhow::anyhow!("opening the forwarded channel: {e}"))?
    }

    /// Open a forwarded channel to `remote` on the server's side.
    pub fn forward(&self, remote: &Remote) -> Result<ChannelStream> {
        let handle = self.parts.handle();
        let channel = self
            .rt
            .block_on(async {
                match remote {
                    Remote::Tcp { host, port } => {
                        handle
                            .channel_open_direct_tcpip(
                                host.clone(),
                                u32::from(*port),
                                "127.0.0.1",
                                0,
                            )
                            .await
                    }
                    Remote::Socket(path) => {
                        handle.channel_open_direct_streamlocal(path.clone()).await
                    }
                }
            })
            .map_err(|e| forward_error(e, remote))?;
        Ok(ChannelStream::new(
            channel,
            self.rt.clone(),
            self.parts.clone(),
        ))
    }

    /// Run `command` on the server and collect what it prints.
    pub fn exec(&self, command: &str, timeout: Duration) -> Result<ExecOutput> {
        let handle = self.parts.handle();
        self.rt
            .block_on(async {
                tokio::time::timeout(timeout, async {
                    let mut channel = handle.channel_open_session().await?;
                    channel.exec(true, command).await?;
                    let mut out = ExecOutput::default();
                    while let Some(msg) = channel.wait().await {
                        match msg {
                            ChannelMsg::Data { data } => append_capped(&mut out.stdout, &data),
                            ChannelMsg::ExtendedData { data, ext: 1 } => {
                                append_capped(&mut out.stderr, &data)
                            }
                            ChannelMsg::ExitStatus { exit_status } => {
                                out.status = Some(exit_status)
                            }
                            ChannelMsg::Failure => bail!("the server refused to run {command:?}"),
                            ChannelMsg::Close => break,
                            _ => {}
                        }
                    }
                    Ok(out)
                })
                .await
            })
            .map_err(|_| anyhow!("{command:?} did not finish within {timeout:?}"))?
    }

    /// End the connection now rather than when the last stream on it goes.
    pub fn close(&self) {
        let handle = self.parts.handle();
        let _ = self.rt.block_on(async {
            tokio::time::timeout(
                Duration::from_secs(2),
                handle.disconnect(Disconnect::ByApplication, "", "en"),
            )
            .await
        });
    }
}

fn append_capped(buf: &mut Vec<u8>, data: &[u8]) {
    let room = EXEC_OUTPUT_LIMIT.saturating_sub(buf.len());
    buf.extend_from_slice(&data[..data.len().min(room)]);
}

fn forward_error(e: russh::Error, remote: &Remote) -> anyhow::Error {
    match e {
        russh::Error::ChannelOpenFailure(reason) => {
            let setting = match remote {
                Remote::Tcp { .. } => "AllowTcpForwarding",
                Remote::Socket(_) => "AllowStreamLocalForwarding",
            };
            anyhow!(
                "the server refused to forward to {remote} ({reason:?}). Is the LynxRDP \
                 server running there, and does its sshd allow forwarding ({setting})?"
            )
        }
        e => anyhow!("opening a forward to {remote}: {e}"),
    }
}

/// One hop of a connection, with its options resolved.
struct Hop {
    /// The name as given, which `~/.ssh/config` was matched against.
    given: String,
    host_name: String,
    port: u16,
    user: String,
    options: Options,
    tokens: Tokens,
}

/// `inherit` is the target's explicit options, for a jump host.
fn resolve(
    host: &str,
    user: Option<String>,
    port: Option<u16>,
    mut options: Options,
    target: &Target,
    inherit: Option<&Options>,
) -> Result<Hop> {
    if target.read_config {
        read_user_config(host, target.home.as_deref(), &mut options);
    }
    if let Some(from) = inherit {
        options.inherit_for_jump(from);
    }
    let local = local_user().unwrap_or_default();
    let user = user
        .or_else(|| options.user.clone())
        .or_else(|| (!local.is_empty()).then(|| local.clone()))
        .ok_or_else(|| anyhow!("no user name for {host}: give one as user@{host}"))?;
    let port = port.or(options.port).unwrap_or(22);
    let mut tokens = Tokens {
        home: target.home.clone(),
        host: host.to_string(),
        original_host: host.to_string(),
        port,
        remote_user: user.clone(),
        local_user: local,
    };
    let host_name = match &options.host_name {
        Some(h) => tokens.expand(h)?,
        None => host.to_string(),
    };
    tokens.host = host_name.clone();
    Ok(Hop {
        given: host.to_string(),
        host_name,
        port,
        user,
        options,
        tokens,
    })
}

/// `[user@]host[:port]`, with brackets around an IPv6 address, or the same
/// as an `ssh://` URI: one entry of a `ProxyJump` list.
pub(crate) fn parse_jump(spec: &str) -> Result<(Option<String>, String, Option<u16>)> {
    let s = spec.strip_prefix("ssh://").unwrap_or(spec);
    let (user, rest) = match s.rsplit_once('@') {
        Some((u, r)) if !u.is_empty() => (Some(u.to_string()), r),
        _ => (None, s),
    };
    let (host, port) = if let Some(inner) = rest.strip_prefix('[') {
        let (h, after) = inner
            .split_once(']')
            .ok_or_else(|| anyhow!("unclosed [ in jump host {spec:?}"))?;
        let port = match after.strip_prefix(':') {
            Some(p) => Some(p),
            None if after.is_empty() => None,
            None => bail!("jump host {spec:?} has junk after the address"),
        };
        (h.to_string(), port)
    } else {
        match rest.split_once(':') {
            Some((h, p)) if !p.contains(':') => (h.to_string(), Some(p)),
            // More than one colon and no brackets: a bare IPv6 address.
            Some(_) => (rest.to_string(), None),
            None => (rest.to_string(), None),
        }
    };
    if host.is_empty() {
        bail!("jump host {spec:?} has no host");
    }
    let port = port
        .map(|p| {
            p.parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| anyhow!("jump host {spec:?} has a bad port"))
        })
        .transpose()?;
    Ok((user, host, port))
}

type HandlePair = (Handle<Checker>, Vec<Handle<Checker>>);

async fn connect_chain(
    target: &Target,
    prompter: Arc<dyn Prompter>,
    timeout: Duration,
) -> Result<(HandlePair, String)> {
    let hop = resolve(
        &target.host,
        target.user.clone(),
        target.port,
        target.options.clone(),
        target,
        None,
    )?;
    let mut jumps: Vec<Handle<Checker>> = Vec::new();
    for spec in hop.options.jump_hosts() {
        let (user, host, port) = parse_jump(&spec)?;
        // A jump host's own ProxyJump is not followed: the chain is the
        // one the target named, and following each hop's would loop on the
        // common `Host *` ProxyJump setups.
        let options = Options {
            proxy_jump: Some("none".into()),
            ..Default::default()
        };
        let jump = resolve(&host, user, port, options, target, Some(&target.options))?;
        let handle = connect_hop(&jump, jumps.last(), target, prompter.clone(), timeout)
            .await
            .with_context(|| format!("through jump host {}", jump.given))?;
        jumps.push(handle);
    }
    let handle = connect_hop(&hop, jumps.last(), target, prompter, timeout).await?;
    let description = format!("{}@{}:{}", hop.user, hop.host_name, hop.port);
    log::info!("SSH connection to {description} is up");
    Ok(((handle, jumps), description))
}

async fn connect_hop(
    hop: &Hop,
    via: Option<&Handle<Checker>>,
    target: &Target,
    prompter: Arc<dyn Prompter>,
    timeout: Duration,
) -> Result<Handle<Checker>> {
    let known = match (&target.known_hosts, &hop.options.user_known_hosts_files) {
        (Some(k), _) => k.clone(),
        (None, Some(files)) => KnownHosts {
            user_files: files
                .iter()
                .map(|f| hop.tokens.path(f))
                .collect::<Result<_>>()?,
            global_files: KnownHosts::defaults(target.home.as_deref()).global_files,
        },
        (None, None) => KnownHosts::defaults(target.home.as_deref()),
    };
    // With an alias the alias alone is the name, port and all, as in OpenSSH.
    let (key_host, key_port) = match &hop.options.host_key_alias {
        Some(alias) => (alias.clone(), 22),
        None => (hop.host_name.clone(), hop.port),
    };
    let lookup = known.lookup(&key_host, key_port);
    let mut preferred = russh::Preferred::default();
    preferred.key = Cow::Owned(lookup.preferred_algorithms(&preferred.key));
    let interval = hop.options.server_alive_interval.unwrap_or(KEEPALIVE);
    let config = Arc::new(client::Config {
        keepalive_interval: (!interval.is_zero()).then_some(interval),
        keepalive_max: hop.options.server_alive_count_max.unwrap_or(KEEPALIVE_MAX) as usize,
        preferred,
        nodelay: true,
        ..Default::default()
    });
    let state = Arc::new(CheckState::default());
    let checker = Checker {
        known,
        key_host,
        key_port,
        lookup,
        strict: hop
            .options
            .strict_host_key_checking
            .unwrap_or(StrictHostKeyChecking::Ask),
        prompter: prompter.clone(),
        state: state.clone(),
    };
    let connect_timeout = hop.options.connect_timeout.unwrap_or(timeout);
    let stream = transport(hop, via, connect_timeout).await?;
    let handshake = client::connect_stream(config, stream, checker);
    let mut handle = match with_deadline(handshake, &state, connect_timeout).await {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => return Err(state.explain(e, hop)),
        Err(()) => bail!(
            "{}:{} did not complete the SSH handshake within {connect_timeout:?}",
            hop.host_name,
            hop.port
        ),
    };
    let identity_files = hop
        .options
        .identity_files
        .iter()
        .map(|f| hop.tokens.path(f))
        .collect::<Result<Vec<_>>>()?;
    let ctx = AuthContext {
        user: hop.user.clone(),
        host: hop.given.clone(),
        identity_files,
        home: target.home.clone(),
        identities_only: hop.options.identities_only.unwrap_or(false),
        use_agent: target.use_agent,
        keys: target.keys.clone(),
        prompter,
    };
    authenticate(&mut handle, &ctx).await?;
    Ok(handle)
}

/// Run `fut`, giving up `timeout` after it started -- not counting time the
/// user spends answering the host key question, which happens in the middle
/// of the handshake.
async fn with_deadline<F: std::future::Future>(
    fut: F,
    state: &CheckState,
    timeout: Duration,
) -> Result<F::Output, ()> {
    tokio::pin!(fut);
    let mut deadline = Instant::now() + timeout;
    loop {
        tokio::select! {
            r = &mut fut => return Ok(r),
            _ = tokio::time::sleep_until(deadline) => {
                if state.prompting.load(Ordering::SeqCst) {
                    deadline = Instant::now() + Duration::from_millis(500);
                    continue;
                }
                let ended = *state.prompt_ended.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(end) = ended {
                    if end + timeout > Instant::now() {
                        deadline = end + timeout;
                        continue;
                    }
                }
                return Err(());
            }
        }
    }
}

/// The byte stream a hop's SSH connection runs over.
trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

async fn transport(
    hop: &Hop,
    via: Option<&Handle<Checker>>,
    timeout: Duration,
) -> Result<Box<dyn Io>> {
    if let Some(jump) = via {
        let channel = jump
            .channel_open_direct_tcpip(hop.host_name.clone(), u32::from(hop.port), "127.0.0.1", 0)
            .await
            .map_err(|e| {
                anyhow!(
                    "the jump host would not connect to {}:{}: {e}",
                    hop.host_name,
                    hop.port
                )
            })?;
        return Ok(Box::new(channel.into_stream()));
    }
    if let Some(command) = hop.options.proxy_command() {
        return proxy_command(&hop.tokens.expand(command)?);
    }
    let tcp = tokio::time::timeout(
        timeout,
        tokio::net::TcpStream::connect((hop.host_name.as_str(), hop.port)),
    )
    .await
    .map_err(|_| anyhow!("connecting to {}:{} timed out", hop.host_name, hop.port))?
    .with_context(|| format!("connecting to {}:{}", hop.host_name, hop.port))?;
    tcp.set_nodelay(true).ok();
    Ok(Box::new(tcp))
}

#[cfg(target_os = "ios")]
fn proxy_command(_command: &str) -> Result<Box<dyn Io>> {
    bail!("ProxyCommand runs a program, which an iOS app cannot do; use ProxyJump")
}

#[cfg(not(target_os = "ios"))]
use proxy::proxy_command;

/// ProxyCommand: a program whose stdin and stdout carry the connection.
#[cfg(not(target_os = "ios"))]
mod proxy {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use anyhow::{Context as _, Result};
    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

    use super::Io;

    pub(super) fn proxy_command(command: &str) -> Result<Box<dyn Io>> {
        // CREATE_NO_WINDOW: a console program started from a GUI process
        // with no console of its own is given a visible one, which would sit
        // open for as long as the connection did. Its stdin and stdout are
        // pipes, so it needs none.
        #[cfg(windows)]
        let mut cmd = {
            let mut c = tokio::process::Command::new("cmd");
            c.arg("/C").arg(command).creation_flags(0x0800_0000);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = tokio::process::Command::new("sh");
            c.arg("-c").arg(command);
            c
        };
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("starting ProxyCommand {command:?}"))?;
        let stdout = child.stdout.take().context("ProxyCommand stdout")?;
        let stdin = child.stdin.take().context("ProxyCommand stdin")?;
        Ok(Box::new(ProxyStream {
            io: tokio::io::join(stdout, stdin),
            _child: child,
        }))
    }

    /// The command's stdout and stdin as one stream, holding the process so
    /// it lives exactly as long as the connection over it.
    struct ProxyStream {
        io: tokio::io::Join<tokio::process::ChildStdout, tokio::process::ChildStdin>,
        _child: tokio::process::Child,
    }

    impl AsyncRead for ProxyStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.io).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for ProxyStream {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.io).poll_write(cx, buf)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.io).poll_flush(cx)
        }

        fn poll_shutdown(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.io).poll_shutdown(cx)
        }
    }
}

/// What the host key check decided, for the error message russh cannot
/// carry (it reports every refusal as an unknown key).
#[derive(Default)]
struct CheckState {
    prompting: AtomicBool,
    prompt_ended: Mutex<Option<Instant>>,
    refusal: Mutex<Option<String>>,
    declined: AtomicBool,
}

impl CheckState {
    fn refuse(&self, why: String) {
        *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
    }

    fn explain(&self, e: russh::Error, hop: &Hop) -> anyhow::Error {
        if self.declined.load(Ordering::SeqCst) {
            return Cancelled.into();
        }
        if let Some(why) = self
            .refusal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            return anyhow!(why);
        }
        anyhow!("SSH to {}:{} failed: {e}", hop.host_name, hop.port)
    }
}

/// The russh handler: checks the host key, and passes the banner on.
struct Checker {
    known: KnownHosts,
    key_host: String,
    key_port: u16,
    lookup: Lookup,
    strict: StrictHostKeyChecking,
    prompter: Arc<dyn Prompter>,
    state: Arc<CheckState>,
}

impl Checker {
    fn record(&self, key: &russh::keys::PublicKey) {
        match self.known.record(&self.key_host, self.key_port, key) {
            Ok(path) => log::info!(
                "added {} to {}",
                lookup_name(&self.key_host, self.key_port),
                path.display()
            ),
            // OpenSSH connects anyway and says so; so do we.
            Err(e) => log::warn!(
                "could not record the host key for {}: {e:#}",
                lookup_name(&self.key_host, self.key_port)
            ),
        }
    }
}

impl client::Handler for Checker {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let name = lookup_name(&self.key_host, self.key_port);
        let key = match server_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(_) => {
                self.state.refuse(format!(
                    "{name} presented a host certificate, which LynxRDP does not support"
                ));
                return Ok(false);
            }
        };
        let algorithm = key.algorithm().to_string();
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        match self.lookup.verdict(&key) {
            Verdict::Trusted => Ok(true),
            Verdict::Revoked => {
                self.state.refuse(format!(
                    "the host key {name} presented ({algorithm} {fingerprint}) is marked \
                     @revoked in known_hosts; refusing to connect"
                ));
                Ok(false)
            }
            Verdict::Changed => {
                let mut known = self.lookup.fingerprints();
                if self.lookup.unreadable > 0 {
                    known.push(format!(
                        "{} entr(y/ies) that could not be read",
                        self.lookup.unreadable
                    ));
                }
                self.state.refuse(format!(
                    "WARNING: the host key for {name} does not match the one in known_hosts. \
                     Someone could be intercepting the connection, or the server's key \
                     changed.\nThe server offered {algorithm} {fingerprint}; known_hosts has \
                     {}.\nIf the key really did change, remove the old entry \
                     (ssh-keygen -R {name}) and connect again.",
                    known.join(", ")
                ));
                Ok(false)
            }
            Verdict::Unknown => match self.strict {
                StrictHostKeyChecking::Yes => {
                    self.state.refuse(format!(
                        "the host key for {name} ({algorithm} {fingerprint}) is not in \
                         known_hosts, and StrictHostKeyChecking=yes forbids adding it"
                    ));
                    Ok(false)
                }
                StrictHostKeyChecking::AcceptNew => {
                    self.record(&key);
                    Ok(true)
                }
                StrictHostKeyChecking::Ask => {
                    let question = HostKeyQuestion {
                        host: self.key_host.clone(),
                        port: self.key_port,
                        algorithm,
                        fingerprint,
                    };
                    self.state.prompting.store(true, Ordering::SeqCst);
                    let prompter = self.prompter.clone();
                    let yes =
                        tokio::task::spawn_blocking(move || prompter.confirm_host_key(&question))
                            .await
                            .unwrap_or(false);
                    *self
                        .state
                        .prompt_ended
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                    self.state.prompting.store(false, Ordering::SeqCst);
                    if !yes {
                        self.state.declined.store(true, Ordering::SeqCst);
                        return Ok(false);
                    }
                    self.record(&key);
                    Ok(true)
                }
            },
        }
    }

    async fn auth_banner(
        &mut self,
        banner: &str,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let prompter = self.prompter.clone();
        let banner = banner.to_string();
        let _ = tokio::task::spawn_blocking(move || prompter.show(&banner)).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_specs() {
        assert_eq!(
            parse_jump("bastion").unwrap(),
            (None, "bastion".into(), None)
        );
        assert_eq!(
            parse_jump("admin@bastion:2200").unwrap(),
            (Some("admin".into()), "bastion".into(), Some(2200))
        );
        assert_eq!(
            parse_jump("ssh://a@[2001:db8::1]:22").unwrap(),
            (Some("a".into()), "2001:db8::1".into(), Some(22))
        );
        assert_eq!(
            parse_jump("2001:db8::1").unwrap(),
            (None, "2001:db8::1".into(), None)
        );
        assert_eq!(
            parse_jump("first.last@corp@bastion").unwrap(),
            (Some("first.last@corp".into()), "bastion".into(), None),
            "the user is everything before the last @"
        );
        for bad in ["", "user@", "host:0", "host:x", "[::1", "[::1]x"] {
            assert!(parse_jump(bad).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn options_resolve_with_explicit_values_first() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".ssh")).unwrap();
        std::fs::write(
            home.path().join(".ssh/config"),
            "Host desk\n  HostName %h.example.com\n  User cfg\n  Port 2200\n",
        )
        .unwrap();
        let mut target = Target::new("desk");
        target.home = Some(home.path().to_path_buf());
        let hop = resolve("desk", None, None, Options::default(), &target, None).unwrap();
        assert_eq!(hop.host_name, "desk.example.com");
        assert_eq!((hop.user.as_str(), hop.port), ("cfg", 2200));
        let hop = resolve(
            "desk",
            Some("me".into()),
            Some(22),
            Options::default(),
            &target,
            None,
        )
        .unwrap();
        assert_eq!((hop.user.as_str(), hop.port), ("me", 22));
        let mut options = Options::default();
        options.add("User=opt").unwrap();
        options.add("HostName=10.0.0.9").unwrap();
        let hop = resolve("desk", None, None, options, &target, None).unwrap();
        assert_eq!(
            (hop.user.as_str(), hop.host_name.as_str()),
            ("opt", "10.0.0.9")
        );
        assert_eq!(hop.tokens.expand("%h:%p %n").unwrap(), "10.0.0.9:2200 desk");
    }
}

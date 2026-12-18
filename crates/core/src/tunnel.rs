//! The way to the server.
//!
//! The client never talks to the server directly. It makes an SSH connection
//! of its own (`lynxrdp_ssh`, built in, on every platform) and opens a
//! forwarded channel to the server's loopback port over it. The channel is a
//! stream in this process: there is no local listening socket, and so
//! nothing another user of this machine could connect to in place of us.
//!
//! The one other way in is `--connect`, an address on this machine that
//! something else is already forwarding.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use lynxrdp_ssh::{Cancel, ChannelStream, NoPrompts, Options, Prompter, Remote, Session, Target};

/// What to forward to on the remote host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteTarget {
    /// `127.0.0.1:<port>` on the remote host.
    Port(u16),
    /// A Unix socket path on the remote host.
    Socket(String),
}

impl RemoteTarget {
    fn remote(&self) -> Remote {
        match self {
            Self::Port(port) => Remote::Tcp {
                host: "127.0.0.1".into(),
                port: *port,
            },
            Self::Socket(path) => Remote::Socket(path.clone()),
        }
    }
}

/// Where and how to connect.
#[derive(Clone)]
pub struct TunnelConfig {
    /// `[user@]host`, or an alias from `~/.ssh/config`.
    pub destination: String,
    /// SSH server port (`None` = the configuration's, or 22).
    pub ssh_port: Option<u16>,
    /// Identity file, tried before any other key file.
    pub identity: Option<PathBuf>,
    /// `Keyword=value` SSH options; see `lynxrdp_ssh::options` for which.
    pub options: Vec<String>,
    /// Remote target of the forward.
    pub remote: RemoteTarget,
    /// Who answers passphrases, passwords, codes and new host keys.
    pub prompter: Arc<dyn Prompter>,
}

impl std::fmt::Debug for TunnelConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TunnelConfig")
            .field("destination", &self.destination)
            .field("ssh_port", &self.ssh_port)
            .field("identity", &self.identity)
            .field("options", &self.options)
            .field("remote", &self.remote)
            .finish_non_exhaustive()
    }
}

impl Default for TunnelConfig {
    fn default() -> Self {
        Self {
            destination: String::new(),
            ssh_port: None,
            identity: None,
            options: Vec::new(),
            remote: RemoteTarget::Port(lynxrdp_proto::DEFAULT_PORT),
            prompter: Arc::new(NoPrompts),
        }
    }
}

impl TunnelConfig {
    /// The SSH target this describes. Fails on an option the built-in client
    /// does not implement, naming it, rather than connecting without it.
    pub fn target(&self) -> Result<Target> {
        let (user, host) = match self.destination.rsplit_once('@') {
            Some((u, h)) if !u.is_empty() => (Some(u.to_string()), h.to_string()),
            _ => (None, self.destination.clone()),
        };
        if host.is_empty() {
            bail!("no host in destination {:?}", self.destination);
        }
        let mut options = Options::default();
        // The connection's own identity first: an explicit choice outranks
        // any `IdentityFile` among the options or in ~/.ssh/config.
        if let Some(identity) = &self.identity {
            options.identity_files.push(identity.display().to_string());
        }
        for option in &self.options {
            options.add(option)?;
        }
        let mut target = Target::new(host);
        target.user = user;
        target.port = self.ssh_port;
        target.options = options;
        Ok(target)
    }
}

// ---- the connection, once made -----------------------------------------

/// A connection to the server: a forwarded SSH channel, or a TCP connection
/// to an address something else is forwarding.
///
/// Everything above this reads and writes bytes or sets a timeout, and both
/// kinds do all of that the way a socket does.
#[derive(Debug)]
pub enum LocalStream {
    /// `--connect`: a loopback TCP port.
    Tcp(TcpStream),
    /// A channel of this process's own SSH connection.
    Channel(ChannelStream),
}

impl LocalStream {
    /// Another handle on the same connection, as `TcpStream::try_clone`.
    pub fn try_clone(&self) -> std::io::Result<Self> {
        match self {
            Self::Tcp(s) => s.try_clone().map(Self::Tcp),
            Self::Channel(s) => s.try_clone().map(Self::Channel),
        }
    }

    /// Disable Nagle. A channel's bytes go out as SSH packets when written,
    /// so there is nothing to disable there and it succeeds.
    pub fn set_nodelay(&self, on: bool) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_nodelay(on),
            Self::Channel(_) => Ok(()),
        }
    }

    pub fn set_read_timeout(&self, d: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_read_timeout(d),
            Self::Channel(s) => s.set_read_timeout(d),
        }
    }

    pub fn set_write_timeout(&self, d: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_write_timeout(d),
            Self::Channel(s) => s.set_write_timeout(d),
        }
    }

    /// Shut down, waking a blocked reader.
    pub fn shutdown(&self, how: std::net::Shutdown) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.shutdown(how),
            Self::Channel(s) => s.shutdown(how),
        }
    }

    /// The socket underneath, where there is one: Windows cancels a send in
    /// progress through it (`outbound.rs`).
    #[cfg(windows)]
    pub fn raw_socket(&self) -> Option<std::os::windows::io::RawSocket> {
        use std::os::windows::io::AsRawSocket;
        match self {
            Self::Tcp(s) => Some(s.as_raw_socket()),
            Self::Channel(_) => None,
        }
    }
}

impl Read for &LocalStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            LocalStream::Tcp(s) => (&*s).read(buf),
            LocalStream::Channel(s) => (&*s).read(buf),
        }
    }
}

impl Read for LocalStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        (&*self).read(buf)
    }
}

impl Write for &LocalStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            LocalStream::Tcp(s) => (&*s).write(buf),
            LocalStream::Channel(s) => (&*s).write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            LocalStream::Tcp(s) => (&*s).flush(),
            LocalStream::Channel(s) => (&*s).flush(),
        }
    }
}

impl Write for LocalStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        (&*self).write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        (&*self).flush()
    }
}

// ---- stopping a connection still being made ----------------------------

/// Stops an SSH connection that is still being made, from another thread.
///
/// The thread making it may be waiting on the user -- a passphrase, a code, a
/// host key -- and cannot be asked to stop, so the exiting path cancels it
/// through this instead. One handle serves every connection an [`Endpoint`]
/// makes over its life, which is why it is armed afresh by each attempt
/// rather than made for one. A kill is permanent: an attempt that arms the
/// handle after it is refused at once, rather than surviving a request that
/// came a moment early.
#[derive(Clone, Debug, Default)]
pub struct KillHandle(Arc<Mutex<KillState>>);

#[derive(Debug, Default)]
struct KillState {
    killed: bool,
    current: Option<Cancel>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl KillHandle {
    /// Stop the attempt in progress, if any, and every later one.
    pub fn kill(&self) {
        let mut state = lock(&self.0);
        state.killed = true;
        if let Some(c) = state.current.take() {
            c.cancel();
        }
    }

    /// A cancel for the attempt about to start; an error if killed already.
    fn arm(&self) -> Result<Cancel> {
        let mut state = lock(&self.0);
        if state.killed {
            bail!("the connection was stopped");
        }
        let cancel = Cancel::new();
        state.current = Some(cancel.clone());
        Ok(cancel)
    }
}

// ---- the SSH connection ------------------------------------------------

/// An SSH connection to the server's host, from which connections to the
/// server are opened as channels.
#[derive(Debug)]
pub struct Tunnel {
    session: Session,
    remote: RemoteTarget,
}

impl Tunnel {
    /// Connect and authenticate. `timeout` bounds the network side of each
    /// hop; time spent answering prompts does not count against it.
    pub fn open(cfg: &TunnelConfig, timeout: Duration) -> Result<Self> {
        Self::open_with(cfg, timeout, &KillHandle::default())
    }

    /// [`Self::open`], stoppable through `kill`.
    pub fn open_with(cfg: &TunnelConfig, timeout: Duration, kill: &KillHandle) -> Result<Self> {
        let target = cfg.target()?;
        let cancel = kill.arm()?;
        let session = Session::connect(&target, cfg.prompter.clone(), &cancel, timeout)?;
        Ok(Self {
            session,
            remote: cfg.remote.clone(),
        })
    }

    /// An SSH connection made some other way -- with a target of the
    /// caller's own, as the mobile apps make (no `~/.ssh`, the app's own
    /// known_hosts and key) -- as a way to the server.
    pub fn from_session(session: Session, remote: RemoteTarget) -> Self {
        Self { session, remote }
    }

    /// A new connection to the server over this SSH connection.
    pub fn connect(&self) -> Result<LocalStream> {
        self.session
            .forward(&self.remote.remote())
            .map(LocalStream::Channel)
    }

    /// Whether the SSH connection is still up.
    pub fn is_alive(&self) -> bool {
        self.session.is_alive()
    }

    /// The SSH connection itself, for running a command on the server.
    pub fn session(&self) -> &Session {
        &self.session
    }
}

/// How to reach the server, now and after the link drops.
///
/// A dropped link is only recoverable if something still knows the way back,
/// and that is two different answers. An SSH connection this process made can
/// open another channel while it lives, and be made afresh from the
/// configuration when it does not; a loopback address someone else is
/// forwarding (`--connect`) can only be dialled, because restarting whatever
/// is behind it is not ours to do.
///
/// Both the first connection and every later one go through
/// [`Endpoint::connect`], so the reconnect path cannot drift from the path
/// that is exercised every time the client starts.
#[derive(Debug)]
pub enum Endpoint {
    /// An SSH connection of our own. Boxed because it is an order of
    /// magnitude larger than the other variant.
    Ssh(Box<SshEndpoint>),
    /// A loopback address that is already forwarded.
    Direct(SocketAddr),
}

/// The SSH half of an [`Endpoint`]: the connection, when there is one, and
/// what it takes to make another.
#[derive(Debug)]
pub struct SshEndpoint {
    tunnel: Option<Tunnel>,
    cfg: TunnelConfig,
    timeout: Duration,
    kill: KillHandle,
}

impl Endpoint {
    /// Reach the server over an SSH connection of our own.
    pub fn ssh(cfg: TunnelConfig, timeout: Duration) -> Self {
        Self::Ssh(Box::new(SshEndpoint {
            tunnel: None,
            cfg,
            timeout,
            kill: KillHandle::default(),
        }))
    }

    /// A handle that stops this endpoint's connection attempts from another
    /// thread. Taken before the endpoint is moved onto a connect worker,
    /// because afterwards there is no other way to reach it. For a direct
    /// endpoint there is nothing to stop and the handle does nothing.
    pub fn kill_handle(&self) -> KillHandle {
        match self {
            Self::Direct(_) => KillHandle::default(),
            Self::Ssh(e) => e.kill.clone(),
        }
    }

    /// Close the SSH connection, if one is up, and forget it.
    pub fn close(&mut self) {
        if let Self::Ssh(e) = self {
            if let Some(t) = e.tunnel.take() {
                t.session.close();
            }
        }
    }

    /// Reach an address that is already tunnelled.
    ///
    /// Loopback only, and refused here rather than at the call site: this is
    /// the one place a connection is made, so it is the one place the
    /// invariant cannot be walked around by a later caller.
    pub fn direct(addr: SocketAddr) -> Result<Self> {
        if !addr.ip().is_loopback() {
            bail!("only loopback addresses can be connected to directly; use an SSH tunnel for remote hosts");
        }
        Ok(Self::Direct(addr))
    }

    /// A connection to the server, making the SSH connection again if that is
    /// what it takes.
    pub fn connect(&mut self) -> Result<LocalStream> {
        match self {
            Self::Direct(addr) => TcpStream::connect_timeout(addr, Duration::from_secs(5))
                .map(LocalStream::Tcp)
                .with_context(|| format!("connecting to {addr}")),
            Self::Ssh(e) => {
                // A connection that has died is forgotten before anything is
                // tried, so what follows is always "open a channel on one that
                // is up" or "make one", never "open one on a corpse".
                if e.tunnel.as_ref().is_some_and(|t| !t.is_alive()) {
                    log::info!("the SSH connection has ended; making another");
                    e.tunnel = None;
                }
                if let Some(t) = &e.tunnel {
                    return t.connect();
                }
                let t = Tunnel::open_with(&e.cfg, e.timeout, &e.kill)?;
                let stream = t.connect()?;
                e.tunnel = Some(t);
                Ok(stream)
            }
        }
    }

    /// Whether a further [`Endpoint::connect`] would reuse a live SSH
    /// connection, rather than making one -- which may ask for a passphrase,
    /// and is worth telling a user apart from an instant, silent reconnect.
    pub fn is_ready(&mut self) -> bool {
        match self {
            Self::Direct(_) => true,
            Self::Ssh(e) => e.tunnel.as_ref().is_some_and(Tunnel::is_alive),
        }
    }
}

/// Parse `[user@]host[:port]` into destination and optional port.
pub fn parse_destination(s: &str) -> Result<(String, Option<u16>)> {
    let s = s.trim();
    if s.is_empty() {
        bail!("empty destination");
    }
    // IPv6 literal in brackets: [::1]:22
    if let Some(rest) = s
        .strip_prefix('[')
        .or_else(|| s.find("@[").map(|i| &s[i + 2..]))
    {
        if let Some(end) = rest.find(']') {
            let host = &rest[..end];
            let user = s.find("@[").map(|i| &s[..i]);
            let dest = match user {
                Some(u) => format!("{u}@{host}"),
                None => host.to_string(),
            };
            let port = rest[end + 1..]
                .strip_prefix(':')
                .map(|p| p.parse::<u16>())
                .transpose()
                .context("bad port")?;
            return Ok((dest, port));
        }
        bail!("unterminated IPv6 literal");
    }
    match s.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') && !port.is_empty() => {
            let port = port
                .parse::<u16>()
                .with_context(|| format!("bad port {port:?}"))?;
            Ok((host.to_string(), Some(port)))
        }
        _ => Ok((s.to_string(), None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn parses_destinations() {
        assert_eq!(parse_destination("host").unwrap(), ("host".into(), None));
        assert_eq!(
            parse_destination("u@host:22").unwrap(),
            ("u@host".into(), Some(22))
        );
        assert_eq!(
            parse_destination("[::1]:2200").unwrap(),
            ("::1".into(), Some(2200))
        );
        assert_eq!(
            parse_destination("u@[fe80::1]").unwrap(),
            ("u@fe80::1".into(), None)
        );
        assert!(parse_destination("").is_err());
        assert!(parse_destination("h:notaport").is_err());
    }

    #[test]
    fn a_config_becomes_a_target_with_its_identity_first() {
        let cfg = TunnelConfig {
            destination: "first.last@corp@desk".into(),
            ssh_port: Some(2222),
            identity: Some(PathBuf::from("/k/id_profile")),
            options: vec![
                "IdentityFile=/k/id_option".into(),
                "ProxyJump=bastion".into(),
            ],
            ..Default::default()
        };
        let t = cfg.target().unwrap();
        assert_eq!(t.host, "desk");
        assert_eq!(t.user.as_deref(), Some("first.last@corp"));
        assert_eq!(t.port, Some(2222));
        assert_eq!(t.options.identity_files, ["/k/id_profile", "/k/id_option"]);
        assert_eq!(t.options.jump_hosts(), ["bastion"]);
    }

    #[test]
    fn an_option_the_client_cannot_honour_is_an_error_not_a_silence() {
        let cfg = TunnelConfig {
            destination: "desk".into(),
            options: vec!["ForwardAgent=yes".into()],
            ..Default::default()
        };
        let err = cfg.target().unwrap_err().to_string();
        assert!(err.contains("ForwardAgent"), "{err}");
    }

    #[test]
    fn a_killed_handle_refuses_later_attempts() {
        let kill = KillHandle::default();
        let first = kill.arm().unwrap();
        kill.kill();
        assert!(first.is_cancelled(), "the attempt in progress is stopped");
        assert!(kill.arm().is_err(), "and none starts afterwards");
    }

    #[test]
    fn a_direct_endpoint_is_loopback_only() {
        // The invariant lives where connections are made, so no caller can
        // reach a non-loopback address by taking a different route to it.
        assert!(Endpoint::direct("127.0.0.1:3390".parse().unwrap()).is_ok());
        assert!(Endpoint::direct("[::1]:3390".parse().unwrap()).is_ok());
        let err = Endpoint::direct("10.0.0.5:3390".parse().unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.contains("loopback"), "{err}");
    }

    #[test]
    fn a_direct_endpoint_connects_and_reconnects() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = std::thread::spawn(move || {
            let mut n = 0;
            for s in listener.incoming().take(2) {
                if s.is_err() {
                    break;
                }
                n += 1;
                // Held: dropping the accepted socket would race the client's
                // own read of it, which is not what this is measuring.
                std::mem::forget(s);
            }
            n
        });
        let mut e = Endpoint::direct(addr).unwrap();
        assert!(e.connect().is_ok());
        assert!(e.is_ready());
        assert!(e.connect().is_ok(), "a second connection is a reconnection");
        assert_eq!(accepted.join().unwrap(), 2);
    }

    #[test]
    fn a_tcp_stream_does_what_the_client_asks_of_it() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (done, finished) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut b = [0u8; 4];
            s.read_exact(&mut b).unwrap();
            s.write_all(&b).unwrap();
            // Held open until the client has shut its side, which some
            // systems refuse on a socket whose peer is already gone.
            let _ = finished.recv();
        });
        let stream = LocalStream::Tcp(TcpStream::connect(addr).unwrap());
        stream.set_nodelay(true).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let clone = stream.try_clone().unwrap();
        (&stream).write_all(b"ping").unwrap();
        let mut b = [0u8; 4];
        (&clone).read_exact(&mut b).unwrap();
        assert_eq!(&b, b"ping");
        stream.shutdown(std::net::Shutdown::Both).unwrap();
        assert_eq!((&clone).read(&mut b).unwrap(), 0);
        done.send(()).unwrap();
        server.join().unwrap();
    }
}

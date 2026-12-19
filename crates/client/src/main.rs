//! `lynxrdp`: the desktop client and its command line.
//!
//! Started with no arguments it opens the connection manager; with a
//! destination it opens a session directly. Both are the same binary, and the
//! macOS owns manager and viewer windows in one process. Other platforms
//! launch viewers by re-invoking this binary.

// Built for the Windows GUI subsystem so that opening the launcher from
// Explorer does not flash up a console. The command line keeps working:
// `console::attach_to_parent` rejoins the terminal we were typed into. On
// every other platform this attribute does nothing.
#![windows_subsystem = "windows"]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use lynxrdp_client::app::{App, AppOptions, Session};
use lynxrdp_client::connection::{Client, ConnectOptions};
use lynxrdp_client::profiles::{MAX_SCALE, MIN_SCREEN_SIDE};
use lynxrdp_client::tunnel::{parse_destination, Endpoint, RemoteTarget, Tunnel, TunnelConfig};

// Part of the binary rather than the library: it is an entry point, reached
// only through this file's argument handling, and nothing that links the
// client as a library has any use for it.
use lynxrdp_client::askpass;

/// Connect to a LynxRDP session over SSH.
#[derive(Parser, Debug)]
#[command(name = "lynxrdp", version, about, long_about = None)]
struct Args {
    /// Transfer files instead of opening a desktop window.
    #[command(subcommand)]
    command: Option<Command>,
    /// SSH destination: [user@]host[:port] or a ~/.ssh/config alias.
    destination: Option<String>,
    /// SSH port (overrides a port given in the destination).
    #[arg(global = true, short = 'p', long)]
    port: Option<u16>,
    /// SSH identity file.
    #[arg(global = true, short = 'i', long)]
    identity: Option<PathBuf>,
    /// SSH option (repeatable), e.g. -o ProxyJump=bastion. The built-in
    /// client takes User, Port, HostName, IdentityFile, IdentitiesOnly,
    /// ProxyJump, ProxyCommand, UserKnownHostsFile, StrictHostKeyChecking,
    /// HostKeyAlias, ConnectTimeout, ServerAliveInterval, ServerAliveCountMax
    /// and Compression, and refuses anything else rather than ignore it.
    #[arg(global = true, short = 'o', long = "ssh-option")]
    ssh_options: Vec<String>,
    /// Gone: LynxRDP has its own SSH client now. Kept only to say so.
    #[arg(global = true, long, hide = true)]
    ssh: Option<String>,
    /// LynxRDP port on the remote host's loopback interface.
    #[arg(global = true, long, default_value_t = lynxrdp_proto::DEFAULT_PORT)]
    remote_port: u16,
    /// Forward to a Unix socket on the remote host instead of a TCP port.
    #[arg(long)]
    remote_socket: Option<String>,
    /// Gone with the external ssh: there is no local end to bind. Kept only
    /// to say so.
    #[arg(long, hide = true)]
    local_port: Option<u16>,
    /// Connect directly to an already tunnelled loopback address and skip
    /// starting ssh (e.g. 127.0.0.1:3390). Only loopback addresses are accepted.
    #[arg(long, conflicts_with = "destination")]
    connect: Option<SocketAddr>,
    /// Initial remote screen size, e.g. 1920x1080 (default: server default).
    #[arg(long, value_parser = parse_size)]
    size: Option<(u16, u16)>,
    /// Start in fullscreen (toggle with Ctrl+Alt+Enter).
    #[arg(short = 'f', long)]
    fullscreen: bool,
    /// Magnify the remote screen by a whole number, 1 to 4
    /// (default: match the display, so a 2x screen gets 2).
    #[arg(long, value_parser = parse_scale)]
    scale: Option<u8>,
    /// Keep the remote screen size fixed instead of following the window.
    #[arg(long)]
    no_dynamic_resize: bool,
    /// Do not synchronise the clipboard.
    #[arg(long)]
    no_clipboard: bool,
    /// Seconds to wait for the server to answer each SSH connection. Time
    /// spent answering prompts does not count.
    #[arg(long, default_value_t = 120)]
    tunnel_timeout: u64,
    /// Connect to a Windows computer's own Remote Desktop instead: the
    /// destination is [user@]host[:port], 3389 unless given.
    #[arg(long)]
    rdp: bool,
    /// The Windows account (user, DOMAIN\user or user@domain) for --rdp,
    /// or the Mac account for --vnc; asked for if neither this nor the
    /// destination gives one.
    #[arg(long)]
    user: Option<String>,
    /// Do not play the Windows computer's sound here (--rdp).
    #[arg(long, requires = "rdp")]
    no_sound: bool,
    /// Keep the password in the system keychain once it signs in, and use
    /// it next time (--rdp, --vnc).
    #[arg(long)]
    remember_password: bool,
    /// Connect to a VNC server instead: a Mac's Screen Sharing, signed in
    /// to with the Mac's account and password, or any other server, with
    /// its VNC password. The destination is [account@]host, then ::port or
    /// :display; 5900 unless given.
    #[arg(long, conflicts_with = "rdp")]
    vnc: bool,
    /// Reach the VNC server through SSH to its host, with -p, -i and -o for
    /// SSH (--vnc): encrypted, where VNC on its own is not.
    #[arg(long, requires = "vnc")]
    through_ssh: bool,
    /// Open a terminal on the host over SSH instead: its login shell, or
    /// with --rterm an rterm session. The destination is [user@]host[:port].
    #[arg(long, conflicts_with_all = ["rdp", "vnc"])]
    terminal: bool,
    /// List the host's rterm sessions and attach to one (--terminal).
    #[arg(long, requires = "terminal")]
    rterm: bool,
    /// The rterm session to attach to, started if there is none of that
    /// name, rather than asking (--terminal --rterm).
    #[arg(long, requires = "rterm")]
    session: Option<String>,
    /// The terminal's text size in points (--terminal); 13 unless given.
    #[arg(long, requires = "terminal", value_parser = clap::value_parser!(u8).range(6..=48))]
    font_size: Option<u8>,
}

/// File transfer subcommands. Each opens the same SSH tunnel the desktop
/// client uses and talks to the user's existing session.
#[derive(Subcommand, Debug)]
enum Command {
    /// List your running desktops without connecting to one.
    Sessions { destination: String },
    /// End a desktop listed by sessions; closes its applications.
    Terminate {
        destination: String,
        pid: u32,
        #[arg(long)]
        started: u64,
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Copy local files into the session.
    Send {
        /// SSH destination: [user@]host[:port].
        destination: String,
        /// Files to upload.
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Destination directory relative to the session's upload directory.
        #[arg(long)]
        into: Option<String>,
        /// Replace existing files only after complete receipt.
        #[arg(long)]
        overwrite: bool,
    },
    /// Copy a file out of the session.
    Get {
        /// SSH destination: [user@]host[:port].
        destination: String,
        /// Path to read inside the session.
        remote: String,
        /// Where to write it locally (default: the file's name here).
        local: Option<PathBuf>,
        /// Replace an existing local file only after complete receipt.
        #[arg(long)]
        overwrite: bool,
    },
}

/// Only whole factors, and only small ones.
///
/// The magnification is nearest-neighbour, which is what keeps the promise
/// that a remote desktop is never resampled and text stays exactly as the
/// server drew it; that only holds at an integer factor. The upper bound is
/// the profile's, so a connection saved in the launcher and a connection
/// typed here cannot disagree about what is allowed.
fn parse_scale(s: &str) -> Result<u8, String> {
    let n: u8 = s
        .parse()
        .map_err(|_| "expected a whole number".to_string())?;
    if !(1..=MAX_SCALE).contains(&n) {
        return Err(format!("the scale must be between 1 and {MAX_SCALE}"));
    }
    Ok(n)
}

/// The floor is the profile's, as the scale's ceiling is: the launcher
/// re-invokes this binary with `--size`, so a size its editor accepts has to
/// be a size this parser accepts, or a saved connection fails with a usage
/// error in a child that has no console to print it on.
fn parse_size(s: &str) -> Result<(u16, u16), String> {
    let (w, h) = s
        .split_once('x')
        .ok_or_else(|| "expected WIDTHxHEIGHT".to_string())?;
    let w: u16 = w.parse().map_err(|_| "bad width".to_string())?;
    let h: u16 = h.parse().map_err(|_| "bad height".to_string())?;
    if w < MIN_SCREEN_SIDE || h < MIN_SCREEN_SIDE {
        return Err(format!(
            "size must be at least {MIN_SCREEN_SIDE}x{MIN_SCREEN_SIDE}"
        ));
    }
    Ok((w, h))
}

fn main() {
    // First of all: the path is read once and kept, and it has to be read
    // while it is still true -- see `exe_path` for what an update does to it.
    let _ = lynxrdp_client::exe_path();
    // Before everything else, including the standard handles. ssh runs this same
    // binary as its askpass helper and reads the answer from our stdout, so
    // `attach_to_parent` -- which points stdout at the terminal the launcher
    // was started from -- would send the answer somewhere ssh is not looking.
    // The prompt also arrives as a bare positional argument that clap would
    // read as a destination.
    if let Some(code) = askpass::run_if_helper() {
        std::process::exit(code);
    }
    // Before the logger: it writes to stderr, which does not exist yet.
    lynxrdp_client::console::attach_to_parent();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_millis()
        .init();
    // After the logger, so what it removes is on record; before any offer,
    // which is what a stale root would collide with.
    lynxrdp_client::app::sweep_stale_clipboard_staging();
    if let Err(e) = run() {
        eprintln!("lynxrdp: {e:#}");
        std::process::exit(1);
    }
}

/// The SSH invocation a destination on this command line asks for.
fn tunnel_config(args: &Args, destination: &str) -> Result<TunnelConfig> {
    let (destination, port_in_dest) = parse_destination(destination)?;
    Ok(TunnelConfig {
        destination,
        ssh_port: args.port.or(port_in_dest),
        identity: args.identity.clone(),
        options: args.ssh_options.clone(),
        remote: match &args.remote_socket {
            Some(p) => RemoteTarget::Socket(p.clone()),
            None => RemoteTarget::Port(args.remote_port),
        },
        // A window if the connection manager started us, the terminal if
        // someone typed this.
        prompter: lynxrdp_client::prompt::prompter(),
    })
}

/// Refuse the flags that belonged to the external ssh, saying why, rather
/// than letting clap call them unknown or quietly accepting them.
fn refuse_retired_flags(args: &Args) -> Result<()> {
    if args.ssh.is_some() {
        bail!(
            "--ssh is no longer used: LynxRDP connects with its own built-in SSH client, \
             which reads ~/.ssh/config, your keys and your agent itself"
        );
    }
    if args.local_port.is_some() {
        bail!(
            "--local-port is no longer used: the built-in SSH client forwards inside this \
             process, with no local port for anything else to reach"
        );
    }
    Ok(())
}

/// A Windows computer's own Remote Desktop, in a session window.
fn run_rdp(args: &Args) -> Result<()> {
    let Some(destination) = &args.destination else {
        bail!("--rdp needs the computer to connect to: [user@]host[:port]");
    };
    let (user, host, port) = lynxrdp_rdp::parse_destination(destination)?;
    let mut target = lynxrdp_rdp::RdpTarget::new(host, lynxrdp_client::connect::pins_path()?);
    target.port = port;
    target.user = args.user.clone().unwrap_or(user);
    let account = target.user.clone();
    if let Some((w, h)) = args.size {
        (target.width, target.height) = (w, h);
    }
    target.sound = !args.no_sound;
    target.clipboard = !args.no_clipboard;
    target.client_name = lynxrdp_client::CLIENT_NAME.to_string();
    let mut dialer = lynxrdp_client::connect::rdp_dialer(target, args.remember_password);
    let (_waker, slot) = lynxrdp_client::app::make_waker();
    let remote = dialer
        .dial(Some(lynxrdp_client::app::shared_waker_for(&slot)))
        .context("connecting to Windows Remote Desktop")?;
    lynxrdp_client::connect::remember_password(&remote, args.remember_password, &account);
    log::info!(
        "connected to {}, screen {}x{}",
        remote.info().server_name,
        remote.size().0,
        remote.size().1
    );
    let app_opts = AppOptions {
        fullscreen: args.fullscreen,
        title: format!("{destination} (Remote Desktop)"),
        dynamic_resize: !args.no_dynamic_resize,
        clipboard: !args.no_clipboard,
        scale: Some(1),
        fit: false,
    };
    let session = Session {
        dialer: Some(dialer),
        waker: slot,
    };
    if let Some(reason) = App::run(remote, app_opts, session)? {
        log::info!("session closed: {reason}");
    }
    Ok(())
}

/// A terminal on a host over SSH, in a session window.
fn run_terminal(args: &Args) -> Result<()> {
    let Some(destination) = &args.destination else {
        bail!("--terminal needs the host to connect to: [user@]host[:port]");
    };
    let cfg = tunnel_config(args, destination)?;
    let host = cfg.target()?.host;
    let mut dialer = lynxrdp_client::connect::terminal_dialer(
        &cfg,
        args.rterm,
        args.session.clone(),
        args.font_size,
        Duration::from_secs(args.tunnel_timeout),
    )?;
    let (_waker, slot) = lynxrdp_client::app::make_waker();
    let remote = dialer
        .dial(Some(lynxrdp_client::app::shared_waker_for(&slot)))
        .with_context(|| format!("opening a terminal on {host}"))?;
    log::info!("opened {}", remote.info().server_name);
    let app_opts = AppOptions {
        fullscreen: args.fullscreen,
        title: remote.info().server_name.clone(),
        dynamic_resize: true,
        clipboard: !args.no_clipboard,
        // Text is drawn at the display's own pixels: nothing to magnify.
        scale: Some(1),
        fit: false,
    };
    let session = Session {
        dialer: Some(dialer),
        waker: slot,
    };
    if let Some(reason) = App::run(remote, app_opts, session)? {
        log::info!("session closed: {reason}");
    }
    Ok(())
}

/// A VNC server, in a session window: directly, or through SSH.
fn run_vnc(args: &Args) -> Result<()> {
    let Some(destination) = &args.destination else {
        bail!("--vnc needs the computer to connect to: [account@]host[::port]");
    };
    let (account, host, port) = lynxrdp_vnc::parse_destination(destination)?;
    let account = args.user.clone().or(account).unwrap_or_default();
    let ssh = args.through_ssh.then(|| TunnelConfig {
        destination: if account.is_empty() {
            host.clone()
        } else {
            format!("{account}@{host}")
        },
        ssh_port: args.port,
        identity: args.identity.clone(),
        options: args.ssh_options.clone(),
        remote: RemoteTarget::Port(port),
        prompter: lynxrdp_client::prompt::prompter(),
    });
    let mut target = lynxrdp_client::connect::vnc_target(&host, port, &account, ssh)?;
    if let Some((w, h)) = args.size {
        (target.width, target.height) = (w.into(), h.into());
    }
    target.clipboard = !args.no_clipboard;
    let key = lynxrdp_client::connect::vnc_key(&host, port);
    let mut dialer = lynxrdp_client::connect::vnc_dialer(target, args.remember_password, &key);
    let (_waker, slot) = lynxrdp_client::app::make_waker();
    let remote = dialer
        .dial(Some(lynxrdp_client::app::shared_waker_for(&slot)))
        .context("connecting to the VNC server")?;
    let mac = remote.vnc_client().is_some_and(|c| c.is_mac());
    let account = remote
        .vnc_client()
        .map_or(account, |c| c.credentials().0.to_string());
    lynxrdp_client::connect::remember_vnc_password(&remote, args.remember_password, &account, &key);
    log::info!(
        "connected to {}, screen {}x{}",
        remote.info().server_name,
        remote.size().0,
        remote.size().1
    );
    let app_opts = AppOptions {
        fullscreen: args.fullscreen,
        title: format!(
            "{destination} ({})",
            if mac { "Screen Sharing" } else { "VNC" }
        ),
        dynamic_resize: !args.no_dynamic_resize,
        clipboard: !args.no_clipboard,
        // A Mac's screen comes at its own pixels, Retina ones included: shown
        // one for one, not magnified.
        scale: if mac { Some(1) } else { args.scale },
        fit: true,
    };
    let session = Session {
        dialer: Some(dialer),
        waker: slot,
    };
    if let Some(reason) = App::run(remote, app_opts, session)? {
        log::info!("session closed: {reason}");
    }
    Ok(())
}

fn run() -> Result<()> {
    let args = Args::parse();
    refuse_retired_flags(&args)?;
    if let Some(command) = &args.command {
        return run_transfer_command(&args, command);
    }
    if args.rdp {
        return run_rdp(&args);
    }
    if args.vnc {
        return run_vnc(&args);
    }
    if args.terminal {
        return run_terminal(&args);
    }
    if args.user.is_some() || args.remember_password {
        bail!("--user and --remember-password are for --rdp and --vnc: a LynxRDP session's user goes in the destination, user@host");
    }
    // The endpoint, not a connection: the session window keeps it and dials it
    // again if the link drops, so the way back is the same way it came. The
    // first connection goes through it too, which is what stops the two paths
    // from drifting -- the reconnect path is exercised by every start.
    let mut endpoint = match (&args.connect, &args.destination) {
        (Some(addr), _) => Endpoint::direct(*addr)?,
        (None, Some(dest)) => Endpoint::ssh(
            tunnel_config(&args, dest)?,
            Duration::from_secs(args.tunnel_timeout),
        ),
        (None, None) => {
            // No arguments is not a usage error any more: this is a desktop
            // application, so show the connection manager. The CLI is still
            // there for anyone who wants it, and for the sessions this
            // launches, which are this same binary with a destination.
            // Marked before the window opens, because the sessions this
            // starts inherit the environment and that is how each of them
            // knows to answer ssh in a window rather than on a terminal it
            // does not have.
            askpass::mark_launcher();
            let path = lynxrdp_client::launcher::default_path()?;
            return lynxrdp_client::launcher::run(path);
        }
    };

    let (waker, slot) = lynxrdp_client::app::make_waker();
    let opts = ConnectOptions {
        size: args.size,
        ..Default::default()
    };
    // One connection, made once: a second would be a second client as far
    // as the daemon is concerned, and it would replace the session this one
    // just attached to.
    let stream = endpoint.connect()?;
    let client = Client::from_stream(stream, &opts, Some(waker))
        .context("connecting to the LynxRDP server")?;
    log::info!(
        "connected to {} as {} (session {}), screen {}x{}",
        client.info().server_name,
        client.info().username,
        client.info().session_id,
        client.size().0,
        client.size().1
    );
    let app_opts = AppOptions {
        fullscreen: args.fullscreen,
        title: "LynxRDP".to_string(),
        dynamic_resize: !args.no_dynamic_resize,
        clipboard: !args.no_clipboard,
        scale: args.scale,

        fit: false,
    };
    let session = Session {
        dialer: Some(lynxrdp_client::remote::Dialer::Lynx {
            endpoint,
            options: opts,
        }),
        waker: slot,
    };
    let reason = App::run(client, app_opts, session)?;
    if let Some(r) = reason {
        log::info!("session closed: {r}");
        if r.starts_with("rejected") || r.starts_with("protocol error") {
            bail!("{r}");
        }
    }
    Ok(())
}

/// Open a tunnel and a connection to the destination, without a window.
fn connect_headless(args: &Args, destination: &str) -> Result<(Client, Option<Tunnel>)> {
    let cfg = tunnel_config(args, destination)?;
    let tunnel = Tunnel::open(&cfg, Duration::from_secs(args.tunnel_timeout))?;
    let opts = ConnectOptions::default();
    let stream = tunnel.connect()?;
    let client =
        Client::from_stream(stream, &opts, None).context("connecting to the LynxRDP server")?;
    Ok((client, Some(tunnel)))
}

/// How long one file transfer may take before giving up.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(3600);

fn run_transfer_command(args: &Args, command: &Command) -> Result<()> {
    if matches!(command, Command::Send { .. } | Command::Get { .. }) {
        ctrlc::set_handler(|| CANCEL_TRANSFER.store(true, std::sync::atomic::Ordering::Relaxed))?;
    }
    match command {
        Command::Sessions { destination } => {
            for record in
                lynxrdp_client::remote_sessions::run(&tunnel_config(args, destination)?, None)?
            {
                println!(
                    "PID {}  started {}  session {}  {}",
                    record.pid,
                    record.started,
                    record.session_id,
                    record.listen.as_deref().unwrap_or("daemon")
                );
            }
            Ok(())
        }
        Command::Terminate {
            destination,
            pid,
            started,
            yes: _,
        } => {
            lynxrdp_client::remote_sessions::run(
                &tunnel_config(args, destination)?,
                Some((*pid, *started)),
            )?;
            println!("Termination requested for desktop {pid}");
            Ok(())
        }
        Command::Send {
            destination,
            files,
            into,
            overwrite,
        } => {
            for f in files {
                if !f.is_file() {
                    bail!("{} is not a regular file", f.display());
                }
            }
            let (mut client, _tunnel) = connect_headless(args, destination)?;
            for local in files {
                let name = local
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .ok_or_else(|| anyhow::anyhow!("{} has no file name", local.display()))?;
                let dest = match into {
                    Some(dir) => format!("{}/{name}", dir.trim_end_matches('/')),
                    None => name.clone(),
                };
                let size = std::fs::metadata(local)?.len();
                let id = client.send_file_with_overwrite(local, &dest, *overwrite)?;
                wait_for_transfer(&mut client, id)?;
                println!("sent {} ({size} bytes) as {dest}", local.display());
            }
            client.disconnect("transfer complete");
            Ok(())
        }
        Command::Get {
            destination,
            remote,
            local,
            overwrite,
        } => {
            let dest = match local {
                Some(p) if p.is_dir() => {
                    let name = remote.rsplit('/').next().unwrap_or("download");
                    p.join(name)
                }
                Some(p) => p.clone(),
                None => PathBuf::from(remote.rsplit('/').next().unwrap_or("download")),
            };
            let (mut client, _tunnel) = connect_headless(args, destination)?;
            let id = client.request_file_with_overwrite(remote, dest.clone(), *overwrite)?;
            wait_for_transfer(&mut client, id)?;
            let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
            println!("received {remote} ({size} bytes) into {}", dest.display());
            client.disconnect("transfer complete");
            Ok(())
        }
    }
}

static CANCEL_TRANSFER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn wait_for_transfer(client: &mut Client, id: u64) -> Result<()> {
    use lynxrdp_client::connection::ClientEvent;
    let deadline = std::time::Instant::now() + TRANSFER_TIMEOUT;
    let mut printed = std::time::Instant::now();
    loop {
        if CANCEL_TRANSFER.load(std::sync::atomic::Ordering::Relaxed)
            || std::time::Instant::now() >= deadline
        {
            client.cancel_transfer(id);
            bail!("transfer cancelled or timed out");
        }
        match client.poll_event(Duration::from_millis(200))? {
            Some(
                ClientEvent::FileUploaded { id: done, .. }
                | ClientEvent::FileDownloaded { id: done, .. },
            ) if done == id => return Ok(()),
            Some(ClientEvent::TransferFailed { id: failed, reason }) if failed == id => {
                bail!("{reason}")
            }
            Some(ClientEvent::Disconnected(reason)) => bail!("{reason}"),
            _ => {}
        }
        if printed.elapsed() >= Duration::from_secs(1) {
            if let Some((_, text)) = client
                .transfer_rows()
                .into_iter()
                .find(|(active, _)| *active == id)
            {
                eprintln!("{text} (Ctrl+C to cancel)");
            }
            printed = std::time::Instant::now();
        }
    }
}

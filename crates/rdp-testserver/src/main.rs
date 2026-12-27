//! `lynxrdp-rdp-testserver`: the RDP test server, from the command line.
//!
//! ```text
//! lynxrdp-rdp-testserver [--bind 127.0.0.1:3390] [--cert server.crt --key server.key]
//!     [--sec tls|hybrid] [--user user] [--pass pass] [--size 1024x768] [--fps 30]
//!     [--client-size] [--no-gfx] [--no-sound]
//! ```
//!
//! With `--client-size` the desktop is the size the client connects with, as
//! Windows' is, rather than `--size`.
//!
//! Without `--cert` it makes a self-signed certificate. Prints `listening
//! ADDR` once ready, then one line per thing the client does.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context as _};
use lynxrdp_rdp_testserver::{parse_size, self_signed, Options, Server};

fn main() -> anyhow::Result<()> {
    let mut options = Options {
        bind: "127.0.0.1:3390".parse()?,
        ..Options::default()
    };
    let mut cert = None;
    let mut key = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--bind" => options.bind = value()?.parse()?,
            "--cert" => cert = Some(PathBuf::from(value()?)),
            "--key" => key = Some(PathBuf::from(value()?)),
            "--sec" => {
                options.nla = match value()?.as_str() {
                    "tls" => false,
                    "hybrid" => true,
                    other => bail!("unknown security {other}"),
                }
            }
            "--user" => options.user = value()?,
            "--pass" => options.password = value()?,
            "--size" => (options.width, options.height) = parse_size(&value()?)?,
            "--fps" => options.fps = value()?.parse()?,
            "--client-size" => options.client_size = true,
            "--no-gfx" => options.gfx = false,
            "--no-sound" => options.sound = false,
            other => bail!("unknown argument {other}"),
        }
    }
    let scratch;
    let (cert, key) = match (cert, key) {
        (Some(cert), Some(key)) => (cert, key),
        (None, None) => {
            scratch =
                std::env::temp_dir().join(format!("lynxrdp-rdp-testserver-{}", std::process::id()));
            std::fs::create_dir_all(&scratch)?;
            self_signed(&scratch, "server")?
        }
        _ => bail!("give both --cert and --key, or neither"),
    };
    let server = Server::start(options, &cert, &key)?;
    println!("listening {}", server.addr());
    loop {
        if let Some(event) = server.wait_for(Duration::from_secs(3600), |_| true) {
            println!("{event:?}");
        }
    }
}

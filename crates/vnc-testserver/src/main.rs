//! `lynxrdp-vnc-testserver`: the VNC test server, from the command line.
//!
//! ```text
//! lynxrdp-vnc-testserver [--bind 127.0.0.1:5990] [--auth none|password|apple]
//!     [--user user] [--pass pass] [--size 1024x768] [--fps 30] [--resizable]
//!     [--encoding raw|zrle|tight] [--no-cursor]
//! ```
//!
//! Prints `listening ADDR` once ready, then one line per thing a client
//! does.

use std::time::Duration;

use anyhow::{bail, Context as _};
use lynxrdp_vnc_testserver::{parse_size, Auth, Encoding, Options, Server};

fn main() -> anyhow::Result<()> {
    let mut options = Options {
        bind: "127.0.0.1:5990".parse()?,
        ..Options::default()
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--bind" => options.bind = value()?.parse()?,
            "--auth" => {
                options.auth = match value()?.as_str() {
                    "none" => Auth::None,
                    "password" => Auth::Password,
                    "apple" => Auth::Apple,
                    other => bail!("unknown sign-in {other}"),
                }
            }
            "--user" => options.user = value()?,
            "--pass" => options.password = value()?,
            "--size" => (options.width, options.height) = parse_size(&value()?)?,
            "--fps" => options.fps = value()?.parse()?,
            "--resizable" => options.resizable = true,
            "--no-cursor" => options.cursor = false,
            "--encoding" => {
                options.encoding = Some(match value()?.as_str() {
                    "raw" => Encoding::Raw,
                    "zrle" => Encoding::Zrle,
                    "tight" => Encoding::Tight,
                    other => bail!("unknown encoding {other}"),
                })
            }
            other => bail!("unknown option {other}"),
        }
    }
    let server = Server::start(options)?;
    println!("listening {}", server.addr());
    // Each event after the seconds since the server started, so a test can
    // tell a double-click from two clicks, and a click just before a drag.
    let started = std::time::Instant::now();
    loop {
        if let Some(seen) = server.wait_for(Duration::from_secs(3600), |_| true) {
            println!("{:.3} {seen:?}", started.elapsed().as_secs_f64());
        }
    }
}

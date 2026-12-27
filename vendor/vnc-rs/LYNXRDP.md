# vnc-rs, in LynxRDP

This is [vnc-rs](https://github.com/HsuJv/vnc-rs) 0.6.1 as published on
crates.io, by Jovi Hsu and contributors, used here under its MIT licence
(`LICENSE-MIT`; `LICENSE-APACHE` is the other choice it gives). The workspace's
`[patch.crates-io]` puts it in place of the published crate.

**Do not update it from upstream.** On 24 December 2026, after 0.6.1, the
project moved to the MIT + No Capture License (MITNC-1.1), which is
source-available rather than open source and excludes some users and uses.
LynxRDP is MIT. Versions already published keep their licences, so 0.6.1 is
the last one that can be used here; nothing written upstream since can be
copied in either, unless its author licenses it to LynxRDP.

Changed from 0.6.1, each marked `LynxRDP:` in the source:

* `src/limits.rs`: desktops of up to 67,108,864 pixels and 16384 a side,
  rather than 8,294,400 (one 4K screen) and 8192. A 5K display, or a few
  monitors side by side, was refused.
* `src/client/connection.rs`: a desktop refused for its size says so, with
  the size, rather than "Image data cannot be decoded correctly".
* `Cargo.toml`: without the development dependencies, which only its
  examples need.

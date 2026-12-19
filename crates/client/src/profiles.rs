//! Saved connections for the launcher.
//!
//! A small TOML file in the platform's usual configuration directory holding
//! everything needed to start a session, so a host is typed once and clicked
//! thereafter.
//!
//! Deliberately free of any UI, and free of any process spawning, so the
//! rules about what a profile means and what arguments it produces can be
//! tested without a window or a network.
//!
//! No credentials are stored here. SSH already owns authentication -- keys,
//! agents, `~/.ssh/config`, hardware tokens, prompts -- and duplicating any
//! of that into a config file of ours would be a step backwards. A profile
//! names an identity *file* at most, which is a path, not a secret.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// File name inside the configuration directory.
pub const FILE_NAME: &str = "connections.toml";

/// Most profiles we will keep. Guards against a corrupt or hostile file
/// making the launcher unusable.
pub const MAX_PROFILES: usize = 500;

/// Longest name, host or user we accept.
pub const MAX_FIELD: usize = 255;

/// Largest client-side magnification a profile may ask for.
///
/// The magnification is nearest-neighbour at a whole factor, which is the
/// only kind that leaves the server's pixels untouched -- the point of it is
/// that a 2x display stops showing a half-size window, not that the picture
/// can be stretched. Four covers every display that exists; past that the
/// framebuffer a session has to hold grows faster than the window it fills.
pub const MAX_SCALE: u8 = 4;

/// Smallest screen side a profile may ask for, in pixels.
///
/// One constant for the launcher's editor and the command line's own
/// parser, because the launcher re-invokes this binary with `--size`: a
/// floor that lived in only one of the two would let a 32x32 profile save
/// cleanly and then fail with a usage error in a child that has no console
/// to print it on.
pub const MIN_SCREEN_SIDE: u16 = 64;

/// How many rejected copies of the connections file we will keep before
/// refusing to make another. A hundred `.bad` files means something is wrong
/// that moving a hundred and first aside will not fix.
pub const MAX_ASIDE: u32 = 100;

/// Whether a flag is off, for `skip_serializing_if`.
///
/// Defaults are left out of the file rather than written as `= false` and
/// `= []`. The file is meant to be readable and hand-editable, and a wall of
/// unset fields buries the two or three lines that actually say anything.
fn is_false(value: &bool) -> bool {
    !*value
}

/// What an absent opt-out switch means, for `serde(default)`.
fn default_true() -> bool {
    true
}

/// One saved connection.
/// What a saved connection speaks.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    /// A LynxRDP session on a Linux server, over SSH.
    #[default]
    Lynx,
    /// A Windows computer's own Remote Desktop.
    Rdp,
    /// A VNC server: a Mac's Screen Sharing, or any other.
    Vnc,
    /// A terminal over SSH: a shell, or an rterm session.
    Terminal,
}

impl Protocol {
    fn is_lynx(&self) -> bool {
        *self == Self::Lynx
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    /// What the user sees in the list. Unique within the store.
    pub name: String,
    /// Host name or address, or a `~/.ssh/config` alias.
    pub host: String,
    /// SSH user. Empty means whatever SSH would pick.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// SSH port. `None` means the default, or whatever the config says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    /// Identity file passed as `ssh -i`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<PathBuf>,
    /// Extra `-o key=value` options.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ssh_options: Vec<String>,
    /// LynxRDP port on the server's loopback interface.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_port: Option<u16>,
    /// Initial screen size. `None` uses the server's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<(u16, u16)>,
    /// Client-side magnification, 1 to [`MAX_SCALE`].
    ///
    /// `None` follows the display, which is the answer a user would give if
    /// asked: a 2x screen wants 2. A number pins it, for the two cases
    /// following the display gets wrong -- a large 1x screen where the remote
    /// desktop is simply too small to read, and a 2x laptop driving a 1x
    /// projector. Not a secret, and not a path: a magnification factor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<u8>,
    /// Start the session fullscreen.
    #[serde(skip_serializing_if = "is_false")]
    pub fullscreen: bool,
    /// Let the remote screen follow the window size.
    ///
    /// On when the key is absent, as is `clipboard`. The launcher writes
    /// both keys every time, but the file is documented as hand-editable,
    /// and an entry someone adds with only a name and a host should get the
    /// session a new connection in the editor gets -- not one with both
    /// conveniences silently off, which is what the struct's own `Default`
    /// would give it.
    #[serde(default = "default_true")]
    pub dynamic_resize: bool,
    /// Synchronise the clipboard.
    #[serde(default = "default_true")]
    pub clipboard: bool,
    /// What the connection speaks: LynxRDP over SSH unless the file says
    /// `rdp`, so every file written before Remote Desktop reads as it did.
    #[serde(skip_serializing_if = "Protocol::is_lynx")]
    pub protocol: Protocol,
    /// Remote Desktop's port on the Windows computer. `None` is 3389.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rdp_port: Option<u16>,
    /// Keep the Windows password in the system keychain. Off unless the
    /// user turns it on; the one stored secret LynxRDP has, and never in
    /// this file.
    #[serde(skip_serializing_if = "is_false")]
    pub remember_password: bool,
    /// Play the Windows computer's sound here.
    #[serde(default = "default_true")]
    pub sound: bool,
    /// The VNC server's port. `None` is 5900.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vnc_port: Option<u16>,
    /// Reach the VNC server through SSH to the host -- the SSH user, port,
    /// identity and options above -- at the host's own `127.0.0.1`, rather
    /// than over a connection of its own, which VNC does not encrypt.
    #[serde(skip_serializing_if = "is_false")]
    pub through_ssh: bool,
    /// A terminal connection lists the host's rterm sessions and attaches
    /// to one, rather than opening a plain shell.
    #[serde(skip_serializing_if = "is_false")]
    pub rterm: bool,
    /// A terminal's text size, in points. `None` is 13.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_size: Option<u8>,
}

impl Profile {
    /// A new profile with the defaults the GUI should start from.
    ///
    /// `Default` cannot be used for this: `dynamic_resize` and `clipboard`
    /// are on unless turned off, and `bool::default()` is false.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            dynamic_resize: true,
            clipboard: true,
            sound: true,
            ..Default::default()
        }
    }

    pub fn is_rdp(&self) -> bool {
        self.protocol == Protocol::Rdp
    }

    pub fn is_vnc(&self) -> bool {
        self.protocol == Protocol::Vnc
    }

    pub fn is_terminal(&self) -> bool {
        self.protocol == Protocol::Terminal
    }

    /// The VNC server, as its password is remembered: `vnc://host:port`,
    /// the host as the connection names it, however it is reached.
    pub fn vnc_endpoint(&self) -> String {
        crate::connect::vnc_key(
            &self.host,
            self.vnc_port.unwrap_or(lynxrdp_vnc::DEFAULT_PORT),
        )
    }

    /// Where a remembered password is kept: the computer, by its kind.
    pub fn password_endpoint(&self) -> String {
        if self.is_vnc() {
            self.vnc_endpoint()
        } else {
            self.rdp_endpoint()
        }
    }

    /// `host:port` of a Remote Desktop connection, as its certificate is
    /// pinned and its password remembered.
    pub fn rdp_endpoint(&self) -> String {
        lynxrdp_rdp::endpoint(
            self.host.trim(),
            self.rdp_port.unwrap_or(lynxrdp_rdp::DEFAULT_PORT),
        )
    }

    /// `user@host`, or just the host when no user is set.
    pub fn destination(&self) -> String {
        if self.user.is_empty() {
            self.host.clone()
        } else {
            format!("{}@{}", self.user, self.host)
        }
    }

    /// What is wrong with this profile, if anything.
    ///
    /// Returned as a message for the editor to show rather than an error to
    /// propagate, because the caller is a form the user is still filling in.
    pub fn problem(&self) -> Option<String> {
        if self.name.trim().is_empty() {
            return Some("A name is required.".into());
        }
        if self.name.len() > MAX_FIELD {
            return Some(format!("The name must be under {MAX_FIELD} characters."));
        }
        if self.host.trim().is_empty() {
            return Some("A host is required.".into());
        }
        if self.host.len() > MAX_FIELD || self.user.len() > MAX_FIELD {
            return Some(format!(
                "The host and user must each be under {MAX_FIELD} characters."
            ));
        }
        // A host with whitespace would be split when it reaches ssh, and a
        // leading dash would be read as an option.
        if self.host.split_whitespace().count() != 1 {
            return Some("The host must not contain spaces.".into());
        }
        if self.host.starts_with('-') || self.user.starts_with('-') {
            return Some("The host and user must not start with '-'.".into());
        }
        if self.vnc_port == Some(0) {
            return Some("Ports must be between 1 and 65535.".into());
        }
        if self.is_rdp() || (self.is_vnc() && !self.through_ssh) {
            // A Windows account can be an e-mail address, DOMAIN\user, or
            // have spaces in it, and so can a Mac's full name; it goes as
            // an argument of its own.
            if self.rdp_port == Some(0) || self.vnc_port == Some(0) {
                return Some("Ports must be between 1 and 65535.".into());
            }
            if let Some((w, h)) = self.size {
                if w < MIN_SCREEN_SIDE || h < MIN_SCREEN_SIDE {
                    return Some(format!(
                        "The screen size must be at least {MIN_SCREEN_SIDE}x{MIN_SCREEN_SIDE}."
                    ));
                }
            }
            return None;
        }
        if self.user.contains('@') || self.user.split_whitespace().count() > 1 {
            return Some("The user must not contain '@' or spaces.".into());
        }
        // For the same reason as the host: each of these is the argument
        // after `--identity` or `--ssh-option` on the child's command line,
        // and clap refuses a value that starts with a dash. `-o Key=value`
        // is the shape the README's command-line example invites, so it is
        // named rather than left as a usage error nobody can see.
        if self
            .identity
            .as_ref()
            .is_some_and(|p| p.to_string_lossy().starts_with('-'))
        {
            return Some("The identity file must not start with '-'.".into());
        }
        if self.ssh_port == Some(0) || self.remote_port == Some(0) {
            return Some("Ports must be between 1 and 65535.".into());
        }
        if let Some((w, h)) = self.size {
            if w < MIN_SCREEN_SIDE || h < MIN_SCREEN_SIDE {
                return Some(format!(
                    "The screen size must be at least {MIN_SCREEN_SIDE}x{MIN_SCREEN_SIDE}."
                ));
            }
        }
        if let Some(scale) = self.scale {
            if !(1..=MAX_SCALE).contains(&scale) {
                return Some(format!("The scale must be between 1 and {MAX_SCALE}."));
            }
        }
        for option in &self.ssh_options {
            if option.trim().is_empty() {
                return Some("An SSH option is blank.".into());
            }
            if option.starts_with('-') {
                return Some(format!(
                    "SSH option {option:?} should be written without the -o, like ProxyJump=bastion."
                ));
            }
            if !option.contains('=') {
                return Some(format!("SSH option {option:?} should look like Key=value."));
            }
            // What the built-in SSH client would refuse at connect time is
            // refused here instead, where it can be fixed.
            if let Err(e) = lynxrdp_ssh::Options::check(option) {
                return Some(format!("{e}"));
            }
        }
        None
    }

    /// The command line that starts this session.
    ///
    /// Returned as separate arguments, never a shell string: the launcher
    /// spawns the binary directly, so a host or option containing a space or
    /// a quote cannot turn into extra arguments.
    pub fn args(&self) -> Vec<String> {
        if self.is_rdp() {
            return self.rdp_args();
        }
        if self.is_vnc() {
            return self.vnc_args();
        }
        let mut args = vec![self.destination()];
        if self.is_terminal() {
            args.insert(0, "--terminal".into());
            if self.rterm {
                args.push("--rterm".into());
            }
            if let Some(points) = self.font_size {
                args.push("--font-size".into());
                args.push(points.to_string());
            }
        }
        if let Some(port) = self.ssh_port {
            args.push("--port".into());
            args.push(port.to_string());
        }
        if let Some(identity) = &self.identity {
            args.push("--identity".into());
            args.push(identity.display().to_string());
        }
        for option in &self.ssh_options {
            args.push("--ssh-option".into());
            args.push(option.clone());
        }
        if let Some(port) = self.remote_port.filter(|_| !self.is_terminal()) {
            args.push("--remote-port".into());
            args.push(port.to_string());
        }
        // A terminal is as big as its window, in characters at the size the
        // text is: there is no screen size to ask for or to magnify.
        let desktop = !self.is_terminal();
        if let Some((w, h)) = self.size.filter(|_| desktop) {
            args.push("--size".into());
            args.push(format!("{w}x{h}"));
        }
        if let Some(scale) = self.scale.filter(|_| desktop) {
            args.push("--scale".into());
            args.push(scale.to_string());
        }
        if self.fullscreen {
            args.push("--fullscreen".into());
        }
        if !self.dynamic_resize && desktop {
            args.push("--no-dynamic-resize".into());
        }
        if !self.clipboard {
            args.push("--no-clipboard".into());
        }
        args
    }
}

impl Profile {
    /// The command line that starts a VNC session: `--vnc` and `host::port`,
    /// with the account as an argument of its own, and through SSH the SSH
    /// settings too.
    fn vnc_args(&self) -> Vec<String> {
        let port = self.vnc_port.unwrap_or(lynxrdp_vnc::DEFAULT_PORT);
        let mut args = vec![
            "--vnc".to_string(),
            format!("{}::{port}", bracketed(self.host.trim())),
        ];
        if !self.user.trim().is_empty() {
            args.push("--user".into());
            args.push(self.user.trim().to_string());
        }
        if self.through_ssh {
            args.push("--through-ssh".into());
            if let Some(port) = self.ssh_port {
                args.push("--port".into());
                args.push(port.to_string());
            }
            if let Some(identity) = &self.identity {
                args.push("--identity".into());
                args.push(identity.display().to_string());
            }
            for option in &self.ssh_options {
                args.push("--ssh-option".into());
                args.push(option.clone());
            }
        }
        if let Some((w, h)) = self.size {
            args.push("--size".into());
            args.push(format!("{w}x{h}"));
        }
        if let Some(scale) = self.scale {
            args.push("--scale".into());
            args.push(scale.to_string());
        }
        if self.fullscreen {
            args.push("--fullscreen".into());
        }
        if !self.dynamic_resize {
            args.push("--no-dynamic-resize".into());
        }
        if !self.clipboard {
            args.push("--no-clipboard".into());
        }
        if self.remember_password {
            args.push("--remember-password".into());
        }
        args
    }

    /// The command line that starts a Remote Desktop session: `--rdp` and
    /// the computer, with the account as an argument of its own, since it
    /// may have an `@` or a space in it.
    fn rdp_args(&self) -> Vec<String> {
        let mut args = vec!["--rdp".to_string(), self.rdp_endpoint()];
        if !self.user.trim().is_empty() {
            args.push("--user".into());
            args.push(self.user.trim().to_string());
        }
        if let Some((w, h)) = self.size {
            args.push("--size".into());
            args.push(format!("{w}x{h}"));
        }
        if self.fullscreen {
            args.push("--fullscreen".into());
        }
        if !self.dynamic_resize {
            args.push("--no-dynamic-resize".into());
        }
        if !self.clipboard {
            args.push("--no-clipboard".into());
        }
        if !self.sound {
            args.push("--no-sound".into());
        }
        if self.remember_password {
            args.push("--remember-password".into());
        }
        args
    }
}

/// An IPv6 address in brackets, so a port after it reads as one.
fn bracketed(host: &str) -> String {
    if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

/// The saved connections, in the order they are shown.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Profiles {
    #[serde(rename = "connection")]
    pub items: Vec<Profile>,
}

impl Profiles {
    /// Where the connections file lives on this platform.
    ///
    /// Honours the usual environment overrides so a test, or a user with an
    /// unusual setup, can point it elsewhere.
    pub fn default_path() -> Result<PathBuf> {
        let dir = config_dir().context("could not determine a configuration directory")?;
        Ok(dir.join(FILE_NAME))
    }

    /// Read the file. A missing file is an empty list, not an error: that is
    /// simply the state before the first connection is saved.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_toml(&text)
                .with_context(|| format!("reading connections from {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Parse, rejecting a file that would make the launcher unusable.
    ///
    /// Two entries with one name are told apart here rather than refused.
    /// The name is the key everywhere else -- [`Self::upsert`],
    /// [`Self::remove`], the editor's clash check -- so a duplicate that got
    /// through would make Delete on the second entry remove the first, and
    /// an edit of the second overwrite it, both saved to disk before anyone
    /// could notice. A copied-and-pasted entry whose name was not changed is
    /// the ordinary way a hand-edited file comes to have one, and renaming
    /// it is what the user would have done next; import does the same to an
    /// incoming clash.
    pub fn from_toml(text: &str) -> Result<Self> {
        let parsed: Self = toml::from_str(text).context("parsing connections")?;
        if parsed.items.len() > MAX_PROFILES {
            bail!(
                "{} saved connections is more than the {MAX_PROFILES} supported",
                parsed.items.len()
            );
        }
        let mut unique = Self::default();
        for mut profile in parsed.items {
            if unique.position(&profile.name).is_some() {
                profile.name = unique.unique_name(&profile.name);
            }
            unique.items.push(profile);
        }
        Ok(unique)
    }

    /// Serialise.
    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).unwrap_or_default()
    }

    /// Write the file, creating the directory if needed.
    ///
    /// Written to a temporary file and renamed, so an interrupted save
    /// cannot leave a half-written file where the connections used to be.
    /// Two details make that actually true rather than merely intended:
    /// the temporary name is unique to this process, and its contents are
    /// on disk before the rename. `temp_path` and `write_durably` say what
    /// goes wrong without each.
    pub fn save(&self, path: &Path) -> Result<()> {
        // The reader refuses a file with more entries than this, so writing
        // one would turn the next start into the read-only state, with no
        // way back but moving the file aside. Everything that adds an entry
        // checks before it does; this is the backstop behind them.
        if self.items.len() > MAX_PROFILES {
            bail!(
                "{} connections is more than the {MAX_PROFILES} supported",
                self.items.len()
            );
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let temporary = temp_path(path);
        if let Err(e) = write_durably(&temporary, self.to_toml().as_bytes()) {
            // Both error paths take the temporary with them. Correctness
            // does not depend on it -- the next save truncates whatever is
            // there -- but this is the user's configuration directory, and a
            // stray connections.toml.4711.new sitting next to the real file
            // is exactly the sort of thing that gets opened and edited by
            // mistake.
            let _ = std::fs::remove_file(&temporary);
            return Err(e).with_context(|| format!("writing {}", temporary.display()));
        }
        if let Err(e) = std::fs::rename(&temporary, path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(e).with_context(|| format!("replacing {}", path.display()));
        }
        Ok(())
    }

    /// Position of a profile by name.
    pub fn position(&self, name: &str) -> Option<usize> {
        self.items.iter().position(|p| p.name == name)
    }

    /// Add a profile, or replace the one that has the same name.
    ///
    /// Returns whether it replaced an existing entry, which the caller uses
    /// to decide whether the list selection should move.
    pub fn upsert(&mut self, profile: Profile) -> bool {
        match self.position(&profile.name) {
            Some(index) => {
                self.items[index] = profile;
                true
            }
            None => {
                self.items.push(profile);
                false
            }
        }
    }

    /// Whether `name` belongs to some profile other than `excluding`.
    ///
    /// The name is the key: [`Self::upsert`] replaces the entry that has it.
    /// So an editor that saved onto a name already in use would not report a
    /// clash, it would quietly fold two connections into one and lose the
    /// host of whichever was there first. `excluding` is the name the editor
    /// started from, since saving a profile back under its own name is not a
    /// clash. Compared exactly, matching [`Self::position`]: a check that
    /// disagreed with the lookup would refuse saves that upsert would have
    /// treated as new.
    pub fn name_taken(&self, name: &str, excluding: Option<&str>) -> bool {
        self.items
            .iter()
            .any(|p| p.name == name && Some(p.name.as_str()) != excluding)
    }

    /// Remove by name, returning whether anything went.
    pub fn remove(&mut self, name: &str) -> bool {
        match self.position(name) {
            Some(index) => {
                self.items.remove(index);
                true
            }
            None => false,
        }
    }

    /// A name not already taken, derived from `base`.
    ///
    /// Used when adding a connection so two entries never collide, since the
    /// name is the key.
    pub fn unique_name(&self, base: &str) -> String {
        let base = if base.trim().is_empty() {
            "New connection"
        } else {
            base.trim()
        };
        if self.position(base).is_none() {
            return base.to_string();
        }
        for n in 2..=MAX_PROFILES + 1 {
            let candidate = format!("{base} {n}");
            if self.position(&candidate).is_none() {
                return candidate;
            }
        }
        // Only reachable with MAX_PROFILES entries already sharing the base.
        format!("{base} {}", self.items.len() + 1)
    }
}

/// Where [`Profiles::save`] stages the new file before renaming it into place.
///
/// The name carries this process's id, and that is the whole point. A fixed
/// `connections.toml.new` is shared by every launcher a user has open: two
/// of them saving at once write the same staging file, so one window's list
/// lands on top of the other's half-written bytes and the rename publishes
/// the mixture. A pid is enough to separate them -- a single process only
/// ever saves from its own UI thread -- and it keeps the leftover, if a save
/// dies outright, identifiable rather than anonymous.
///
/// Shared with the settings file, which stages its writes the same way.
pub(crate) fn temp_path(path: &Path) -> PathBuf {
    with_suffix(path, &format!(".{}.new", std::process::id()))
}

/// Write `bytes` to `path` and do not return until they are on the disk.
///
/// `fs::write` alone leaves the contents in the page cache. The rename that
/// follows is atomic with respect to *other processes*, but not with respect
/// to power loss: the directory entry can reach the disk before the data it
/// points at, so a crash in the wrong second leaves `connections.toml`
/// present, renamed, and empty -- every saved connection gone, with no
/// broken file to hint that anything was lost.
pub(crate) fn write_durably(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// `path` with `suffix` appended to the file name.
///
/// Built from the `OsString` rather than through `Display`, because a path
/// under a directory whose name is not valid UTF-8 would otherwise come back
/// with replacement characters in it and name a different file.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Reserve a name to move an unreadable connections file to.
///
/// `<path>.bad`, then `<path>.bad.2` and upwards. Numbered rather than
/// overwriting, because the file being moved aside is by definition the only
/// copy of connections we could not read, and a second bad save that
/// clobbered the first would destroy the thing the move exists to preserve.
///
/// The chosen name is created empty here rather than merely tested for
/// absence: two launcher windows can hit this at the same moment, and an
/// `exists()` check would let both pick the same name and one overwrite the
/// other. The empty file is replaced by the rename in [`move_aside`].
fn reserve_aside(path: &Path) -> Result<PathBuf> {
    for n in 1..=MAX_ASIDE {
        let candidate = match n {
            1 => with_suffix(path, ".bad"),
            n => with_suffix(path, &format!(".bad.{n}")),
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating {}", candidate.display())),
        }
    }
    bail!(
        "{} and {} numbered copies of it already exist",
        with_suffix(path, ".bad").display(),
        MAX_ASIDE - 1
    )
}

/// Move a connections file that could not be read out of the way, returning
/// where it went.
///
/// The escape hatch from an unparseable file: the launcher will not write
/// over one, so without this a single stray character in the file leaves the
/// user with a launcher that can never save again and no way out but a
/// terminal.
pub fn move_aside(path: &Path) -> Result<PathBuf> {
    let destination = reserve_aside(path)?;
    // Replaces the empty file reserved above; `fs::rename` overwrites on
    // both Unix and Windows.
    if let Err(e) = std::fs::rename(path, &destination) {
        let _ = std::fs::remove_file(&destination);
        return Err(e)
            .with_context(|| format!("moving {} to {}", path.display(), destination.display()));
    }
    Ok(destination)
}

/// Configuration directory for this application on this platform.
fn config_dir() -> Option<PathBuf> {
    // An explicit override wins everywhere, which is what the tests use and
    // what a portable install would want.
    if let Some(dir) = std::env::var_os("LYNXRDP_CONFIG_DIR") {
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("LynxRDP"),
        )
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("APPDATA")?;
        Some(PathBuf::from(base).join("LynxRDP"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // XDG: $XDG_CONFIG_HOME, else ~/.config.
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return Some(PathBuf::from(xdg).join("lynxrdp"));
            }
        }
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join(".config").join("lynxrdp"))
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Profile {
        let mut p = Profile::new("workstation");
        p.host = "10.0.0.5".into();
        p.user = "alice".into();
        p
    }

    // ---- Profile ------------------------------------------------------

    #[test]
    fn a_vnc_connection_starts_with_vnc_and_its_settings() {
        let mut p = Profile::new("mac");
        p.protocol = Protocol::Vnc;
        p.host = "mac.local".into();
        p.user = "Robert Hilton".into();
        p.remember_password = true;
        assert_eq!(p.problem(), None, "a Mac's full name has a space");
        assert_eq!(
            p.args(),
            [
                "--vnc",
                "mac.local::5900",
                "--user",
                "Robert Hilton",
                "--remember-password"
            ]
        );
        assert_eq!(p.vnc_endpoint(), "vnc://mac.local:5900");

        p.user = "rob".into();
        p.vnc_port = Some(5901);
        p.through_ssh = true;
        p.ssh_port = Some(2222);
        p.ssh_options = vec!["ProxyJump=bastion".into()];
        p.remember_password = false;
        assert_eq!(
            p.args(),
            [
                "--vnc",
                "mac.local::5901",
                "--user",
                "rob",
                "--through-ssh",
                "--port",
                "2222",
                "--ssh-option",
                "ProxyJump=bastion"
            ]
        );
        p.host = "fe80::1".into();
        assert_eq!(p.args()[1], "[fe80::1]::5901");

        p.vnc_port = Some(0);
        assert!(p.problem().is_some());
    }

    #[test]
    fn a_terminal_connection_starts_with_terminal_and_its_settings() {
        let mut p = Profile::new("box");
        p.protocol = Protocol::Terminal;
        p.host = "box.local".into();
        p.user = "rob".into();
        p.ssh_port = Some(2222);
        p.rterm = true;
        p.font_size = Some(15);
        assert_eq!(p.problem(), None);
        assert_eq!(
            p.args(),
            [
                "--terminal",
                "rob@box.local",
                "--rterm",
                "--font-size",
                "15",
                "--port",
                "2222"
            ]
        );
        let store = Profiles {
            items: vec![p.clone()],
        };
        let text = store.to_toml();
        assert!(text.contains("protocol = \"terminal\""), "{text}");
        assert_eq!(Profiles::from_toml(&text).unwrap().items, [p]);
    }

    #[test]
    fn a_vnc_connection_is_kept_and_read_back() {
        let mut p = Profile::new("pi");
        p.protocol = Protocol::Vnc;
        p.host = "pi.local".into();
        p.through_ssh = true;
        p.vnc_port = Some(5901);
        let store = Profiles {
            items: vec![p.clone()],
        };
        let text = store.to_toml();
        assert!(text.contains("protocol = \"vnc\""), "{text}");
        assert_eq!(Profiles::from_toml(&text).unwrap().items, [p]);
    }

    #[test]
    fn a_new_profile_has_the_conveniences_switched_on() {
        // Default would give false for both, which is the wrong starting
        // point for a form: these are opt-out features.
        let p = Profile::new("x");
        assert!(p.dynamic_resize);
        assert!(p.clipboard);
    }

    #[test]
    fn destination_joins_user_and_host() {
        assert_eq!(sample().destination(), "alice@10.0.0.5");
        let mut p = sample();
        p.user.clear();
        assert_eq!(p.destination(), "10.0.0.5");
    }

    #[test]
    fn a_plain_profile_produces_just_a_destination() {
        // Everything else is a default, so nothing else should be passed.
        assert_eq!(sample().args(), vec!["alice@10.0.0.5"]);
    }

    #[test]
    fn every_setting_reaches_the_command_line() {
        let mut p = sample();
        p.ssh_port = Some(2222);
        p.identity = Some(PathBuf::from("/k/id"));
        p.ssh_options = vec![
            "ProxyJump=bastion".into(),
            "StrictHostKeyChecking=yes".into(),
        ];
        p.remote_port = Some(3391);
        p.size = Some((1920, 1080));
        p.scale = Some(2);
        p.fullscreen = true;
        p.dynamic_resize = false;
        p.clipboard = false;
        let args = p.args();
        assert_eq!(args[0], "alice@10.0.0.5");
        assert!(args.windows(2).any(|w| w == ["--port", "2222"]));
        assert!(args.windows(2).any(|w| w == ["--identity", "/k/id"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--ssh-option", "ProxyJump=bastion"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--ssh-option", "StrictHostKeyChecking=yes"]));
        assert!(args.windows(2).any(|w| w == ["--remote-port", "3391"]));
        assert!(args.windows(2).any(|w| w == ["--size", "1920x1080"]));
        assert!(args.windows(2).any(|w| w == ["--scale", "2"]));
        assert!(args.iter().any(|a| a == "--fullscreen"));
        assert!(args.iter().any(|a| a == "--no-dynamic-resize"));
        assert!(args.iter().any(|a| a == "--no-clipboard"));
    }

    #[test]
    fn the_opt_out_flags_are_absent_when_the_feature_is_on() {
        let p = sample();
        let args = p.args();
        assert!(!args.iter().any(|a| a == "--no-dynamic-resize"));
        assert!(!args.iter().any(|a| a == "--no-clipboard"));
        assert!(!args.iter().any(|a| a == "--fullscreen"));
    }

    #[test]
    fn arguments_are_separate_so_odd_values_cannot_split() {
        // Passed to the process directly, never through a shell, so a value
        // with a space stays one argument.
        let mut p = sample();
        p.identity = Some(PathBuf::from("/home/a b/id key"));
        let args = p.args();
        let index = args.iter().position(|a| a == "--identity").unwrap();
        assert_eq!(args[index + 1], "/home/a b/id key");
    }

    #[test]
    fn a_good_profile_has_no_problem() {
        assert_eq!(sample().problem(), None);
    }

    #[test]
    fn a_name_and_host_are_required() {
        let mut p = sample();
        p.name = "  ".into();
        assert!(p.problem().unwrap().contains("name"));

        let mut p = sample();
        p.host = "".into();
        assert!(p.problem().unwrap().contains("host"));
    }

    #[test]
    fn a_host_that_would_confuse_ssh_is_refused() {
        // These would become extra arguments or be split when they reach ssh.
        for host in ["two words", "-oProxyCommand=evil", "a\tb"] {
            let mut p = sample();
            p.host = host.into();
            assert!(p.problem().is_some(), "{host:?} should be refused");
        }
        let mut p = sample();
        p.user = "-oX=1".into();
        assert!(p.problem().is_some());
        let mut p = sample();
        p.user = "bob@elsewhere".into();
        assert!(p.problem().is_some());
    }

    #[test]
    fn zero_ports_and_undersized_screens_are_refused() {
        let mut p = sample();
        p.ssh_port = Some(0);
        assert!(p.problem().is_some());
        let mut p = sample();
        p.remote_port = Some(0);
        assert!(p.problem().is_some());
        let mut p = sample();
        p.size = Some((0, 1080));
        assert!(p.problem().is_some());
        // The command line's floor, not merely "positive": a size the editor
        // accepts is a size the session it starts must accept too.
        p.size = Some((MIN_SCREEN_SIDE - 1, 1080));
        assert!(p.problem().unwrap().contains("at least"));
        p.size = Some((MIN_SCREEN_SIDE, MIN_SCREEN_SIDE));
        assert_eq!(p.problem(), None);
    }

    #[test]
    fn an_identity_or_option_that_reads_as_a_flag_is_refused() {
        // Each is the argument after `--identity` or `--ssh-option` when the
        // launcher re-invokes the binary, and clap refuses a value that
        // starts with a dash -- in a child with no console to say so on.
        let mut p = sample();
        p.identity = Some(PathBuf::from("-k"));
        assert!(p.problem().unwrap().contains("identity"));
        let mut p = sample();
        p.ssh_options = vec!["-o ProxyJump=bastion".into()];
        let problem = p.problem().unwrap();
        // Named, because it is the shape the command line's own `-o` invites.
        assert!(problem.contains("-o"), "{problem}");
        assert!(problem.contains("ProxyJump=bastion"), "{problem}");
    }

    #[test]
    fn an_entry_that_omits_the_switches_gets_the_editor_defaults() {
        // The file is hand-editable, and an entry typed with only a name and
        // a host must not come up with the clipboard and resizing off.
        let text = "[[connection]]\nname = \"terse\"\nhost = \"h\"\n";
        let store = Profiles::from_toml(text).unwrap();
        assert!(store.items[0].dynamic_resize);
        assert!(store.items[0].clipboard);
        // Saying so explicitly still works both ways.
        let text = "[[connection]]\nname = \"off\"\nhost = \"h\"\nclipboard = false\n";
        let store = Profiles::from_toml(text).unwrap();
        assert!(!store.items[0].clipboard);
        assert!(store.items[0].dynamic_resize);
    }

    #[test]
    fn a_file_from_before_remote_desktop_reads_as_it_did() {
        let text = "[[connection]]\nname = \"old\"\nhost = \"h\"\nuser = \"me\"\n";
        let store = Profiles::from_toml(text).unwrap();
        assert_eq!(store.items[0].protocol, Protocol::Lynx);
        assert!(!store.items[0].is_rdp());
        // And writing it back adds nothing a file before it would not have had.
        let written = store.to_toml();
        assert!(!written.contains("protocol"), "{written}");
        assert!(!written.contains("remember_password"), "{written}");
    }

    #[test]
    fn a_remote_desktop_connection_round_trips_and_starts_with_its_own_arguments() {
        let mut p = Profile::new("pc");
        p.protocol = Protocol::Rdp;
        p.host = "pc.local".into();
        p.user = "me@outlook.com".into();
        p.rdp_port = Some(3390);
        p.remember_password = true;
        p.sound = false;
        assert_eq!(p.problem(), None, "an e-mail account is a Windows account");
        let mut store = Profiles::default();
        store.upsert(p.clone());
        let back = Profiles::from_toml(&store.to_toml()).unwrap();
        assert_eq!(back.items[0], p);
        assert_eq!(
            p.args(),
            [
                "--rdp",
                "pc.local:3390",
                "--user",
                "me@outlook.com",
                "--no-sound",
                "--remember-password"
            ]
        );
        assert_eq!(p.rdp_endpoint(), "pc.local:3390");
        // The forms Windows takes an account in.
        for user in ["CORP\\rob", "Rob Smith", "rob@CORP"] {
            p.user = user.into();
            assert_eq!(p.problem(), None, "{user}");
        }
        p.rdp_port = Some(0);
        assert!(p.problem().is_some());
    }

    #[test]
    fn duplicate_names_in_a_file_are_told_apart_rather_than_merged() {
        // The name is the key: with two entries called "work", Delete on the
        // second would remove the first and an edit of the second would
        // overwrite it. Renaming the second is what import does with a clash
        // and what the user would have done next.
        let text = "[[connection]]\nname = \"work\"\nhost = \"a.example\"\n\
                    [[connection]]\nname = \"work\"\nhost = \"b.example\"\n\
                    [[connection]]\nname = \"work\"\nhost = \"c.example\"\n";
        let store = Profiles::from_toml(text).unwrap();
        let names: Vec<_> = store.items.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["work", "work 2", "work 3"]);
        // In file order, with every host still there.
        let hosts: Vec<_> = store.items.iter().map(|p| p.host.as_str()).collect();
        assert_eq!(hosts, vec!["a.example", "b.example", "c.example"]);
        assert!(!store.name_taken("work 4", None));
    }

    #[test]
    fn a_list_over_the_limit_is_refused_by_save_as_well_as_by_load() {
        // Writing a 501-entry file would make the next start unreadable, and
        // the launcher's read-only state is a poor reward for pressing New.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let mut store = Profiles::default();
        for i in 0..=MAX_PROFILES {
            store.items.push(Profile::new(format!("n{i}")));
        }
        let err = store.save(&path).unwrap_err().to_string();
        assert!(err.contains(&MAX_PROFILES.to_string()), "{err}");
        assert!(!path.exists(), "the file was written anyway");
        store.items.pop();
        store.save(&path).unwrap();
        assert!(Profiles::load(&path).is_ok());
    }

    #[test]
    fn only_whole_magnifications_in_range_are_accepted() {
        // The factor reaches the command line, so a file edited by hand must
        // not be able to smuggle a 0 (a window of no pixels) or a 200 (a
        // framebuffer no machine will allocate) past the launcher.
        let mut p = sample();
        p.scale = Some(0);
        assert!(p.problem().unwrap().contains("scale"));
        p.scale = Some(MAX_SCALE + 1);
        assert!(p.problem().is_some());
        p.scale = Some(MAX_SCALE);
        assert_eq!(p.problem(), None);
        // Unset is the normal case and means "follow the display".
        p.scale = None;
        assert_eq!(p.problem(), None);
    }

    #[test]
    fn ssh_options_must_look_like_options() {
        let mut p = sample();
        p.ssh_options = vec!["not an option".into()];
        assert!(p.problem().unwrap().contains("Key=value"));
        let mut p = sample();
        p.ssh_options = vec!["  ".into()];
        assert!(p.problem().unwrap().contains("blank"));
    }

    #[test]
    fn overlong_fields_are_refused() {
        let mut p = sample();
        p.name = "n".repeat(MAX_FIELD + 1);
        assert!(p.problem().is_some());
        let mut p = sample();
        p.host = "h".repeat(MAX_FIELD + 1);
        assert!(p.problem().is_some());
    }

    // ---- Profiles -----------------------------------------------------

    #[test]
    fn roundtrips_through_toml() {
        let mut store = Profiles::default();
        let mut p = sample();
        p.ssh_port = Some(2222);
        p.size = Some((1280, 720));
        p.ssh_options = vec!["ProxyJump=bastion".into()];
        store.upsert(p);
        store.upsert(Profile::new("empty"));
        let text = store.to_toml();
        assert_eq!(Profiles::from_toml(&text).unwrap(), store);
    }

    #[test]
    fn an_empty_file_is_an_empty_list() {
        assert_eq!(Profiles::from_toml("").unwrap(), Profiles::default());
    }

    #[test]
    fn unknown_keys_are_rejected_rather_than_silently_dropped() {
        // Better to say the file is wrong than to quietly lose a setting.
        let text = "[[connection]]\nname = \"a\"\nhost = \"h\"\nbogus = 1\n";
        assert!(Profiles::from_toml(text).is_err());
    }

    #[test]
    fn an_absurd_number_of_connections_is_refused() {
        let mut text = String::new();
        for i in 0..(MAX_PROFILES + 1) {
            text.push_str(&format!("[[connection]]\nname = \"n{i}\"\nhost = \"h\"\n"));
        }
        assert!(Profiles::from_toml(&text).is_err());
    }

    #[test]
    fn a_missing_file_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nope").join(FILE_NAME);
        assert_eq!(Profiles::load(&path).unwrap(), Profiles::default());
    }

    #[test]
    fn saving_creates_the_directory_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(FILE_NAME);
        let mut store = Profiles::default();
        store.upsert(sample());
        store.save(&path).unwrap();
        assert!(path.exists());
        assert_eq!(Profiles::load(&path).unwrap(), store);
    }

    #[test]
    fn saving_leaves_no_temporary_file_behind() {
        // The save is a write-then-rename so an interrupted save cannot
        // truncate the real file; the temporary must not linger either.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        Profiles::default().save(&path).unwrap();
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != FILE_NAME)
            .collect();
        assert!(leftovers.is_empty(), "left behind {leftovers:?}");
    }

    #[test]
    fn the_staging_file_is_unique_to_this_process() {
        // A shared "connections.toml.new" is what lets two launcher windows
        // interleave their saves into one file.
        let path = Path::new("/cfg/connections.toml");
        let temporary = temp_path(path);
        assert_ne!(temporary, path.with_extension("toml.new"));
        assert!(temporary
            .to_string_lossy()
            .contains(&std::process::id().to_string()));
        assert_eq!(temporary.parent(), path.parent());
    }

    #[test]
    fn a_save_that_cannot_be_published_cleans_up_after_itself() {
        // A directory where the connections file should be: the staging
        // write succeeds and the rename cannot. The staging file is named
        // after this process, so leaving it would poison the next save.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("occupied"), b"x").unwrap();

        let mut store = Profiles::default();
        store.upsert(sample());
        assert!(store.save(&path).is_err());
        assert!(
            !temp_path(&path).exists(),
            "the staging file was left behind"
        );
    }

    #[test]
    fn a_bad_file_is_moved_to_the_first_free_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);

        std::fs::write(&path, "not toml at all").unwrap();
        let first = move_aside(&path).unwrap();
        assert_eq!(first.file_name().unwrap(), "connections.toml.bad");
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "not toml at all");
        assert!(!path.exists());

        // The second one must not overwrite the first: each is the only copy
        // of whatever connections it holds.
        std::fs::write(&path, "still not toml").unwrap();
        let second = move_aside(&path).unwrap();
        assert_eq!(second.file_name().unwrap(), "connections.toml.bad.2");
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "not toml at all");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "still not toml");
    }

    #[test]
    fn a_hundred_bad_files_is_where_it_stops() {
        // The loop has to end somewhere, and the end has to be an error
        // rather than a silent reuse of the last name: reusing it would
        // overwrite a file that is, by definition, the only copy of some
        // connections we could not read.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        for _ in 0..MAX_ASIDE {
            reserve_aside(&path).unwrap();
        }
        let err = reserve_aside(&path).unwrap_err().to_string();
        assert!(err.contains("already exist"), "{err}");
    }

    #[test]
    fn reserving_an_aside_name_claims_it_rather_than_just_checking() {
        // Two launchers can reach this at the same moment; an exists() test
        // would let both pick the same name and one destroy the other.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let first = reserve_aside(&path).unwrap();
        let second = reserve_aside(&path).unwrap();
        assert_ne!(first, second);
        assert!(first.exists() && second.exists());
    }

    #[test]
    fn moving_a_missing_file_aside_leaves_no_empty_placeholder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert!(move_aside(&path).is_err());
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(leftovers.is_empty(), "left behind {leftovers:?}");
    }

    #[test]
    fn a_name_in_use_is_reported_except_for_the_profile_being_edited() {
        let mut store = Profiles::default();
        store.upsert(Profile::new("work"));
        store.upsert(Profile::new("home"));

        // Adding: any existing name is taken.
        assert!(store.name_taken("work", None));
        assert!(!store.name_taken("lab", None));
        // Editing "work" and leaving the name alone is not a clash.
        assert!(!store.name_taken("work", Some("work")));
        // Renaming "work" onto "home" is: upsert would merge the two.
        assert!(store.name_taken("home", Some("work")));
        assert!(!store.name_taken("lab", Some("work")));
    }

    #[test]
    fn upsert_replaces_by_name_rather_than_duplicating() {
        let mut store = Profiles::default();
        assert!(!store.upsert(sample()));
        let mut changed = sample();
        changed.host = "10.0.0.9".into();
        assert!(store.upsert(changed));
        assert_eq!(store.items.len(), 1);
        assert_eq!(store.items[0].host, "10.0.0.9");
    }

    #[test]
    fn upsert_keeps_the_order_of_an_edited_entry() {
        // An edit must not make a row jump to the bottom of the list.
        let mut store = Profiles::default();
        store.upsert(Profile::new("a"));
        store.upsert(Profile::new("b"));
        store.upsert(Profile::new("c"));
        let mut edited = Profile::new("b");
        edited.host = "changed".into();
        store.upsert(edited);
        let names: Vec<_> = store.items.iter().map(|p| p.name.clone()).collect();
        assert_eq!(names, vec!["a", "b", "c"]);
        assert_eq!(store.items[1].host, "changed");
    }

    #[test]
    fn remove_reports_whether_it_did_anything() {
        let mut store = Profiles::default();
        store.upsert(sample());
        assert!(store.remove("workstation"));
        assert!(!store.remove("workstation"));
        assert!(store.items.is_empty());
    }

    #[test]
    fn unique_name_avoids_collisions() {
        let mut store = Profiles::default();
        assert_eq!(store.unique_name("New connection"), "New connection");
        store.upsert(Profile::new("New connection"));
        assert_eq!(store.unique_name("New connection"), "New connection 2");
        store.upsert(Profile::new("New connection 2"));
        assert_eq!(store.unique_name("New connection"), "New connection 3");
    }

    #[test]
    fn unique_name_handles_a_blank_base() {
        let store = Profiles::default();
        assert_eq!(store.unique_name("   "), "New connection");
    }

    #[test]
    fn unset_fields_are_left_out_of_the_file() {
        // The file is meant to be hand-editable, so a profile that sets
        // nothing optional should not produce a page of empty values.
        let mut store = Profiles::default();
        store.items.push(sample());
        let text = toml::to_string_pretty(&store).unwrap();
        for absent in [
            "ssh_port",
            "identity",
            "ssh_options",
            "remote_port",
            "size",
            "scale",
            "fullscreen",
        ] {
            // Matched at the start of a line: "size" is also a substring of
            // "dynamic_resize", which is written.
            let key = format!("\n{absent} =");
            assert!(!text.contains(&key), "{absent} should be omitted:\n{text}");
        }
        // The two opt-out flags are still always written, even though an
        // absent key now reads as on: an older client, whose absent-key
        // default is off, would otherwise read the same file as a
        // connection with both switched off.
        assert!(text.contains("dynamic_resize = true"), "{text}");
        assert!(text.contains("clipboard = true"), "{text}");
    }

    #[test]
    fn a_terse_file_reloads_to_the_same_profiles() {
        let mut store = Profiles::default();
        store.items.push(sample());
        let mut full = Profile::new("everything");
        full.host = "gpu-01.lan".into();
        full.user = "carol".into();
        full.ssh_port = Some(2200);
        full.identity = Some(PathBuf::from("/home/carol/.ssh/id_ed25519"));
        full.ssh_options = vec!["ProxyJump=bastion".into()];
        full.remote_port = Some(4000);
        full.size = Some((1600, 900));
        full.scale = Some(2);
        full.fullscreen = true;
        store.items.push(full);

        let text = toml::to_string_pretty(&store).unwrap();
        let back: Profiles = toml::from_str(&text).unwrap();
        assert_eq!(back.items, store.items);
    }

    #[test]
    fn the_config_directory_can_be_overridden() {
        // The override is what makes this testable without touching a real
        // home directory, and what a portable install would use.
        let dir = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("LYNXRDP_CONFIG_DIR");
        std::env::set_var("LYNXRDP_CONFIG_DIR", dir.path());
        let path = Profiles::default_path().unwrap();
        match previous {
            Some(v) => std::env::set_var("LYNXRDP_CONFIG_DIR", v),
            None => std::env::remove_var("LYNXRDP_CONFIG_DIR"),
        }
        assert_eq!(path, dir.path().join(FILE_NAME));
    }
}

//! A terminal over SSH, as a [`Remote`](crate::remote::Remote): a login
//! shell, or an rterm session, drawn by `lynxrdp-term` into a framebuffer
//! the session window shows like any desktop.
//!
//! A thread of its own takes the program's output off the SSH channel,
//! feeds the terminal, answers what it asks, and draws what changed; the
//! window is told a frame is ready, coalesced, as it is for Remote
//! Desktop. Keys, the mouse, the wheel and resizes come the other way
//! through the same calls every session takes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{bail, Result};
use crossbeam_channel::{Receiver, Sender};
use lynxrdp_proto::message::{button, features};
use lynxrdp_proto::{Framebuffer, Message, Rect};
use lynxrdp_ssh::{PtyChannel, PtyEvent, Session};
use lynxrdp_term::{Effect, Modifiers, MouseButton, Terminal};

use crate::connection::{ClientEvent, ServerInfo};

/// Text, by default, in points.
pub const DEFAULT_FONT_POINTS: f32 = 13.0;
/// How much one step of Cmd-+ or Cmd-- changes it.
const FONT_STEP: f32 = 1.0;

/// Wakes the user interface when there is something to poll.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

enum Report {
    FrameReady,
    Event(ClientEvent),
}

/// What the window and the reader share.
struct Shared {
    term: Mutex<Terminal>,
    dirty: Mutex<Option<Rect>>,
    reports: Sender<Report>,
    waker: Option<Waker>,
}

impl Shared {
    fn term(&self) -> MutexGuard<'_, Terminal> {
        self.term.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn report(&self, event: ClientEvent) {
        let _ = self.reports.send(Report::Event(event));
        self.wake();
    }

    fn wake(&self) {
        if let Some(wake) = &self.waker {
            wake();
        }
    }

    /// Draw what changed, and tell the window, once until it looks.
    fn redraw(&self, term: &mut Terminal) {
        let Some(rect) = term.render() else {
            return;
        };
        let mut dirty = self.dirty.lock().unwrap_or_else(|e| e.into_inner());
        let first = dirty.is_none();
        *dirty = Some(dirty.map_or(rect, |d| d.union(&rect)));
        drop(dirty);
        if first {
            let _ = self.reports.send(Report::FrameReady);
            self.wake();
        }
    }
}

/// A terminal on a host, open.
pub struct TerminalRemote {
    shared: Arc<Shared>,
    pty: Arc<PtyChannel>,
    /// Kept for the life of the terminal: its connection.
    _session: Session,
    reports: Receiver<Report>,
    info: ServerInfo,
    rterm_session: Option<String>,
    frame_id: u64,
    closed: Option<String>,
    input: Mutex<Input>,
    stop: Arc<AtomicBool>,
}

/// What the input side keeps between calls.
#[derive(Default)]
struct Input {
    mods: Modifiers,
    pointer: (u32, u32),
    /// The local clipboard's text, as the window last said: what a paste
    /// types.
    clipboard: String,
    font_points: f32,
    /// The display's scaling, in percent: text is drawn at points times it.
    scale: u32,
}

impl TerminalRemote {
    /// Start reading `pty`, the program `label` names, into `term`.
    fn start(
        session: Session,
        pty: PtyChannel,
        term: Terminal,
        label: String,
        font_points: f32,
        ending: Ending,
        waker: Option<Waker>,
    ) -> Self {
        let (reports_tx, reports) = crossbeam_channel::unbounded();
        let shared = Arc::new(Shared {
            term: Mutex::new(term),
            dirty: Mutex::new(None),
            reports: reports_tx,
            waker,
        });
        let pty = Arc::new(pty);
        let stop = Arc::new(AtomicBool::new(false));
        let rterm_session = match &ending {
            Ending::Rterm { name, .. } => Some(name.clone()),
            Ending::Shell => None,
        };
        {
            let shared = Arc::clone(&shared);
            let pty = Arc::clone(&pty);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name(String::from("lynxrdp-terminal"))
                .spawn(move || read(shared, pty, stop, ending))
                .expect("starting the terminal's thread");
        }
        // The first picture, before any output.
        {
            let mut term = shared.term();
            shared.redraw(&mut term);
        }
        Self {
            shared,
            pty,
            _session: session,
            reports,
            rterm_session,
            info: ServerInfo {
                server_name: label,
                features: features::CLIPBOARD | features::RESIZE,
                session_id: 0,
                username: String::new(),
            },
            frame_id: 0,
            closed: None,
            input: Mutex::new(Input {
                font_points,
                scale: 100,
                ..Input::default()
            }),
            stop,
        }
    }

    fn input(&self) -> MutexGuard<'_, Input> {
        self.input.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn info(&self) -> &ServerInfo {
        &self.info
    }

    pub fn framebuffer(&self) -> TerminalFramebuffer<'_> {
        TerminalFramebuffer(self.shared.term())
    }

    pub fn size(&self) -> (u32, u32) {
        let term = self.shared.term();
        (term.framebuffer().width(), term.framebuffer().height())
    }

    pub fn closed(&self) -> Option<&str> {
        self.closed.as_deref()
    }

    /// The text on the screen, row by row: for tests and diagnosis.
    pub fn screen_text(&self) -> String {
        self.shared.term().screen_text()
    }

    /// The rterm session this is attached to, if it is one.
    pub fn rterm_session(&self) -> Option<&str> {
        self.rterm_session.as_deref()
    }

    /// The grid: columns and rows.
    pub fn grid(&self) -> (u16, u16) {
        self.shared.term().grid()
    }

    fn write(&self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.pty.write(bytes)
    }

    /// A message in LynxRDP's vocabulary: the pointer, its buttons and the
    /// wheel, resizes, and the local clipboard's text.
    pub fn send(&self, msg: &Message) -> Result<()> {
        match msg {
            Message::PointerMotion { x, y } => {
                let mods = {
                    let mut input = self.input();
                    input.pointer = (u32::from(*x), u32::from(*y));
                    input.mods
                };
                let mut term = self.shared.term();
                let bytes = term.mouse_moved(u32::from(*x), u32::from(*y), mods);
                self.shared.redraw(&mut term);
                drop(term);
                self.write(&bytes)
            }
            Message::PointerButton { button: b, down } => {
                let button = match *b {
                    button::LEFT => MouseButton::Left,
                    button::MIDDLE => MouseButton::Middle,
                    button::RIGHT => MouseButton::Right,
                    _ => return Ok(()),
                };
                let (mods, (x, y)) = {
                    let input = self.input();
                    (input.mods, input.pointer)
                };
                let mut term = self.shared.term();
                let bytes = term.mouse_button(button, *down, x, y, mods);
                self.shared.redraw(&mut term);
                drop(term);
                self.write(&bytes)
            }
            Message::Scroll { dy, .. } => {
                let (mods, (x, y)) = {
                    let input = self.input();
                    (input.mods, input.pointer)
                };
                let mut term = self.shared.term();
                let bytes = term.wheel(i32::from(*dy), x, y, mods);
                self.shared.redraw(&mut term);
                drop(term);
                self.write(&bytes)
            }
            Message::KeyEvent { keysym, down } => self.key(*keysym, *down),
            Message::ResizeRequest { width, height } => {
                self.resize(u32::from(*width), u32::from(*height));
                Ok(())
            }
            Message::ClipboardText { text } => {
                self.input().clipboard = text.clone();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn resize(&self, width: u32, height: u32) {
        let mut term = self.shared.term();
        if let Some((cols, rows)) = term.resize(width, height) {
            self.pty.resize(cols, rows);
        }
        let (w, h) = (term.framebuffer().width(), term.framebuffer().height());
        // The picture is a new size: drop what was waiting to be drawn.
        *self.shared.dirty.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.shared.report(ClientEvent::Resized {
            width: w,
            height: h,
        });
        self.shared.redraw(&mut term);
    }

    /// A key, by keysym. The terminal's own shortcuts -- copy, paste, text
    /// size -- are Cmd with a key on a Mac and Ctrl+Shift with one
    /// elsewhere; the rest go to the program as an xterm sends them.
    pub fn key(&self, keysym: u32, down: bool) -> Result<()> {
        let mods = {
            let mut input = self.input();
            if input.mods.track(keysym, down) {
                return Ok(());
            }
            input.mods
        };
        if !down {
            return Ok(());
        }
        let shortcut = if cfg!(target_os = "macos") {
            mods.cmd
        } else {
            mods.ctrl && mods.shift
        };
        if shortcut {
            return self.shortcut(keysym);
        }
        if mods.cmd {
            // The window's, not the program's.
            return Ok(());
        }
        let mut term = self.shared.term();
        let bytes = term.key(keysym, mods);
        if !bytes.is_empty() {
            term.scroll_to_bottom();
            term.clear_selection();
        }
        self.shared.redraw(&mut term);
        drop(term);
        self.write(&bytes)
    }

    fn shortcut(&self, keysym: u32) -> Result<()> {
        let c = lynxrdp_proto::keysym::char_from_keysym(keysym).map(|c| c.to_ascii_lowercase());
        match c {
            Some('c') => {
                let text = self.shared.term().selection();
                if let Some(text) = text {
                    self.input().clipboard = text.clone();
                    self.shared.report(ClientEvent::Clipboard(text));
                }
                Ok(())
            }
            Some('v') => {
                let text = self.input().clipboard.clone();
                let bytes = {
                    let mut term = self.shared.term();
                    term.scroll_to_bottom();
                    let bytes = term.paste(&text);
                    self.shared.redraw(&mut term);
                    bytes
                };
                self.write(&bytes)
            }
            Some('=') | Some('+') => {
                self.font(|pt| pt + FONT_STEP);
                Ok(())
            }
            Some('-') | Some('_') => {
                self.font(|pt| (pt - FONT_STEP).max(6.0));
                Ok(())
            }
            Some('0') | Some(')') => {
                self.font(|_| DEFAULT_FONT_POINTS);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn font(&self, change: impl FnOnce(f32) -> f32) {
        let (points, scale) = {
            let mut input = self.input();
            input.font_points = change(input.font_points).clamp(6.0, 48.0);
            (input.font_points, input.scale)
        };
        self.apply_font(points, scale);
    }

    fn apply_font(&self, points: f32, scale: u32) {
        let mut term = self.shared.term();
        if let Some((cols, rows)) = term.set_font_px(font_px(points, scale)) {
            self.pty.resize(cols, rows);
        }
        self.shared.redraw(&mut term);
    }

    /// The display's scaling, in percent: the text follows it, so it is the
    /// size it should be in the display's own pixels, and the grid stays as
    /// it was -- the picture, and so the window, grows or shrinks with it.
    pub fn set_scale(&self, scale: u32) {
        let scale = scale.clamp(50, 500);
        let points = {
            let mut input = self.input();
            if input.scale == scale {
                return;
            }
            input.scale = scale;
            input.font_points
        };
        let mut term = self.shared.term();
        let (width, height) = term.rescale(font_px(points, scale));
        *self.shared.dirty.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.shared.report(ClientEvent::Resized { width, height });
        self.shared.redraw(&mut term);
    }

    /// Text typed through an input method: as it is.
    pub fn type_text(&self, text: &str) -> Result<()> {
        self.write(text.as_bytes())
    }

    /// Draw the whole terminal again.
    pub fn request_refresh(&self) {
        let mut term = self.shared.term();
        term.invalidate();
        self.shared.redraw(&mut term);
    }

    pub fn poll_event(&mut self, timeout: Duration) -> Option<ClientEvent> {
        let report = self.reports.recv_timeout(timeout).ok()?;
        self.take(report)
    }

    pub fn try_event(&mut self) -> Option<ClientEvent> {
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

    fn take(&mut self, report: Report) -> Option<ClientEvent> {
        let event = match report {
            Report::FrameReady => {
                let dirty = self
                    .shared
                    .dirty
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()?;
                self.frame_id += 1;
                ClientEvent::Frame {
                    frame_id: self.frame_id,
                    dirty,
                }
            }
            Report::Event(event) => event,
        };
        if let ClientEvent::Disconnected(reason) = &event {
            self.closed = Some(reason.clone());
        }
        Some(event)
    }

    /// Hang up: the program sees its terminal close. An rterm session goes
    /// on running on the host.
    pub fn disconnect(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.pty.close();
        self.closed
            .get_or_insert_with(|| String::from("Disconnected."));
    }
}

impl Drop for TerminalRemote {
    fn drop(&mut self) {
        self.disconnect();
    }
}

/// The terminal's picture, borrowed for as long as the window draws it.
pub struct TerminalFramebuffer<'a>(MutexGuard<'a, Terminal>);

impl std::ops::Deref for TerminalFramebuffer<'_> {
    type Target = Framebuffer;
    fn deref(&self) -> &Framebuffer {
        self.0.framebuffer()
    }
}

/// Text `points` high at `scale` percent, in pixels: what `lynxrdp-term`
/// takes, a line's height.
pub fn font_px(points: f32, scale: u32) -> f32 {
    // A line is about 1.2 of the text's point size.
    points * 1.2 * scale as f32 / 100.0
}

/// What a terminal's program is, for saying how it ended.
#[derive(Clone, Debug)]
pub enum Ending {
    /// The account's shell.
    Shell,
    /// `rterm attach name`, on `host`.
    Rterm { name: String, host: String },
}

/// What every reason a terminal's program ended -- not its connection --
/// starts with: the window's cue not to reconnect. Detaching from an rterm
/// session is meant, and the shell that exited is gone; starting either
/// again unasked would undo what the user just did.
pub const PROGRAM_ENDED: &str = "Terminal closed: ";

/// Whether `reason` says the program ended, rather than its connection.
pub fn program_ended(reason: &str) -> bool {
    reason.contains(PROGRAM_ENDED)
}

impl Ending {
    /// Why the terminal closed, from its exit status and the screen it left
    /// -- or the last of its output, which says the same.
    pub fn reason(&self, status: Option<u32>, screen: &str) -> String {
        let why = match self {
            Self::Shell => match status {
                Some(0) | None => String::from("the shell ended."),
                Some(code) => format!("the shell ended with status {code}."),
            },
            // rterm says which on the way out: "[rterm: detached from session
            // 'main']" or "[rterm: session 'main' exited]".
            Self::Rterm { name, host } => {
                if screen.contains(&format!("session '{name}' exited]")) {
                    format!("the rterm session {name} ended.")
                } else {
                    format!(
                        "detached from the rterm session {name}, which goes on running on \
                         {host}."
                    )
                }
            }
        };
        format!("{PROGRAM_ENDED}{why}")
    }
}

/// The reader: the program's output into the terminal, until it ends.
fn read(shared: Arc<Shared>, pty: Arc<PtyChannel>, stop: Arc<AtomicBool>, ending: Ending) {
    let mut status = None;
    let mut refused = false;
    let mut lost = false;
    while let Ok(event) = pty.events().recv() {
        match event {
            PtyEvent::Output(bytes) => {
                let mut term = shared.term();
                let effects = term.feed(&bytes);
                shared.redraw(&mut term);
                drop(term);
                for effect in effects {
                    match effect {
                        Effect::Reply(bytes) => {
                            let _ = pty.write(&bytes);
                        }
                        Effect::Copy(text) => shared.report(ClientEvent::Clipboard(text)),
                        Effect::Title(_) => {}
                    }
                }
            }
            PtyEvent::Exited(code) => status = Some(code),
            PtyEvent::Refused => refused = true,
            PtyEvent::Closed => break,
            PtyEvent::Lost => {
                lost = true;
                break;
            }
        }
    }
    if stop.load(Ordering::SeqCst) {
        return;
    }
    let reason = if refused {
        format!("{PROGRAM_ENDED}the host would not open a terminal.")
    } else if lost {
        String::from("connection closed")
    } else {
        let screen = shared.term().screen_text();
        ending.reason(status, &screen)
    };
    shared.report(ClientEvent::Disconnected(reason));
}

/// What a terminal connection runs on the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Program {
    /// The account's login shell.
    Shell,
    /// An rterm session: asked which when connecting, unless `session` is
    /// already chosen -- as it is on reconnecting, to the one chosen before.
    Rterm {
        rterm: lynxrdp_rterm::Rterm,
        session: Option<String>,
    },
}

/// How to reach a terminal again: the SSH connection, and what it runs.
pub struct TerminalDialer {
    pub target: Box<lynxrdp_ssh::Target>,
    pub prompter: Arc<dyn lynxrdp_ssh::Prompter>,
    pub program: Program,
    pub font_points: f32,
    pub timeout: Duration,
}

impl TerminalDialer {
    /// Connect, ask which rterm session if that is to be asked, and open
    /// the terminal. Blocks; run it on a worker.
    pub fn dial(&mut self, waker: Option<Waker>) -> Result<TerminalRemote> {
        let host = self.target.host.clone();
        let session = Session::connect(
            &self.target,
            Arc::clone(&self.prompter),
            &lynxrdp_ssh::Cancel::new(),
            self.timeout,
        )?;
        let attach = match &mut self.program {
            Program::Shell => None,
            Program::Rterm {
                rterm,
                session: chosen,
            } => {
                let name = match chosen.clone() {
                    Some(name) => Some(name),
                    None => choose(&session, rterm, &*self.prompter, &host, self.timeout)?,
                };
                match name {
                    Some(name) => {
                        *chosen = Some(name.clone());
                        Some((rterm.attach_command(&name, None), name))
                    }
                    None => None,
                }
            }
        };
        let (command, label, ending) = match attach {
            Some((command, name)) => (
                Some(command),
                format!("{host} — rterm {name}"),
                Ending::Rterm {
                    name,
                    host: host.clone(),
                },
            ),
            None => {
                // A plain shell, chosen on a host without rterm: the same
                // again on reconnecting, without asking.
                self.program = Program::Shell;
                (None, format!("{host} (SSH)"), Ending::Shell)
            }
        };
        let px = font_px(self.font_points, 100);
        let probe = Terminal::new(1, 1, px);
        let (cw, ch) = probe.cell();
        let term = Terminal::new(cw * 100, ch * 30, px);
        let (cols, rows) = term.grid();
        let pty = session.open_pty(command.as_deref(), lynxrdp_term::TERM, cols, rows)?;
        Ok(TerminalRemote::start(
            session,
            pty,
            term,
            label,
            self.font_points,
            ending,
            waker,
        ))
    }
}

/// Which rterm session to attach to, asked: `None` for a plain shell, on a
/// host without rterm where the user chose one.
fn choose(
    session: &Session,
    rterm: &mut lynxrdp_rterm::Rterm,
    prompter: &dyn lynxrdp_ssh::Prompter,
    host: &str,
    timeout: Duration,
) -> Result<Option<String>> {
    let sessions = match rterm.list(session, timeout) {
        Ok(sessions) => sessions,
        Err(lynxrdp_rterm::ListError::NotInstalled { windows }) => {
            let why = lynxrdp_rterm::ListError::NotInstalled { windows }.to_string();
            if prompter.confirm(&format!("{why}\n\nOpen a plain shell on {host} instead?")) {
                return Ok(None);
            }
            bail!(lynxrdp_ssh::Cancelled);
        }
        Err(e) => bail!("{e}"),
    };
    let mut choices: Vec<String> = sessions
        .iter()
        .map(|s| {
            let mut line = format!("{}  {}", s.name, s.status);
            for part in [&s.age, &s.size, &s.title] {
                if !part.is_empty() {
                    line.push_str("  ");
                    line.push_str(part);
                }
            }
            line
        })
        .collect();
    let suggested = lynxrdp_rterm::suggest_name(&sessions);
    choices.push(format!("New session ({suggested})"));
    choices.push(String::from("New session, named…"));
    choices.push(String::from("A plain shell, without rterm"));
    let question = if sessions.is_empty() {
        format!("No rterm sessions on {host} yet.")
    } else {
        format!("rterm sessions on {host}:")
    };
    let Some(i) = prompter.choose(&question, &choices) else {
        bail!(lynxrdp_ssh::Cancelled);
    };
    let n = sessions.len();
    if i < n {
        return Ok(Some(sessions[i].name.clone()));
    }
    if i == n {
        return Ok(Some(suggested));
    }
    if i == n + 2 {
        return Ok(None);
    }
    for _ in 0..3 {
        let Some(typed) = prompter.secret(&format!("Name for the new session on {host}:"), true)
        else {
            bail!(lynxrdp_ssh::Cancelled);
        };
        let name = typed.trim().to_string();
        match lynxrdp_rterm::validate_name(&name) {
            Ok(()) => return Ok(Some(name)),
            Err(why) => prompter.show(&why),
        }
    }
    bail!("no session name was given");
}

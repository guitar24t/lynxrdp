//! LynxRDP's terminal: a terminal emulator drawn into a [`Framebuffer`], so
//! the session window that shows remote desktops shows a terminal the same
//! way -- fullscreen, the connection bar, resizing and all.
//!
//! The emulator is alacritty_terminal's (Apache-2.0), the one Rob Terminal
//! uses. Output from the program is fed to it; [`Terminal::render`] draws
//! the rows it changed into the framebuffer, in the display's own pixels,
//! with egui's monospace font (Hack) rasterised by ab_glyph, Noto Emoji
//! where Hack has no glyph, and bold drawn twice a pixel apart. Input goes
//! the other way as the bytes an xterm sends ([`keys`]), following the
//! modes the program set. A program's copy (OSC 52), its replies to
//! queries and its title come out as [`Effect`]s.

pub mod keys;
mod raster;

use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{Config, Osc52, Term, TermDamage, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb};
use lynxrdp_proto::{Framebuffer, Rect};

pub use keys::Modifiers;
use raster::Fonts;

/// The terminal type programs are told they are in.
pub const TERM: &str = "xterm-256color";

/// What the program asked of the terminal that is not drawing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Bytes to send it back: an answer to a query (the cursor's position,
    /// the terminal's colours).
    Reply(Vec<u8>),
    /// Text it copied (OSC 52), for the local clipboard.
    Copy(String),
    /// Its window title.
    Title(String),
}

/// A mouse button, as a terminal reports them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Default)]
struct Listener(Arc<Mutex<Vec<Event>>>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(event);
    }
}

struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// The colours a program gets until it sets its own: dark, as most terminals
/// default to.
const FOREGROUND: u32 = 0xd8_d8_d8;
const BACKGROUND: u32 = 0x1d_1f_21;
const SELECTION: u32 = 0x37_4f_70;
const ANSI: [u32; 16] = [
    0x1d_1f_21, 0xcc_66_66, 0xb5_bd_68, 0xf0_c6_74, 0x81_a2_be, 0xb2_94_bb, 0x8a_be_b7, 0xc5_c8_c6,
    0x66_66_66, 0xd5_4e_53, 0xb9_ca_4a, 0xe7_c5_47, 0x7a_a6_da, 0xc3_97_d8, 0x70_c0_b1, 0xea_ea_ea,
];

/// A terminal: the emulator, and the picture of it.
pub struct Terminal {
    term: Term<Listener>,
    parser: Processor,
    events: Listener,
    fonts: Fonts,
    fb: Framebuffer,
    /// Draw everything next time: a resize, a new font, a scroll.
    full: bool,
    /// Something may have changed since the last picture: output arrived.
    /// The emulator reports the cursor's row as changed every time it is
    /// asked, so it is asked only then.
    pending: bool,
    /// Where the cursor was drawn, and as what: its row is drawn again when
    /// it moves or changes, and only then.
    drawn_cursor: Option<(usize, usize, CursorShape)>,
    /// A drag selecting, from where it started.
    selecting: bool,
    /// The buttons held, for reporting drags to programs that ask.
    buttons: u8,
}

impl std::fmt::Debug for Terminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Terminal")
            .field("cols", &self.term.columns())
            .field("rows", &self.term.screen_lines())
            .finish_non_exhaustive()
    }
}

impl Terminal {
    /// A terminal `width` by `height` pixels, its text `font_px` pixels
    /// high: as many characters as fit.
    pub fn new(width: u32, height: u32, font_px: f32) -> Self {
        let fonts = Fonts::new(font_px);
        let (cols, rows) = fonts.grid(width, height);
        let events = Listener::default();
        let config = Config {
            scrolling_history: 10_000,
            // A program may copy to the clipboard, as rterm-connect lets it;
            // it may not read it.
            osc52: Osc52::OnlyCopy,
            ..Config::default()
        };
        let term = Term::new(config, &Size { cols, rows }, events.clone());
        let mut fb = Framebuffer::new(width.max(1), height.max(1));
        fb.fill(&fb.bounds(), BACKGROUND);
        Self {
            term,
            parser: Processor::new(),
            events,
            fonts,
            fb,
            full: true,
            pending: true,
            drawn_cursor: None,
            selecting: false,
            buttons: 0,
        }
    }

    /// The grid: columns and rows.
    pub fn grid(&self) -> (u16, u16) {
        (
            u16::try_from(self.term.columns()).unwrap_or(u16::MAX),
            u16::try_from(self.term.screen_lines()).unwrap_or(u16::MAX),
        )
    }

    /// One character cell, in pixels.
    pub fn cell(&self) -> (u32, u32) {
        (self.fonts.cell_w, self.fonts.cell_h)
    }

    pub fn framebuffer(&self) -> &Framebuffer {
        &self.fb
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    /// The program's output.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Effect> {
        self.parser.advance(&mut self.term, bytes);
        self.pending = true;
        self.effects()
    }

    fn effects(&mut self) -> Vec<Effect> {
        let events = std::mem::take(&mut *self.events.0.lock().unwrap_or_else(|e| e.into_inner()));
        events
            .into_iter()
            .filter_map(|event| match event {
                Event::PtyWrite(text) => Some(Effect::Reply(text.into_bytes())),
                Event::ClipboardStore(_, text) => Some(Effect::Copy(text)),
                Event::Title(title) => Some(Effect::Title(title)),
                Event::ResetTitle => Some(Effect::Title(String::new())),
                Event::ColorRequest(index, format) => {
                    let rgb = self.color_of(index);
                    Some(Effect::Reply(format(rgb).into_bytes()))
                }
                Event::TextAreaSizeRequest(format) => {
                    let size = alacritty_terminal::event::WindowSize {
                        num_lines: self.term.screen_lines() as u16,
                        num_cols: self.term.columns() as u16,
                        cell_width: self.fonts.cell_w as u16,
                        cell_height: self.fonts.cell_h as u16,
                    };
                    Some(Effect::Reply(format(size).into_bytes()))
                }
                _ => None,
            })
            .collect()
    }

    /// The terminal is now `width` by `height` pixels: the new grid, if it
    /// changed, for the program's terminal to be told.
    pub fn resize(&mut self, width: u32, height: u32) -> Option<(u16, u16)> {
        let (width, height) = (width.max(1), height.max(1));
        let before = self.grid();
        if (self.fb.width(), self.fb.height()) != (width, height) {
            self.fb = Framebuffer::new(width, height);
            self.full = true;
        }
        let (cols, rows) = self.fonts.grid(width, height);
        self.term.resize(Size { cols, rows });
        self.full = true;
        (self.grid() != before).then(|| self.grid())
    }

    /// Text `font_px` pixels high: the new grid, if it changed.
    pub fn set_font_px(&mut self, font_px: f32) -> Option<(u16, u16)> {
        if (font_px - self.fonts.px).abs() < 0.01 {
            return None;
        }
        self.fonts = Fonts::new(font_px);
        let (w, h) = (self.fb.width(), self.fb.height());
        self.full = true;
        let before = self.grid();
        let (cols, rows) = self.fonts.grid(w, h);
        self.term.resize(Size { cols, rows });
        (self.grid() != before).then(|| self.grid())
    }

    pub fn font_px(&self) -> f32 {
        self.fonts.px
    }

    /// Text `font_px` pixels high on a display of another density: the grid
    /// stays as it is and the picture takes the size it now needs, which
    /// is returned.
    pub fn rescale(&mut self, font_px: f32) -> (u32, u32) {
        if (font_px - self.fonts.px).abs() >= 0.01 {
            let (cols, rows) = (self.term.columns() as u32, self.term.screen_lines() as u32);
            self.fonts = Fonts::new(font_px);
            let (w, h) = (cols * self.fonts.cell_w, rows * self.fonts.cell_h);
            self.fb = Framebuffer::new(w.max(1), h.max(1));
            self.full = true;
        }
        (self.fb.width(), self.fb.height())
    }

    /// Draw what changed since the last time: the area drawn, if any.
    pub fn render(&mut self) -> Option<Rect> {
        if !std::mem::take(&mut self.pending) && !self.full {
            return None;
        }
        let rows = self.term.screen_lines();
        let mut changed = vec![false; rows];
        let mut full = std::mem::take(&mut self.full);
        match self.term.damage() {
            TermDamage::Full => full = true,
            TermDamage::Partial(lines) => {
                for d in lines {
                    if d.line < rows {
                        changed[d.line] = true;
                    }
                }
            }
        }
        self.term.reset_damage();
        let content = self.term.renderable_content();
        let offset = content.display_offset as i32;
        let cursor = content.cursor;
        let now = usize::try_from(cursor.point.line.0 + offset)
            .ok()
            .filter(|&r| r < rows && cursor.shape != CursorShape::Hidden)
            .map(|r| (r, cursor.point.column.0, cursor.shape));
        // A cursor that moved or changed: its row now, and where it was.
        if now != self.drawn_cursor {
            for (row, _, _) in [now, self.drawn_cursor].into_iter().flatten() {
                if row < rows {
                    changed[row] = true;
                }
            }
        }
        if full {
            changed.iter_mut().for_each(|c| *c = true);
        }
        if !changed.iter().any(|&c| c) {
            return None;
        }
        let selection = content.selection;
        let colors = content.colors;
        let (cw, ch) = (self.fonts.cell_w, self.fonts.cell_h);
        let mut cells = Vec::new();
        for item in content.display_iter {
            let Ok(row) = usize::try_from(item.point.line.0 + offset) else {
                continue;
            };
            if row >= rows || !changed[row] {
                continue;
            }
            let cell = item.cell;
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let mut fg = color(cell.fg, colors, cell.flags);
            let mut bg = color(cell.bg, colors, Flags::empty());
            if cell.flags.contains(Flags::DIM) {
                fg = dim(fg);
            }
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if selection.is_some_and(|s| s.contains(item.point)) {
                bg = SELECTION;
            }
            let at_cursor = item.point == cursor.point && cursor.shape != CursorShape::Hidden;
            if at_cursor && cursor.shape == CursorShape::Block {
                let cursor_colour = colors[NamedColor::Cursor].map_or(FOREGROUND, rgb);
                fg = bg;
                bg = cursor_colour;
            }
            let span = if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            cells.push(Drawn {
                x: item.point.column.0 as u32 * cw,
                y: row as u32 * ch,
                span,
                c: if cell.flags.contains(Flags::HIDDEN) {
                    ' '
                } else {
                    cell.c
                },
                fg,
                bg,
                flags: cell.flags,
                cursor: at_cursor.then_some(cursor.shape),
            });
        }
        for d in &cells {
            self.draw(d);
        }
        // The margin past the last column and row, in the background.
        let grid_w = self.term.columns() as u32 * cw;
        let grid_h = rows as u32 * ch;
        let (w, h) = (self.fb.width(), self.fb.height());
        for (row, _) in changed.iter().enumerate().filter(|(_, &c)| c) {
            let y = row as u32 * ch;
            if grid_w < w && y < h {
                self.fb
                    .fill(&Rect::new(grid_w, y, w - grid_w, ch.min(h - y)), BACKGROUND);
            }
        }
        if full && grid_h < h {
            self.fb
                .fill(&Rect::new(0, grid_h, w, h - grid_h), BACKGROUND);
        }
        self.drawn_cursor = now;
        if full {
            return Some(self.fb.bounds());
        }
        let first = changed.iter().position(|&c| c)?;
        let last = changed.iter().rposition(|&c| c)?;
        Some(
            Rect::new(0, first as u32 * ch, w, (last - first + 1) as u32 * ch)
                .intersect(&self.fb.bounds()),
        )
    }

    fn draw(&mut self, d: &Drawn) {
        let (cw, ch) = (self.fonts.cell_w, self.fonts.cell_h);
        let bounds = self.fb.bounds();
        let cell = Rect::new(d.x, d.y, cw * d.span, ch).intersect(&bounds);
        if cell.is_empty() {
            return;
        }
        self.fb.fill(&cell, d.bg);
        if d.c != ' ' && d.c != '\0' {
            let bold = d.flags.contains(Flags::BOLD);
            if let Some(glyph) = self.fonts.raster(d.c) {
                let glyph = glyph.clone();
                // Bold, without a bold font: the glyph again, a little to the
                // right -- by more on a denser display, or it does not show.
                let heavier = (self.fonts.px / 18.0).round().max(1.0) as i32;
                let passes: &[i32] = if bold { &[0, heavier] } else { &[0] };
                for &dx in passes {
                    blend(
                        &mut self.fb,
                        &glyph,
                        d.x as i32 + dx,
                        d.y as i32,
                        d.fg,
                        cell,
                    );
                }
            }
        }
        let thickness = (ch / 16).max(1);
        if d.flags.intersects(Flags::ALL_UNDERLINES) {
            let y = d.y + self.fonts.baseline + thickness;
            self.fb.fill(
                &Rect::new(d.x, y.min(d.y + ch - thickness), cw * d.span, thickness)
                    .intersect(&cell),
                d.fg,
            );
        }
        if d.flags.contains(Flags::STRIKEOUT) {
            self.fb.fill(
                &Rect::new(d.x, d.y + ch / 2, cw * d.span, thickness).intersect(&cell),
                d.fg,
            );
        }
        match d.cursor {
            Some(CursorShape::Beam) => {
                self.fb.fill(
                    &Rect::new(d.x, d.y, (cw / 8).max(2), ch).intersect(&cell),
                    FOREGROUND,
                );
            }
            Some(CursorShape::Underline) => {
                let t = (ch / 10).max(2);
                self.fb.fill(
                    &Rect::new(d.x, d.y + ch - t, cw, t).intersect(&cell),
                    FOREGROUND,
                );
            }
            Some(CursorShape::HollowBlock) => {
                for r in [
                    Rect::new(d.x, d.y, cw, 1),
                    Rect::new(d.x, d.y + ch - 1, cw, 1),
                    Rect::new(d.x, d.y, 1, ch),
                    Rect::new(d.x + cw - 1, d.y, 1, ch),
                ] {
                    self.fb.fill(&r.intersect(&cell), FOREGROUND);
                }
            }
            _ => {}
        }
    }

    fn color_of(&self, index: usize) -> Rgb {
        let colors = self.term.colors();
        if let Some(rgb) = colors[index] {
            return rgb;
        }
        let v = match index {
            i if i < 256 => indexed(i as u8),
            i if i == NamedColor::Background as usize => BACKGROUND,
            _ => FOREGROUND,
        };
        Rgb {
            r: (v >> 16) as u8,
            g: (v >> 8) as u8,
            b: v as u8,
        }
    }

    /// The cell at a pixel of the framebuffer, as the grid counts it with
    /// scrollback, and which half of it.
    fn point_at(&self, x: u32, y: u32) -> (Point, Side) {
        let (cw, ch) = (self.fonts.cell_w, self.fonts.cell_h);
        let cols = self.term.columns().max(1);
        let rows = self.term.screen_lines().max(1);
        let col = ((x / cw) as usize).min(cols - 1);
        let row = ((y / ch) as usize).min(rows - 1);
        let offset = self.term.grid().display_offset() as i32;
        let side = if x % cw < cw / 2 {
            Side::Left
        } else {
            Side::Right
        };
        (Point::new(Line(row as i32 - offset), Column(col)), side)
    }

    /// Whether the program wants the mouse: then presses, drags and the
    /// wheel go to it, and Shift selects instead.
    pub fn wants_mouse(&self) -> bool {
        self.term.mode().intersects(TermMode::MOUSE_MODE)
    }

    /// A button pressed or released at a pixel: bytes for the program, if it
    /// wants the mouse and `select` is not asked for; otherwise selection.
    pub fn mouse_button(
        &mut self,
        button: MouseButton,
        down: bool,
        x: u32,
        y: u32,
        mods: Modifiers,
    ) -> Vec<u8> {
        let bit = match button {
            MouseButton::Left => 1,
            MouseButton::Middle => 2,
            MouseButton::Right => 4,
        };
        if down {
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
        if self.wants_mouse() && !mods.shift {
            let code = match button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
            };
            return self.report(code, down, x, y, mods);
        }
        if button != MouseButton::Left {
            return Vec::new();
        }
        let (point, side) = self.point_at(x, y);
        if down {
            self.term.selection = Some(Selection::new(SelectionType::Simple, point, side));
            self.selecting = true;
        } else {
            self.selecting = false;
            if self.term.selection.as_ref().is_some_and(|s| s.is_empty()) {
                self.term.selection = None;
            }
        }
        self.full = true;
        Vec::new()
    }

    /// The pointer moved to a pixel, perhaps dragging.
    pub fn mouse_moved(&mut self, x: u32, y: u32, mods: Modifiers) -> Vec<u8> {
        let mode = *self.term.mode();
        if self.wants_mouse() && !mods.shift {
            let held = self.buttons != 0;
            if (held && mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION))
                || (!held && mode.contains(TermMode::MOUSE_MOTION))
            {
                let code = match self.buttons {
                    b if b & 1 != 0 => 0,
                    b if b & 2 != 0 => 1,
                    b if b & 4 != 0 => 2,
                    _ => 3,
                } + 32;
                return self.report(code, true, x, y, mods);
            }
            return Vec::new();
        }
        if self.selecting {
            let (point, side) = self.point_at(x, y);
            if let Some(selection) = self.term.selection.as_mut() {
                selection.update(point, side);
                self.full = true;
            }
        }
        Vec::new()
    }

    /// Wheel notches at a pixel, down positive: to the program, as arrow
    /// keys to a full-screen program that has not asked for the mouse, or
    /// through the scrollback.
    pub fn wheel(&mut self, notches: i32, x: u32, y: u32, mods: Modifiers) -> Vec<u8> {
        if notches == 0 {
            return Vec::new();
        }
        let mode = *self.term.mode();
        if self.wants_mouse() && !mods.shift {
            let code = if notches < 0 { 64 } else { 65 };
            return (0..notches.unsigned_abs().min(20))
                .flat_map(|_| self.report(code, true, x, y, mods))
                .collect();
        }
        if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            let key = if notches < 0 { "A" } else { "B" };
            let prefix = if mode.contains(TermMode::APP_CURSOR) {
                "\x1bO"
            } else {
                "\x1b["
            };
            return (0..notches.unsigned_abs() * 3)
                .flat_map(|_| format!("{prefix}{key}").into_bytes())
                .collect();
        }
        self.term.scroll_display(Scroll::Delta(-notches * 3));
        self.full = true;
        Vec::new()
    }

    /// A mouse report, as the program asked for it.
    fn report(&self, code: u8, down: bool, x: u32, y: u32, mods: Modifiers) -> Vec<u8> {
        let (point, _) = self.point_at(x, y);
        let col = point.column.0 + 1;
        let row = (point.line.0 + self.term.grid().display_offset() as i32 + 1).max(1) as usize;
        let code = code
            + if mods.shift { 4 } else { 0 }
            + if mods.alt { 8 } else { 0 }
            + if mods.ctrl { 16 } else { 0 };
        if self.term.mode().contains(TermMode::SGR_MOUSE) {
            format!("\x1b[<{code};{col};{row}{}", if down { 'M' } else { 'm' }).into_bytes()
        } else {
            // The original encoding: a release is button 3, and positions
            // past 223 cannot be said.
            let code = if down { code } else { 3 + (code & !3) };
            let byte = |v: usize| u8::try_from(32 + v).unwrap_or(255);
            vec![0x1b, b'[', b'M', 32 + code, byte(col), byte(row)]
        }
    }

    /// The selected text, if any.
    pub fn selection(&self) -> Option<String> {
        self.term.selection_to_string().filter(|s| !s.is_empty())
    }

    pub fn clear_selection(&mut self) {
        if self.term.selection.take().is_some() {
            self.full = true;
        }
    }

    /// Draw everything next time, as when the window lost what it had.
    pub fn invalidate(&mut self) {
        self.full = true;
    }

    /// Back to the end of the output, as typing does.
    pub fn scroll_to_bottom(&mut self) {
        if self.term.grid().display_offset() != 0 {
            self.term.scroll_display(Scroll::Bottom);
            self.full = true;
        }
    }

    /// A key, as bytes for the program; empty for one that sends nothing.
    /// A key: what to send the program, or nothing -- Shift with Page Up
    /// or Page Down scrolls back through the output instead, unless a
    /// full-screen program has the screen, as in other terminals.
    pub fn key(&mut self, keysym: u32, mods: Modifiers) -> Vec<u8> {
        use lynxrdp_proto::keysym::{PAGE_DOWN, PAGE_UP};
        let alternate = self.term.mode().contains(TermMode::ALT_SCREEN);
        if mods.shift && !mods.ctrl && !mods.alt && !alternate {
            let page = (self.term.screen_lines() as i32 - 1).max(1);
            let scroll = match keysym {
                PAGE_UP => Some(Scroll::Delta(page)),
                PAGE_DOWN => Some(Scroll::Delta(-page)),
                _ => None,
            };
            if let Some(scroll) = scroll {
                self.term.scroll_display(scroll);
                self.full = true;
                return Vec::new();
            }
        }
        keys::encode(keysym, mods, *self.term.mode())
    }

    /// Text pasted: bracketed, if the program asked, so it knows it was not
    /// typed.
    pub fn paste(&self, text: &str) -> Vec<u8> {
        // Line ends as a terminal sends Return.
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.term.mode().contains(TermMode::BRACKETED_PASTE) {
            // A paste that ends the bracketing early would type the rest.
            let text = text.replace("\x1b[201~", "");
            format!("\x1b[200~{text}\x1b[201~").into_bytes()
        } else {
            text.into_bytes()
        }
    }

    /// The text in view, row by row, for tests and diagnosis.
    pub fn screen_text(&self) -> String {
        let mut out = String::new();
        let grid = self.term.grid();
        let offset = grid.display_offset() as i32;
        for row in 0..self.term.screen_lines() {
            let line = &grid[Line(row as i32 - offset)];
            let text: String = (0..self.term.columns())
                .map(|c| line[Column(c)].c)
                .collect();
            out.push_str(text.trim_end());
            out.push('\n');
        }
        out
    }
}

/// One cell, resolved and placed, ready to draw.
struct Drawn {
    x: u32,
    y: u32,
    span: u32,
    c: char,
    fg: u32,
    bg: u32,
    flags: Flags,
    cursor: Option<CursorShape>,
}

fn rgb(c: Rgb) -> u32 {
    (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)
}

fn dim(c: u32) -> u32 {
    let ch = |s: u32| (((c >> s) & 0xff) * 2 / 3) << s;
    ch(16) | ch(8) | ch(0)
}

/// The 256-colour palette: the 16, a 6x6x6 cube, and 24 greys.
fn indexed(i: u8) -> u32 {
    match i {
        0..=15 => ANSI[usize::from(i)],
        16..=231 => {
            let i = u32::from(i - 16);
            let level = |v: u32| if v == 0 { 0 } else { 55 + v * 40 };
            (level(i / 36) << 16) | (level(i / 6 % 6) << 8) | level(i % 6)
        }
        _ => {
            let v = 8 + 10 * u32::from(i - 232);
            (v << 16) | (v << 8) | v
        }
    }
}

/// A cell's colour: the program's choice, or this terminal's own, with bold
/// brightening the first eight as terminals do.
fn color(c: Color, colors: &Colors, flags: Flags) -> u32 {
    match c {
        Color::Spec(c) => rgb(c),
        Color::Indexed(i) => {
            let i = if flags.contains(Flags::BOLD) && i < 8 {
                i + 8
            } else {
                i
            };
            colors[usize::from(i)].map_or_else(|| indexed(i), rgb)
        }
        Color::Named(n) => {
            let n = if flags.contains(Flags::BOLD) && (n as usize) < 8 {
                n.to_bright()
            } else {
                n
            };
            if let Some(c) = colors[n] {
                return rgb(c);
            }
            match n as usize {
                i if i < 16 => ANSI[i],
                _ => match n {
                    NamedColor::Background => BACKGROUND,
                    NamedColor::DimForeground => dim(FOREGROUND),
                    NamedColor::BrightForeground => 0xff_ff_ff,
                    NamedColor::DimBlack
                    | NamedColor::DimRed
                    | NamedColor::DimGreen
                    | NamedColor::DimYellow
                    | NamedColor::DimBlue
                    | NamedColor::DimMagenta
                    | NamedColor::DimCyan
                    | NamedColor::DimWhite => dim(ANSI[n as usize - NamedColor::DimBlack as usize]),
                    _ => FOREGROUND,
                },
            }
        }
    }
}

/// A glyph's coverage over the framebuffer in `fg`, within `clip`.
fn blend(fb: &mut Framebuffer, glyph: &raster::Raster, x: i32, y: i32, fg: u32, clip: Rect) {
    for gy in 0..glyph.h {
        let py = y + glyph.top + gy as i32;
        if py < clip.y as i32 || py >= clip.bottom() as i32 {
            continue;
        }
        for gx in 0..glyph.w {
            let px = x + glyph.left + gx as i32;
            if px < clip.x as i32 || px >= clip.right() as i32 {
                continue;
            }
            let a = u32::from(glyph.coverage[(gy * glyph.w + gx) as usize]);
            if a == 0 {
                continue;
            }
            let (px, py) = (px as u32, py as u32);
            let under = fb.get(px, py);
            let mix = |s: u32| {
                let (f, b) = ((fg >> s) & 0xff, (under >> s) & 0xff);
                ((f * a + b * (255 - a)) / 255) << s
            };
            fb.set(px, py, mix(16) | mix(8) | mix(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal() -> Terminal {
        Terminal::new(800, 480, 16.0)
    }

    #[test]
    fn output_lands_on_the_screen_and_in_the_picture() {
        let mut t = terminal();
        let (cols, rows) = t.grid();
        assert!(cols > 50 && rows > 15, "{cols}x{rows}");
        t.feed(b"hello\r\n\x1b[31mred\x1b[0m");
        assert!(
            t.screen_text().starts_with("hello\nred\n"),
            "{}",
            t.screen_text()
        );
        let dirty = t.render().expect("something drawn");
        assert_eq!(
            dirty,
            t.framebuffer().bounds(),
            "the first picture is whole"
        );
        // Some pixel of the first cell is drawn in the foreground's colour.
        let (cw, ch) = t.cell();
        let fb = t.framebuffer();
        let lit = (0..ch).any(|y| (0..cw).any(|x| fb.get(x, y) != BACKGROUND));
        assert!(lit, "the h was drawn");
        // The red text is red.
        let red = (ch..2 * ch).any(|y| {
            (0..3 * cw).any(|x| {
                let p = fb.get(x, y);
                (p >> 16) & 0xff > 150 && (p >> 8) & 0xff < 140
            })
        });
        assert!(red, "the red word was drawn red");
        assert!(t.render().is_none(), "nothing changed since");
    }

    #[test]
    fn only_the_rows_that_change_are_drawn_again() {
        let mut t = terminal();
        t.feed(b"one\r\ntwo\r\nthree");
        t.render();
        t.feed(b"\x1b[1;1Hx");
        let (_, ch) = t.cell();
        let dirty = t.render().expect("drawn");
        assert!(
            dirty.y < ch && dirty.height <= 3 * ch,
            "{dirty:?}: the first row, and the cursor's"
        );
    }

    #[test]
    fn a_query_is_answered_and_a_copy_comes_out() {
        let mut t = terminal();
        // Where is the cursor?
        let effects = t.feed(b"ab\x1b[6n");
        assert_eq!(effects, [Effect::Reply(b"\x1b[1;3R".to_vec())]);
        // OSC 52: copy "hi" (base64 aGk=).
        let effects = t.feed(b"\x1b]52;c;aGk=\x07");
        assert_eq!(effects, [Effect::Copy("hi".into())]);
        let effects = t.feed(b"\x1b]2;a title\x07");
        assert_eq!(effects, [Effect::Title("a title".into())]);
    }

    #[test]
    fn a_resize_changes_the_grid_by_whole_characters() {
        let mut t = terminal();
        let (cw, ch) = t.cell();
        assert_eq!(t.resize(cw * 60 + cw / 2, ch * 20 + 1), Some((60, 20)));
        assert_eq!(t.resize(cw * 60 + 1, ch * 20 + 2), None, "the same grid");
        assert_eq!(
            t.framebuffer().width(),
            cw * 60 + 1,
            "the picture is the window's size"
        );
        let before = t.grid();
        assert!(
            t.set_font_px(32.0).is_some(),
            "bigger text, fewer characters"
        );
        assert!(t.grid().0 < before.0);
    }

    #[test]
    fn a_denser_display_keeps_the_grid_and_grows_the_picture() {
        let mut t = terminal();
        let grid = t.grid();
        let (w, h) = t.rescale(32.0);
        assert_eq!(t.grid(), grid, "the same characters");
        assert!(w > 1500 && h > 900, "{w}x{h}: twice the pixels");
    }

    #[test]
    fn shift_page_up_scrolls_back_and_typing_does_not_move_it() {
        use lynxrdp_proto::keysym::{PAGE_DOWN, PAGE_UP};
        let mut t = terminal();
        let (_, rows) = t.grid();
        for i in 0..rows * 3 {
            t.feed(format!("line {i}\r\n").as_bytes());
        }
        let _ = t.render();
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert!(t.key(PAGE_UP, shift).is_empty(), "nothing typed");
        assert!(t.render().is_some(), "drawn again");
        assert!(t.screen_text().contains(&format!("line {}", rows + 2)));
        assert!(!t.screen_text().contains(&format!("line {}", rows * 3 - 1)));
        assert!(t.key(PAGE_DOWN, shift).is_empty());
        assert!(t.screen_text().contains(&format!("line {}", rows * 3 - 1)));
        // Without Shift it is the program's key.
        assert_eq!(t.key(PAGE_UP, Modifiers::default()), b"\x1b[5~");
        // And a full-screen program gets it with Shift too.
        t.feed(b"\x1b[?1049h");
        assert_eq!(t.key(PAGE_UP, shift), b"\x1b[5;2~");
    }

    #[test]
    fn dragging_selects_and_the_selection_is_text() {
        let mut t = terminal();
        t.feed(b"select me please");
        let (cw, ch) = t.cell();
        let none = Modifiers::default();
        t.mouse_button(MouseButton::Left, true, cw * 7 + 1, ch / 2, none);
        t.mouse_moved(cw * 9 - 1, ch / 2, none);
        t.mouse_button(MouseButton::Left, false, cw * 9 - 1, ch / 2, none);
        assert_eq!(t.selection().as_deref(), Some("me"));
        t.clear_selection();
        assert_eq!(t.selection(), None);
    }

    #[test]
    fn a_program_that_wants_the_mouse_gets_it_and_shift_still_selects() {
        let mut t = terminal();
        // SGR reports of clicks and drags, as vim asks.
        t.feed(b"\x1b[?1002h\x1b[?1006h");
        let (cw, ch) = t.cell();
        let none = Modifiers::default();
        assert_eq!(
            t.mouse_button(MouseButton::Left, true, cw * 4 + 1, ch * 2 + 1, none),
            b"\x1b[<0;5;3M"
        );
        assert_eq!(
            t.mouse_moved(cw * 5 + 1, ch * 2 + 1, none),
            b"\x1b[<32;6;3M"
        );
        assert_eq!(
            t.mouse_button(MouseButton::Left, false, cw * 5 + 1, ch * 2 + 1, none),
            b"\x1b[<0;6;3m"
        );
        assert_eq!(t.wheel(1, cw, ch, none), b"\x1b[<65;2;2M");
        let shift = Modifiers {
            shift: true,
            ..none
        };
        assert!(
            t.mouse_button(MouseButton::Left, true, 1, 1, shift)
                .is_empty(),
            "selects"
        );
    }

    #[test]
    fn the_wheel_scrolls_back_and_typing_comes_back() {
        let mut t = terminal();
        for i in 0..200 {
            t.feed(format!("line {i}\r\n").as_bytes());
        }
        t.render();
        let none = Modifiers::default();
        assert!(t.wheel(-5, 1, 1, none).is_empty(), "scrolled, not sent");
        assert!(!t.screen_text().contains("line 199"), "older lines show");
        t.scroll_to_bottom();
        assert!(t.screen_text().contains("line 199"));
    }

    #[test]
    fn a_paste_is_bracketed_when_asked_and_line_ends_are_returns() {
        let mut t = terminal();
        assert_eq!(t.paste("a\nb"), b"a\rb");
        t.feed(b"\x1b[?2004h");
        assert_eq!(t.paste("x\x1b[201~y"), b"\x1b[200~xy\x1b[201~");
    }

    #[test]
    fn the_palette_has_its_cube_and_greys() {
        assert_eq!(indexed(16), 0x000000);
        assert_eq!(indexed(196), 0xff0000);
        assert_eq!(indexed(231), 0xffffff);
        assert_eq!(indexed(232), 0x080808);
    }
}

//! Keys, as the bytes an xterm sends for them, following the modes the
//! program set: application cursor keys, application keypad.

use alacritty_terminal::term::TermMode;
use lynxrdp_proto::keysym;

/// The modifiers held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    /// The Command key on a Mac, the Windows key elsewhere: never sent to a
    /// terminal, it is the window's own shortcuts'.
    pub cmd: bool,
}

impl Modifiers {
    /// xterm's modifier parameter: 1 plus Shift 1, Alt 2, Ctrl 4.
    fn param(self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.ctrl)
    }

    fn any(self) -> bool {
        self.shift || self.alt || self.ctrl
    }

    /// A modifier key's press or release, as a key event reports it.
    /// Whether it was one.
    pub fn track(&mut self, ks: u32, down: bool) -> bool {
        match ks {
            keysym::SHIFT_L | keysym::SHIFT_R => self.shift = down,
            keysym::CONTROL_L | keysym::CONTROL_R => self.ctrl = down,
            keysym::ALT_L | keysym::ALT_R | keysym::ISO_LEVEL3_SHIFT => self.alt = down,
            keysym::SUPER_L | keysym::SUPER_R => self.cmd = down,
            // Meta, on some keyboards.
            0xffe7 | 0xffe8 => self.alt = down,
            _ => return false,
        }
        true
    }
}

/// The bytes for `ks` pressed with `mods` held, in a terminal in `mode`.
pub fn encode(ks: u32, mods: Modifiers, mode: TermMode) -> Vec<u8> {
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let app_keypad = mode.contains(TermMode::APP_KEYPAD);
    // A cursor key: ESC [ A, or ESC O A in application mode, or with
    // modifiers ESC [ 1 ; m A.
    let cursor = |letter: char| -> Vec<u8> {
        if mods.any() {
            format!("\x1b[1;{}{letter}", mods.param()).into_bytes()
        } else if app_cursor {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        }
    };
    // A key that is ESC [ n ~, or with modifiers ESC [ n ; m ~.
    let tilde = |n: u8| -> Vec<u8> {
        if mods.any() {
            format!("\x1b[{n};{}~", mods.param()).into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        }
    };
    let alt = |mut bytes: Vec<u8>| -> Vec<u8> {
        if mods.alt {
            bytes.insert(0, 0x1b);
        }
        bytes
    };
    match ks {
        keysym::RETURN | keysym::KP_ENTER => {
            if ks == keysym::KP_ENTER && app_keypad {
                b"\x1bOM".to_vec()
            } else {
                alt(b"\r".to_vec())
            }
        }
        keysym::BACKSPACE => alt(if mods.ctrl { vec![0x08] } else { vec![0x7f] }),
        keysym::TAB => {
            if mods.shift {
                b"\x1b[Z".to_vec()
            } else {
                alt(b"\t".to_vec())
            }
        }
        keysym::ISO_LEFT_TAB => b"\x1b[Z".to_vec(),
        keysym::ESCAPE => alt(vec![0x1b]),
        keysym::UP | keysym::KP_UP => cursor('A'),
        keysym::DOWN | keysym::KP_DOWN => cursor('B'),
        keysym::RIGHT | keysym::KP_RIGHT => cursor('C'),
        keysym::LEFT | keysym::KP_LEFT => cursor('D'),
        keysym::HOME | keysym::KP_HOME => cursor('H'),
        keysym::END | keysym::KP_END => cursor('F'),
        keysym::INSERT | keysym::KP_INSERT => tilde(2),
        keysym::DELETE | keysym::KP_DELETE => tilde(3),
        keysym::PAGE_UP | keysym::KP_PAGE_UP => tilde(5),
        keysym::PAGE_DOWN | keysym::KP_PAGE_DOWN => tilde(6),
        ks if (keysym::F1..keysym::F1 + 4).contains(&ks) => {
            let letter = (b'P' + (ks - keysym::F1) as u8) as char;
            if mods.any() {
                format!("\x1b[1;{}{letter}", mods.param()).into_bytes()
            } else {
                format!("\x1bO{letter}").into_bytes()
            }
        }
        ks if (keysym::F1 + 4..keysym::F1 + 12).contains(&ks) => {
            // F5..F12: 15, 17, 18, 19, 20, 21, 23, 24.
            const CODES: [u8; 8] = [15, 17, 18, 19, 20, 21, 23, 24];
            tilde(CODES[(ks - keysym::F1 - 4) as usize])
        }
        ks if keysym::is_modifier(ks) => Vec::new(),
        ks => match keysym::char_from_keysym(ks) {
            Some(c) => {
                if mods.ctrl {
                    if let Some(code) = control(c) {
                        return alt(vec![code]);
                    }
                }
                let mut buf = [0u8; 4];
                alt(c.encode_utf8(&mut buf).as_bytes().to_vec())
            }
            None => Vec::new(),
        },
    }
}

/// The control character Ctrl and `c` make, if they make one.
fn control(c: char) -> Option<u8> {
    match c {
        'a'..='z' => Some(c as u8 - b'a' + 1),
        'A'..='Z' => Some(c as u8 - b'A' + 1),
        '@' | ' ' | '2' => Some(0),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '-' | '7' => Some(0x1f),
        '?' | '8' => Some(0x7f),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> Modifiers {
        Modifiers::default()
    }

    #[test]
    fn characters_and_control_characters() {
        let m = TermMode::empty();
        assert_eq!(encode(u32::from('a'), none(), m), b"a");
        assert_eq!(encode(0x0100_0000 | 0x00e9, none(), m), "é".as_bytes());
        let ctrl = Modifiers {
            ctrl: true,
            ..none()
        };
        assert_eq!(encode(u32::from('c'), ctrl, m), [3]);
        assert_eq!(
            encode(u32::from('\\'), ctrl, m),
            [0x1c],
            "rterm's detach key"
        );
        let alt = Modifiers {
            alt: true,
            ..none()
        };
        assert_eq!(encode(u32::from('b'), alt, m), b"\x1bb");
        assert_eq!(encode(keysym::RETURN, none(), m), b"\r");
        assert_eq!(encode(keysym::BACKSPACE, none(), m), [0x7f]);
        assert_eq!(encode(keysym::SHIFT_L, none(), m), b"");
    }

    #[test]
    fn cursor_keys_follow_the_programs_mode_and_modifiers() {
        assert_eq!(encode(keysym::UP, none(), TermMode::empty()), b"\x1b[A");
        assert_eq!(encode(keysym::UP, none(), TermMode::APP_CURSOR), b"\x1bOA");
        let ctrl = Modifiers {
            ctrl: true,
            ..none()
        };
        assert_eq!(encode(keysym::RIGHT, ctrl, TermMode::empty()), b"\x1b[1;5C");
        let shift = Modifiers {
            shift: true,
            ..none()
        };
        assert_eq!(encode(keysym::TAB, shift, TermMode::empty()), b"\x1b[Z");
        assert_eq!(
            encode(keysym::PAGE_UP, none(), TermMode::empty()),
            b"\x1b[5~"
        );
        assert_eq!(
            encode(keysym::DELETE, shift, TermMode::empty()),
            b"\x1b[3;2~"
        );
    }

    #[test]
    fn function_keys() {
        let m = TermMode::empty();
        assert_eq!(encode(keysym::F1, none(), m), b"\x1bOP");
        assert_eq!(encode(keysym::F1 + 4, none(), m), b"\x1b[15~");
        assert_eq!(encode(keysym::F1 + 11, none(), m), b"\x1b[24~");
    }

    #[test]
    fn modifiers_are_tracked_from_their_keys() {
        let mut m = Modifiers::default();
        assert!(m.track(keysym::CONTROL_L, true));
        assert!(m.ctrl);
        assert!(m.track(keysym::SUPER_R, true));
        assert!(m.cmd);
        assert!(!m.track(u32::from('a'), true));
        m.track(keysym::CONTROL_L, false);
        assert!(!m.ctrl);
    }
}

//! Keyboard and pointer input, as RDP sends it.
//!
//! Keys go as the scancodes of the physical keys pressed (PC/AT set 1, an
//! extended key with `0xE0` in the high byte), so Windows applies its own
//! keyboard layout to them, exactly as it would to a keyboard plugged into
//! the computer. Text that comes from no key -- an on-screen keyboard, an
//! input method, a paste typed out -- goes as Unicode characters instead.
//! The table follows the one IronRDP's web client and WRHS use, keyed by
//! the W3C `KeyboardEvent.code` names, which winit's `KeyCode` and the
//! browser share; iOS's HID usages map onto the same names.

/// A mouse button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    Left,
    Middle,
    Right,
    /// Back.
    X1,
    /// Forward.
    X2,
}

/// One piece of input for the remote desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// A physical key, by scancode.
    Key {
        scancode: u16,
        down: bool,
    },
    /// Characters typed with no key behind them.
    Text(String),
    /// The pointer, in desktop pixels.
    PointerMove {
        x: u16,
        y: u16,
    },
    Button {
        button: Button,
        down: bool,
    },
    /// Wheel movement in Windows' units: 120 is one notch. Positive
    /// `vertical` scrolls up (away from the user), positive `horizontal`
    /// scrolls right.
    Wheel {
        vertical: i16,
        horizontal: i16,
    },
    /// The local lock keys' state, sent when the window gains focus so the
    /// computer's agree with the keyboard's lights.
    Locks {
        caps: bool,
        num: bool,
        scroll: bool,
    },
    /// Release every key and button held, as when the window loses focus
    /// with a key down.
    ReleaseAll,
}

/// Scancodes the client sends of its own accord.
pub mod scancode {
    pub const CONTROL: u16 = 0x1d;
    pub const ALT: u16 = 0x38;
    pub const SHIFT: u16 = 0x2a;
    pub const DELETE: u16 = 0xe053;
    pub const WINDOWS: u16 = 0xe05b;
    pub const TAB: u16 = 0x0f;
    pub const ESCAPE: u16 = 0x01;
}

/// The scancode of the key a W3C `KeyboardEvent.code` (or winit `KeyCode`)
/// names.
pub fn scancode_for_code(code: &str) -> Option<u16> {
    let code = match code {
        // Older Firefox, and winit, name some keys differently.
        "OSLeft" | "SuperLeft" => "MetaLeft",
        "OSRight" | "SuperRight" => "MetaRight",
        "VolumeMute" => "AudioVolumeMute",
        "VolumeDown" => "AudioVolumeDown",
        "VolumeUp" => "AudioVolumeUp",
        other => other,
    };
    CODES
        .iter()
        .find(|(name, _)| *name == code)
        .map(|&(_, scancode)| scancode)
}

/// The scancode of a USB HID keyboard usage (page 7), as iOS reports keys
/// from a hardware keyboard.
pub fn scancode_for_hid_usage(usage: u16) -> Option<u16> {
    scancode_for_code(code_for_hid_usage(usage)?)
}

/// The W3C `KeyboardEvent.code` name of a USB HID keyboard usage (page 7).
pub fn code_for_hid_usage(usage: u16) -> Option<&'static str> {
    let code = match usage {
        0x04..=0x1d => {
            const LETTERS: [&str; 26] = [
                "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ",
                "KeyK", "KeyL", "KeyM", "KeyN", "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT",
                "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ",
            ];
            LETTERS[usize::from(usage - 0x04)]
        }
        0x1e..=0x27 => {
            const DIGITS: [&str; 10] = [
                "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8",
                "Digit9", "Digit0",
            ];
            DIGITS[usize::from(usage - 0x1e)]
        }
        0x28 => "Enter",
        0x29 => "Escape",
        0x2a => "Backspace",
        0x2b => "Tab",
        0x2c => "Space",
        0x2d => "Minus",
        0x2e => "Equal",
        0x2f => "BracketLeft",
        0x30 => "BracketRight",
        // The non-US "#~" key sits where the backslash does and shares its
        // scancode.
        0x31 | 0x32 => "Backslash",
        0x33 => "Semicolon",
        0x34 => "Quote",
        0x35 => "Backquote",
        0x36 => "Comma",
        0x37 => "Period",
        0x38 => "Slash",
        0x39 => "CapsLock",
        0x3a..=0x45 => {
            const F: [&str; 12] = [
                "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
            ];
            F[usize::from(usage - 0x3a)]
        }
        0x46 => "PrintScreen",
        0x47 => "ScrollLock",
        0x48 => "Pause",
        0x49 => "Insert",
        0x4a => "Home",
        0x4b => "PageUp",
        0x4c => "Delete",
        0x4d => "End",
        0x4e => "PageDown",
        0x4f => "ArrowRight",
        0x50 => "ArrowLeft",
        0x51 => "ArrowDown",
        0x52 => "ArrowUp",
        0x53 => "NumLock",
        0x54 => "NumpadDivide",
        0x55 => "NumpadMultiply",
        0x56 => "NumpadSubtract",
        0x57 => "NumpadAdd",
        0x58 => "NumpadEnter",
        0x59..=0x61 => {
            const PAD: [&str; 9] = [
                "Numpad1", "Numpad2", "Numpad3", "Numpad4", "Numpad5", "Numpad6", "Numpad7",
                "Numpad8", "Numpad9",
            ];
            PAD[usize::from(usage - 0x59)]
        }
        0x62 => "Numpad0",
        0x63 => "NumpadDecimal",
        0x64 => "IntlBackslash",
        0x65 => "ContextMenu",
        0x66 => "Power",
        0x67 => "NumpadEqual",
        0x68..=0x73 => {
            const F: [&str; 12] = [
                "F13", "F14", "F15", "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24",
            ];
            F[usize::from(usage - 0x68)]
        }
        0x7f => "AudioVolumeMute",
        0x80 => "AudioVolumeUp",
        0x81 => "AudioVolumeDown",
        0x85 => "NumpadComma",
        0x87 => "IntlRo",
        0x88 => "KanaMode",
        0x89 => "IntlYen",
        0x8a => "Convert",
        0x8b => "NonConvert",
        0x90 => "Lang1",
        0x91 => "Lang2",
        0xe0 => "ControlLeft",
        0xe1 => "ShiftLeft",
        0xe2 => "AltLeft",
        0xe3 => "MetaLeft",
        0xe4 => "ControlRight",
        0xe5 => "ShiftRight",
        0xe6 => "AltRight",
        0xe7 => "MetaRight",
        _ => return None,
    };
    Some(code)
}

/// Ctrl+Alt+Del, which Windows answers with its security screen.
pub fn ctrl_alt_del() -> Vec<Input> {
    let keys = [scancode::CONTROL, scancode::ALT, scancode::DELETE];
    let press = keys.iter().map(|&scancode| Input::Key {
        scancode,
        down: true,
    });
    let release = keys.iter().rev().map(|&scancode| Input::Key {
        scancode,
        down: false,
    });
    press.chain(release).collect()
}

const CODES: &[(&str, u16)] = &[
    ("Escape", 0x01),
    ("Digit1", 0x02),
    ("Digit2", 0x03),
    ("Digit3", 0x04),
    ("Digit4", 0x05),
    ("Digit5", 0x06),
    ("Digit6", 0x07),
    ("Digit7", 0x08),
    ("Digit8", 0x09),
    ("Digit9", 0x0a),
    ("Digit0", 0x0b),
    ("Minus", 0x0c),
    ("Equal", 0x0d),
    ("Backspace", 0x0e),
    ("Tab", 0x0f),
    ("KeyQ", 0x10),
    ("KeyW", 0x11),
    ("KeyE", 0x12),
    ("KeyR", 0x13),
    ("KeyT", 0x14),
    ("KeyY", 0x15),
    ("KeyU", 0x16),
    ("KeyI", 0x17),
    ("KeyO", 0x18),
    ("KeyP", 0x19),
    ("BracketLeft", 0x1a),
    ("BracketRight", 0x1b),
    ("Enter", 0x1c),
    ("ControlLeft", 0x1d),
    ("KeyA", 0x1e),
    ("KeyS", 0x1f),
    ("KeyD", 0x20),
    ("KeyF", 0x21),
    ("KeyG", 0x22),
    ("KeyH", 0x23),
    ("KeyJ", 0x24),
    ("KeyK", 0x25),
    ("KeyL", 0x26),
    ("Semicolon", 0x27),
    ("Quote", 0x28),
    ("Backquote", 0x29),
    ("ShiftLeft", 0x2a),
    ("Backslash", 0x2b),
    ("KeyZ", 0x2c),
    ("KeyX", 0x2d),
    ("KeyC", 0x2e),
    ("KeyV", 0x2f),
    ("KeyB", 0x30),
    ("KeyN", 0x31),
    ("KeyM", 0x32),
    ("Comma", 0x33),
    ("Period", 0x34),
    ("Slash", 0x35),
    ("ShiftRight", 0x36),
    ("NumpadMultiply", 0x37),
    ("AltLeft", 0x38),
    ("Space", 0x39),
    ("CapsLock", 0x3a),
    ("F1", 0x3b),
    ("F2", 0x3c),
    ("F3", 0x3d),
    ("F4", 0x3e),
    ("F5", 0x3f),
    ("F6", 0x40),
    ("F7", 0x41),
    ("F8", 0x42),
    ("F9", 0x43),
    ("F10", 0x44),
    ("ScrollLock", 0x46),
    ("Numpad7", 0x47),
    ("Numpad8", 0x48),
    ("Numpad9", 0x49),
    ("NumpadSubtract", 0x4a),
    ("Numpad4", 0x4b),
    ("Numpad5", 0x4c),
    ("Numpad6", 0x4d),
    ("NumpadAdd", 0x4e),
    ("Numpad1", 0x4f),
    ("Numpad2", 0x50),
    ("Numpad3", 0x51),
    ("Numpad0", 0x52),
    ("NumpadDecimal", 0x53),
    ("IntlBackslash", 0x56),
    ("F11", 0x57),
    ("F12", 0x58),
    ("NumpadEqual", 0x59),
    ("F13", 0x64),
    ("F14", 0x65),
    ("F15", 0x66),
    ("F16", 0x67),
    ("F17", 0x68),
    ("F18", 0x69),
    ("F19", 0x6a),
    ("F20", 0x6b),
    ("F21", 0x6c),
    ("F22", 0x6d),
    ("F23", 0x6e),
    ("KanaMode", 0x70),
    ("Lang2", 0x71),
    ("Lang1", 0x72),
    ("IntlRo", 0x73),
    ("F24", 0x76),
    ("Lang4", 0x77),
    ("Lang3", 0x78),
    ("Convert", 0x79),
    ("NonConvert", 0x7b),
    ("IntlYen", 0x7d),
    ("NumpadComma", 0x7e),
    // Extended keys.
    ("Undo", 0xe008),
    ("Paste", 0xe00a),
    ("MediaTrackPrevious", 0xe010),
    ("Cut", 0xe017),
    ("Copy", 0xe018),
    ("MediaTrackNext", 0xe019),
    ("NumpadEnter", 0xe01c),
    ("ControlRight", 0xe01d),
    ("AudioVolumeMute", 0xe020),
    ("LaunchApp2", 0xe021),
    ("MediaPlayPause", 0xe022),
    ("MediaStop", 0xe024),
    ("Eject", 0xe02c),
    ("AudioVolumeDown", 0xe02e),
    ("AudioVolumeUp", 0xe030),
    ("BrowserHome", 0xe032),
    ("NumpadDivide", 0xe035),
    ("PrintScreen", 0xe037),
    ("AltRight", 0xe038),
    ("Help", 0xe03b),
    ("NumLock", 0xe045),
    ("Pause", 0xe046),
    ("Home", 0xe047),
    ("ArrowUp", 0xe048),
    ("PageUp", 0xe049),
    ("ArrowLeft", 0xe04b),
    ("ArrowRight", 0xe04d),
    ("End", 0xe04f),
    ("ArrowDown", 0xe050),
    ("PageDown", 0xe051),
    ("Insert", 0xe052),
    ("Delete", 0xe053),
    ("MetaLeft", 0xe05b),
    ("MetaRight", 0xe05c),
    ("ContextMenu", 0xe05d),
    ("Power", 0xe05e),
    ("Sleep", 0xe05f),
    ("WakeUp", 0xe063),
    ("BrowserSearch", 0xe065),
    ("BrowserFavorites", 0xe066),
    ("BrowserRefresh", 0xe067),
    ("BrowserStop", 0xe068),
    ("BrowserForward", 0xe069),
    ("BrowserBack", 0xe06a),
    ("LaunchApp1", 0xe06b),
    ("LaunchMail", 0xe06c),
    ("MediaSelect", 0xe06d),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_map_to_their_set_one_scancodes() {
        assert_eq!(scancode_for_code("KeyA"), Some(0x1e));
        assert_eq!(scancode_for_code("Enter"), Some(0x1c));
        assert_eq!(
            scancode_for_code("NumpadEnter"),
            Some(0xe01c),
            "the keypad's is extended"
        );
        assert_eq!(scancode_for_code("ArrowUp"), Some(0xe048));
        assert_eq!(
            scancode_for_code("SuperLeft"),
            Some(0xe05b),
            "winit's name for the Windows key"
        );
        assert_eq!(scancode_for_code("MetaRight"), Some(0xe05c));
        assert_eq!(scancode_for_code("NoSuchKey"), None);
    }

    #[test]
    fn every_name_is_in_the_table_once() {
        for (i, (name, code)) in CODES.iter().enumerate() {
            assert!(CODES[..i].iter().all(|(n, _)| n != name), "{name} twice");
            assert!(CODES[..i].iter().all(|(_, c)| c != code), "{code:#x} twice");
        }
    }

    #[test]
    fn hid_usages_reach_the_same_keys() {
        assert_eq!(scancode_for_hid_usage(0x04), scancode_for_code("KeyA"));
        assert_eq!(scancode_for_hid_usage(0x1d), scancode_for_code("KeyZ"));
        assert_eq!(scancode_for_hid_usage(0x1e), scancode_for_code("Digit1"));
        assert_eq!(scancode_for_hid_usage(0x27), scancode_for_code("Digit0"));
        assert_eq!(scancode_for_hid_usage(0x3a), Some(0x3b), "F1");
        assert_eq!(scancode_for_hid_usage(0x45), Some(0x58), "F12");
        assert_eq!(scancode_for_hid_usage(0x52), Some(0xe048), "up");
        assert_eq!(scancode_for_hid_usage(0x58), Some(0xe01c), "keypad Enter");
        assert_eq!(scancode_for_hid_usage(0x62), Some(0x52), "keypad 0");
        assert_eq!(
            scancode_for_hid_usage(0xe3),
            Some(0xe05b),
            "left GUI is the Windows key"
        );
        assert_eq!(scancode_for_hid_usage(0xe6), Some(0xe038), "right Alt");
        assert_eq!(scancode_for_hid_usage(0x01), None);
        // Every usage that maps at all maps to a real key.
        for usage in 0..=0xff {
            if let Some(code) = scancode_for_hid_usage(usage) {
                assert!(CODES.iter().any(|&(_, c)| c == code), "{usage:#x}");
            }
        }
    }

    #[test]
    fn ctrl_alt_del_presses_then_releases_in_reverse() {
        let keys = ctrl_alt_del();
        assert_eq!(keys.len(), 6);
        assert_eq!(
            keys[0],
            Input::Key {
                scancode: scancode::CONTROL,
                down: true
            }
        );
        assert_eq!(
            keys[2],
            Input::Key {
                scancode: scancode::DELETE,
                down: true
            }
        );
        assert_eq!(
            keys[3],
            Input::Key {
                scancode: scancode::DELETE,
                down: false
            }
        );
        assert_eq!(
            keys[5],
            Input::Key {
                scancode: scancode::CONTROL,
                down: false
            }
        );
    }
}

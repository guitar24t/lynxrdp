//! Hardware keys to X keysyms.
//!
//! iOS reports a hardware keyboard's keys as USB HID usages (page 7,
//! `UIKeyboardHIDUsage`), and Android's are mapped to the same codes by the
//! app, so this table is shared. It covers the keys that produce no character
//! of their own -- arrows, function keys, modifiers, editing keys, the keypad
//! -- and the printable keys of a US layout as a fallback. The apps send a
//! printable key as the character the system says it produced, which follows
//! the user's own layout ([`crate::keysym_for_character`]), and use this table
//! only when there is no character, as the desktop client does with winit's
//! logical keys.

/// The X keysym for HID usage `usage` on page 7, if there is one.
pub fn keysym_for_hid_usage(usage: u32) -> Option<u32> {
    let ks = match usage {
        // Letters a-z.
        0x04..=0x1D => 0x61 + (usage - 0x04),
        // 1-9, then 0.
        0x1E..=0x26 => 0x31 + (usage - 0x1E),
        0x27 => 0x30,
        0x28 => 0xff0d, // Return
        0x29 => 0xff1b, // Escape
        0x2A => 0xff08, // BackSpace
        0x2B => 0xff09, // Tab
        0x2C => 0x20,   // space
        0x2D => 0x2d,   // minus
        0x2E => 0x3d,   // equal
        0x2F => 0x5b,   // bracketleft
        0x30 => 0x5d,   // bracketright
        0x31 => 0x5c,   // backslash
        0x32 => 0x23,   // non-US # (numbersign)
        0x33 => 0x3b,   // semicolon
        0x34 => 0x27,   // apostrophe
        0x35 => 0x60,   // grave
        0x36 => 0x2c,   // comma
        0x37 => 0x2e,   // period
        0x38 => 0x2f,   // slash
        0x39 => 0xffe5, // Caps_Lock
        // F1-F12.
        0x3A..=0x45 => 0xffbe + (usage - 0x3A),
        0x46 => 0xff61, // Print
        0x47 => 0xff14, // Scroll_Lock
        0x48 => 0xff13, // Pause
        0x49 => 0xff63, // Insert
        0x4A => 0xff50, // Home
        0x4B => 0xff55, // Prior (Page Up)
        0x4C => 0xffff, // Delete
        0x4D => 0xff57, // End
        0x4E => 0xff56, // Next (Page Down)
        0x4F => 0xff53, // Right
        0x50 => 0xff51, // Left
        0x51 => 0xff54, // Down
        0x52 => 0xff52, // Up
        0x53 => 0xff7f, // Num_Lock
        0x54 => 0xffaf, // KP_Divide
        0x55 => 0xffaa, // KP_Multiply
        0x56 => 0xffad, // KP_Subtract
        0x57 => 0xffab, // KP_Add
        0x58 => 0xff8d, // KP_Enter
        // KP_1-KP_9, then KP_0.
        0x59..=0x61 => 0xffb1 + (usage - 0x59),
        0x62 => 0xffb0,
        0x63 => 0xffae, // KP_Decimal
        0x64 => 0x3c,   // non-US \ (less, on ISO layouts)
        0x65 => 0xff67, // Menu (Application)
        0x67 => 0xffbd, // KP_Equal
        // F13-F24.
        0x68..=0x73 => 0xffca + (usage - 0x68),
        0xE0 => 0xffe3, // Control_L
        0xE1 => 0xffe1, // Shift_L
        0xE2 => 0xffe9, // Alt_L
        0xE3 => 0xffeb, // Super_L (Command / Windows)
        0xE4 => 0xffe4, // Control_R
        0xE5 => 0xffe2, // Shift_R
        0xE6 => 0xffea, // Alt_R
        0xE7 => 0xffec, // Super_R
        _ => return None,
    };
    Some(ks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_line_up_with_their_keysyms() {
        assert_eq!(keysym_for_hid_usage(0x04), Some('a' as u32));
        assert_eq!(keysym_for_hid_usage(0x1D), Some('z' as u32));
        assert_eq!(keysym_for_hid_usage(0x1E), Some('1' as u32));
        assert_eq!(keysym_for_hid_usage(0x26), Some('9' as u32));
        assert_eq!(keysym_for_hid_usage(0x27), Some('0' as u32));
        assert_eq!(keysym_for_hid_usage(0x3A), Some(0xffbe), "F1");
        assert_eq!(keysym_for_hid_usage(0x45), Some(0xffc9), "F12");
        assert_eq!(keysym_for_hid_usage(0x59), Some(0xffb1), "KP_1");
        assert_eq!(keysym_for_hid_usage(0x61), Some(0xffb9), "KP_9");
        assert_eq!(keysym_for_hid_usage(0x62), Some(0xffb0), "KP_0");
        assert_eq!(keysym_for_hid_usage(0x68), Some(0xffca), "F13");
        assert_eq!(keysym_for_hid_usage(0x73), Some(0xffd5), "F24");
    }

    #[test]
    fn modifiers_are_modifiers() {
        for usage in 0xE0..=0xE7 {
            let ks = keysym_for_hid_usage(usage).unwrap();
            assert!(
                lynxrdp_proto::keysym::is_modifier(ks),
                "{usage:#x} -> {ks:#x}"
            );
        }
    }

    #[test]
    fn unknown_usages_are_none() {
        for usage in [0x00, 0x01, 0x03, 0x66, 0x74, 0xDF, 0xE8, 0xFFFF] {
            assert_eq!(keysym_for_hid_usage(usage), None, "{usage:#x}");
        }
    }
}

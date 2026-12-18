import UIKit

/// Hardware keyboard keys to X keysyms.
///
/// A key that types a character is sent as that character, ignoring
/// modifiers -- so it follows the user's own keyboard layout, and Shift,
/// Control and the rest go as keys of their own, the way the desktop client
/// sends them. A key that types nothing (arrows, function keys, Return,
/// modifiers) is looked up by its HID usage in the Rust core's table.
enum KeyMapping {
    static func keysym(for key: UIKey) -> UInt32? {
        keysym(usage: UInt32(key.keyCode.rawValue), character: key.charactersIgnoringModifiers)
    }

    /// The decision, apart from `UIKey`, so it can be tested.
    static func keysym(usage: UInt32, character: String) -> UInt32? {
        if isNonPrinting(usage) {
            return keysymForHidUsage(usage: usage)
        }
        if character.count == 1, let scalar = character.unicodeScalars.first,
           !CharacterSet.controlCharacters.contains(scalar),
           let ks = keysymForCharacter(text: character) {
            return ks
        }
        return keysymForHidUsage(usage: usage)
    }

    /// Keys whose `charactersIgnoringModifiers` is not a character to send:
    /// Return, Escape, Backspace, Tab, Caps Lock and everything from the
    /// function keys through the keypad's Num Lock, keypad Enter, Menu, F13
    /// on, and the modifiers.
    static func isNonPrinting(_ usage: UInt32) -> Bool {
        switch usage {
        case 0x28...0x2B, 0x39...0x53, 0x58, 0x65, 0x67...0x73, 0xE0...0xE7:
            return true
        default:
            return false
        }
    }
}

/// X keysyms the accessory bar sends.
enum Keysym {
    static let escape: UInt32 = 0xff1b
    static let tab: UInt32 = 0xff09
    static let backspace: UInt32 = 0xff08
    static let returnKey: UInt32 = 0xff0d
    static let left: UInt32 = 0xff51
    static let up: UInt32 = 0xff52
    static let right: UInt32 = 0xff53
    static let down: UInt32 = 0xff54
    static let controlL: UInt32 = 0xffe3
    static let altL: UInt32 = 0xffe9
    static let superL: UInt32 = 0xffeb
    static let shiftL: UInt32 = 0xffe1

    static func function(_ n: UInt32) -> UInt32 { 0xffbe + (n - 1) }
}

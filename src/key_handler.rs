// Boshiamy key mappings and IME keystroke handler

/// Maximum number of root characters accepted in one composition.
pub const MAX_COMPOSITION_LEN: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    None,
    EatOnly,
    AddChar(char),
    Backspace,
    Space,
    CommitCandidate(usize), // Selection index 0..9
    PrevPage,
    NextPage,
    Escape,
    ToggleImeMode, // Shift or hotkey toggle
}

/// Punctuation keys that are valid Boshiamy root characters.
pub fn is_root_punctuation(c: char) -> bool {
    matches!(c, ',' | '.' | ';' | '\'' | '[' | ']')
}

fn fallback_punctuation(vk: u32, shift_down: bool) -> Option<char> {
    match vk {
        0xBC => Some(if shift_down { '<' } else { ',' }),
        0xBE => Some(if shift_down { '>' } else { '.' }),
        0xBA => Some(if shift_down { ':' } else { ';' }),
        0xDE => Some(if shift_down { '"' } else { '\'' }),
        0xDB => Some(if shift_down { '{' } else { '[' }),
        0xDD => Some(if shift_down { '}' } else { ']' }),
        _ => None,
    }
}

fn is_printable_char(ch: char) -> bool {
    !ch.is_control() && !ch.is_whitespace()
}

/// Convert virtual key, produced character and modifier state into a Boshiamy action.
///
/// `ch` should be the character actually produced by the current keyboard layout
/// (for example from `ToUnicodeEx` on Windows or the XKB keysym on Wayland).
/// `vk == 0` is used on non-Windows backends when only a character is known.
pub fn classify_key(
    vk: u32,
    ch: char,
    ctrl_down: bool,
    alt_down: bool,
    shift_down: bool,
    is_composing: bool,
    has_candidates: bool,
) -> KeyAction {
    // If Ctrl or Alt is held, do not process IME keystrokes
    if ctrl_down || alt_down {
        return KeyAction::None;
    }

    let active = is_composing || has_candidates;

    match vk {
        0x10 => KeyAction::None, // VK_SHIFT is handled as a preserved key
        0x1B => {
            // VK_ESCAPE
            if active {
                KeyAction::Escape
            } else {
                KeyAction::None
            }
        }
        0x08 => {
            // VK_BACK
            if is_composing {
                KeyAction::Backspace
            } else {
                KeyAction::None
            }
        }
        0x20 => {
            // VK_SPACE
            if active {
                KeyAction::Space
            } else {
                KeyAction::None
            }
        }
        0x21 => {
            // VK_PRIOR (Page Up)
            if has_candidates {
                KeyAction::PrevPage
            } else {
                KeyAction::None
            }
        }
        0x22 => {
            // VK_NEXT (Page Down)
            if has_candidates {
                KeyAction::NextPage
            } else {
                KeyAction::None
            }
        }
        // Enter, Tab, Home/End, arrows, Insert, Delete: never let them mutate the
        // document while a composition is active.
        0x09 | 0x0D | 0x23..=0x28 | 0x2D | 0x2E => {
            if active {
                KeyAction::EatOnly
            } else {
                KeyAction::None
            }
        }
        // Number selection: main row '1'..='9', '0' (only when the key actually produces a digit)
        0x30..=0x39 => {
            let produces_digit = ch.is_ascii_digit() || ch == '\0';
            let idx = match vk {
                0x30 => 9,
                other => (other - 0x31) as usize,
            };
            if has_candidates && produces_digit {
                KeyAction::CommitCandidate(idx)
            } else if active {
                KeyAction::EatOnly
            } else {
                KeyAction::None
            }
        }
        // Numpad digits
        0x60..=0x69 => {
            let n = (vk - 0x60) as usize;
            let idx = if n == 0 { 9 } else { n - 1 };
            if has_candidates {
                KeyAction::CommitCandidate(idx)
            } else if active {
                KeyAction::EatOnly
            } else {
                KeyAction::None
            }
        }
        // Other numpad operators
        0x6A..=0x6F => {
            if active {
                KeyAction::EatOnly
            } else {
                KeyAction::None
            }
        }
        // Boshiamy root letters: A-Z (case-insensitive, follows layout-produced character)
        0x41..=0x5A => {
            let lower = if ch.is_ascii_alphabetic() {
                ch.to_ascii_lowercase()
            } else {
                (b'a' + (vk - 0x41) as u8) as char
            };
            KeyAction::AddChar(lower)
        }
        // OEM punctuation keys
        0xBA | 0xBB | 0xBC | 0xBD | 0xBE | 0xBF | 0xC0 | 0xDB | 0xDC | 0xDD | 0xDE => {
            let produced = if ch != '\0' && !ch.is_control() {
                Some(ch)
            } else {
                fallback_punctuation(vk, shift_down)
            };
            match produced {
                Some(c) if is_root_punctuation(c) => KeyAction::AddChar(c),
                Some(c) if c.is_ascii_alphabetic() => KeyAction::AddChar(c.to_ascii_lowercase()),
                _ => {
                    // Shifted symbols or non-root punctuation: don't leak into the document
                    // while composing, otherwise let the application handle them.
                    if active {
                        KeyAction::EatOnly
                    } else {
                        KeyAction::None
                    }
                }
            }
        }
        // Unknown VK (e.g. character-only backends): accept root punctuation / letters by character
        0 => {
            if ch.is_ascii_alphabetic() {
                KeyAction::AddChar(ch.to_ascii_lowercase())
            } else if is_root_punctuation(ch) {
                KeyAction::AddChar(ch)
            } else if active && is_printable_char(ch) {
                KeyAction::EatOnly
            } else {
                KeyAction::None
            }
        }
        // Any other key that produces printable text must not leak while composing
        _ => {
            if active && is_printable_char(ch) {
                KeyAction::EatOnly
            } else {
                KeyAction::None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_classify_key() {
        assert_eq!(
            classify_key(0x41, 'A', false, false, false, false, false),
            KeyAction::AddChar('a')
        );
        assert_eq!(
            classify_key(0x41, '\0', false, false, false, false, false),
            KeyAction::AddChar('a')
        );
        assert_eq!(
            classify_key(0xBC, '\0', false, false, false, false, false),
            KeyAction::AddChar(',')
        );
        assert_eq!(
            classify_key(0x20, ' ', false, false, false, true, true),
            KeyAction::Space
        );
        assert_eq!(
            classify_key(0x08, '\x08', false, false, false, true, false),
            KeyAction::Backspace
        );
        assert_eq!(
            classify_key(0x31, '1', false, false, false, true, true),
            KeyAction::CommitCandidate(0)
        );
        assert_eq!(
            classify_key(0x31, '1', false, false, false, true, false),
            KeyAction::EatOnly
        );
        assert_eq!(
            classify_key(0x30, '0', false, false, false, true, true),
            KeyAction::CommitCandidate(9)
        );
        assert_eq!(
            classify_key(0x41, 'A', true, false, false, true, false),
            KeyAction::None
        );
    }

    #[test]
    fn test_shifted_digit_and_symbols_do_not_select_candidates() {
        // Shift+1 produces '!' - must not commit candidate 1
        assert_eq!(
            classify_key(0x31, '!', false, false, true, true, true),
            KeyAction::EatOnly
        );
        // When not composing, shifted digits pass through to the application
        assert_eq!(
            classify_key(0x31, '!', false, false, true, false, false),
            KeyAction::None
        );
        // Shift+; produces ':'
        assert_eq!(
            classify_key(0xBA, ':', false, false, true, false, false),
            KeyAction::None
        );
        assert_eq!(
            classify_key(0xBA, ':', false, false, true, true, true),
            KeyAction::EatOnly
        );
        // Plain ';' is a Boshiamy root
        assert_eq!(
            classify_key(0xBA, ';', false, false, false, false, false),
            KeyAction::AddChar(';')
        );
    }

    #[test]
    fn test_azerty_digit_with_shift_still_selects_candidate() {
        // On AZERTY, producing '1' requires Shift; the produced character decides.
        assert_eq!(
            classify_key(0x31, '1', false, false, true, true, true),
            KeyAction::CommitCandidate(0)
        );
    }

    #[test]
    fn test_navigation_and_text_are_eaten_while_composing() {
        for vk in [0x0D, 0x09, 0x25, 0x26, 0x27, 0x28, 0x2E, 0x23, 0x24, 0x2D] {
            assert_eq!(
                classify_key(vk, '\0', false, false, false, true, true),
                KeyAction::EatOnly,
                "vk {vk:#x} should be eaten while composing"
            );
            assert_eq!(
                classify_key(vk, '\0', false, false, false, false, false),
                KeyAction::None,
                "vk {vk:#x} should pass through when not composing"
            );
        }
        // Non-root punctuation from a layout (e.g. minus) is eaten while composing
        assert_eq!(
            classify_key(0xBD, '-', false, false, false, true, true),
            KeyAction::EatOnly
        );
        assert_eq!(
            classify_key(0xBD, '-', false, false, false, false, false),
            KeyAction::None
        );
    }

    #[test]
    fn test_numpad_digits_select_candidates() {
        assert_eq!(
            classify_key(0x61, '1', false, false, false, true, true),
            KeyAction::CommitCandidate(0)
        );
        assert_eq!(
            classify_key(0x60, '0', false, false, false, true, true),
            KeyAction::CommitCandidate(9)
        );
        assert_eq!(
            classify_key(0x61, '1', false, false, false, true, false),
            KeyAction::EatOnly
        );
        assert_eq!(
            classify_key(0x61, '1', false, false, false, false, false),
            KeyAction::None
        );
    }

    #[test]
    fn test_layout_letter_on_official_oem_key() {
        // e.g. German layout: the key at VK_OEM_1 position produces 'ö' (not ASCII) -> not a root
        assert_eq!(
            classify_key(0xBA, 'ö', false, false, false, false, false),
            KeyAction::None
        );
    }
}

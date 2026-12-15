// Cross-platform IME runner using imekit

use std::collections::HashSet;

use crate::composition::{CompositionEngine, CompositionResult};
use imekit::{InputMethod, InputMethodEvent, KeyState};

pub struct ImekitRunner {
    pub im: InputMethod,
    pub engine: CompositionEngine,
    /// Keycodes whose press was forwarded to the client; their release must be forwarded too.
    forwarded_presses: HashSet<u32>,
}

impl ImekitRunner {
    pub fn new() -> Result<Self, imekit::Error> {
        #[allow(unused_mut)]
        let mut im = InputMethod::new()?;

        #[cfg(target_os = "linux")]
        {
            if let InputMethod::Wayland(ref mut wim) = im {
                if let Err(e) = wim.grab_keyboard() {
                    eprintln!("[NoneIME] Wayland keyboard grab failed: {}", e);
                } else {
                    println!("[NoneIME] Wayland keyboard grab activated successfully.");
                }
            }
        }

        Ok(Self {
            im,
            engine: CompositionEngine::new(),
            forwarded_presses: HashSet::new(),
        })
    }

    /// Update preedit text in the IME based on the composition engine state
    pub fn update_preedit(&self, serial: u32) -> Result<(), imekit::Error> {
        if self.engine.is_composing() {
            let mut preedit_display = self.engine.composition_buffer_display();

            if self.engine.has_candidates() {
                preedit_display.push(' ');
                let cands = self.engine.current_page_candidates();
                for (i, cand) in cands.iter().enumerate() {
                    let num = (i + 1) % 10;
                    preedit_display.push_str(&format!("{}.{} ", num, cand.value));
                }
                let total_pages = self.engine.page_count();
                if total_pages > 1 {
                    preedit_display.push_str(&format!(
                        "[{}/{}]",
                        self.engine.current_page + 1,
                        total_pages
                    ));
                }
            }

            let len = preedit_display.chars().count() as i32;
            self.im.set_preedit_string(&preedit_display, len, len)?;
            self.im.commit(serial)?;
        } else {
            self.im.set_preedit_string("", 0, 0)?;
            self.im.commit(serial)?;
        }
        Ok(())
    }

    /// Commit candidate text to the client
    pub fn commit_text(&mut self, text: &str, serial: u32) -> Result<(), imekit::Error> {
        self.im.commit_string(text)?;
        self.im.commit(serial)?;
        self.engine.clear();
        self.im.set_preedit_string("", 0, 0)?;
        self.im.commit(serial)?;
        Ok(())
    }

    /// Forward a key event to the focused application on backends where that is needed
    /// (currently Wayland with a grabbed keyboard). Returns true if it was forwarded.
    fn forward_key_to_client(&mut self, keycode: u32, state: KeyState) -> bool {
        #[cfg(target_os = "linux")]
        {
            if let InputMethod::Wayland(ref wim) = self.im {
                if wim.forward_key(keycode, state).is_ok() {
                    if state == KeyState::Pressed {
                        self.forwarded_presses.insert(keycode);
                    }
                    return true;
                }
                return false;
            }
        }
        let _ = (keycode, state);
        false
    }

    /// Characters that would insert text into the document. While composing, these must
    /// not be forwarded to the application even if they are not Boshiamy root keys.
    fn is_text_keysym(keysym: u32) -> bool {
        (0x0020..=0x007e).contains(&keysym)
            || (0x00a0..=0x00ff).contains(&keysym)
            || keysym >= 0x0100_0000
    }

    /// Map XKB keysym to Windows-style VK code and produced character
    pub fn map_keysym_to_vk(keysym: u32) -> (u32, char) {
        match keysym {
            // Escape
            0xff1b => (0x1B, '\x1B'),
            // BackSpace
            0xff08 => (0x08, '\x08'),
            // Tab
            0xff09 => (0x09, '\t'),
            // Return / KP_Enter
            0xff0d | 0xff8d => (0x0D, '\r'),
            // Space
            0x0020 => (0x20, ' '),
            // Prior / Page_Up
            0xff55 => (0x21, '\0'),
            // Next / Page_Down
            0xff56 => (0x22, '\0'),
            // End
            0xff57 => (0x23, '\0'),
            // Home
            0xff50 => (0x24, '\0'),
            // Arrows
            0xff51 => (0x25, '\0'),
            0xff52 => (0x26, '\0'),
            0xff53 => (0x27, '\0'),
            0xff54 => (0x28, '\0'),
            // Insert
            0xff63 => (0x2D, '\0'),
            // Delete
            0xffff => (0x2E, '\0'),
            // Keypad digits
            0xffb0..=0xffb9 => {
                let vk = 0x60 + (keysym - 0xffb0);
                let ch = (b'0' + (keysym - 0xffb0) as u8) as char;
                (vk, ch)
            }
            // Keypad operators
            0xffae | 0xff9f => (0x6E, '.'),
            0xffaf => (0x6F, '/'),
            0xffaa => (0x6A, '*'),
            0xffab => (0x6B, '+'),
            0xffad => (0x6D, '-'),
            // Numbers 0..9
            0x0030..=0x0039 => {
                let code = keysym;
                (code, (keysym as u8) as char)
            }
            // Lowercase a..z
            0x0061..=0x007a => {
                let vk = 0x41 + (keysym - 0x0061);
                (vk, (keysym as u8) as char)
            }
            // Uppercase A..Z
            0x0041..=0x005a => {
                let vk = keysym;
                (vk, (keysym as u8) as char)
            }
            // Punctuation (unshifted and shifted ASCII variants)
            0x002c => (0xBC, ','),
            0x003c => (0xBC, '<'),
            0x002e => (0xBE, '.'),
            0x003e => (0xBE, '>'),
            0x003b => (0xBA, ';'),
            0x003a => (0xBA, ':'),
            0x0027 => (0xDE, '\''),
            0x0022 => (0xDE, '"'),
            0x005b => (0xDB, '['),
            0x007b => (0xDB, '{'),
            0x005d => (0xDD, ']'),
            0x007d => (0xDD, '}'),
            0x002d => (0xBD, '-'),
            0x005f => (0xBD, '_'),
            0x003d => (0xBB, '='),
            0x002b => (0xBB, '+'),
            0x002f => (0xBF, '/'),
            0x003f => (0xBF, '?'),
            0x005c => (0xDC, '\\'),
            0x007c => (0xDC, '|'),
            0x0060 => (0xC0, '`'),
            0x007e => (0xC0, '~'),
            0x0021 => (0x31, '!'),
            0x0040 => (0x32, '@'),
            0x0023 => (0x33, '#'),
            0x0024 => (0x34, '$'),
            0x0025 => (0x35, '%'),
            0x005e => (0x36, '^'),
            0x0026 => (0x37, '&'),
            0x002a => (0x38, '*'),
            0x0028 => (0x39, '('),
            0x0029 => (0x30, ')'),
            _ => (0, '\0'),
        }
    }

    /// Run the main IME event loop
    pub fn run(&mut self) -> Result<(), imekit::Error> {
        println!("[NoneIME] None IME initialized and waiting for events...");

        let mut current_serial: u32 = 0;

        loop {
            while let Some(event) = self.im.next_event() {
                match event {
                    InputMethodEvent::Activate { serial } => {
                        current_serial = serial;
                        println!("[NoneIME] IME Activated (serial: {})", serial);
                    }
                    InputMethodEvent::Deactivate => {
                        println!("[NoneIME] IME Deactivated");
                        self.engine.clear();
                        self.forwarded_presses.clear();
                    }
                    InputMethodEvent::KeyEvent {
                        keycode,
                        keysym,
                        state,
                        modifiers,
                    } => {
                        #[allow(unused_variables)]
                        let _ = keycode;
                        if state == KeyState::Pressed {
                            let (vk, ch) = Self::map_keysym_to_vk(keysym);
                            let result = self.engine.on_key_down(
                                vk,
                                ch,
                                modifiers.ctrl || modifiers.logo,
                                modifiers.alt,
                                modifiers.shift,
                            );
                            match result {
                                CompositionResult::DoNothing => {
                                    // While composing, printable characters that are not root
                                    // keys are swallowed instead of leaking into the document.
                                    if !(self.engine.is_composing()
                                        && Self::is_text_keysym(keysym))
                                    {
                                        self.forward_key_to_client(keycode, state);
                                    }
                                }
                                CompositionResult::Eaten => {
                                    // Keystroke consumed by IME; release will not be forwarded.
                                }
                                CompositionResult::UpdateUI => {
                                    let _ = self.update_preedit(current_serial);
                                }
                                CompositionResult::CommitText(text) => {
                                    let _ = self.commit_text(&text, current_serial);
                                }
                            }
                        } else if self.forwarded_presses.remove(&keycode) {
                            // Only forward a release if the matching press was forwarded.
                            self.forward_key_to_client(keycode, state);
                        }
                    }
                    InputMethodEvent::Unavailable => {
                        eprintln!("[NoneIME] Input method protocol unavailable!");
                        return Ok(());
                    }
                    _ => {}
                }
            }

            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_map_keysym_to_vk() {
        assert_eq!(ImekitRunner::map_keysym_to_vk(0x0061), (0x41, 'a'));
        assert_eq!(ImekitRunner::map_keysym_to_vk(0x0020), (0x20, ' '));
        assert_eq!(ImekitRunner::map_keysym_to_vk(0xff08), (0x08, '\x08'));
        assert_eq!(ImekitRunner::map_keysym_to_vk(0x0031), (0x31, '1'));
        assert_eq!(ImekitRunner::map_keysym_to_vk(0x002c), (0xBC, ','));
        assert_eq!(ImekitRunner::map_keysym_to_vk(0x003a), (0xBA, ':'));
        assert_eq!(ImekitRunner::map_keysym_to_vk(0x003c), (0xBC, '<'));
        assert_eq!(ImekitRunner::map_keysym_to_vk(0xff0d), (0x0D, '\r'));
        assert_eq!(ImekitRunner::map_keysym_to_vk(0xff09), (0x09, '\t'));
        assert_eq!(ImekitRunner::map_keysym_to_vk(0xff51), (0x25, '\0'));
        assert_eq!(ImekitRunner::map_keysym_to_vk(0xffb1), (0x61, '1'));
        assert_eq!(ImekitRunner::map_keysym_to_vk(0x0021), (0x31, '!'));
    }

    #[test]
    fn test_text_keysym_detection() {
        assert!(ImekitRunner::is_text_keysym(0x0061));
        assert!(ImekitRunner::is_text_keysym(0x0021));
        assert!(ImekitRunner::is_text_keysym(0x00e4));
        assert!(!ImekitRunner::is_text_keysym(0xff0d));
        assert!(!ImekitRunner::is_text_keysym(0xff51));
        assert!(!ImekitRunner::is_text_keysym(0));
    }
}

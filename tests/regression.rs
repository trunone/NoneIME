// Regression tests covering review findings at the public API level.

use NoneIME::composition::{CompositionEngine, CompositionResult};
use NoneIME::dictionary::{get_dictionary_engine, EMBEDDED_DICT_DATA};
use NoneIME::imekit_engine::ImekitRunner;
use NoneIME::key_handler::{classify_key, KeyAction};

fn press(engine: &mut CompositionEngine, vk: u32, ch: char) -> CompositionResult {
    engine.on_key_down(vk, ch, false, false, false)
}

#[test]
fn embedded_dictionary_is_consistent() {
    let data = EMBEDDED_DICT_DATA;
    assert_eq!(&data[0..4], b"NIME");
    let version = u32::from_le_bytes(data[4..8].try_into().unwrap());
    let index_count = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
    let phrase_count = u32::from_le_bytes(data[12..16].try_into().unwrap()) as usize;
    assert_eq!(version, 1);
    assert_eq!(index_count, 21949);
    assert_eq!(
        data.len(),
        16 + index_count * 10 + phrase_count * 2,
        "dictionary must contain no trailing/unused bytes"
    );

    let engine = get_dictionary_engine();
    assert!(engine.search("a").contains(&"對".to_string()));
    assert!(engine.search("zzzzz").is_empty());
    assert!(engine.search("ABC").is_empty());
    assert!(engine.search("a b").is_empty());
}

#[test]
fn shift_digit_does_not_commit_candidate_but_plain_digit_does() {
    let mut engine = CompositionEngine::new();
    press(&mut engine, 0x43, 'c');
    press(&mut engine, 0x41, 'a');
    assert!(engine.candidates.len() >= 2);
    let expected = engine.candidates[0].value.clone();

    // Shift+1 => '!' must not select candidate 1, composition stays active
    let res = engine.on_key_down(0x31, '!', false, false, true);
    assert_eq!(res, CompositionResult::Eaten);
    assert!(engine.is_composing());
    assert_eq!(engine.candidates[0].value, expected);

    // Plain '1' commits the first candidate
    let res = engine.on_key_down(0x31, '1', false, false, false);
    assert_eq!(res, CompositionResult::CommitText(expected));
    assert!(!engine.is_composing());
}

#[test]
fn unknown_root_does_not_leak_digits_or_navigation_keys() {
    let mut engine = CompositionEngine::new();
    for _ in 0..5 {
        press(&mut engine, 0x5A, 'z');
    }
    assert!(engine.is_composing());
    assert!(!engine.has_candidates());

    for (vk, ch) in [
        (0x31, '1'), // digit
        (0x0D, '\r'), // Enter
        (0x09, '\t'), // Tab
        (0x25, '\0'), // Left
        (0x28, '\0'), // Down
        (0x2E, '\0'), // Delete
        (0xBD, '-'),  // non-root punctuation
    ] {
        let action = classify_key(vk, ch, false, false, false, true, false);
        assert_eq!(
            action,
            KeyAction::EatOnly,
            "vk {vk:#x} must be eaten while composing an invalid root"
        );
    }

    // Backspace edits the root and Space cancels without committing text
    assert_eq!(press(&mut engine, 0x08, '\x08'), CompositionResult::UpdateUI);
    assert_eq!(engine.composition_buffer, "zzzz");
    assert_eq!(press(&mut engine, 0x20, ' '), CompositionResult::UpdateUI);
    assert!(!engine.is_composing());
}

#[test]
fn english_mode_passes_everything_through() {
    let mut engine = CompositionEngine::new();
    engine.ime_mode_chinese = false;
    for (vk, ch) in [(0x41, 'a'), (0x31, '1'), (0xBC, ','), (0x0D, '\r')] {
        assert_eq!(
            engine.on_key_down(vk, ch, false, false, false),
            CompositionResult::DoNothing
        );
    }
    assert!(!engine.is_composing());
    // Mirrors OnTestKeyDown: no key is claimed in English mode.
    assert_eq!(
        classify_key(0x41, 'a', false, false, false, false, false),
        KeyAction::AddChar('a')
    );
}

#[test]
fn ctrl_and_alt_shortcuts_are_never_consumed() {
    for (ctrl, alt) in [(true, false), (false, true), (true, true)] {
        assert_eq!(
            classify_key(0x41, 'a', ctrl, alt, false, true, true),
            KeyAction::None
        );
        assert_eq!(
            classify_key(0x43, 'c', ctrl, alt, false, true, true),
            KeyAction::None
        );
    }
}

#[test]
fn keysym_mapping_covers_navigation_and_punctuation() {
    assert_eq!(ImekitRunner::map_keysym_to_vk(0x0031), (0x31, '1'));
    assert_eq!(ImekitRunner::map_keysym_to_vk(0x0021), (0x31, '!'));
    assert_eq!(ImekitRunner::map_keysym_to_vk(0x003a), (0xBA, ':'));
    assert_eq!(ImekitRunner::map_keysym_to_vk(0xff0d), (0x0D, '\r'));
    assert_eq!(ImekitRunner::map_keysym_to_vk(0xff51), (0x25, '\0'));
    assert_eq!(ImekitRunner::map_keysym_to_vk(0xffb1), (0x61, '1'));

    // A shifted symbol on the '1' key must be eaten while composing
    let (vk, ch) = ImekitRunner::map_keysym_to_vk(0x0021);
    assert_eq!(
        classify_key(vk, ch, false, false, true, true, true),
        KeyAction::EatOnly
    );
    // ... and passed through when not composing
    assert_eq!(
        classify_key(vk, ch, false, false, true, false, false),
        KeyAction::None
    );
}

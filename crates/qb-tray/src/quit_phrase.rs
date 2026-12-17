//! The typed phrase that confirms quitting quota-baton. Pure text rules, no
//! Windows types, so every platform runs the tests.

use crate::i18n::UiLanguage;

/// Drain seconds of a confirmed quit. The dialog text and the shutdown request
/// both read this value, so they cannot drift apart.
pub const QUIT_DRAIN_SECS: u64 = 30;

/// The phrase the user types, in the configured language.
pub fn phrase(language: UiLanguage) -> &'static str {
    match language {
        UiLanguage::En => "quit",
        _ => "종료합니다",
    }
}

/// Normalises what an input method may produce for the same typed phrase:
/// full width forms, conjoining Hangul jamo, surrounding whitespace and ASCII
/// case. Nothing else is accepted.
pub fn canonical(input: &str) -> String {
    let narrow = input.chars().map(|c| match c {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        '\u{3000}' => ' ',
        c => c,
    });
    let mut composed: Vec<char> = Vec::new();
    for c in narrow {
        let code = c as u32;
        let last = composed.last().map(|&l| l as u32);
        match (last, code) {
            // Leading consonant followed by a vowel.
            (Some(l @ 0x1100..=0x1112), 0x1161..=0x1175) => {
                composed.pop();
                let syllable = 0xAC00 + ((l - 0x1100) * 21 + (code - 0x1161)) * 28;
                composed.push(char::from_u32(syllable).unwrap_or(c));
            }
            // A syllable without a final, followed by a trailing consonant.
            (Some(s @ 0xAC00..=0xD7A3), 0x11A8..=0x11C2) if (s - 0xAC00) % 28 == 0 => {
                composed.pop();
                composed.push(char::from_u32(s + code - 0x11A7).unwrap_or(c));
            }
            _ => composed.push(c),
        }
    }
    let text: String = composed.into_iter().collect();
    text.trim_matches(char::is_whitespace).to_ascii_lowercase()
}

/// True only for the configured language's phrase.
pub fn matches(input: &str, language: UiLanguage) -> bool {
    canonical(input) == phrase(language)
}

/// The hint line under the field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    None,
    PasteRefused,
    WrongKeyboardMode,
    Mismatch,
}

fn hangul(c: char) -> bool {
    matches!(c as u32, 0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xD7B0..=0xD7FF)
}

/// Hint priority: refused paste, wrong keyboard mode, Enter on a mismatch.
pub fn hint(
    input: &str,
    language: UiLanguage,
    paste_refused: bool,
    enter_on_mismatch: bool,
) -> Hint {
    if paste_refused {
        return Hint::PasteRefused;
    }
    let text = canonical(input);
    let wrong_mode = match language {
        UiLanguage::En => text.chars().any(hangul),
        _ => !text.is_empty() && text.chars().all(|c| c.is_ascii_alphabetic()),
    };
    if wrong_mode {
        Hint::WrongKeyboardMode
    } else if enter_on_mismatch && !text.is_empty() && text != phrase(language) {
        Hint::Mismatch
    } else {
        Hint::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use UiLanguage::{En, Ko};

    #[test]
    fn the_configured_phrase_matches_in_every_typed_spelling() {
        let jamo = "\u{110C}\u{1169}\u{11BC}\u{1105}\u{116D}\u{1112}\u{1161}\u{11B8}\u{1102}\u{1175}\u{1103}\u{1161}";
        for input in [
            "종료합니다",
            "종료합니다 ",
            " 종료합니다",
            "\u{3000}종료합니다\u{3000}",
            jamo,
        ] {
            assert!(matches(input, Ko), "{input:?}");
        }
        for input in ["quit", "QUIT", "Quit", " quit ", "ｑｕｉｔ"] {
            assert!(matches(input, En), "{input:?}");
        }
    }

    #[test]
    fn anything_else_does_not_match() {
        for input in [
            "",
            "   ",
            "종료합니",
            "종료합니다.",
            "종료 합니다",
            "종료합니다다",
            "quit",
        ] {
            assert!(!matches(input, Ko), "{input:?}");
        }
        for input in ["", " ", "quit!", "quitt", "q u i t", "“quit”", "종료합니다"] {
            assert!(!matches(input, En), "{input:?}");
        }
        let long = "가".repeat(33);
        assert!(!matches(&long, Ko));
        let padded = format!("종료합니다{}x", " ".repeat(40));
        assert!(!matches(&padded, Ko));
        let padded = format!("quit{}x", " ".repeat(40));
        assert!(!matches(&padded, En));
    }

    #[test]
    fn hints_follow_their_priority() {
        assert_eq!(hint("", Ko, false, false), Hint::None);
        assert_eq!(hint("종료", Ko, true, true), Hint::PasteRefused);
        assert_eq!(hint("whdfy", Ko, false, true), Hint::WrongKeyboardMode);
        assert_eq!(hint("벼ㅑㅅ", En, false, true), Hint::WrongKeyboardMode);
        assert_eq!(hint("종료", Ko, false, true), Hint::Mismatch);
        assert_eq!(hint("qui", En, false, true), Hint::Mismatch);
        assert_eq!(hint("종료", Ko, false, false), Hint::None);
        assert_eq!(hint("종료합니다", Ko, false, true), Hint::None);
        assert_eq!(hint("", Ko, false, true), Hint::None);
        assert_eq!(hint("quit", En, false, false), Hint::None);
    }
}

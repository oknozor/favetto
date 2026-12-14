//! Keyboard and paste encoding for the local terminal.
//!
//! The terminal owns shell input while it is focused, so this module turns a
//! GPUI [`Keystroke`] into the bytes the PTY expects. It is deliberately pure:
//! the key table can be tested without a window, a shell or a daemon. The
//! bottom panel (C2) only has to decide when to call it.
#![allow(dead_code)] // Consumed by the terminal panel in C2; headlessly tested here.

use alacritty_terminal::term::TermMode;
use gpui::Keystroke;

/// Encode a key press for an interactive shell.
///
/// Returns `None` for shortcuts the desktop app keeps for itself (the platform
/// modifier), so the terminal never steals `Cmd+…`/`Super+…` bindings.
pub fn encode_key(keystroke: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    if keystroke.modifiers.platform {
        return None;
    }

    let key = keystroke.key.as_str();
    let shift = keystroke.modifiers.shift;
    let control = keystroke.modifiers.control;
    let alt = keystroke.modifiers.alt;

    let mut bytes = if control {
        control_bytes(key, shift)?
    } else if shift && key.eq_ignore_ascii_case("tab") {
        b"\x1b[Z".to_vec()
    } else {
        match named_bytes(key, mode, shift) {
            Some(Some(bytes)) => bytes,
            Some(None) => return None,
            None => text_bytes(keystroke, shift),
        }
    };

    if alt && !control {
        let mut prefixed = Vec::with_capacity(bytes.len() + 1);
        prefixed.push(0x1b);
        prefixed.append(&mut bytes);
        bytes = prefixed;
    }

    Some(bytes)
}

/// Encode a paste. When the shell enabled bracketed paste, wrap the payload so
/// it cannot be interpreted as commands.
pub fn encode_paste(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let mut bytes = Vec::with_capacity(text.len() + 12);
        bytes.extend_from_slice(b"\x1b[200~");
        bytes.extend_from_slice(text.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
        bytes
    } else {
        text.as_bytes().to_vec()
    }
}

fn control_bytes(key: &str, shift: bool) -> Option<Vec<u8>> {
    if key.eq_ignore_ascii_case("space") || key == "@" {
        return Some(vec![0x00]);
    }
    if key == "?" {
        return Some(vec![0x7f]);
    }

    // Ctrl+letter and the punctuation aliases use the same C0 mapping a
    // terminal expects. Shift does not change the control code.
    let mut chars = key.chars();
    let character = chars.next()?;
    if chars.next().is_some() || !character.is_ascii() {
        return None;
    }
    let byte = character.to_ascii_uppercase() as u8;
    let code = match byte {
        b'@'..=b'_' => byte & 0x1f,
        b'?' if shift => 0x7f,
        _ => return None,
    };
    Some(vec![code])
}

fn text_bytes(keystroke: &Keystroke, shift: bool) -> Vec<u8> {
    if let Some(text) = keystroke
        .key_char
        .as_deref()
        .filter(|text| !text.is_empty())
    {
        return text.as_bytes().to_vec();
    }

    if shift && keystroke.key.len() == 1 {
        let mut text = keystroke.key.clone();
        text.make_ascii_uppercase();
        return text.into_bytes();
    }

    keystroke.key.as_bytes().to_vec()
}

/// Named keys shared by every terminal, with the application-cursor variants
/// for the arrows and Home/End. `None` means "not a named key", while
/// `Some(None)` means the key is deliberately not sent to the shell.
fn named_bytes(key: &str, mode: TermMode, shift: bool) -> Option<Option<Vec<u8>>> {
    let app = mode.contains(TermMode::APP_CURSOR);
    let modifier = 1 + shift as u8;

    let sequence = match key {
        "enter" | "return" => Some(b"\r".to_vec()),
        "tab" => Some(b"\t".to_vec()),
        "backspace" => Some(b"\x7f".to_vec()),
        "escape" => Some(b"\x1b".to_vec()),
        "space" => Some(b" ".to_vec()),
        "backtab" => Some(b"\x1b[Z".to_vec()),
        "delete" => Some(csi_tilde(3, modifier)),
        "insert" => Some(csi_tilde(2, modifier)),
        "pageup" => Some(csi_tilde(5, modifier)),
        "pagedown" => Some(csi_tilde(6, modifier)),
        "home" | "end" => {
            let final_byte = if key == "home" { b'H' } else { b'F' };
            if app && modifier == 1 {
                Some(vec![0x1b, b'O', final_byte])
            } else {
                Some(csi_letter(final_byte, modifier))
            }
        }
        "left" | "right" | "up" | "down" => {
            let final_byte = match key {
                "left" => b'D',
                "right" => b'C',
                "up" => b'A',
                _ => b'B',
            };
            if app && modifier == 1 {
                Some(vec![0x1b, b'O', final_byte])
            } else {
                Some(csi_letter(final_byte, modifier))
            }
        }
        "f1" | "f2" | "f3" | "f4" => {
            let final_byte = b'P' + (key.as_bytes()[1] - b'1');
            if modifier == 1 {
                Some(vec![0x1b, b'O', final_byte])
            } else {
                Some(csi_letter(final_byte, modifier))
            }
        }
        "f5" | "f6" | "f7" | "f8" | "f9" | "f10" | "f11" | "f12" => {
            let code = match key {
                "f5" => 15,
                "f6" => 17,
                "f7" => 18,
                "f8" => 19,
                "f9" => 20,
                "f10" => 21,
                "f11" => 23,
                _ => 24,
            };
            Some(csi_tilde(code, modifier))
        }
        "capslock" | "shift" | "control" | "alt" | "platform" | "function" => None,
        _ => return None,
    };

    Some(sequence)
}

fn csi_letter(final_byte: u8, modifier: u8) -> Vec<u8> {
    if modifier == 1 {
        vec![0x1b, b'[', final_byte]
    } else {
        let mut bytes = format!("\x1b[1;{modifier}").into_bytes();
        bytes.push(final_byte);
        bytes
    }
}

fn csi_tilde(code: u8, modifier: u8) -> Vec<u8> {
    if modifier == 1 {
        format!("\x1b[{code}~").into_bytes()
    } else {
        format!("\x1b[{code};{modifier}~").into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(source: &str) -> Keystroke {
        Keystroke::parse(source).expect("test keystroke must parse")
    }

    fn encode(source: &str, mode: TermMode) -> Vec<u8> {
        encode_key(&key(source), mode).expect("test keystroke must encode")
    }

    #[test]
    fn control_keys_match_c0_codes() {
        let table = [
            ("ctrl-c", b"\x03"),
            ("ctrl-d", b"\x04"),
            ("ctrl-w", b"\x17"),
        ];
        for (source, expected) in table {
            assert_eq!(encode(source, TermMode::NONE), expected, "{source}");
        }
    }

    #[test]
    fn arrows_follow_normal_and_application_cursor_mode() {
        let table = [
            ("up", b"\x1b[A".as_slice(), b"\x1bOA".as_slice()),
            ("down", b"\x1b[B", b"\x1bOB"),
            ("right", b"\x1b[C", b"\x1bOC"),
            ("left", b"\x1b[D", b"\x1bOD"),
        ];
        for (source, normal, application) in table {
            assert_eq!(encode(source, TermMode::NONE), normal, "{source}");
            assert_eq!(
                encode(source, TermMode::APP_CURSOR),
                application,
                "{source}"
            );
        }
    }

    #[test]
    fn shift_tab_and_alt_prefix_are_sent() {
        assert_eq!(encode("shift-tab", TermMode::NONE), b"\x1b[Z");
        assert_eq!(encode("alt-b", TermMode::NONE), b"\x1bb");
        assert_eq!(encode("alt-up", TermMode::NONE), b"\x1b\x1b[A");
    }

    #[test]
    fn function_keys_match_xterm() {
        let table = [
            ("f1", b"\x1bOP".as_slice()),
            ("f2", b"\x1bOQ"),
            ("f3", b"\x1bOR"),
            ("f4", b"\x1bOS"),
            ("f5", b"\x1b[15~"),
            ("f6", b"\x1b[17~"),
            ("f7", b"\x1b[18~"),
            ("f8", b"\x1b[19~"),
            ("f9", b"\x1b[20~"),
            ("f10", b"\x1b[21~"),
            ("f11", b"\x1b[23~"),
            ("f12", b"\x1b[24~"),
        ];
        for (source, expected) in table {
            assert_eq!(encode(source, TermMode::NONE), expected, "{source}");
        }
    }

    #[test]
    fn text_is_utf8_and_prefers_the_typed_character() {
        let mut accented = key("e");
        accented.key = "e".to_string();
        accented.key_char = Some("é".to_string());
        assert_eq!(
            encode_key(&accented, TermMode::NONE).unwrap(),
            "é".as_bytes()
        );

        let emoji = Keystroke {
            modifiers: gpui::Modifiers::none(),
            key: "🙂".to_string(),
            key_char: Some("🙂".to_string()),
        };
        assert_eq!(encode_key(&emoji, TermMode::NONE).unwrap(), "🙂".as_bytes());
    }

    #[test]
    fn bracketed_paste_wraps_only_when_enabled() {
        assert_eq!(encode_paste("echo hi", TermMode::NONE), b"echo hi");
        assert_eq!(
            encode_paste("echo hi", TermMode::BRACKETED_PASTE),
            b"\x1b[200~echo hi\x1b[201~"
        );
    }

    #[test]
    fn reserved_terminal_panel_chords_are_not_sent_to_the_shell() {
        for chord in ["ctrl-`", "ctrl-~", "ctrl-²", "ctrl-³", "ctrl-shift-²"] {
            assert_eq!(encode_key(&key(chord), TermMode::NONE), None, "{chord}");
        }
    }

    #[test]
    fn platform_shortcuts_stay_with_the_desktop_app() {
        assert_eq!(encode_key(&key("cmd-c"), TermMode::NONE), None);
        assert_eq!(
            encode_key(&key("ctrl-shift-c"), TermMode::NONE),
            Some(vec![0x03])
        );
    }
}

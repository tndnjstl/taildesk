//! 키 이름 → W3C `KeyboardEvent.code`.
//!
//! 플랫폼(윈도우 VK / 맥 CGKeyCode)은 **W3C code** 만 해석하면 된다.
//! AI·CLI 가 쓰는 사람용 이름("ctrl+shift+esc", "win+r", "hangul")은 여기서 code 로 바꾼다.
//! 정확한 W3C code("KeyA", "ControlRight" …)를 그대로 써도 된다.

/// 플랫폼이 지원해야 하는 W3C code 목록.
pub const SUPPORTED_CODES: &[&str] = &[
    "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK", "KeyL", "KeyM",
    "KeyN", "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT", "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ",
    "Digit0", "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9",
    "Minus", "Equal", "BracketLeft", "BracketRight", "Backslash", "Semicolon", "Quote", "Backquote",
    "Comma", "Period", "Slash", "IntlBackslash", "IntlRo", "IntlYen",
    "Enter", "Escape", "Backspace", "Tab", "Space", "CapsLock",
    "ShiftLeft", "ShiftRight", "ControlLeft", "ControlRight", "AltLeft", "AltRight", "MetaLeft", "MetaRight",
    "ContextMenu",
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
    "F13", "F14", "F15", "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24",
    "PrintScreen", "ScrollLock", "Pause", "Insert", "Delete", "Home", "End", "PageUp", "PageDown",
    "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight",
    "NumLock", "Numpad0", "Numpad1", "Numpad2", "Numpad3", "Numpad4", "Numpad5", "Numpad6", "Numpad7",
    "Numpad8", "Numpad9", "NumpadAdd", "NumpadSubtract", "NumpadMultiply", "NumpadDivide", "NumpadDecimal",
    "NumpadEnter", "NumpadEqual", "NumpadComma",
    // 한/영, 한자 (맥 키보드에선 Lang1/Lang2 가 각각 영/한 전환 키)
    "Lang1", "Lang2",
    "AudioVolumeMute", "AudioVolumeDown", "AudioVolumeUp", "MediaPlayPause", "MediaTrackNext",
    "MediaTrackPrevious", "MediaStop",
];

/// 사람용 키 이름 하나 → W3C code. 대소문자 무시.
pub fn code_for(name: &str) -> Option<&'static str> {
    let n = name.trim();
    if let Some(c) = SUPPORTED_CODES.iter().find(|c| c.eq_ignore_ascii_case(n)) {
        return Some(c);
    }
    let l = n.to_ascii_lowercase();
    // 한 글자 영문/숫자
    if l.len() == 1 {
        let ch = l.as_bytes()[0];
        if ch.is_ascii_lowercase() {
            return SUPPORTED_CODES.iter().copied().find(|c| c.len() == 4 && c.starts_with("Key") && c.as_bytes()[3] == ch.to_ascii_uppercase());
        }
        if ch.is_ascii_digit() {
            return SUPPORTED_CODES.iter().copied().find(|c| c.len() == 6 && c.starts_with("Digit") && c.as_bytes()[5] == ch);
        }
    }
    // F1..F24
    if let Some(num) = l.strip_prefix('f') {
        if let Ok(k) = num.parse::<u32>() {
            if (1..=24).contains(&k) {
                return SUPPORTED_CODES.iter().copied().find(|c| c.eq_ignore_ascii_case(&l));
            }
        }
    }
    let c = match l.as_str() {
        "ctrl" | "control" | "lctrl" => "ControlLeft",
        "rctrl" => "ControlRight",
        "shift" | "lshift" => "ShiftLeft",
        "rshift" => "ShiftRight",
        "alt" | "option" | "opt" | "lalt" => "AltLeft",
        "ralt" | "altgr" => "AltRight",
        "win" | "windows" | "meta" | "cmd" | "command" | "super" | "lwin" => "MetaLeft",
        "rwin" | "rcmd" => "MetaRight",
        "enter" | "return" => "Enter",
        "esc" | "escape" => "Escape",
        "backspace" | "bksp" => "Backspace",
        "tab" => "Tab",
        "space" | "spacebar" => "Space",
        "capslock" | "caps" => "CapsLock",
        "del" | "delete" => "Delete",
        "ins" | "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pgup" | "pageup" => "PageUp",
        "pgdn" | "pagedown" => "PageDown",
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "prtsc" | "printscreen" | "print" => "PrintScreen",
        "scrolllock" => "ScrollLock",
        "pause" | "break" => "Pause",
        "menu" | "apps" | "contextmenu" => "ContextMenu",
        "numlock" => "NumLock",
        "-" | "minus" => "Minus",
        "=" | "equal" | "equals" => "Equal",
        "[" => "BracketLeft",
        "]" => "BracketRight",
        "\\" => "Backslash",
        ";" | "semicolon" => "Semicolon",
        "'" | "quote" => "Quote",
        "`" | "backquote" | "grave" => "Backquote",
        "," | "comma" => "Comma",
        "." | "period" | "dot" => "Period",
        "/" | "slash" => "Slash",
        "hangul" | "hanyeong" | "한영" | "한/영" | "kana" => "Lang1",
        "hanja" | "한자" => "Lang2",
        "mute" | "volumemute" => "AudioVolumeMute",
        "volumedown" => "AudioVolumeDown",
        "volumeup" => "AudioVolumeUp",
        "playpause" => "MediaPlayPause",
        _ => return None,
    };
    Some(c)
}

/// 조합키 해석 결과.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Combo {
    /// Ctrl+Alt+Del → 보안 주의 시퀀스
    Sas,
    /// 순서대로 누르고 역순으로 뗀다
    Keys(Vec<&'static str>),
}

/// "ctrl+shift+esc" 같은 조합 해석. "+" 자체는 "plus" 로 쓴다.
pub fn parse_combo(s: &str) -> Result<Combo, String> {
    let parts: Vec<&str> = s.split('+').map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return Err("빈 키 조합".into());
    }
    let mut codes = Vec::new();
    for p in &parts {
        let p = if p.eq_ignore_ascii_case("plus") { "Equal" } else { p };
        match code_for(p) {
            Some(c) => codes.push(c),
            None => return Err(format!("알 수 없는 키: {p}")),
        }
    }
    let has = |c: &str| codes.iter().any(|x| x.starts_with(c));
    if codes.len() == 3 && has("Control") && has("Alt") && codes.iter().any(|c| *c == "Delete") {
        return Ok(Combo::Sas);
    }
    Ok(Combo::Keys(codes))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn combos() {
        assert_eq!(parse_combo("ctrl+alt+del").unwrap(), Combo::Sas);
        assert_eq!(parse_combo("Ctrl+C").unwrap(), Combo::Keys(vec!["ControlLeft", "KeyC"]));
        assert_eq!(parse_combo("win+r").unwrap(), Combo::Keys(vec!["MetaLeft", "KeyR"]));
        assert_eq!(parse_combo("alt+f4").unwrap(), Combo::Keys(vec!["AltLeft", "F4"]));
        assert_eq!(parse_combo("enter").unwrap(), Combo::Keys(vec!["Enter"]));
        assert_eq!(parse_combo("hangul").unwrap(), Combo::Keys(vec!["Lang1"]));
        assert_eq!(parse_combo("KeyZ").unwrap(), Combo::Keys(vec!["KeyZ"]));
        assert_eq!(parse_combo("shift+1").unwrap(), Combo::Keys(vec!["ShiftLeft", "Digit1"]));
        assert_eq!(parse_combo("f12").unwrap(), Combo::Keys(vec!["F12"]));
        assert!(parse_combo("ctrl+nope").is_err());
    }
}

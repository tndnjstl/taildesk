//! W3C `KeyboardEvent.code` → macOS 가상 키코드(kVK_*, HIToolbox/Events.h).
//!
//! 순수 표라서 맥이 아니어도 컴파일·시험된다.

/// 키 하나를 맥에서 어떻게 낼지.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    /// 일반 키 (CGEventCreateKeyboardEvent)
    Vk(u16),
    /// 수정키 (Shift/Control/Option/Command/CapsLock) — 플래그를 함께 관리
    Modifier(u16, Modifier),
    /// 미디어 키 (NX_KEYTYPE_*, NSSystemDefined 이벤트로 보냄)
    Media(i32),
    /// 한/영 — 입력 소스(한국어 ↔ ABC) 전환
    ToggleInputSource,
    /// 한자 — 맥 한국어 입력기의 한자 변환(Option+Return)
    Hanja,
    /// 맥에 해당 키가 없음 (무시)
    Unsupported(&'static str),
}

/// 수정키 종류 (왼쪽/오른쪽 구분).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Modifier {
    ShiftL,
    ShiftR,
    ControlL,
    ControlR,
    OptionL,
    OptionR,
    CommandL,
    CommandR,
    CapsLock,
}

// CGEventFlags (kCGEventFlagMask*) + 장치 의존 비트(NX_DEVICE*KEYMASK, IOLLEvent.h)
pub const FLAG_ALPHA_SHIFT: u64 = 0x0001_0000;
pub const FLAG_SHIFT: u64 = 0x0002_0000;
pub const FLAG_CONTROL: u64 = 0x0004_0000;
pub const FLAG_ALTERNATE: u64 = 0x0008_0000;
pub const FLAG_COMMAND: u64 = 0x0010_0000;
pub const FLAG_NUMERIC_PAD: u64 = 0x0020_0000;
pub const FLAG_SECONDARY_FN: u64 = 0x0080_0000;
const NX_DEVICELCTLKEYMASK: u64 = 0x0000_0001;
const NX_DEVICELSHIFTKEYMASK: u64 = 0x0000_0002;
const NX_DEVICERSHIFTKEYMASK: u64 = 0x0000_0004;
const NX_DEVICELCMDKEYMASK: u64 = 0x0000_0008;
const NX_DEVICERCMDKEYMASK: u64 = 0x0000_0010;
const NX_DEVICELALTKEYMASK: u64 = 0x0000_0020;
const NX_DEVICERALTKEYMASK: u64 = 0x0000_0040;
const NX_DEVICERCTLKEYMASK: u64 = 0x0000_2000;

impl Modifier {
    /// 이 수정키가 눌려 있을 때 켜지는 플래그.
    pub fn flags(self) -> u64 {
        match self {
            Modifier::ShiftL => FLAG_SHIFT | NX_DEVICELSHIFTKEYMASK,
            Modifier::ShiftR => FLAG_SHIFT | NX_DEVICERSHIFTKEYMASK,
            Modifier::ControlL => FLAG_CONTROL | NX_DEVICELCTLKEYMASK,
            Modifier::ControlR => FLAG_CONTROL | NX_DEVICERCTLKEYMASK,
            Modifier::OptionL => FLAG_ALTERNATE | NX_DEVICELALTKEYMASK,
            Modifier::OptionR => FLAG_ALTERNATE | NX_DEVICERALTKEYMASK,
            Modifier::CommandL => FLAG_COMMAND | NX_DEVICELCMDKEYMASK,
            Modifier::CommandR => FLAG_COMMAND | NX_DEVICERCMDKEYMASK,
            Modifier::CapsLock => FLAG_ALPHA_SHIFT,
        }
    }
}

// 자주 쓰는 키코드
pub const VK_RETURN: u16 = 0x24;
pub const VK_OPTION: u16 = 0x3A;
pub const VK_ANSI_A: u16 = 0x00;

// NX_KEYTYPE_* (IOKit/hidsystem/ev_keymap.h)
pub const NX_KEYTYPE_SOUND_UP: i32 = 0;
pub const NX_KEYTYPE_SOUND_DOWN: i32 = 1;
pub const NX_KEYTYPE_MUTE: i32 = 7;
pub const NX_KEYTYPE_PLAY: i32 = 16;
pub const NX_KEYTYPE_NEXT: i32 = 17;
pub const NX_KEYTYPE_PREVIOUS: i32 = 18;

/// W3C code → 맥 동작. 모르는 code 면 None.
pub fn action_for(code: &str) -> Option<KeyAction> {
    use KeyAction::{Hanja, Media, ToggleInputSource, Unsupported, Vk};
    let vk = |v: u16| Some(Vk(v));
    let m = |v: u16, k: Modifier| Some(KeyAction::Modifier(v, k));
    match code {
        "KeyA" => vk(0x00),
        "KeyS" => vk(0x01),
        "KeyD" => vk(0x02),
        "KeyF" => vk(0x03),
        "KeyH" => vk(0x04),
        "KeyG" => vk(0x05),
        "KeyZ" => vk(0x06),
        "KeyX" => vk(0x07),
        "KeyC" => vk(0x08),
        "KeyV" => vk(0x09),
        "IntlBackslash" => vk(0x0A), // kVK_ISO_Section
        "KeyB" => vk(0x0B),
        "KeyQ" => vk(0x0C),
        "KeyW" => vk(0x0D),
        "KeyE" => vk(0x0E),
        "KeyR" => vk(0x0F),
        "KeyY" => vk(0x10),
        "KeyT" => vk(0x11),
        "Digit1" => vk(0x12),
        "Digit2" => vk(0x13),
        "Digit3" => vk(0x14),
        "Digit4" => vk(0x15),
        "Digit6" => vk(0x16),
        "Digit5" => vk(0x17),
        "Equal" => vk(0x18),
        "Digit9" => vk(0x19),
        "Digit7" => vk(0x1A),
        "Minus" => vk(0x1B),
        "Digit8" => vk(0x1C),
        "Digit0" => vk(0x1D),
        "BracketRight" => vk(0x1E),
        "KeyO" => vk(0x1F),
        "KeyU" => vk(0x20),
        "BracketLeft" => vk(0x21),
        "KeyI" => vk(0x22),
        "KeyP" => vk(0x23),
        "Enter" => vk(0x24),
        "KeyL" => vk(0x25),
        "KeyJ" => vk(0x26),
        "Quote" => vk(0x27),
        "KeyK" => vk(0x28),
        "Semicolon" => vk(0x29),
        "Backslash" => vk(0x2A),
        "Comma" => vk(0x2B),
        "Slash" => vk(0x2C),
        "KeyN" => vk(0x2D),
        "KeyM" => vk(0x2E),
        "Period" => vk(0x2F),
        "Tab" => vk(0x30),
        "Space" => vk(0x31),
        "Backquote" => vk(0x32),
        "Backspace" => vk(0x33),
        "Escape" => vk(0x35),
        "MetaRight" => m(0x36, Modifier::CommandR),
        "MetaLeft" => m(0x37, Modifier::CommandL),
        "ShiftLeft" => m(0x38, Modifier::ShiftL),
        "CapsLock" => m(0x39, Modifier::CapsLock),
        "AltLeft" => m(0x3A, Modifier::OptionL),
        "ControlLeft" => m(0x3B, Modifier::ControlL),
        "ShiftRight" => m(0x3C, Modifier::ShiftR),
        "AltRight" => m(0x3D, Modifier::OptionR),
        "ControlRight" => m(0x3E, Modifier::ControlR),
        "F17" => vk(0x40),
        "NumpadDecimal" => vk(0x41),
        "NumpadMultiply" => vk(0x43),
        "NumpadAdd" => vk(0x45),
        "NumLock" => vk(0x47), // kVK_ANSI_KeypadClear (맥 키패드의 NumLock 자리)
        "NumpadDivide" => vk(0x4B),
        "NumpadEnter" => vk(0x4C),
        "NumpadSubtract" => vk(0x4E),
        "F18" => vk(0x4F),
        "F19" => vk(0x50),
        "NumpadEqual" => vk(0x51),
        "Numpad0" => vk(0x52),
        "Numpad1" => vk(0x53),
        "Numpad2" => vk(0x54),
        "Numpad3" => vk(0x55),
        "Numpad4" => vk(0x56),
        "Numpad5" => vk(0x57),
        "Numpad6" => vk(0x58),
        "Numpad7" => vk(0x59),
        "F20" => vk(0x5A),
        "Numpad8" => vk(0x5B),
        "Numpad9" => vk(0x5C),
        "IntlYen" => vk(0x5D),     // kVK_JIS_Yen
        "IntlRo" => vk(0x5E),      // kVK_JIS_Underscore
        "NumpadComma" => vk(0x5F), // kVK_JIS_KeypadComma
        "F5" => vk(0x60),
        "F6" => vk(0x61),
        "F7" => vk(0x62),
        "F3" => vk(0x63),
        "F8" => vk(0x64),
        "F9" => vk(0x65),
        "F11" => vk(0x67),
        // 맥은 PC 키보드의 PrintScreen/ScrollLock/Pause 를 F13/F14/F15 로 받는다
        "PrintScreen" | "F13" => vk(0x69),
        "F16" => vk(0x6A),
        "ScrollLock" | "F14" => vk(0x6B),
        "F10" => vk(0x6D),
        "ContextMenu" => vk(0x6E), // kVK_ContextualMenu
        "F12" => vk(0x6F),
        "Pause" | "F15" => vk(0x71),
        "Insert" => vk(0x72), // kVK_Help (맥 확장 키보드의 Insert 자리)
        "Home" => vk(0x73),
        "PageUp" => vk(0x74),
        "Delete" => vk(0x75), // kVK_ForwardDelete
        "F4" => vk(0x76),
        "End" => vk(0x77),
        "F2" => vk(0x78),
        "PageDown" => vk(0x79),
        "F1" => vk(0x7A),
        "ArrowLeft" => vk(0x7B),
        "ArrowRight" => vk(0x7C),
        "ArrowDown" => vk(0x7D),
        "ArrowUp" => vk(0x7E),
        "F21" | "F22" | "F23" | "F24" => Some(Unsupported("맥에는 F21~F24 키코드가 없음")),
        "Lang1" => Some(ToggleInputSource),
        "Lang2" => Some(Hanja),
        "AudioVolumeMute" => Some(Media(NX_KEYTYPE_MUTE)),
        "AudioVolumeDown" => Some(Media(NX_KEYTYPE_SOUND_DOWN)),
        "AudioVolumeUp" => Some(Media(NX_KEYTYPE_SOUND_UP)),
        "MediaPlayPause" => Some(Media(NX_KEYTYPE_PLAY)),
        "MediaTrackNext" => Some(Media(NX_KEYTYPE_NEXT)),
        "MediaTrackPrevious" => Some(Media(NX_KEYTYPE_PREVIOUS)),
        // 맥 미디어 키에는 '정지'가 없어 재생/일시정지로 대신한다
        "MediaStop" => Some(Media(NX_KEYTYPE_PLAY)),
        _ => None,
    }
}

/// 실제 맥 키보드가 이 키에 붙이는 추가 플래그 (화살표·키패드 = NumericPad, 기능키·탐색키 = Fn).
pub fn extra_flags(vk: u16) -> u64 {
    match vk {
        0x7B..=0x7E => FLAG_NUMERIC_PAD | FLAG_SECONDARY_FN,
        0x41 | 0x43 | 0x45 | 0x47 | 0x4B | 0x4C | 0x4E | 0x51..=0x59 | 0x5B | 0x5C | 0x5F => FLAG_NUMERIC_PAD,
        // F1~F20, Help/Home/End/PgUp/PgDn/ForwardDelete
        0x40 | 0x4F | 0x50 | 0x5A | 0x60..=0x65 | 0x67 | 0x69..=0x6B | 0x6D | 0x6F | 0x71..=0x7A => FLAG_SECONDARY_FN,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use taildesk_proto::keys::SUPPORTED_CODES;

    #[test]
    fn every_supported_code_is_mapped() {
        for c in SUPPORTED_CODES {
            assert!(action_for(c).is_some(), "표에 없는 code: {c}");
        }
    }

    #[test]
    fn vk_codes_are_unique_except_aliases() {
        // 서로 다른 W3C code 가 같은 키코드로 가면 안 된다 (의도한 별칭 제외)
        let aliases = [("PrintScreen", "F13"), ("ScrollLock", "F14"), ("Pause", "F15")];
        let mut seen: std::collections::HashMap<u16, &str> = Default::default();
        for c in SUPPORTED_CODES {
            let v = match action_for(c) {
                Some(KeyAction::Vk(v)) | Some(KeyAction::Modifier(v, _)) => v,
                _ => continue,
            };
            if let Some(prev) = seen.insert(v, c) {
                assert!(
                    aliases.iter().any(|(a, b)| (*a == prev && *b == *c) || (*a == *c && *b == prev)),
                    "{prev} 와 {c} 가 같은 키코드 0x{v:02X}"
                );
            }
        }
    }

    #[test]
    fn known_values() {
        // HIToolbox/Events.h 값과 대조
        assert_eq!(action_for("KeyA"), Some(KeyAction::Vk(0x00)));
        assert_eq!(action_for("KeyQ"), Some(KeyAction::Vk(0x0C)));
        assert_eq!(action_for("Digit0"), Some(KeyAction::Vk(0x1D)));
        assert_eq!(action_for("Enter"), Some(KeyAction::Vk(VK_RETURN)));
        assert_eq!(action_for("Backspace"), Some(KeyAction::Vk(0x33)));
        assert_eq!(action_for("Delete"), Some(KeyAction::Vk(0x75)));
        assert_eq!(action_for("ArrowUp"), Some(KeyAction::Vk(0x7E)));
        assert_eq!(action_for("F1"), Some(KeyAction::Vk(0x7A)));
        assert_eq!(action_for("F12"), Some(KeyAction::Vk(0x6F)));
        assert_eq!(action_for("MetaLeft"), Some(KeyAction::Modifier(0x37, Modifier::CommandL)));
        assert_eq!(action_for("AltLeft"), Some(KeyAction::Modifier(VK_OPTION, Modifier::OptionL)));
        assert_eq!(action_for("Lang1"), Some(KeyAction::ToggleInputSource));
        assert_eq!(action_for("Lang2"), Some(KeyAction::Hanja));
        assert_eq!(action_for("Nope"), None);
        assert_eq!(extra_flags(0x7E), FLAG_NUMERIC_PAD | FLAG_SECONDARY_FN);
        assert_eq!(extra_flags(0x00), 0);
        assert_eq!(Modifier::CommandL.flags() & FLAG_COMMAND, FLAG_COMMAND);
    }
}

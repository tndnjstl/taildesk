//! 원격 마우스·키보드 이벤트(`InputEvent`) → 폰 동작([`Op`]).
//!
//! | 원격 입력 | 폰 동작 |
//! |---|---|
//! | 왼쪽 버튼 누름·이동·뗌 | 한 손가락 터치 (탭·길게 누르기·끌기·쓸기 모두 이것으로) |
//! | 오른쪽 버튼 / 뒤로 버튼(3) | 뒤로 |
//! | 가운데 버튼 | 홈 |
//! | 앞으로 버튼(4) | 최근 앱 |
//! | 휠 | 그 자리에서 스크롤 (쓸기 제스처) |
//! | Escape, BrowserBack, Alt+← | 뒤로 |
//! | Home, BrowserHome, Meta(윈도우 키) 혼자 눌렀다 떼기 | 홈 |
//! | ContextMenu, Alt+Tab, Meta+Tab | 최근 앱 |
//! | Meta+N / Meta+A / Meta+L | 알림 창 / 빠른 설정 / 화면 잠금 (윈도우 단축키와 비슷하게) |
//! | PrintScreen | 폰 스크린샷 |
//! | Ctrl+Alt+Del (`sas`) | 전원 메뉴 |
//! | Enter, Backspace, Delete, Tab, 화살표, End, PageUp/Down | 입력칸 편집 ([`EditKey`]) |
//! | Ctrl+A / C / X / V | 모두 선택 / 복사 / 잘라내기 / 붙여넣기 |
//! | 글자 키(KeyA, Digit1, Minus …) | 미국 배열로 글자를 만들어 입력 (Shift·CapsLock 반영) |
//! | `txt` (IME 조합 결과·모바일 키보드·붙여넣기 타이핑) | 그대로 입력. 줄바꿈 하나만이면 Enter |
//! | 소리 크게/작게/음소거, 미디어 키 | 같은 동작 |
//! | `rel` (모두 떼기) | 진행 중인 터치 취소, 조합키 풀기 |

use taildesk_proto::{InputEvent, BTN_BACK, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, WHEEL_NOTCH};

use crate::ops::{EditKey, GlobalAction, MediaKey, Op, TouchAction};

const SHIFT_L: u8 = 1;
const SHIFT_R: u8 = 2;
const CTRL_L: u8 = 4;
const CTRL_R: u8 = 8;
const ALT_L: u8 = 16;
const ALT_R: u8 = 32;
const META_L: u8 = 64;
const META_R: u8 = 128;

fn modifier_bit(code: &str) -> Option<u8> {
    Some(match code {
        "ShiftLeft" => SHIFT_L,
        "ShiftRight" => SHIFT_R,
        "ControlLeft" => CTRL_L,
        "ControlRight" => CTRL_R,
        "AltLeft" => ALT_L,
        "AltRight" => ALT_R,
        "MetaLeft" | "OSLeft" => META_L,
        "MetaRight" | "OSRight" => META_R,
        _ => return None,
    })
}

/// 원격 입력 상태 (코어 실행 하나에 하나).
#[derive(Debug, Default)]
pub struct InputMapper {
    x: f64,
    y: f64,
    /// 왼쪽 버튼이 눌려 터치 중
    touching: bool,
    mods: u8,
    caps: bool,
    /// Meta 를 누른 뒤 다른 키를 안 눌렀다 (떼면 홈)
    meta_alone: bool,
}

impl InputMapper {
    pub fn new() -> Self {
        Self { x: 0.5, y: 0.5, ..Default::default() }
    }

    fn shift(&self) -> bool {
        self.mods & (SHIFT_L | SHIFT_R) != 0
    }
    fn ctrl(&self) -> bool {
        self.mods & (CTRL_L | CTRL_R) != 0
    }
    fn alt(&self) -> bool {
        self.mods & (ALT_L | ALT_R) != 0
    }
    fn meta(&self) -> bool {
        self.mods & (META_L | META_R) != 0
    }

    /// 지금 터치 중인지 (시험용)
    pub fn touching(&self) -> bool {
        self.touching
    }

    pub fn map(&mut self, ev: InputEvent) -> Vec<Op> {
        match ev {
            InputEvent::MouseMove { x, y } => {
                if !x.is_finite() || !y.is_finite() {
                    return vec![];
                }
                self.x = x.clamp(0.0, 1.0);
                self.y = y.clamp(0.0, 1.0);
                if self.touching {
                    vec![self.touch(TouchAction::Move)]
                } else {
                    vec![]
                }
            }
            InputEvent::MouseDown { b } => match b {
                BTN_LEFT if !self.touching => {
                    self.touching = true;
                    vec![self.touch(TouchAction::Down)]
                }
                BTN_RIGHT | BTN_BACK => vec![global(GlobalAction::Back)],
                BTN_MIDDLE => vec![global(GlobalAction::Home)],
                BTN_FORWARD => vec![global(GlobalAction::Recents)],
                _ => vec![],
            },
            InputEvent::MouseUp { b } => {
                if b == BTN_LEFT && self.touching {
                    self.touching = false;
                    vec![self.touch(TouchAction::Up)]
                } else {
                    vec![]
                }
            }
            InputEvent::Wheel { dx, dy } => {
                if self.touching || !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
                    return vec![];
                }
                vec![Op::Scroll { x: self.x, y: self.y, dx: dx / WHEEL_NOTCH, dy: dy / WHEEL_NOTCH }]
            }
            InputEvent::KeyDown { c } => self.key_down(&c),
            InputEvent::KeyUp { c } => self.key_up(&c),
            InputEvent::Text { s } => {
                if s.is_empty() {
                    vec![]
                } else if s == "\n" || s == "\r" || s == "\r\n" {
                    vec![Op::Key { k: EditKey::Enter, shift: false }]
                } else {
                    vec![Op::Text { s }]
                }
            }
            InputEvent::Sas => vec![global(GlobalAction::PowerDialog)],
            InputEvent::ReleaseAll => {
                self.mods = 0;
                self.meta_alone = false;
                if self.touching {
                    self.touching = false;
                    vec![self.touch(TouchAction::Cancel)]
                } else {
                    vec![]
                }
            }
        }
    }

    fn touch(&self, a: TouchAction) -> Op {
        Op::Touch { a, x: self.x, y: self.y }
    }

    fn key_down(&mut self, code: &str) -> Vec<Op> {
        if let Some(bit) = modifier_bit(code) {
            self.mods |= bit;
            if bit & (META_L | META_R) != 0 {
                self.meta_alone = true;
            }
            return vec![];
        }
        if self.meta() {
            self.meta_alone = false;
            let a = match code {
                "KeyN" => Some(GlobalAction::Notifications),
                "KeyA" => Some(GlobalAction::QuickSettings),
                "KeyL" => Some(GlobalAction::LockScreen),
                "KeyD" | "KeyH" => Some(GlobalAction::Home),
                "Tab" => Some(GlobalAction::Recents),
                "Backspace" | "Escape" | "ArrowLeft" => Some(GlobalAction::Back),
                "KeyS" if self.shift() => Some(GlobalAction::Screenshot),
                _ => None,
            };
            return a.map(global).into_iter().collect();
        }
        if self.alt() {
            match code {
                "Tab" => return vec![global(GlobalAction::Recents)],
                "ArrowLeft" => return vec![global(GlobalAction::Back)],
                _ => {}
            }
        }
        if self.ctrl() {
            let k = match code {
                "KeyA" => Some(EditKey::SelectAll),
                "KeyC" | "Insert" => Some(EditKey::Copy),
                "KeyX" => Some(EditKey::Cut),
                "KeyV" => Some(EditKey::Paste),
                "Backspace" => Some(EditKey::Backspace),
                "Delete" => Some(EditKey::Delete),
                "Enter" | "NumpadEnter" => Some(EditKey::Enter),
                "ArrowLeft" => Some(EditKey::Left),
                "ArrowRight" => Some(EditKey::Right),
                "Home" => None, // Ctrl+Home: 아래의 홈과 구별하지 않음
                _ => None,
            };
            return k.map(|k| Op::Key { k, shift: self.shift() }).into_iter().collect();
        }
        let shift = self.shift();
        let edit = |k| vec![Op::Key { k, shift }];
        match code {
            "Escape" | "BrowserBack" => vec![global(GlobalAction::Back)],
            "Home" | "BrowserHome" => vec![global(GlobalAction::Home)],
            "ContextMenu" => vec![global(GlobalAction::Recents)],
            "PrintScreen" => vec![global(GlobalAction::Screenshot)],
            "Enter" | "NumpadEnter" => edit(EditKey::Enter),
            "Backspace" => edit(EditKey::Backspace),
            "Delete" => edit(EditKey::Delete),
            "Tab" => edit(EditKey::Tab),
            "ArrowLeft" => edit(EditKey::Left),
            "ArrowRight" => edit(EditKey::Right),
            "ArrowUp" => edit(EditKey::Up),
            "ArrowDown" => edit(EditKey::Down),
            "End" => edit(EditKey::End),
            "PageUp" => edit(EditKey::PageUp),
            "PageDown" => edit(EditKey::PageDown),
            "Insert" if shift => vec![Op::Key { k: EditKey::Paste, shift: false }],
            "AudioVolumeUp" | "VolumeUp" => vec![Op::Volume { d: 1 }],
            "AudioVolumeDown" | "VolumeDown" => vec![Op::Volume { d: -1 }],
            "AudioVolumeMute" | "VolumeMute" => vec![Op::Volume { d: 0 }],
            "MediaPlayPause" => vec![Op::Media { k: MediaKey::PlayPause }],
            "MediaTrackNext" => vec![Op::Media { k: MediaKey::Next }],
            "MediaTrackPrevious" => vec![Op::Media { k: MediaKey::Previous }],
            "MediaStop" => vec![Op::Media { k: MediaKey::Stop }],
            "CapsLock" => {
                self.caps = !self.caps;
                vec![]
            }
            _ => match char_for(code, shift, self.caps) {
                Some(ch) => vec![Op::Text { s: ch.to_string() }],
                None => vec![],
            },
        }
    }

    fn key_up(&mut self, code: &str) -> Vec<Op> {
        if let Some(bit) = modifier_bit(code) {
            let was_meta = bit & (META_L | META_R) != 0 && self.mods & bit != 0;
            self.mods &= !bit;
            if was_meta && self.meta_alone && !self.meta() {
                self.meta_alone = false;
                return vec![global(GlobalAction::Home)];
            }
        }
        vec![]
    }
}

fn global(a: GlobalAction) -> Op {
    Op::Global { a }
}

/// W3C code → 미국 배열 글자. 글자를 만들지 않는 키면 None.
pub fn char_for(code: &str, shift: bool, caps: bool) -> Option<char> {
    if let Some(l) = code.strip_prefix("Key") {
        let b = l.as_bytes();
        if b.len() == 1 && b[0].is_ascii_uppercase() {
            let upper = shift ^ caps;
            return Some(if upper { b[0] as char } else { b[0].to_ascii_lowercase() as char });
        }
        return None;
    }
    if let Some(d) = code.strip_prefix("Digit") {
        let b = d.as_bytes();
        if b.len() == 1 && b[0].is_ascii_digit() {
            let i = (b[0] - b'0') as usize;
            return Some(if shift { ")!@#$%^&*(".as_bytes()[i] as char } else { b[0] as char });
        }
        return None;
    }
    if let Some(d) = code.strip_prefix("Numpad") {
        let b = d.as_bytes();
        if b.len() == 1 && b[0].is_ascii_digit() {
            return Some(b[0] as char);
        }
        return match d {
            "Add" => Some('+'),
            "Subtract" => Some('-'),
            "Multiply" => Some('*'),
            "Divide" => Some('/'),
            "Decimal" => Some('.'),
            "Equal" => Some('='),
            "Comma" => Some(','),
            _ => None,
        };
    }
    let (n, s) = match code {
        "Space" => (' ', ' '),
        "Minus" => ('-', '_'),
        "Equal" => ('=', '+'),
        "BracketLeft" => ('[', '{'),
        "BracketRight" => (']', '}'),
        "Backslash" | "IntlBackslash" => ('\\', '|'),
        "Semicolon" => (';', ':'),
        "Quote" => ('\'', '"'),
        "Backquote" => ('`', '~'),
        "Comma" => (',', '<'),
        "Period" => ('.', '>'),
        "Slash" => ('/', '?'),
        _ => return None,
    };
    Some(if shift { s } else { n })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kd(c: &str) -> InputEvent {
        InputEvent::KeyDown { c: c.into() }
    }
    fn ku(c: &str) -> InputEvent {
        InputEvent::KeyUp { c: c.into() }
    }
    fn run(m: &mut InputMapper, evs: Vec<InputEvent>) -> Vec<Op> {
        evs.into_iter().flat_map(|e| m.map(e)).collect()
    }
    fn text(s: &str) -> Op {
        Op::Text { s: s.into() }
    }

    #[test]
    fn tap_drag_and_buttons() {
        let mut m = InputMapper::new();
        let ops = run(
            &mut m,
            vec![
                InputEvent::MouseMove { x: 0.2, y: 0.3 }, // 안 누르고 이동 → 아무것도 안 함
                InputEvent::MouseDown { b: 0 },
                InputEvent::MouseMove { x: 0.25, y: 0.5 },
                InputEvent::MouseDown { b: 0 }, // 중복 누름 무시
                InputEvent::MouseUp { b: 0 },
                InputEvent::MouseUp { b: 0 }, // 중복 뗌 무시
                InputEvent::MouseMove { x: 2.0, y: -1.0 },
                InputEvent::MouseMove { x: f64::NAN, y: 0.0 },
                InputEvent::MouseDown { b: 2 },
                InputEvent::MouseUp { b: 2 },
                InputEvent::MouseDown { b: 1 },
                InputEvent::MouseDown { b: 3 },
                InputEvent::MouseDown { b: 4 },
            ],
        );
        assert_eq!(
            ops,
            vec![
                Op::Touch { a: TouchAction::Down, x: 0.2, y: 0.3 },
                Op::Touch { a: TouchAction::Move, x: 0.25, y: 0.5 },
                Op::Touch { a: TouchAction::Up, x: 0.25, y: 0.5 },
                Op::Global { a: GlobalAction::Back },
                Op::Global { a: GlobalAction::Home },
                Op::Global { a: GlobalAction::Back },
                Op::Global { a: GlobalAction::Recents },
            ]
        );
        // 마지막 위치는 화면 안으로 잘림
        assert_eq!(m.map(InputEvent::Wheel { dx: 0.0, dy: 240.0 }), vec![Op::Scroll { x: 1.0, y: 0.0, dx: 0.0, dy: 2.0 }]);
        assert!(m.map(InputEvent::Wheel { dx: 0.0, dy: 0.0 }).is_empty());
    }

    #[test]
    fn release_all_cancels_touch_and_mods() {
        let mut m = InputMapper::new();
        m.map(InputEvent::MouseMove { x: 0.5, y: 0.5 });
        m.map(InputEvent::MouseDown { b: 0 });
        m.map(kd("ShiftLeft"));
        // 터치 중 휠은 무시
        assert!(m.map(InputEvent::Wheel { dx: 0.0, dy: 120.0 }).is_empty());
        assert_eq!(m.map(InputEvent::ReleaseAll), vec![Op::Touch { a: TouchAction::Cancel, x: 0.5, y: 0.5 }]);
        assert!(!m.touching());
        assert_eq!(m.map(kd("KeyA")), vec![text("a")], "Shift 가 풀려야 함");
        assert!(m.map(InputEvent::ReleaseAll).is_empty());
    }

    #[test]
    fn typing_with_shift_and_caps() {
        let mut m = InputMapper::new();
        let ops = run(
            &mut m,
            vec![
                kd("KeyH"),
                ku("KeyH"),
                kd("ShiftLeft"),
                kd("KeyI"),
                kd("Digit1"),
                ku("ShiftLeft"),
                kd("Space"),
                kd("CapsLock"),
                kd("KeyQ"),
                kd("ShiftRight"),
                kd("KeyQ"),
                kd("Slash"),
                ku("ShiftRight"),
                kd("Numpad7"),
                kd("NumpadAdd"),
                kd("F5"),
                kd("Lang1"),
            ],
        );
        let s: String = ops
            .iter()
            .map(|o| match o {
                Op::Text { s } => s.as_str(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(s, "hI! Qq?7+");
    }

    #[test]
    fn editing_keys_and_ctrl_combos() {
        let mut m = InputMapper::new();
        assert_eq!(m.map(kd("Enter")), vec![Op::Key { k: EditKey::Enter, shift: false }]);
        assert_eq!(m.map(kd("Backspace")), vec![Op::Key { k: EditKey::Backspace, shift: false }]);
        m.map(kd("ShiftLeft"));
        assert_eq!(m.map(kd("ArrowLeft")), vec![Op::Key { k: EditKey::Left, shift: true }]);
        m.map(ku("ShiftLeft"));
        m.map(kd("ControlLeft"));
        assert_eq!(m.map(kd("KeyA")), vec![Op::Key { k: EditKey::SelectAll, shift: false }]);
        assert_eq!(m.map(kd("KeyC")), vec![Op::Key { k: EditKey::Copy, shift: false }]);
        assert_eq!(m.map(kd("KeyX")), vec![Op::Key { k: EditKey::Cut, shift: false }]);
        assert_eq!(m.map(kd("KeyV")), vec![Op::Key { k: EditKey::Paste, shift: false }]);
        assert!(m.map(kd("KeyZ")).is_empty(), "모르는 Ctrl 조합은 글자를 넣지 않음");
        m.map(ku("ControlLeft"));
        assert_eq!(m.map(kd("KeyZ")), vec![text("z")]);
    }

    #[test]
    fn global_keys() {
        let mut m = InputMapper::new();
        assert_eq!(m.map(kd("Escape")), vec![Op::Global { a: GlobalAction::Back }]);
        assert_eq!(m.map(kd("BrowserBack")), vec![Op::Global { a: GlobalAction::Back }]);
        assert_eq!(m.map(kd("Home")), vec![Op::Global { a: GlobalAction::Home }]);
        assert_eq!(m.map(kd("ContextMenu")), vec![Op::Global { a: GlobalAction::Recents }]);
        assert_eq!(m.map(kd("PrintScreen")), vec![Op::Global { a: GlobalAction::Screenshot }]);
        assert_eq!(m.map(InputEvent::Sas), vec![Op::Global { a: GlobalAction::PowerDialog }]);
        // Meta 혼자 → 떼는 순간 홈
        assert!(m.map(kd("MetaLeft")).is_empty());
        assert_eq!(m.map(ku("MetaLeft")), vec![Op::Global { a: GlobalAction::Home }]);
        // Meta+N → 알림, 뗄 때 홈 아님
        m.map(kd("MetaLeft"));
        assert_eq!(m.map(kd("KeyN")), vec![Op::Global { a: GlobalAction::Notifications }]);
        assert!(m.map(ku("MetaLeft")).is_empty());
        m.map(kd("MetaRight"));
        assert_eq!(m.map(kd("KeyA")), vec![Op::Global { a: GlobalAction::QuickSettings }]);
        assert_eq!(m.map(kd("KeyL")), vec![Op::Global { a: GlobalAction::LockScreen }]);
        assert_eq!(m.map(kd("Tab")), vec![Op::Global { a: GlobalAction::Recents }]);
        m.map(ku("MetaRight"));
        // Alt+Tab, Alt+←
        m.map(kd("AltLeft"));
        assert_eq!(m.map(kd("Tab")), vec![Op::Global { a: GlobalAction::Recents }]);
        assert_eq!(m.map(kd("ArrowLeft")), vec![Op::Global { a: GlobalAction::Back }]);
        m.map(ku("AltLeft"));
        assert_eq!(m.map(kd("AudioVolumeUp")), vec![Op::Volume { d: 1 }]);
        assert_eq!(m.map(kd("AudioVolumeMute")), vec![Op::Volume { d: 0 }]);
        assert_eq!(m.map(kd("MediaPlayPause")), vec![Op::Media { k: MediaKey::PlayPause }]);
    }

    #[test]
    fn text_events() {
        let mut m = InputMapper::new();
        assert_eq!(m.map(InputEvent::Text { s: "안녕하세요".into() }), vec![text("안녕하세요")]);
        assert_eq!(m.map(InputEvent::Text { s: "\n".into() }), vec![Op::Key { k: EditKey::Enter, shift: false }]);
        assert_eq!(m.map(InputEvent::Text { s: "a\nb".into() }), vec![text("a\nb")]);
        assert!(m.map(InputEvent::Text { s: String::new() }).is_empty());
    }

    #[test]
    fn every_supported_code_is_safe() {
        // 모든 W3C code 를 눌렀다 떼도 패닉 없이, 글자 키는 글자 하나만 만든다
        for code in taildesk_proto::keys::SUPPORTED_CODES {
            let mut m = InputMapper::new();
            let ops = run(&mut m, vec![kd(code), ku(code)]);
            assert!(ops.len() <= 1, "{code}: {ops:?}");
            if let Some(Op::Text { s }) = ops.first() {
                assert_eq!(s.chars().count(), 1, "{code}");
            }
        }
    }
}

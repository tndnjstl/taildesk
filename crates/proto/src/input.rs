//! `input` 데이터채널 (ordered, reliable). 메시지 하나 = JSON 하나.
//!
//! 좌표는 **현재 보고 있는 화면** 기준 0.0~1.0 정규화 값.

use serde::{Deserialize, Serialize};

/// 마우스 버튼 번호 = W3C `MouseEvent.button`.
pub const BTN_LEFT: u8 = 0;
pub const BTN_MIDDLE: u8 = 1;
pub const BTN_RIGHT: u8 = 2;
pub const BTN_BACK: u8 = 3;
pub const BTN_FORWARD: u8 = 4;

/// 휠 한 칸 = 120 (윈도우 WHEEL_DELTA 와 같음).
pub const WHEEL_NOTCH: f64 = 120.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum InputEvent {
    /// 마우스 이동 (절대 좌표, 0~1)
    #[serde(rename = "mm")]
    MouseMove { x: f64, y: f64 },
    #[serde(rename = "md")]
    MouseDown { b: u8 },
    #[serde(rename = "mu")]
    MouseUp { b: u8 },
    /// 휠. 120 = 한 칸. dy 양수 = 아래로 스크롤(브라우저 WheelEvent.deltaY 와 같은 방향),
    /// dx 양수 = 오른쪽.
    #[serde(rename = "wh")]
    Wheel {
        #[serde(default)]
        dx: f64,
        #[serde(default)]
        dy: f64,
    },
    /// 키 누름/뗌. `c` = W3C `KeyboardEvent.code` (예: "KeyA", "ControlLeft", "Lang1"=한/영)
    #[serde(rename = "kd")]
    KeyDown { c: String },
    #[serde(rename = "ku")]
    KeyUp { c: String },
    /// 유니코드 문자열 입력 (IME 조합 결과, 붙여넣기 타이핑)
    #[serde(rename = "txt")]
    Text { s: String },
    /// Ctrl+Alt+Del (보안 주의 시퀀스)
    #[serde(rename = "sas")]
    Sas,
    /// 눌린 키·버튼 모두 떼기 (창 포커스 잃음, 연결 끊김 때)
    #[serde(rename = "rel")]
    ReleaseAll,
}

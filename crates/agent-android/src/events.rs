//! Kotlin → Rust 이벤트 (`nativeEvent(json)`). 스크린샷·프레임은 바이너리라 따로(`nativeScreenshot`, `nativePushFrame`).
//!
//! | JSON | 코어로 가는 이벤트 |
//! |---|---|
//! | `{"ev":"displays","list":[DisplayInfo],"current":0}` | `Displays` (화면 크기·회전이 바뀔 때마다) |
//! | `{"ev":"state","state":DesktopState}` | `State` (잠금·화면 꺼짐·권한 문제) |
//! | `{"ev":"clipboard","text":"…"}` | `Clipboard` (폰 클립보드가 바뀜) |
//! | `{"ev":"clipboardReply","req":1,"text":"…"\|null}` | `ClipboardReply` |
//! | `{"ev":"kick","id":"s-…"\|"*"}` | `KickRequest` (알림의 [끊기]. `*` = 모두) |
//! | `{"ev":"log","level":"warn","msg":"…"}` | `Log` |
//! | `{"ev":"chatReply","text":"…"}` | `ChatReply` (채팅 알림에서 답장) |
//! | `{"ev":"media","videoEncoder":"c2.exynos.h264.encoder","hardware":true}` | `MediaInfo` (고른 인코더, `/api/info` 의 `media`) |

use serde::Deserialize;
use taildesk_proto::{DesktopEvent, DesktopState, DisplayInfo, MediaInfo};

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "ev", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum KotlinEvent {
    Displays {
        list: Vec<DisplayInfo>,
        #[serde(default)]
        current: u32,
    },
    State {
        state: DesktopState,
    },
    Clipboard {
        text: String,
    },
    ClipboardReply {
        req: u64,
        #[serde(default)]
        text: Option<String>,
    },
    Kick {
        id: String,
    },
    Log {
        #[serde(default)]
        level: String,
        msg: String,
    },
    ChatReply {
        text: String,
    },
    Media {
        video_encoder: String,
        #[serde(default)]
        hardware: bool,
    },
}

impl KotlinEvent {
    pub fn parse(json: &str) -> Result<Self, String> {
        serde_json::from_str(json).map_err(|e| format!("이벤트 JSON 오류: {e}"))
    }

    /// `Kick{"*"}` 처럼 여러 이벤트가 될 수 있는 것은 [`crate::agent`] 가 처리한다. 나머지는 하나로.
    pub fn into_desktop(self) -> DesktopEvent {
        match self {
            KotlinEvent::Displays { list, current } => DesktopEvent::Displays { list, current },
            KotlinEvent::State { state } => DesktopEvent::State(state),
            KotlinEvent::Clipboard { text } => DesktopEvent::Clipboard { text },
            KotlinEvent::ClipboardReply { req, text } => DesktopEvent::ClipboardReply { req, text },
            KotlinEvent::Kick { id } => DesktopEvent::KickRequest { id },
            KotlinEvent::Log { level, msg } => DesktopEvent::Log { level: if level.is_empty() { "info".into() } else { level }, msg },
            KotlinEvent::ChatReply { text } => DesktopEvent::ChatReply { text },
            KotlinEvent::Media { video_encoder, hardware } => DesktopEvent::MediaInfo(MediaInfo {
                video_encoder,
                hardware,
                audio: false,
                audio_source: "안드로이드 폰은 원격 소리를 보내지 않음".into(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_all() {
        let d = KotlinEvent::parse(
            r#"{"ev":"displays","list":[{"id":0,"name":"SM-G998N","x":0,"y":0,"width":1440,"height":3200,"scale":3.5,"primary":true}],"current":0}"#,
        )
        .unwrap();
        match d.into_desktop() {
            DesktopEvent::Displays { list, current } => {
                assert_eq!(current, 0);
                assert_eq!((list[0].width, list[0].height), (1440, 3200));
                assert_eq!(list[0].scale, 3.5);
            }
            other => panic!("{other:?}"),
        }
        let s = KotlinEvent::parse(r#"{"ev":"state","state":{"desktop":"default","sessionId":0,"user":"S21","locked":true,"capturing":false,"problems":["화면 공유 허용 필요"]}}"#).unwrap();
        match s.into_desktop() {
            DesktopEvent::State(st) => {
                assert!(st.locked);
                assert_eq!(st.problems, vec!["화면 공유 허용 필요".to_string()]);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            KotlinEvent::parse(r#"{"ev":"clipboardReply","req":5,"text":null}"#).unwrap().into_desktop(),
            DesktopEvent::ClipboardReply { req: 5, text: None }
        );
        assert_eq!(
            KotlinEvent::parse(r#"{"ev":"clipboardReply","req":6}"#).unwrap().into_desktop(),
            DesktopEvent::ClipboardReply { req: 6, text: None }
        );
        match KotlinEvent::parse(r#"{"ev":"media","videoEncoder":"c2.exynos.h264.encoder","hardware":true}"#).unwrap().into_desktop() {
            DesktopEvent::MediaInfo(m) => {
                assert_eq!(m.video_encoder, "c2.exynos.h264.encoder");
                assert!(m.hardware && !m.audio);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(KotlinEvent::parse(r#"{"ev":"kick","id":"s-1"}"#).unwrap().into_desktop(), DesktopEvent::KickRequest { id: "s-1".into() });
        assert_eq!(
            KotlinEvent::parse(r#"{"ev":"log","msg":"안녕"}"#).unwrap().into_desktop(),
            DesktopEvent::Log { level: "info".into(), msg: "안녕".into() }
        );
        assert!(KotlinEvent::parse(r#"{"ev":"nope"}"#).is_err());
        assert!(KotlinEvent::parse("not json").is_err());
    }
}

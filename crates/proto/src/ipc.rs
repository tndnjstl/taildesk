//! 윈도우 서비스 ↔ 세션 헬퍼 파이프 프레이밍.
//!
//! 프레임 = `u32 LE 길이` + MessagePack(이름 있는 필드, `rmp_serde::to_vec_named`) 본문.
//! 서비스 → 헬퍼: [`crate::DesktopCommand`], 헬퍼 → 서비스: [`crate::DesktopEvent`].
//! (헬퍼는 연결 직후 [`HelperHello`] 를 먼저 보낸다.)

use serde::{de::DeserializeOwned, Deserialize, Serialize};

/// 프레임 최대 크기 (스크린샷 PNG 포함)
pub const MAX_FRAME: usize = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("encode: {0}")]
    Encode(#[from] rmp_serde::encode::Error),
    #[error("decode: {0}")]
    Decode(#[from] rmp_serde::decode::Error),
    #[error("frame too large: {0}")]
    TooLarge(usize),
}

/// 헬퍼가 파이프 연결 직후 보내는 첫 메시지.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HelperHello {
    pub session_id: u32,
    pub pid: u32,
    pub version: String,
}

/// 길이 접두어까지 붙인 프레임 바이트.
pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>, IpcError> {
    let body = rmp_serde::to_vec_named(msg)?;
    if body.len() > MAX_FRAME {
        return Err(IpcError::TooLarge(body.len()));
    }
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// 길이 접두어를 뺀 본문을 해석.
pub fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, IpcError> {
    Ok(rmp_serde::from_slice(body)?)
}

/// 길이 접두어(4바이트) 해석. 너무 크면 오류.
pub fn frame_len(prefix: [u8; 4]) -> Result<usize, IpcError> {
    let n = u32::from_le_bytes(prefix) as usize;
    if n > MAX_FRAME {
        return Err(IpcError::TooLarge(n));
    }
    Ok(n)
}

/// 동기 읽기 (헬퍼 쪽 등에서 사용).
pub fn read_frame<R: std::io::Read, T: DeserializeOwned>(r: &mut R) -> Result<T, IpcError> {
    let mut p = [0u8; 4];
    r.read_exact(&mut p)?;
    let n = frame_len(p)?;
    let mut body = vec![0u8; n];
    r.read_exact(&mut body)?;
    decode(&body)
}

/// 동기 쓰기.
pub fn write_frame<W: std::io::Write, T: Serialize>(w: &mut W, msg: &T) -> Result<(), IpcError> {
    let buf = encode(msg)?;
    w.write_all(&buf)?;
    w.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;

    #[test]
    fn roundtrip_commands_and_events() {
        let cmds = vec![
            DesktopCommand::StartStream,
            DesktopCommand::Input { display: 1, event: InputEvent::MouseMove { x: 0.5, y: 0.25 } },
            DesktopCommand::Input { display: 0, event: InputEvent::Sas },
            DesktopCommand::Input { display: 0, event: InputEvent::KeyDown { c: "KeyA".into() } },
            DesktopCommand::SetEncoding(EncodingParams::default()),
            DesktopCommand::Screenshot { req: 7, display: None, scale: 0.5, format: ImageFormat::Jpeg, quality: 80 },
            DesktopCommand::Banner { sessions: vec![SessionInfo::default()] },
        ];
        for c in cmds {
            let buf = encode(&c).unwrap();
            let back: DesktopCommand = read_frame(&mut &buf[..]).unwrap();
            assert_eq!(back, c);
        }
        let evs = vec![
            DesktopEvent::Frame { data: vec![0, 0, 0, 1, 0x67, 1, 2, 3], keyframe: true, ts_us: 9, width: 1920, height: 1080 },
            DesktopEvent::Screenshot { req: 1, result: Err("nope".into()) },
            DesktopEvent::Screenshot {
                req: 2,
                result: Ok(Screenshot { data: vec![1; 10], format: ImageFormat::Png, display: 0, width: 1, height: 1, native_width: 1, native_height: 1 }),
            },
            DesktopEvent::State(DesktopState { desktop: "winlogon".into(), session_id: 1, user: "mira".into(), locked: true, capturing: false, problems: vec!["화면 기록 권한 없음".into()] }),
            DesktopEvent::Cursor(CursorShape { id: "ab".into(), png: vec![1, 2], hx: 1, hy: 2, w: 32, h: 32 }),
        ];
        for e in evs {
            let buf = encode(&e).unwrap();
            let back: DesktopEvent = read_frame(&mut &buf[..]).unwrap();
            assert_eq!(back, e);
        }
        // 프레임 바이트가 bin 으로 실려 크기가 부풀지 않는지
        let big = DesktopEvent::Frame { data: vec![7; 100_000], keyframe: false, ts_us: 0, width: 1, height: 1 };
        assert!(encode(&big).unwrap().len() < 100_200);
    }

    #[test]
    fn json_shapes() {
        let s = serde_json::to_string(&InputEvent::MouseMove { x: 0.5, y: 0.5 }).unwrap();
        assert_eq!(s, r#"{"t":"mm","x":0.5,"y":0.5}"#);
        let s = serde_json::to_string(&ClientControl::Quality { max_bitrate: Some(1), max_fps: None, scale: None, auto: None }).unwrap();
        assert_eq!(s, r#"{"t":"quality","maxBitrate":1,"maxFps":null,"scale":null}"#);
        let c: ClientSignal = serde_json::from_str(r#"{"t":"hello","client":{"name":"x","platform":"web","app":"web"},"viewOnly":true}"#).unwrap();
        assert!(matches!(c, ClientSignal::Hello { view_only: true, .. }));
        let ice: ClientSignal = serde_json::from_str(r#"{"t":"ice","candidate":{"candidate":"candidate:1 1 udp 1 1.2.3.4 5 typ host","sdpMid":"0","sdpMLineIndex":0,"usernameFragment":"ab"}}"#).unwrap();
        assert!(matches!(ice, ClientSignal::Ice { candidate: IceCandidate { sdp_mline_index: Some(0), .. } }));
        let a: InputRequest = serde_json::from_str(r#"{"actions":[{"type":"click","x":10,"y":20},{"type":"key","combo":"ctrl+c"},{"type":"drag","fromX":1,"fromY":2,"toX":3,"toY":4}]}"#).unwrap();
        assert_eq!(a.actions.len(), 3);
        assert!(matches!(a.actions[0], Action::Click { count: 1, button: MouseButton::Left, .. }));
        let s = serde_json::to_string(&AgentControl::Sessions { list: vec![], self_id: "a".into() }).unwrap();
        assert_eq!(s, r#"{"t":"sessions","list":[],"selfId":"a"}"#);
        let s = serde_json::to_string(&AgentControl::CursorId { id: "z".into() }).unwrap();
        assert_eq!(s, r#"{"t":"cursorId","id":"z"}"#);
    }

    /// media 담당 추가분: 소리·자동 화질·인코더 정보 (구버전 메시지와도 호환)
    #[test]
    fn media_shapes() {
        // 구버전 클라의 quality (auto 없음) → auto: None
        let q: ClientControl = serde_json::from_str(r#"{"t":"quality","maxBitrate":1,"maxFps":30,"scale":1}"#).unwrap();
        assert!(matches!(q, ClientControl::Quality { auto: None, .. }));
        let q: ClientControl = serde_json::from_str(r#"{"t":"quality","maxBitrate":null,"maxFps":null,"scale":null,"auto":true}"#).unwrap();
        assert!(matches!(q, ClientControl::Quality { auto: Some(true), .. }));
        let a: ClientControl = serde_json::from_str(r#"{"t":"audio","on":true}"#).unwrap();
        assert_eq!(a, ClientControl::Audio { on: true });
        let s = serde_json::to_string(&AgentControl::Audio { on: true, available: false }).unwrap();
        assert_eq!(s, r#"{"t":"audio","on":true,"available":false}"#);
        // 구버전 에이전트의 quality (auto 없음)
        let q: AgentControl = serde_json::from_str(r#"{"t":"quality","maxBitrate":8000000,"maxFps":30,"scale":1.0}"#).unwrap();
        assert!(matches!(q, AgentControl::Quality { auto: false, .. }));
        let m = MediaStatus { video_encoder: "VideoToolbox".into(), hardware: true, target_bitrate: 5_000_000, target_fps: 60, auto: true, ..Default::default() };
        let s = serde_json::to_string(&AgentControl::Media(m.clone())).unwrap();
        assert!(s.starts_with(r#"{"t":"media","videoEncoder":"VideoToolbox","hardware":true,"targetBitrate":5000000"#), "{s}");
        assert_eq!(serde_json::from_str::<AgentControl>(&s).unwrap(), AgentControl::Media(m));
        // 구버전 HostInfo (media 없음)
        let h: HostInfo = serde_json::from_str(r#"{"name":"a","hostname":"b","os":"windows","osVersion":"","version":"0.1.0","protocol":1,"tailscaleIps":[],"dnsName":"","displays":[],"currentDisplay":0,"state":{"desktop":"default","sessionId":1,"user":"","locked":false,"capturing":false},"sessions":[]}"#).unwrap();
        assert_eq!(h.media, MediaStatus::default());
        // 파이프: 소리 패킷·인코더 정보·SetAudio
        for e in [
            DesktopEvent::Audio { data: vec![0xfc, 1, 2], ts_us: 20_000, samples: 960 },
            DesktopEvent::MediaInfo(MediaInfo { video_encoder: "openh264".into(), hardware: false, audio: true, audio_source: "WASAPI".into() }),
        ] {
            let buf = encode(&e).unwrap();
            assert_eq!(read_frame::<_, DesktopEvent>(&mut &buf[..]).unwrap(), e);
        }
        let c = DesktopCommand::SetAudio { on: true };
        assert_eq!(read_frame::<_, DesktopCommand>(&mut &encode(&c).unwrap()[..]).unwrap(), c);
    }
}

//! 에이전트 설정 (환경 변수 + 설정 파일). 윈도우·맥 에이전트의 main 이 같이 쓴다.
//!
//! 설정 파일 (JSON, 없어도 됨):
//! - 윈도우: `%ProgramData%\TailDesk\config.json`
//! - 맥: `~/Library/Application Support/TailDesk/config.json`
//! - 그 밖: `$XDG_CONFIG_HOME/taildesk/config.json` (없으면 `~/.config/taildesk/config.json`)
//!
//! ```json
//! { "server": "http://100.115.34.104:47900" }
//! ```
//!
//! 서버 주소 우선순위: 환경 변수 `TAILDESK_SERVER` → 설정 파일 `server` → 기본값
//! ([`taildesk_proto::server::DEFAULT_SERVER`]). **빈 문자열이면 서버를 쓰지 않는다** (직접 접속만).

use std::path::PathBuf;

use serde_json::Value;

/// 설정 파일 경로 (OS 별). 홈·ProgramData 를 모르면 None.
pub fn config_path() -> Option<PathBuf> {
    if cfg!(windows) {
        let base = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        Some(base.join("TailDesk").join("config.json"))
    } else if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join("Library/Application Support/TailDesk/config.json"))
    } else {
        let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            Some(x) => PathBuf::from(x),
            None => PathBuf::from(std::env::var_os("HOME")?).join(".config"),
        };
        Some(base.join("taildesk").join("config.json"))
    }
}

/// 설정 파일의 키 하나 (문자열). 파일이 없거나 형식이 틀리면 None.
fn file_value(key: &str) -> Option<String> {
    let path = config_path()?;
    let text = std::fs::read_to_string(&path).ok()?;
    match serde_json::from_str::<Value>(&text) {
        Ok(v) => v.get(key).and_then(Value::as_str).map(str::to_string),
        Err(e) => {
            tracing::warn!("설정 파일 {} 을(를) 해석할 수 없습니다 (무시): {e}", path.display());
            None
        }
    }
}

/// 서버 주소 결정 규칙 (시험용으로 분리): 환경 변수 → 설정 파일 → 기본값. 빈 문자열 = 끔.
fn pick(env: Option<String>, file: Option<String>) -> Option<String> {
    let v = env.or(file).unwrap_or_else(|| taildesk_proto::server::DEFAULT_SERVER.to_string());
    let v = v.trim().to_string();
    if v.is_empty() || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("none") {
        None
    } else {
        Some(v)
    }
}

/// 에이전트가 붙을 TailDesk 서버 주소. None = 서버 쓰지 않음.
///
/// 예: `AgentConfig { server: taildesk_agent_core::settings::server(), ..Default::default() }`
pub fn server() -> Option<String> {
    pick(std::env::var("TAILDESK_SERVER").ok(), file_value("server"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_rules() {
        let def = Some(taildesk_proto::server::DEFAULT_SERVER.to_string());
        assert_eq!(pick(None, None), def);
        assert_eq!(pick(Some("".into()), Some("http://x:1".into())), None, "환경 변수의 빈 값 = 끔");
        assert_eq!(pick(None, Some(" ".into())), None, "설정 파일의 빈 값 = 끔");
        assert_eq!(pick(None, Some("han-ubuntu".into())).as_deref(), Some("han-ubuntu"));
        assert_eq!(pick(Some("http://127.0.0.1:5".into()), Some("han-ubuntu".into())).as_deref(), Some("http://127.0.0.1:5"));
        assert_eq!(pick(Some("off".into()), None), None);
        assert!(config_path().is_some());
    }
}

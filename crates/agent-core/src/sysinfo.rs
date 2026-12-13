//! OS 정보 (호스트 이름 등).

/// OS 호스트 이름. 실패하면 "unknown".
pub fn hostname() -> String {
    #[cfg(windows)]
    {
        if let Ok(n) = std::env::var("COMPUTERNAME") {
            if !n.trim().is_empty() {
                return n.trim().to_string();
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(out) = std::process::Command::new("hostname").output() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s.strip_suffix(".local").unwrap_or(&s).to_string();
            }
        }
        if let Ok(n) = std::env::var("HOSTNAME") {
            if !n.trim().is_empty() {
                return n.trim().to_string();
            }
        }
    }
    "unknown".to_string()
}

/// 사람이 읽는 "누구" 표기: `기기(사용자)`.
pub fn who(device: &str, user: &str) -> String {
    match (device.is_empty(), user.is_empty()) {
        (false, false) => format!("{device}({user})"),
        (false, true) => device.to_string(),
        (true, false) => user.to_string(),
        (true, true) => "알 수 없는 기기".to_string(),
    }
}

/// 문자열을 최대 `max` 글자(char)로 자른다.
pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

//! 파일 관리자·원격 동작용 플랫폼 기능: 사용자 폴더, 휴지통, 화면 잠그기, 에이전트 재시작.
//!
//! 맥 에이전트는 로그인한 사용자 권한으로 돌므로 '콘솔 사용자' = 이 프로세스 사용자다.

use std::path::{Path, PathBuf};
use std::time::Duration;

use objc2::rc::autoreleasepool;
use objc2_foundation::{NSFileManager, NSString, NSURL};
use taildesk_proto::UserDirs;

/// 홈 폴더
pub fn home_dir() -> String {
    std::env::var("HOME").ok().filter(|h| !h.is_empty()).unwrap_or_else(|| objc2_foundation::NSHomeDirectory().to_string())
}

/// 홈·바탕화면·문서·다운로드 (없는 폴더는 빈 문자열)
pub fn user_dirs() -> UserDirs {
    let home = home_dir();
    let sub = |n: &str| {
        let p = Path::new(&home).join(n);
        if p.is_dir() {
            p.to_string_lossy().into_owned()
        } else {
            String::new()
        }
    };
    UserDirs { user: crate::shared::current_user(), desktop: sub("Desktop"), documents: sub("Documents"), downloads: sub("Downloads"), home }
}

/// 하나를 휴지통으로. 돌려주는 값: 휴지통 안의 새 경로
pub fn trash_one(path: &str) -> Result<Option<PathBuf>, String> {
    autoreleasepool(|_| {
        let fm = NSFileManager::defaultManager();
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        let mut out: Option<objc2::rc::Retained<NSURL>> = None;
        match fm.trashItemAtURL_resultingItemURL_error(&url, Some(&mut out)) {
            Ok(()) => Ok(out.and_then(|u| u.path()).map(|p| PathBuf::from(p.to_string()))),
            Err(e) => Err(e.localizedDescription().to_string()),
        }
    })
}

/// 여러 개를 휴지통으로. 실패한 것이 있으면 모아서 오류 문구
pub fn trash(paths: &[String]) -> Option<String> {
    let mut fails = Vec::new();
    for p in paths {
        if let Err(e) = trash_one(p) {
            let name = Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.clone());
            tracing::warn!("휴지통으로 옮기지 못함 {p}: {e}");
            fails.push(format!("{name}: {e}"));
        }
    }
    if fails.is_empty() {
        None
    } else {
        Some(format!("{}개를 휴지통으로 옮기지 못했습니다 — {}", fails.len(), fails.join(" / ")))
    }
}

/// 화면 잠그기. login.framework 의 SACLockScreenImmediate(비공개, 제어 센터의 '화면 잠금' 과 같은 동작),
/// 없으면 디스플레이 끄기(잠자기 후 암호 요구 설정에 따라 잠김).
pub fn lock_screen() -> Result<String, String> {
    const LOGIN: &std::ffi::CStr = c"/System/Library/PrivateFrameworks/login.framework/Versions/Current/login";
    unsafe {
        let h = libc::dlopen(LOGIN.as_ptr(), libc::RTLD_LAZY);
        if !h.is_null() {
            let f = libc::dlsym(h, c"SACLockScreenImmediate".as_ptr());
            if !f.is_null() {
                let f: extern "C" fn() -> i32 = std::mem::transmute(f);
                let r = f();
                if r == 0 {
                    tracing::info!("화면 잠금 (SACLockScreenImmediate)");
                    return Ok("원격 PC 화면을 잠갔습니다".into());
                }
                tracing::warn!("SACLockScreenImmediate 실패: {r}");
            } else {
                tracing::warn!("SACLockScreenImmediate 없음");
            }
        } else {
            tracing::warn!("login.framework 를 열 수 없음");
        }
    }
    match std::process::Command::new("/usr/bin/pmset").arg("displaysleepnow").status() {
        Ok(s) if s.success() => Ok("원격 PC 디스플레이를 껐습니다 (잠금 여부는 '잠자기 후 암호 요구' 설정에 따름)".into()),
        Ok(s) => Err(format!("화면을 잠그지 못했습니다 (pmset {s})")),
        Err(e) => Err(format!("화면을 잠그지 못했습니다: {e}")),
    }
}

/// LaunchAgent(launchd, KeepAlive)로 실행 중인가
pub fn under_launchd() -> bool {
    std::env::var_os("XPC_SERVICE_NAME").is_some_and(|v| v.to_string_lossy().to_ascii_lowercase().contains("taildesk"))
}

/// 에이전트 재시작: launchd 아래에서만. 응답을 보낼 틈을 두고 자신에게 SIGTERM
/// → 코어가 시청자에게 종료를 알리고 정상 종료 → launchd(KeepAlive)가 다시 띄운다.
pub fn restart_agent() -> Result<String, String> {
    if !under_launchd() {
        return Err("터미널에서 실행 중이라 다시 시작할 수 없습니다 (LaunchAgent 로 실행할 때만 가능)".into());
    }
    tracing::warn!("원격 요청으로 에이전트를 다시 시작합니다");
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(700));
        unsafe {
            libc::kill(libc::getpid(), libc::SIGTERM);
        }
        // SIGTERM 처리가 막혔으면 강제로
        std::thread::sleep(Duration::from_secs(10));
        std::process::exit(0);
    });
    Ok("에이전트를 다시 시작합니다".into())
}

/// 맥은 원격 PC 입력 차단을 지원하지 않는다 (CGEventTap 으로 막으면 풀 방법이 없어 사용자가 갇힐 수 있음)
pub fn block_input(on: bool) -> Result<String, String> {
    if on {
        Err("맥에서는 원격 PC 입력 차단을 지원하지 않습니다 (맥에는 Ctrl+Alt+Del 같은 안전한 해제 수단이 없어 사용자가 갇힐 수 있음)".into())
    } else {
        Ok(String::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirs() {
        let d = user_dirs();
        assert!(!d.user.is_empty());
        assert!(Path::new(&d.home).is_dir());
        for p in [&d.desktop, &d.documents, &d.downloads] {
            assert!(p.is_empty() || p.starts_with(&d.home), "{p}");
        }
    }

    #[test]
    fn trash_missing_file_fails() {
        let r = trash(&["/tmp/taildesk-없는-파일-zzz".into()]);
        assert!(r.is_some_and(|e| e.contains("1개")));
    }

    #[test]
    fn block_input_refused() {
        assert!(block_input(true).is_err());
        assert!(block_input(false).is_ok());
    }
}

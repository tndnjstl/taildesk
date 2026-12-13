//! 콘솔 사용자 권한으로 해야 하는 일: 휴지통으로 보내기, 화면 잠그기.
//!
//! 서비스는 SYSTEM 이라 휴지통(사용자별)·`LockWorkStation`(로그인 사용자의 대화형 데스크톱 전용)을 직접 못 쓴다.
//! 그래서 서비스가 이 exe 를 콘솔 사용자 토큰으로 **창 없이** 띄우고(`user-trash <hex>` / `user-lock`) 종료 코드를 본다.
//! `run` 모드(현재 사용자)에서는 같은 함수를 프로세스 안에서 바로 부른다.

use std::path::Path;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumePathNameW};
use windows::Win32::UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW};

use super::util::wide;

/// 휴지통 실패 이유 (사용자 프로세스의 종료 코드로 전달)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrashErr {
    /// 고정 디스크가 아님 (네트워크·이동식 드라이브는 휴지통 없이 바로 지워짐)
    NoRecycleBin = 10,
    /// 휴지통 용량을 넘을 수 있음 (윈도우가 묻지 않고 영구 삭제할 수 있어 미리 거절)
    TooBig = 11,
    /// 셸 작업 실패 (권한·사용 중·긴 경로 등)
    Failed = 12,
    /// 잘못된 인자
    BadArgs = 13,
    /// 없는 경로
    NotFound = 14,
}

impl TrashErr {
    pub fn from_code(c: u32) -> Option<TrashErr> {
        Some(match c {
            10 => TrashErr::NoRecycleBin,
            11 => TrashErr::TooBig,
            12 => TrashErr::Failed,
            13 => TrashErr::BadArgs,
            14 => TrashErr::NotFound,
            _ => return None,
        })
    }

    pub fn message(self) -> &'static str {
        match self {
            TrashErr::NoRecycleBin => "휴지통이 없는 드라이브(네트워크·이동식)입니다 — 영구 삭제를 고르세요",
            TrashErr::TooBig => "휴지통 용량보다 클 수 있어 옮기지 않았습니다 — 영구 삭제를 고르세요",
            TrashErr::Failed => "휴지통으로 옮기지 못했습니다 (권한이 없거나, 사용 중이거나, 경로가 너무 깁니다)",
            TrashErr::BadArgs => "잘못된 요청",
            TrashErr::NotFound => "항목이 없습니다",
        }
    }
}

/// 경로 목록 → 명령줄 인자 (UTF-8 을 '\n' 으로 이은 16진수; 따옴표·공백 걱정 없음)
pub fn encode_paths(paths: &[String]) -> String {
    paths.join("\n").bytes().map(|b| format!("{b:02x}")).collect()
}

pub fn decode_paths(s: &str) -> Option<Vec<String>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect();
    let text = String::from_utf8(bytes?).ok()?;
    let v: Vec<String> = text.split('\n').filter(|p| !p.is_empty()).map(str::to_string).collect();
    (!v.is_empty()).then_some(v)
}

/// 경로가 있는 볼륨의 루트 (예: `C:\`)
fn volume_root(p: &str) -> Option<String> {
    let w = wide(p);
    let mut buf = [0u16; 512];
    unsafe { GetVolumePathNameW(PCWSTR(w.as_ptr()), &mut buf).ok()? };
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

/// 크기 합 (링크는 따라가지 않음). `limit` 를 넘으면 바로 멈춘다.
fn size_upto(p: &Path, limit: u64) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![p.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(md) = std::fs::symlink_metadata(&p) else { continue };
        if md.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        } else {
            total += md.len();
        }
        if total > limit {
            break;
        }
    }
    total
}

/// 휴지통으로 보내기 (지금 프로세스의 사용자 휴지통). 고정 디스크만, 볼륨 크기의 5% 넘는 항목은 거절.
pub fn trash_paths(paths: &[String]) -> Result<(), TrashErr> {
    if paths.is_empty() {
        return Err(TrashErr::BadArgs);
    }
    for p in paths {
        let path = Path::new(p);
        if std::fs::symlink_metadata(path).is_err() {
            return Err(TrashErr::NotFound);
        }
        let root = volume_root(p).ok_or(TrashErr::Failed)?;
        let wr = wide(&root);
        // DRIVE_FIXED = 3
        if unsafe { GetDriveTypeW(PCWSTR(wr.as_ptr())) } != 3 {
            return Err(TrashErr::NoRecycleBin);
        }
        let mut total = 0u64;
        if unsafe { GetDiskFreeSpaceExW(PCWSTR(wr.as_ptr()), None, Some(&mut total), None) }.is_ok() && total > 0 {
            let limit = total / 20;
            if size_upto(path, limit) > limit {
                return Err(TrashErr::TooBig);
            }
        }
    }
    // pFrom: 경로마다 \0, 끝에 \0 하나 더
    let mut from: Vec<u16> = Vec::new();
    for p in paths {
        from.extend(p.encode_utf16());
        from.push(0);
    }
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 || op.fAnyOperationsAborted.as_bool() {
        tracing::warn!("SHFileOperationW 실패: {r:#x}");
        return Err(TrashErr::Failed);
    }
    if paths.iter().any(|p| std::fs::symlink_metadata(p).is_ok()) {
        return Err(TrashErr::Failed);
    }
    Ok(())
}

/// 지금 사용자의 화면 잠그기
pub fn lock_workstation() -> Result<(), String> {
    unsafe { windows::Win32::System::Shutdown::LockWorkStation() }.map_err(|e| format!("LockWorkStation 실패: {e}"))
}

/// `user-trash <hex>`: 콘솔 사용자로 실행됨. 종료 코드 0 = 성공, 그 밖은 [`TrashErr`].
pub fn user_trash_main(args: &[String]) -> i32 {
    let Some(paths) = args.first().and_then(|a| decode_paths(a)) else { return TrashErr::BadArgs as i32 };
    match trash_paths(&paths) {
        Ok(()) => 0,
        Err(e) => e as i32,
    }
}

/// `user-lock`: 콘솔 사용자로 실행됨
pub fn user_lock_main() -> i32 {
    match lock_workstation() {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

// ---------------- 서비스(SYSTEM) 쪽 ----------------

/// 명령줄 한 번에 넣을 인자 길이 (명령줄 최대 32767 자보다 넉넉히 작게)
const ARG_MAX: usize = 24_000;

/// 콘솔 사용자로 `exe args` 를 창 없이 실행하고 종료 코드를 기다림
fn run_user(args: &str, wait: Duration) -> Result<u32, String> {
    let exe = super::util::current_exe();
    let child = super::session::spawn_console_user_hidden(&exe, args).map_err(|e| format!("{e:#}"))?;
    if !child.wait(wait.as_millis() as u32) {
        child.kill();
        return Err("시간 안에 끝나지 않았습니다".into());
    }
    child.exit_code().ok_or_else(|| "종료 코드를 알 수 없습니다".into())
}

/// 서비스에서: 콘솔 사용자 휴지통으로 (명령줄이 길면 나눠서)
pub fn trash_as_console_user(paths: Vec<String>) -> Result<(), String> {
    let mut batch: Vec<String> = Vec::new();
    let mut len = 0;
    let mut batches = Vec::new();
    for p in paths {
        let n = p.len() * 2 + 2;
        if !batch.is_empty() && len + n > ARG_MAX {
            batches.push(std::mem::take(&mut batch));
            len = 0;
        }
        len += n;
        batch.push(p);
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    for b in batches {
        let code = run_user(&format!("user-trash {}", encode_paths(&b)), Duration::from_secs(120))?;
        if code != 0 {
            return Err(TrashErr::from_code(code).map(|e| e.message().to_string()).unwrap_or_else(|| format!("휴지통 작업 실패 (코드 {code})")));
        }
    }
    Ok(())
}

/// 서비스에서: 콘솔 사용자 화면 잠그기
pub fn lock_as_console_user() -> Result<String, String> {
    match run_user("user-lock", Duration::from_secs(15)) {
        Ok(0) => Ok("원격 PC 화면을 잠갔습니다".into()),
        Ok(c) => Err(format!("화면을 잠그지 못했습니다 (코드 {c})")),
        Err(e) if e.contains("WTSQueryUserToken") => Ok("로그인한 사용자가 없어 이미 잠긴 상태입니다".into()),
        Err(e) => Err(format!("화면을 잠그지 못했습니다: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_roundtrip() {
        let v = vec![r"C:\Users\a b\문서\x.txt".to_string(), r"D:\y".to_string()];
        assert_eq!(decode_paths(&encode_paths(&v)).unwrap(), v);
        assert!(decode_paths("zz").is_none());
        assert!(decode_paths("").is_none());
    }

    #[test]
    fn codes() {
        for e in [TrashErr::NoRecycleBin, TrashErr::TooBig, TrashErr::Failed, TrashErr::BadArgs, TrashErr::NotFound] {
            assert_eq!(TrashErr::from_code(e as u32), Some(e));
        }
    }
}

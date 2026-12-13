//! `fs` 데이터채널 (ordered, reliable, 양방향) — 원격 파일 관리자 + 클립보드 이미지 주고받기.
//!
//! - 텍스트 메시지 = JSON 하나. 클라 → 에이전트 [`FsRequest`], 에이전트 → 클라 [`FsResponse`].
//!   요청마다 클라가 정한 `id`(u32)를 붙이고, 응답도 같은 `id` 로 온다.
//! - 바이너리 메시지 = 앞 4바이트 요청 id (u32 big-endian) + 데이터. 메시지 하나는 [`FS_CHUNK`] 바이트 이하
//!   (webrtc-rs 송신은 64KiB 미만이어야 한다).
//!   - 에이전트 → 클라: 내려받기([`FsRequest::Download`])·클립보드 이미지([`FsRequest::ClipImage`]) 데이터
//!   - 클라 → 에이전트: 클립보드 이미지 올리기([`FsRequest::PutClipImage`]) 데이터
//! - 내려받기 흐름: `dlBegin` → 바이너리 조각들 → `dlEnd` (실패·취소는 `error`). 같은 채널이라 순서가 보장된다.
//! - 흐름 제어: 클라는 받은 바이트 수를 [`FsRequest::Ack`] 로 알린다 (1MiB 마다 권장).
//!   에이전트는 보냈지만 확인받지 못한 바이트가 [`FS_WINDOW`] 를 넘으면 기다린다 (받는 쪽 메모리 보호).
//! - 파일 **올리기**는 기존 `file` 채널 ([`crate::FileControl::Begin`] 의 `dir` 로 폴더 지정).
//! - 경로는 원격 PC 의 절대 경로 문자열 그대로 (윈도우 `C:\Users\mira`, 맥 `/Users/me`).
//!   보기 전용 세션은 목록·내려받기만 되고 바꾸는 요청(새 폴더·이름 바꾸기·삭제·클립보드 이미지 넣기)은 거절된다.

use serde::{Deserialize, Serialize};

/// 데이터채널 이름 (에이전트가 만든다. 없는 에이전트 = 파일 관리자 미지원)
pub const DC_FS: &str = "fs";
/// 바이너리 메시지 하나의 최대 크기 (머리 4바이트 포함)
pub const FS_CHUNK: usize = 60 * 1024;
/// 확인(ack) 없이 보낼 수 있는 최대 바이트
pub const FS_WINDOW: u64 = 8 * 1024 * 1024;
/// 목록 응답 메시지 하나의 JSON 크기 목표 (넘으면 나눠 보냄)
pub const FS_LIST_PART: usize = 48 * 1024;

/// 클라 → 에이전트.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum FsRequest {
    /// 시작 위치: 콘솔 사용자 홈·바탕 화면·문서·다운로드 + 드라이브(윈도우)/볼륨(맥). 응답 = [`FsResponse::Places`]
    Places { id: u32 },
    /// 폴더 내용. 응답 = [`FsResponse::List`] 하나 이상 (마지막에 `done: true`)
    List { id: u32, path: String },
    /// `dir` 안에 새 폴더 `name`. 응답 = `ok` (path = 만든 폴더)
    Mkdir { id: u32, dir: String, name: String },
    /// 같은 폴더 안에서 이름만 바꾸기. 응답 = `ok` (path = 새 경로). 같은 이름이 있으면 오류(code "exists")
    Rename { id: u32, path: String, name: String },
    /// 지우기. trash=true 면 휴지통으로 (안 되면 오류 code "trashUnavailable" → 클라가 영구 삭제를 다시 물어봄)
    Delete {
        id: u32,
        paths: Vec<String>,
        #[serde(default)]
        trash: bool,
    },
    /// 내려받기. 파일 하나면 그대로, 폴더가 있거나 여러 개면 zip 으로 묶어서 (`zipName` = zip 파일 이름)
    Download {
        id: u32,
        paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zip_name: Option<String>,
    },
    /// 받은 바이트 수 (내려받기 흐름 제어)
    Ack { id: u32, received: u64 },
    /// 진행 중인 내려받기·올리기 취소
    Cancel { id: u32 },
    /// 원격 클립보드 이미지(control `clipImage` 의 seq) 가져오기. 응답 = 내려받기와 같은 흐름 (PNG)
    ClipImage { id: u32, seq: u64 },
    /// 원격 클립보드에 이미지 넣기: 이 요청 뒤에 바이너리 조각(머리 = id)으로 PNG `size` 바이트. 응답 = `ok`
    PutClipImage { id: u32, size: u64 },
}

/// 시작 위치 하나.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsPlace {
    /// 표시 이름 ("바탕 화면", "C:", "Macintosh HD")
    pub name: String,
    pub path: String,
    /// "home" | "desktop" | "documents" | "downloads" | "drive" | "volume" | "root"
    pub kind: String,
}

/// 폴더 안 항목 하나.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsEntry {
    pub name: String,
    /// 폴더인가 (심볼릭 링크면 가리키는 대상 기준)
    pub dir: bool,
    /// 바이트 (폴더는 0)
    pub size: u64,
    /// 수정 시각 (유닉스 ms, 모르면 0)
    pub mtime: u64,
    /// 심볼릭 링크·정션
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub link: bool,
    /// 숨김 (윈도우 숨김·시스템 속성, 맥·리눅스 `.` 으로 시작)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
}

/// 에이전트 → 클라.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum FsResponse {
    Places {
        id: u32,
        /// 경로 구분자 ("\\" 또는 "/")
        sep: String,
        /// 처음 열 폴더 (콘솔 사용자 홈)
        home: String,
        /// 콘솔 사용자 이름 (모르면 빈 문자열)
        user: String,
        places: Vec<FsPlace>,
        roots: Vec<FsPlace>,
    },
    List {
        id: u32,
        /// 정규화된 폴더 경로
        path: String,
        /// 위 폴더 (최상위면 없음 → 클라는 places/roots 를 보여 줌)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        entries: Vec<FsEntry>,
        /// 마지막 조각인가
        done: bool,
        /// 항목이 너무 많아 일부만 보냄
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    Ok {
        id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    Error {
        id: u32,
        message: String,
        /// 기계용 구분: "" | "notFound" | "exists" | "denied" | "trashUnavailable" | "canceled" | "viewOnly" | "invalid"
        #[serde(default, skip_serializing_if = "String::is_empty")]
        code: String,
    },
    /// 내려받기 시작. 이어서 바이너리 조각들 → `dlEnd`.
    DlBegin {
        id: u32,
        /// 저장할 파일 이름 (zip 이면 "….zip")
        name: String,
        /// 정확한 크기 (파일 하나·클립보드 이미지). zip 이면 없음
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
        /// 진행률용 대략 크기 (zip 이면 안에 든 파일 크기 합)
        total: u64,
        zip: bool,
        /// 든 파일 수 (zip)
        files: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mime: Option<String>,
    },
    /// 내려받기 끝. size = 보낸 바이트. skipped = 읽지 못해 빠진 항목 (zip)
    DlEnd {
        id: u32,
        size: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skipped: Vec<String>,
    },
}

impl FsResponse {
    pub fn error(id: u32, code: &str, message: impl Into<String>) -> Self {
        FsResponse::Error { id, message: message.into(), code: code.to_string() }
    }
}

/// 바이너리 조각 머리 붙이기
pub fn fs_frame(id: u32, data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(4 + data.len());
    v.extend_from_slice(&id.to_be_bytes());
    v.extend_from_slice(data);
    v
}

/// 바이너리 조각 머리 읽기 → (id, 데이터)
pub fn fs_unframe(msg: &[u8]) -> Option<(u32, &[u8])> {
    if msg.len() < 4 {
        return None;
    }
    Some((u32::from_be_bytes([msg[0], msg[1], msg[2], msg[3]]), &msg[4..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        let r: FsRequest = serde_json::from_str(r#"{"t":"delete","id":3,"paths":["C:\\a"],"trash":true}"#).unwrap();
        assert_eq!(r, FsRequest::Delete { id: 3, paths: vec!["C:\\a".into()], trash: true });
        let r: FsRequest = serde_json::from_str(r#"{"t":"download","id":4,"paths":["/a","/b"],"zipName":"x.zip"}"#).unwrap();
        assert!(matches!(r, FsRequest::Download { zip_name: Some(ref n), .. } if n == "x.zip"));
        let s = serde_json::to_string(&FsResponse::DlBegin { id: 1, name: "a".into(), size: Some(3), total: 3, zip: false, files: 1, mime: None }).unwrap();
        assert_eq!(s, r#"{"t":"dlBegin","id":1,"name":"a","size":3,"total":3,"zip":false,"files":1}"#);
        let s = serde_json::to_string(&FsEntry { name: "a".into(), dir: true, size: 0, mtime: 5, link: false, hidden: false }).unwrap();
        assert_eq!(s, r#"{"name":"a","dir":true,"size":0,"mtime":5}"#);
        let s = serde_json::to_string(&FsResponse::error(9, "exists", "있음")).unwrap();
        assert_eq!(s, r#"{"t":"error","id":9,"message":"있음","code":"exists"}"#);
        let f = fs_frame(0x01020304, b"xy");
        assert_eq!(fs_unframe(&f), Some((0x01020304, &b"xy"[..])));
        assert_eq!(fs_unframe(b"ab"), None);
    }
}

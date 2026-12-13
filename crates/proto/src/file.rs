//! `file` 데이터채널 (ordered, reliable).
//!
//! 텍스트 메시지(JSON)로 `begin` → 바이너리 메시지(최대 60KiB — webrtc-rs 수신 버퍼 65535 바이트 미만)들 → `end`.
//! 한 번에 파일 하나. 결과는 control 채널의 `fileStatus` 로 온다.
//! 받은 파일은 원격 PC 콘솔 사용자의 '다운로드' 폴더에 저장(이름 겹치면 " (1)" 붙임).
//! `begin` 에 `dir`(원격 절대 경로)을 주면 그 폴더에 저장한다 (`fs` 채널이 있는 에이전트만 — 없는 에이전트는 무시하고 다운로드 폴더).

use serde::{Deserialize, Serialize};

pub const FILE_CHUNK: usize = 60 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum FileControl {
    Begin {
        id: String,
        name: String,
        size: u64,
        /// 저장할 폴더 (없으면 다운로드 폴더)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dir: Option<String>,
    },
    End { id: String },
    Cancel { id: String },
}

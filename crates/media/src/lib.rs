//! 화면 처리 공용 모듈 (윈도우 헬퍼·맥 에이전트가 같이 씀).
//!
//! - [`convert`] : BGRA(행 간격 stride 지원) 축소, BGRA → I420(BT.601 제한범위)
//! - [`H264Encoder`] : openh264 래퍼 (화면 공유용 설정, 강제 IDR, 해상도 바뀌면 자동 재생성)
//! - [`encode_image`] : BGRA → PNG/JPEG (스크린샷)
//! - [`cursor_png`] : 커서 BGRA → PNG + 모양 id
//!
//! 성능: 디버그 빌드는 매우 느리다. 실측은 `--release` 로.

pub mod convert;
mod encoder;
mod image_enc;

pub use encoder::{EncodedFrame, EncoderSettings, H264Encoder};
pub use image_enc::{cursor_png, encode_image, fnv1a64, ImageKind};

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("openh264: {0}")]
    H264(String),
    #[error("image: {0}")]
    Image(String),
    #[error("잘못된 크기: {0}")]
    BadSize(String),
}

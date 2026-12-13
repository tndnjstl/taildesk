//! libopus 최소 FFI (TailDesk 가 쓰는 것만). 자세한 뜻은 `libopus/include/opus.h`.
#![allow(non_camel_case_types)]

use std::os::raw::{c_char, c_int, c_uchar};

/// 불투명 인코더 상태
#[repr(C)]
pub struct OpusEncoder {
    _p: [u8; 0],
}
/// 불투명 디코더 상태
#[repr(C)]
pub struct OpusDecoder {
    _p: [u8; 0],
}

pub type opus_int32 = i32;

pub const OPUS_OK: c_int = 0;
pub const OPUS_APPLICATION_VOIP: c_int = 2048;
pub const OPUS_APPLICATION_AUDIO: c_int = 2049;
pub const OPUS_APPLICATION_RESTRICTED_LOWDELAY: c_int = 2051;

pub const OPUS_SET_BITRATE_REQUEST: c_int = 4002;
pub const OPUS_SET_VBR_REQUEST: c_int = 4006;
pub const OPUS_SET_COMPLEXITY_REQUEST: c_int = 4010;
pub const OPUS_SET_INBAND_FEC_REQUEST: c_int = 4012;
pub const OPUS_SET_PACKET_LOSS_PERC_REQUEST: c_int = 4014;
pub const OPUS_SET_DTX_REQUEST: c_int = 4016;
pub const OPUS_SET_SIGNAL_REQUEST: c_int = 4024;
pub const OPUS_SIGNAL_MUSIC: c_int = 3002;

extern "C" {
    pub fn opus_get_version_string() -> *const c_char;
    pub fn opus_strerror(error: c_int) -> *const c_char;

    pub fn opus_encoder_create(fs: opus_int32, channels: c_int, application: c_int, error: *mut c_int) -> *mut OpusEncoder;
    pub fn opus_encode_float(st: *mut OpusEncoder, pcm: *const f32, frame_size: c_int, data: *mut c_uchar, max_data_bytes: opus_int32) -> opus_int32;
    pub fn opus_encoder_ctl(st: *mut OpusEncoder, request: c_int, ...) -> c_int;
    pub fn opus_encoder_destroy(st: *mut OpusEncoder);

    pub fn opus_decoder_create(fs: opus_int32, channels: c_int, error: *mut c_int) -> *mut OpusDecoder;
    pub fn opus_decode_float(st: *mut OpusDecoder, data: *const c_uchar, len: opus_int32, pcm: *mut f32, frame_size: c_int, decode_fec: c_int) -> c_int;
    pub fn opus_decoder_destroy(st: *mut OpusDecoder);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_sine() {
        unsafe {
            let mut err = 0;
            let enc = opus_encoder_create(48000, 2, OPUS_APPLICATION_AUDIO, &mut err);
            assert_eq!(err, OPUS_OK);
            assert_eq!(opus_encoder_ctl(enc, OPUS_SET_BITRATE_REQUEST, 96000 as opus_int32), OPUS_OK);
            let dec = opus_decoder_create(48000, 2, &mut err);
            assert_eq!(err, OPUS_OK);
            let mut pcm = vec![0f32; 960 * 2];
            let mut out = vec![0f32; 960 * 2];
            let mut buf = vec![0u8; 4000];
            let mut energy = 0.0;
            for f in 0..20 {
                for i in 0..960 {
                    let t = (f * 960 + i) as f32 / 48000.0;
                    let s = (t * 440.0 * std::f32::consts::TAU).sin() * 0.5;
                    pcm[i * 2] = s;
                    pcm[i * 2 + 1] = s;
                }
                let n = opus_encode_float(enc, pcm.as_ptr(), 960, buf.as_mut_ptr(), buf.len() as i32);
                assert!(n > 0, "encode {n}");
                let m = opus_decode_float(dec, buf.as_ptr(), n, out.as_mut_ptr(), 960, 0);
                assert_eq!(m, 960);
                if f > 5 {
                    energy += out.iter().map(|v| v * v).sum::<f32>();
                }
            }
            let rms = (energy / (14.0 * 1920.0)).sqrt();
            assert!(rms > 0.2 && rms < 0.5, "rms {rms}");
            opus_encoder_destroy(enc);
            opus_decoder_destroy(dec);
            let v = std::ffi::CStr::from_ptr(opus_get_version_string()).to_string_lossy();
            assert!(v.contains("1.5"), "{v}");
        }
    }
}

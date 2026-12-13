//! H.264 Annex-B 도우미 (시험 클라이언트·시험용): NAL 나누기, SPS 에서 해상도 읽기.

/// Annex-B 바이트열 → NAL 단위들 (시작 코드 제외).
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new(); // (시작코드 시작, 페이로드 시작)
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let sc = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
            starts.push((sc, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &(_, p)) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map(|&(sc, _)| sc).unwrap_or(data.len());
        if p < end {
            out.push(&data[p..end]);
        }
    }
    out
}

/// NAL 종류 (5 = IDR, 7 = SPS, 8 = PPS …)
pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map(|b| b & 0x1f).unwrap_or(0)
}

/// 액세스 유닛에 IDR 이 있는지
pub fn is_keyframe(annexb: &[u8]) -> bool {
    split_annexb(annexb).iter().any(|n| nal_type(n) == 5)
}

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.d.get(self.pos / 8)?;
        let b = (byte >> (7 - (self.pos % 8))) & 1;
        self.pos += 1;
        Some(b as u32)
    }
    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }
    fn se(&mut self) -> Option<i32> {
        let k = self.ue()?;
        Some(if k % 2 == 1 { k.div_ceil(2) as i32 } else { -((k / 2) as i32) })
    }
}

/// 방지 바이트(00 00 03) 제거
fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

fn skip_scaling_list(b: &mut Bits, size: usize) -> Option<()> {
    let (mut last, mut next) = (8i32, 8i32);
    for _ in 0..size {
        if next != 0 {
            next = (last + b.se()? + 256) % 256;
        }
        last = if next == 0 { last } else { next };
    }
    Some(())
}

/// SPS NAL (헤더 바이트 포함) → (너비, 높이).
pub fn sps_resolution(nal: &[u8]) -> Option<(u32, u32)> {
    if nal_type(nal) != 7 {
        return None;
    }
    let raw = unescape(&nal[1..]);
    let mut b = Bits { d: &raw, pos: 0 };
    let profile = b.bits(8)?;
    b.bits(8)?; // constraint flags
    b.bits(8)?; // level
    b.ue()?; // sps id
    let mut chroma_format = 1;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        chroma_format = b.ue()?;
        if chroma_format == 3 {
            b.bit()?;
        }
        b.ue()?;
        b.ue()?;
        b.bit()?;
        if b.bit()? == 1 {
            let n = if chroma_format != 3 { 8 } else { 12 };
            for i in 0..n {
                if b.bit()? == 1 {
                    skip_scaling_list(&mut b, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    b.ue()?; // log2_max_frame_num
    let poc_type = b.ue()?;
    if poc_type == 0 {
        b.ue()?;
    } else if poc_type == 1 {
        b.bit()?;
        b.se()?;
        b.se()?;
        let n = b.ue()?;
        for _ in 0..n {
            b.se()?;
        }
    }
    b.ue()?; // max_num_ref_frames
    b.bit()?;
    let w_mbs = b.ue()? + 1;
    let h_units = b.ue()? + 1;
    let frame_mbs_only = b.bit()?;
    if frame_mbs_only == 0 {
        b.bit()?;
    }
    b.bit()?;
    let (mut cl, mut cr, mut ct, mut cb) = (0, 0, 0, 0);
    if b.bit()? == 1 {
        cl = b.ue()?;
        cr = b.ue()?;
        ct = b.ue()?;
        cb = b.ue()?;
    }
    let (sub_w, sub_h) = match chroma_format {
        0 => (1, 1),
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    let crop_x = sub_w;
    let crop_y = sub_h * (2 - frame_mbs_only);
    let w = w_mbs * 16 - crop_x * (cl + cr);
    let h = (2 - frame_mbs_only) * h_units * 16 - crop_y * (ct + cb);
    Some((w, h))
}

/// 액세스 유닛 안 SPS 의 해상도
pub fn resolution(annexb: &[u8]) -> Option<(u32, u32)> {
    split_annexb(annexb).into_iter().find(|n| nal_type(n) == 7).and_then(sps_resolution)
}

#[cfg(test)]
mod tests {
    use super::*;
    use taildesk_media::{EncoderSettings, H264Encoder};

    #[test]
    fn split() {
        let d = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9];
        let n = split_annexb(&d);
        assert_eq!(n, vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 9][..]]);
        assert!(is_keyframe(&d));
    }

    #[test]
    fn sps_from_encoder() {
        for (w, h) in [(1280usize, 720usize), (320, 240), (1024, 768), (642, 362)] {
            let mut e = H264Encoder::new(EncoderSettings { bitrate: 1_000_000, fps: 30 });
            let img = vec![90u8; w * h * 4];
            let f = e.encode_bgra(&img, w, h, w * 4, 1.0).unwrap().unwrap();
            assert!(is_keyframe(&f.data));
            assert_eq!(resolution(&f.data), Some((f.width, f.height)), "{w}x{h}");
        }
    }
}

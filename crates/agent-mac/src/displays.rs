//! 화면(디스플레이) 목록. CoreGraphics 전역 좌표(포인트, 주 화면 왼쪽 위 원점, y 아래로).

use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayIsBuiltin, CGDisplayMirrorsDisplay, CGDisplayMode,
    CGGetActiveDisplayList, CGMainDisplayID,
};
use taildesk_proto::DisplayInfo;

/// 화면 하나.
#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    /// 코어에 알리는 정보 (물리 픽셀). `info.id` = 목록 순번 (0 = 주 화면)
    pub info: DisplayInfo,
    pub cg: CGDirectDisplayID,
    /// 전역 좌표(포인트): x, y, w, h
    pub bounds: (f64, f64, f64, f64),
    /// 물리 픽셀 크기
    pub px: (u32, u32),
}

impl Display {
    /// 포인트 → 물리 픽셀 배율
    pub fn scale(&self) -> f64 {
        self.info.scale
    }

    /// 정규화 좌표(0~1) → 전역 포인트 좌표
    pub fn to_global(&self, nx: f64, ny: f64) -> (f64, f64) {
        let (x, y, w, h) = self.bounds;
        let nx = if nx.is_finite() { nx.clamp(0.0, 1.0) } else { 0.5 };
        let ny = if ny.is_finite() { ny.clamp(0.0, 1.0) } else { 0.5 };
        // 오른쪽/아래 끝 픽셀 안쪽으로
        (x + (nx * w).min(w - 0.5), y + (ny * h).min(h - 0.5))
    }

    /// 전역 포인트 → 정규화 좌표, 화면 안이면 visible
    pub fn to_normalized(&self, gx: f64, gy: f64) -> (f64, f64, bool) {
        let (x, y, w, h) = self.bounds;
        let nx = (gx - x) / w;
        let ny = (gy - y) / h;
        let inside = (0.0..1.0).contains(&nx) && (0.0..1.0).contains(&ny);
        (nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0), inside)
    }
}

const MAX_DISPLAYS: usize = 16;

/// 현재 활성 화면들 (주 화면이 0번, 미러링의 사본 화면은 뺌).
pub fn enumerate() -> Vec<Display> {
    let mut ids = [0 as CGDirectDisplayID; MAX_DISPLAYS];
    let mut n: u32 = 0;
    let err = unsafe { CGGetActiveDisplayList(MAX_DISPLAYS as u32, ids.as_mut_ptr(), &mut n) };
    if err.0 != 0 {
        return Vec::new();
    }
    let main = CGMainDisplayID();
    let mut list: Vec<CGDirectDisplayID> = ids[..n as usize].iter().copied().filter(|&d| CGDisplayMirrorsDisplay(d) == 0).collect();
    list.sort_by_key(|&d| if d == main { 0 } else { 1 });
    list.into_iter()
        .enumerate()
        .map(|(i, cg)| {
            let b = CGDisplayBounds(cg);
            let (bw, bh) = (b.size.width.max(1.0), b.size.height.max(1.0));
            let mode = CGDisplayCopyDisplayMode(cg);
            let (pw, ph) = match mode.as_deref() {
                Some(m) => (CGDisplayMode::pixel_width(Some(m)) as u32, CGDisplayMode::pixel_height(Some(m)) as u32),
                None => (bw as u32, bh as u32),
            };
            let scale = (pw as f64 / bw).max(0.5);
            let name = if CGDisplayIsBuiltin(cg) { format!("내장 디스플레이 ({cg})") } else { format!("디스플레이 {cg}") };
            Display {
                info: DisplayInfo {
                    id: i as u32,
                    name,
                    x: (b.origin.x * scale).round() as i32,
                    y: (b.origin.y * scale).round() as i32,
                    width: pw,
                    height: ph,
                    scale,
                    primary: cg == main,
                },
                cg,
                bounds: (b.origin.x, b.origin.y, bw, bh),
                px: (pw, ph),
            }
        })
        .collect()
}

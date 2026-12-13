//! 스트리밍 zip 쓰기 (압축 없음 = STORE, 앞으로만 쓰기 → 데이터채널로 바로 흘려보낼 수 있다).
//!
//! - 항목마다 로컬 헤더(크기는 미리 알고 있으므로 채움, CRC 는 0) → 데이터 → 데이터 서술자(CRC·크기).
//!   일반 비트 3(데이터 서술자) + 비트 11(UTF-8 이름).
//! - 4GiB 이상 파일·오프셋, 65535 개 넘는 항목은 ZIP64 로.
//! - 수정 시각: DOS 시각(UTC 기준) + 확장 타임스탬프(0x5455, 유닉스 초) — 요즘 압축 프로그램은 0x5455 를 쓴다.
//! - 만든 곳(made by) = MS-DOS → 풀 때 기본 권한으로 풀린다 (유닉스 권한 0 문제 없음).

const SIG_LOCAL: u32 = 0x0403_4b50;
const SIG_DESC: u32 = 0x0807_4b50;
const SIG_CENTRAL: u32 = 0x0201_4b50;
const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_EOCD64: u32 = 0x0606_4b50;
const SIG_LOC64: u32 = 0x0706_4b50;
const FLAG_DESC: u16 = 0x0008;
const FLAG_UTF8: u16 = 0x0800;
const MAX32: u64 = 0xFFFF_FFFF;

struct Entry {
    name: Vec<u8>,
    dir: bool,
    crc: u32,
    size: u64,
    offset: u64,
    time: u16,
    date: u16,
    unix: Option<u32>,
    zip64: bool,
}

/// zip 한 개를 앞에서부터 만든다. 돌려받은 바이트를 그대로 순서대로 내보내면 된다.
#[derive(Default)]
pub struct ZipStream {
    offset: u64,
    entries: Vec<Entry>,
    open: Option<usize>,
}

fn put16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn put32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn put64(v: &mut Vec<u8>, x: u64) {
    v.extend_from_slice(&x.to_le_bytes());
}

/// 유닉스 초 → DOS (시각, 날짜). 1980 년 전은 1980-01-01.
pub fn dos_time(unix: i64) -> (u16, u16) {
    let unix = unix.max(315_532_800); // 1980-01-01
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    // 그레고리력 (Howard Hinnant 의 civil_from_days)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let y = y.clamp(1980, 2107);
    let time = ((secs / 3600) << 11 | ((secs / 60) % 60) << 5 | (secs % 60) / 2) as u16;
    let date = (((y - 1980) << 9) | (m << 5) | d) as u16;
    (time, date)
}

impl ZipStream {
    pub fn new() -> Self {
        Self::default()
    }

    /// 지금까지 내보낸 바이트
    #[cfg(test)]
    pub fn written(&self) -> u64 {
        self.offset
    }

    /// 폴더 항목 ("a/b/" — 끝 / 는 자동). 돌려준 바이트를 내보낼 것.
    pub fn dir(&mut self, name: &str, mtime_unix: Option<i64>) -> Vec<u8> {
        assert!(self.open.is_none(), "파일 항목이 끝나지 않음");
        let mut n = name.trim_end_matches('/').to_string();
        n.push('/');
        self.header(n, true, 0, mtime_unix)
    }

    /// 파일 항목 시작 (크기 `size` 를 그대로 써야 한다). 돌려준 바이트(로컬 헤더)를 내보내고 데이터를 내보낸 뒤 [`Self::end_file`].
    pub fn begin_file(&mut self, name: &str, size: u64, mtime_unix: Option<i64>) -> Vec<u8> {
        assert!(self.open.is_none(), "파일 항목이 끝나지 않음");
        let out = self.header(name.to_string(), false, size, mtime_unix);
        self.open = Some(self.entries.len() - 1);
        out
    }

    /// 파일 데이터를 다 내보낸 뒤: CRC 를 받아 데이터 서술자를 돌려준다.
    pub fn end_file(&mut self, crc: u32) -> Vec<u8> {
        let i = self.open.take().expect("열린 파일 항목 없음");
        let e = &mut self.entries[i];
        e.crc = crc;
        self.offset += e.size;
        let mut v = Vec::with_capacity(24);
        put32(&mut v, SIG_DESC);
        put32(&mut v, crc);
        if e.zip64 {
            put64(&mut v, e.size);
            put64(&mut v, e.size);
        } else {
            put32(&mut v, e.size as u32);
            put32(&mut v, e.size as u32);
        }
        self.offset += v.len() as u64;
        v
    }

    fn header(&mut self, name: String, dir: bool, size: u64, mtime_unix: Option<i64>) -> Vec<u8> {
        let (time, date) = dos_time(mtime_unix.unwrap_or(0));
        let unix = mtime_unix.and_then(|t| u32::try_from(t).ok());
        let zip64 = size >= MAX32;
        let name = name.into_bytes();
        let mut extra = Vec::new();
        if zip64 {
            put16(&mut extra, 0x0001);
            put16(&mut extra, 16);
            put64(&mut extra, size);
            put64(&mut extra, size);
        }
        if let Some(t) = unix {
            put16(&mut extra, 0x5455);
            put16(&mut extra, 5);
            extra.push(1);
            put32(&mut extra, t);
        }
        let mut v = Vec::with_capacity(30 + name.len() + extra.len());
        put32(&mut v, SIG_LOCAL);
        put16(&mut v, if zip64 { 45 } else { 20 });
        put16(&mut v, FLAG_UTF8 | if dir { 0 } else { FLAG_DESC });
        put16(&mut v, 0); // STORE
        put16(&mut v, time);
        put16(&mut v, date);
        put32(&mut v, 0); // CRC 는 데이터 서술자에
        let sz = if zip64 { MAX32 as u32 } else { size as u32 };
        put32(&mut v, sz);
        put32(&mut v, sz);
        put16(&mut v, name.len() as u16);
        put16(&mut v, extra.len() as u16);
        v.extend_from_slice(&name);
        v.extend_from_slice(&extra);
        self.entries.push(Entry { name, dir, crc: 0, size, offset: self.offset, time, date, unix, zip64 });
        self.offset += v.len() as u64;
        v
    }

    /// 중앙 디렉터리 + 끝 레코드. 이걸 내보내면 zip 완성.
    pub fn finish(mut self) -> Vec<u8> {
        assert!(self.open.is_none(), "파일 항목이 끝나지 않음");
        let cd_start = self.offset;
        let mut v = Vec::new();
        for e in &self.entries {
            let big_size = e.size >= MAX32;
            let big_off = e.offset >= MAX32;
            let mut extra = Vec::new();
            if big_size || big_off {
                let mut z = Vec::new();
                if big_size {
                    put64(&mut z, e.size);
                    put64(&mut z, e.size);
                }
                if big_off {
                    put64(&mut z, e.offset);
                }
                put16(&mut extra, 0x0001);
                put16(&mut extra, z.len() as u16);
                extra.extend_from_slice(&z);
            }
            if let Some(t) = e.unix {
                put16(&mut extra, 0x5455);
                put16(&mut extra, 5);
                extra.push(1);
                put32(&mut extra, t);
            }
            let need = if big_size || big_off || e.zip64 { 45 } else { 20 };
            put32(&mut v, SIG_CENTRAL);
            put16(&mut v, 45); // made by: MS-DOS, 4.5
            put16(&mut v, need);
            put16(&mut v, FLAG_UTF8 | if e.dir { 0 } else { FLAG_DESC });
            put16(&mut v, 0);
            put16(&mut v, e.time);
            put16(&mut v, e.date);
            put32(&mut v, e.crc);
            let sz = if big_size { MAX32 as u32 } else { e.size as u32 };
            put32(&mut v, sz);
            put32(&mut v, sz);
            put16(&mut v, e.name.len() as u16);
            put16(&mut v, extra.len() as u16);
            put16(&mut v, 0); // 설명
            put16(&mut v, 0); // 디스크
            put16(&mut v, 0); // 내부 속성
            put32(&mut v, if e.dir { 0x10 } else { 0x20 }); // DOS: 폴더 / 보관
            put32(&mut v, if big_off { MAX32 as u32 } else { e.offset as u32 });
            v.extend_from_slice(&e.name);
            v.extend_from_slice(&extra);
        }
        let cd_size = v.len() as u64;
        let n = self.entries.len() as u64;
        let need64 = n >= 0xFFFF || cd_size >= MAX32 || cd_start >= MAX32;
        if need64 {
            let eocd64_at = cd_start + cd_size;
            put32(&mut v, SIG_EOCD64);
            put64(&mut v, 44);
            put16(&mut v, 45);
            put16(&mut v, 45);
            put32(&mut v, 0);
            put32(&mut v, 0);
            put64(&mut v, n);
            put64(&mut v, n);
            put64(&mut v, cd_size);
            put64(&mut v, cd_start);
            put32(&mut v, SIG_LOC64);
            put32(&mut v, 0);
            put64(&mut v, eocd64_at);
            put32(&mut v, 1);
        }
        put32(&mut v, SIG_EOCD);
        put16(&mut v, 0);
        put16(&mut v, 0);
        let n16 = if need64 { 0xFFFF } else { n as u16 };
        put16(&mut v, n16);
        put16(&mut v, n16);
        put32(&mut v, if need64 { MAX32 as u32 } else { cd_size as u32 });
        put32(&mut v, if need64 { MAX32 as u32 } else { cd_start as u32 });
        put16(&mut v, 0);
        self.offset += v.len() as u64;
        self.entries.clear();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dos_dates() {
        // 2026-12-13 14:30:58 UTC
        let (t, d) = dos_time(1_797_172_258);
        assert_eq!(d >> 9, 2026 - 1980);
        assert_eq!((d >> 5) & 0xF, 12);
        assert_eq!(d & 0x1F, 13);
        assert_eq!(t >> 11, 14);
        assert_eq!((t >> 5) & 0x3F, 30);
        assert_eq!((t & 0x1F) * 2, 58);
        // 1980 이전 → 1980-01-01
        assert_eq!(dos_time(0), (0, (1 << 5) | 1));
        // 윤년
        let (_, d) = dos_time(951_782_400); // 2000-02-29
        assert_eq!((d >> 5) & 0xF, 2);
        assert_eq!(d & 0x1F, 29);
    }

    /// 만든 zip 을 시스템 도구로 풀어 확인 (맥은 ditto — 애플 unzip 은 UTF-8 이름을 못 다룸. 도구가 없으면 구조만 확인)
    #[test]
    fn roundtrip() {
        let files: Vec<(&str, Vec<u8>)> = vec![("폴더/한글 파일.txt", "안녕 TailDesk".as_bytes().to_vec()), ("폴더/빈.bin", vec![]), ("b.bin", (0..200_000u32).map(|i| (i * 7) as u8).collect())];
        let mut z = ZipStream::new();
        let mut out = Vec::new();
        out.extend(z.dir("폴더", Some(1_700_000_000)));
        for (name, data) in &files {
            out.extend(z.begin_file(name, data.len() as u64, Some(1_700_000_000)));
            out.extend_from_slice(data);
            out.extend(z.end_file(crc32fast::hash(data)));
        }
        assert_eq!(z.written(), out.len() as u64);
        out.extend(z.finish());
        assert_eq!(&out[out.len() - 22..out.len() - 18], &SIG_EOCD.to_le_bytes());
        let dir = std::env::temp_dir().join(format!("taildesk-zipw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let zp = dir.join("t.zip");
        std::fs::write(&zp, &out).unwrap();
        let unzip = if cfg!(target_os = "macos") {
            std::process::Command::new("ditto").arg("-x").arg("-k").arg(&zp).arg(dir.join("x")).output()
        } else if cfg!(windows) {
            // 윈도우 10+ 의 tar(bsdtar)는 zip 도 푼다
            std::fs::create_dir_all(dir.join("x")).unwrap();
            std::process::Command::new("tar").arg("-xf").arg(&zp).arg("-C").arg(dir.join("x")).output()
        } else {
            std::process::Command::new("unzip").arg("-q").arg(&zp).arg("-d").arg(dir.join("x")).output()
        };
        if let Ok(o) = unzip {
            assert!(o.status.success(), "unzip 실패: {}", String::from_utf8_lossy(&o.stderr));
            for (name, data) in &files {
                assert_eq!(&std::fs::read(dir.join("x").join(name)).unwrap(), data, "{name}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

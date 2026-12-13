//! `fs` 데이터채널: 원격 파일 관리자 (docs/PROTOCOL.md 2.4).
//!
//! - 목록·새 폴더·이름 바꾸기·지우기(휴지통/영구)·내려받기(파일 하나 또는 zip 스트리밍)·클립보드 이미지 주고받기.
//! - 파일 작업은 코어가 직접 한다 (윈도우는 서비스 = SYSTEM 권한). 시작 위치(콘솔 사용자 홈 등)와 휴지통만 플랫폼에 묻는다.
//! - 보내기: 응답(텍스트)은 우선 대기열, 내려받기 흐름(dlBegin·조각·dlEnd)은 크기 제한 대기열 → 송신 태스크 하나가
//!   우선 대기열을 먼저 비운다. 내려받기 흐름은 한 대기열이라 순서가 지켜진다.
//! - 흐름 제어: 클라 ack 기준 [`FS_WINDOW`] 를 넘게 앞서가지 않는다. 내려받기는 세션마다 한 번에 하나씩.
//! - 경로: 절대 경로만, `.`/`..` 를 글자 그대로 정리. 재귀(zip)는 폴더 링크를 따라가지 않고 방문한 폴더를 기억해 고리를 막는다.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use taildesk_proto::{fs_frame, fs_unframe, DesktopCommand, FsEntry, FsPlace, FsRequest, FsResponse, UserDirs, FS_CHUNK, FS_LIST_PART, FS_WINDOW};
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, watch};
use webrtc::data_channel::RTCDataChannel;

use crate::core::Core;
use crate::zipw::ZipStream;

pub enum FsIn {
    Text(Bytes),
    Binary(Bytes),
}

/// 폴더 하나에서 보내는 최대 항목 수
const MAX_LIST: usize = 50_000;
/// zip 하나에 넣는 최대 항목 수
const MAX_ZIP_ENTRIES: usize = 200_000;
const MAX_DEPTH: usize = 64;
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const ACK_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_CLIP_IMAGE: u64 = 32 * 1024 * 1024;
/// 조각 하나의 데이터 크기 (머리 4바이트 제외)
const DATA_CHUNK: usize = FS_CHUNK - 4;
/// 파일 읽기 단위
const READ_BLOCK: usize = DATA_CHUNK * 8;
/// 건너뛴 항목 기록 상한
const MAX_SKIPPED: usize = 500;
const SKIPPED_NOTE: &str = "TailDesk-건너뛴-항목.txt";

// ───────────── 경로 ─────────────

/// 요청 경로 → 절대 경로 (글자 그대로 `.`·`..` 정리). 윈도우 "C:" 는 "C:\".
pub fn clean_path(s: &str) -> Result<PathBuf, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("경로가 비어 있습니다".into());
    }
    #[cfg(windows)]
    let owned = if s.len() == 2 && s.ends_with(':') { format!("{s}\\") } else { s.to_string() };
    #[cfg(not(windows))]
    let owned = s.to_string();
    let p = PathBuf::from(&owned);
    if !p.is_absolute() {
        return Err(format!("절대 경로가 필요합니다: {s}"));
    }
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => out.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(x) => out.push(x),
        }
    }
    Ok(out)
}

/// 표시용 경로 (윈도우 `\\?\` 접두어 제거)
pub fn show(p: &Path) -> String {
    let s = p.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(r) = s.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{r}");
        }
        if let Some(r) = s.strip_prefix(r"\\?\") {
            return r.to_string();
        }
    }
    s.into_owned()
}

/// 실제 경로 (링크 풀기). 안 되면 글자 그대로.
fn canonical(p: &Path) -> PathBuf {
    match std::fs::canonicalize(p) {
        Ok(c) => PathBuf::from(show(&c)),
        Err(_) => p.to_path_buf(),
    }
}

/// 새 이름 검사 (폴더 만들기·이름 바꾸기)
pub fn valid_name(name: &str) -> Result<String, String> {
    let n = name.trim();
    if n.is_empty() || n == "." || n == ".." {
        return Err("이름이 올바르지 않습니다".into());
    }
    if n.chars().any(|c| c == '/' || c == '\\' || c.is_control()) {
        return Err("이름에 / 나 \\ 는 쓸 수 없습니다".into());
    }
    if n.len() > 255 {
        return Err("이름이 너무 깁니다".into());
    }
    if cfg!(windows) {
        if let Some(c) = n.chars().find(|c| "<>:\"|?*".contains(*c)) {
            return Err(format!("윈도우에서는 이름에 {c} 를 쓸 수 없습니다"));
        }
        if n.ends_with('.') {
            return Err("윈도우에서는 이름이 . 으로 끝날 수 없습니다".into());
        }
        let stem = n.split('.').next().unwrap_or("").to_ascii_uppercase();
        let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
            || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
        if reserved {
            return Err(format!("윈도우 예약 이름이라 쓸 수 없습니다: {n}"));
        }
    }
    Ok(n.to_string())
}

fn same_name(a: &Path, b: &Path) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// 지우거나 이름을 바꾸면 안 되는 경로 (최상위, 홈과 그 위, 시스템 폴더)
fn protected(p: &Path, home: &str) -> bool {
    if p.parent().is_none() {
        return true;
    }
    if !home.is_empty() {
        let h = PathBuf::from(home);
        if h.ancestors().any(|a| same_name(a, p)) {
            return true;
        }
    }
    let sys: &[&str] = if cfg!(windows) {
        &[r"C:\Windows", r"C:\Program Files", r"C:\Program Files (x86)", r"C:\ProgramData", r"C:\Users"]
    } else {
        &["/System", "/Library", "/Applications", "/Users", "/usr", "/bin", "/sbin", "/etc", "/var", "/private", "/opt", "/home", "/Volumes"]
    };
    sys.iter().any(|s| same_name(Path::new(s), p))
}

fn io_err(e: &std::io::Error, what: &str) -> (&'static str, String) {
    match e.kind() {
        ErrorKind::NotFound => ("notFound", format!("{what}: 없는 경로입니다")),
        ErrorKind::PermissionDenied => ("denied", format!("{what}: 권한이 없습니다")),
        ErrorKind::AlreadyExists => ("exists", format!("{what}: 같은 이름이 이미 있습니다")),
        _ => ("", format!("{what}: {e}")),
    }
}

fn mtime_ms(m: &std::fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn mtime_secs(m: &std::fs::Metadata) -> Option<i64> {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64)
}

fn is_hidden(name: &str, _m: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM
        if _m.file_attributes() & 0x6 != 0 {
            return true;
        }
    }
    name.starts_with('.')
}

// ───────────── 시작 위치·목록 (동기, spawn_blocking 에서) ─────────────

fn place(name: &str, path: &str, kind: &str) -> FsPlace {
    FsPlace { name: name.into(), path: path.into(), kind: kind.into() }
}

pub fn places(id: u32, dirs: &UserDirs) -> FsResponse {
    let mut places = Vec::new();
    let home = if !dirs.home.is_empty() && Path::new(&dirs.home).is_dir() { dirs.home.clone() } else { fallback_home() };
    places.push(place(if dirs.user.is_empty() { "홈" } else { &dirs.user }, &home, "home"));
    for (label, p, kind) in [("바탕 화면", &dirs.desktop, "desktop"), ("문서", &dirs.documents, "documents"), ("다운로드", &dirs.downloads, "downloads")] {
        if !p.is_empty() && Path::new(p).is_dir() {
            places.push(place(label, p, kind));
        }
    }
    FsResponse::Places { id, sep: std::path::MAIN_SEPARATOR_STR.into(), home, user: dirs.user.clone(), places, roots: roots() }
}

pub fn fallback_home() -> String {
    std::env::var("USERPROFILE")
        .ok()
        .or_else(|| std::env::var("HOME").ok())
        .filter(|h| !h.is_empty() && Path::new(h).is_dir())
        .unwrap_or_else(|| std::path::MAIN_SEPARATOR_STR.into())
}

fn roots() -> Vec<FsPlace> {
    let mut v = Vec::new();
    if cfg!(windows) {
        // A:·B: (플로피)는 확인이 느릴 수 있어 건너뜀
        for l in b'C'..=b'Z' {
            let p = format!("{}:\\", l as char);
            if Path::new(&p).exists() {
                v.push(place(&format!("{}:", l as char), &p, "drive"));
            }
        }
    } else {
        v.push(place("/", "/", "root"));
        if cfg!(target_os = "macos") {
            if let Ok(rd) = std::fs::read_dir("/Volumes") {
                let mut vols: Vec<(String, String)> = rd
                    .flatten()
                    .filter(|e| {
                        // 시동 디스크(/ 로 가는 링크)는 이미 있음
                        !std::fs::symlink_metadata(e.path()).map(|m| m.file_type().is_symlink()).unwrap_or(false)
                    })
                    .map(|e| (e.file_name().to_string_lossy().into_owned(), show(&e.path())))
                    .collect();
                vols.sort();
                v.extend(vols.into_iter().map(|(n, p)| place(&n, &p, "volume")));
            }
        }
    }
    v
}

pub fn list(id: u32, path: &str) -> Vec<FsResponse> {
    let fail = |code: &str, msg: String| vec![FsResponse::error(id, code, msg)];
    let p = match clean_path(path) {
        Ok(p) => p,
        Err(e) => return fail("invalid", e),
    };
    let dir = canonical(&p);
    match std::fs::metadata(&dir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return fail("invalid", format!("폴더가 아닙니다: {}", show(&dir))),
        Err(e) => {
            let (c, m) = io_err(&e, &show(&dir));
            return fail(c, m);
        }
    }
    let rd = match std::fs::read_dir(&dir) {
        Ok(r) => r,
        Err(e) => {
            let (c, m) = io_err(&e, &show(&dir));
            return fail(c, m);
        }
    };
    let mut entries = Vec::new();
    let mut truncated = false;
    for e in rd.flatten() {
        if entries.len() >= MAX_LIST {
            truncated = true;
            break;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(sm) = std::fs::symlink_metadata(e.path()) else { continue };
        let link = sm.file_type().is_symlink();
        // 링크면 대상 기준 (깨진 링크는 크기 0 파일로)
        let m = if link { std::fs::metadata(e.path()).unwrap_or_else(|_| sm.clone()) } else { sm.clone() };
        let dir = m.is_dir();
        entries.push(FsEntry { hidden: is_hidden(&name, &sm), name, dir, size: if dir { 0 } else { m.len() }, mtime: mtime_ms(&m), link });
    }
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    let shown = show(&dir);
    let parent = dir.parent().map(show);
    // 메시지 하나가 64KiB 를 넘지 않게 나눈다
    let mut parts = Vec::new();
    let mut cur: Vec<FsEntry> = Vec::new();
    let mut cur_len = 0usize;
    for e in entries {
        let n = serde_json::to_string(&e).map(|s| s.len() + 1).unwrap_or(200);
        if !cur.is_empty() && cur_len + n > FS_LIST_PART {
            parts.push(std::mem::take(&mut cur));
            cur_len = 0;
        }
        cur_len += n;
        cur.push(e);
    }
    parts.push(cur);
    let last = parts.len() - 1;
    parts
        .into_iter()
        .enumerate()
        .map(|(i, entries)| FsResponse::List { id, path: shown.clone(), parent: parent.clone(), entries, done: i == last, truncated: truncated && i == last })
        .collect()
}

pub fn mkdir(id: u32, dir: &str, name: &str) -> FsResponse {
    let r = (|| -> Result<PathBuf, (&'static str, String)> {
        let d = clean_path(dir).map_err(|e| ("invalid", e))?;
        let n = valid_name(name).map_err(|e| ("invalid", e))?;
        let p = d.join(n);
        std::fs::create_dir(&p).map_err(|e| io_err(&e, &show(&p)))?;
        Ok(p)
    })();
    match r {
        Ok(p) => FsResponse::Ok { id, path: Some(show(&p)), message: None },
        Err((c, m)) => FsResponse::error(id, c, m),
    }
}

pub fn rename(id: u32, path: &str, name: &str, home: &str) -> FsResponse {
    let r = (|| -> Result<PathBuf, (&'static str, String)> {
        let p = clean_path(path).map_err(|e| ("invalid", e))?;
        if protected(&p, home) {
            return Err(("denied", format!("이 폴더는 이름을 바꿀 수 없습니다: {}", show(&p))));
        }
        let n = valid_name(name).map_err(|e| ("invalid", e))?;
        let parent = p.parent().ok_or(("invalid", "최상위는 이름을 바꿀 수 없습니다".to_string()))?;
        let to = parent.join(&n);
        std::fs::symlink_metadata(&p).map_err(|e| io_err(&e, &show(&p)))?;
        // 대소문자만 바뀌는 경우(대소문자 무시 파일 시스템)는 허용
        if std::fs::symlink_metadata(&to).is_ok() && !same_name(&p, &to) {
            return Err(("exists", format!("같은 이름이 이미 있습니다: {n}")));
        }
        std::fs::rename(&p, &to).map_err(|e| io_err(&e, &show(&p)))?;
        Ok(to)
    })();
    match r {
        Ok(p) => FsResponse::Ok { id, path: Some(show(&p)), message: None },
        Err((c, m)) => FsResponse::error(id, c, m),
    }
}

fn remove_one(p: &Path) -> std::io::Result<()> {
    let m = std::fs::symlink_metadata(p)?;
    let ft = m.file_type();
    if ft.is_symlink() {
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTypeExt;
            if ft.is_symlink_dir() {
                return std::fs::remove_dir(p);
            }
        }
        return std::fs::remove_file(p);
    }
    if ft.is_dir() {
        // 표준 라이브러리 remove_dir_all 은 링크를 따라가지 않는다
        return std::fs::remove_dir_all(p);
    }
    match std::fs::remove_file(p) {
        Err(e) if e.kind() == ErrorKind::PermissionDenied && m.permissions().readonly() => {
            // 윈도우 읽기 전용 파일
            let mut perm = m.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            std::fs::set_permissions(p, perm)?;
            std::fs::remove_file(p)
        }
        r => r,
    }
}

/// 영구 삭제. 실패한 것들의 설명을 돌려준다.
pub fn delete_permanent(paths: &[PathBuf]) -> Vec<String> {
    let mut failed = Vec::new();
    for p in paths {
        if let Err(e) = remove_one(p) {
            failed.push(io_err(&e, &show(p)).1);
        }
    }
    failed
}

// ───────────── zip 목록 만들기 ─────────────

struct ZipItem {
    abs: PathBuf,
    rel: String,
    dir: bool,
    size: u64,
    mtime: Option<i64>,
}

struct Walk {
    items: Vec<ZipItem>,
    skipped: Vec<String>,
    visited: HashSet<PathBuf>,
}

impl Walk {
    fn skip(&mut self, s: String) {
        if self.skipped.len() < MAX_SKIPPED {
            self.skipped.push(s);
        }
    }

    fn full(&self) -> bool {
        self.items.len() >= MAX_ZIP_ENTRIES
    }

    fn dir(&mut self, abs: &Path, rel: &str, depth: usize) {
        if depth > MAX_DEPTH {
            self.skip(format!("{rel}/ (폴더가 너무 깊음)"));
            return;
        }
        // 정션·하드링크 등으로 이미 본 폴더면 (고리) 건너뜀
        if !self.visited.insert(canonical(abs)) {
            self.skip(format!("{rel}/ (이미 넣은 폴더로 이어짐)"));
            return;
        }
        let rd = match std::fs::read_dir(abs) {
            Ok(r) => r,
            Err(e) => {
                self.skip(format!("{rel}/ ({})", io_err(&e, "읽기").1));
                return;
            }
        };
        let mut list: Vec<std::fs::DirEntry> = rd.flatten().collect();
        list.sort_by_key(|e| e.file_name());
        for e in list {
            if self.full() {
                self.skip("(항목이 너무 많아 나머지는 뺐습니다)".into());
                return;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            let crel = format!("{rel}/{name}");
            let Ok(sm) = std::fs::symlink_metadata(&path) else {
                self.skip(crel);
                continue;
            };
            if sm.file_type().is_symlink() {
                match std::fs::metadata(&path) {
                    Ok(m) if m.is_file() => self.items.push(ZipItem { abs: path, rel: crel, dir: false, size: m.len(), mtime: mtime_secs(&m) }),
                    Ok(m) if m.is_dir() => self.skip(format!("{crel}/ (폴더 링크는 따라가지 않음)")),
                    _ => self.skip(format!("{crel} (깨진 링크)")),
                }
                continue;
            }
            if sm.is_dir() {
                self.items.push(ZipItem { abs: path.clone(), rel: crel.clone(), dir: true, size: 0, mtime: mtime_secs(&sm) });
                self.dir(&path, &crel, depth + 1);
            } else if sm.is_file() {
                self.items.push(ZipItem { abs: path, rel: crel, dir: false, size: sm.len(), mtime: mtime_secs(&sm) });
            }
        }
    }
}

/// 고른 경로들 → zip 항목 목록 (+ 건너뛴 것, 기본 zip 이름)
fn walk(paths: &[PathBuf]) -> (Vec<ZipItem>, Vec<String>, String) {
    let mut w = Walk { items: Vec::new(), skipped: Vec::new(), visited: HashSet::new() };
    let mut used: HashSet<String> = HashSet::new();
    for p in paths {
        let mut base = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| show(p).replace([':', '\\', '/'], ""));
        if base.is_empty() {
            base = "root".into();
        }
        let mut n = 2;
        let orig = base.clone();
        while !used.insert(base.to_lowercase()) {
            base = format!("{orig} ({n})");
            n += 1;
        }
        match std::fs::metadata(p) {
            Ok(m) if m.is_dir() => {
                w.items.push(ZipItem { abs: p.clone(), rel: base.clone(), dir: true, size: 0, mtime: mtime_secs(&m) });
                w.dir(p, &base, 1);
            }
            Ok(m) => w.items.push(ZipItem { abs: p.clone(), rel: base, dir: false, size: m.len(), mtime: mtime_secs(&m) }),
            Err(e) => w.skip(io_err(&e, &show(p)).1),
        }
    }
    let name = if paths.len() == 1 {
        let b = paths[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "files".into());
        format!("{b}.zip")
    } else {
        paths
            .first()
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .map(|n| format!("{}.zip", n.to_string_lossy()))
            .unwrap_or_else(|| "files.zip".into())
    };
    (w.items, w.skipped, name)
}

// ───────────── 송신 ─────────────

enum Out {
    Text(String),
    Bin(Bytes),
}

#[derive(Clone)]
struct Tx {
    prio: mpsc::UnboundedSender<String>,
    bulk: mpsc::Sender<Out>,
}

impl Tx {
    fn reply(&self, r: &FsResponse) {
        if let Ok(s) = serde_json::to_string(r) {
            let _ = self.prio.send(s);
        }
    }

    async fn stream_text(&self, r: &FsResponse) -> bool {
        match serde_json::to_string(r) {
            Ok(s) => self.bulk.send(Out::Text(s)).await.is_ok(),
            Err(_) => false,
        }
    }
}

async fn writer(dc: Arc<RTCDataChannel>, mut prio: mpsc::UnboundedReceiver<String>, mut bulk: mpsc::Receiver<Out>) {
    loop {
        let out = tokio::select! {
            biased;
            m = prio.recv() => match m { Some(t) => Out::Text(t), None => break },
            m = bulk.recv() => match m { Some(o) => o, None => break },
        };
        let r = match out {
            Out::Text(t) => tokio::time::timeout(SEND_TIMEOUT, dc.send_text(t)).await.map(|r| r.map(|_| ())),
            Out::Bin(b) => tokio::time::timeout(SEND_TIMEOUT, dc.send(&b)).await.map(|r| r.map(|_| ())),
        };
        match r {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::debug!("fs 보내기 실패: {e}");
                break;
            }
            Err(_) => {
                tracing::info!("fs 채널 보내기가 {}초 넘게 막힘 → 중단", SEND_TIMEOUT.as_secs());
                break;
            }
        }
    }
}

/// 진행 중(또는 대기 중)인 내려받기 하나
struct Transfer {
    cancel: AtomicBool,
    acked: watch::Sender<u64>,
}

type Transfers = Arc<Mutex<HashMap<u32, Arc<Transfer>>>>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum Job {
    Paths { id: u32, paths: Vec<String>, zip_name: Option<String> },
    Bytes { id: u32, name: String, mime: String, data: Arc<Vec<u8>> },
}

impl Job {
    fn id(&self) -> u32 {
        match self {
            Job::Paths { id, .. } | Job::Bytes { id, .. } => *id,
        }
    }
}

enum DlErr {
    /// 채널이 닫힘 (세션 끝)
    Gone,
    Msg(&'static str, String),
}

/// 조각 보내기 + 흐름 제어 + 취소 확인
struct Stream<'a> {
    tx: &'a Tx,
    t: &'a Transfer,
    acked: watch::Receiver<u64>,
    id: u32,
    sent: u64,
}

impl Stream<'_> {
    fn check(&self) -> Result<(), DlErr> {
        if self.t.cancel.load(Ordering::Relaxed) {
            Err(DlErr::Msg("canceled", "취소됨".into()))
        } else {
            Ok(())
        }
    }

    async fn data(&mut self, mut data: &[u8]) -> Result<(), DlErr> {
        while !data.is_empty() {
            self.check()?;
            while self.sent.saturating_sub(*self.acked.borrow()) > FS_WINDOW {
                match tokio::time::timeout(ACK_TIMEOUT, self.acked.changed()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => return Err(DlErr::Gone),
                    Err(_) => return Err(DlErr::Msg("", "받는 쪽이 응답하지 않습니다".into())),
                }
                self.check()?;
            }
            let n = data.len().min(DATA_CHUNK);
            if self.tx.bulk.send(Out::Bin(Bytes::from(fs_frame(self.id, &data[..n])))).await.is_err() {
                return Err(DlErr::Gone);
            }
            self.sent += n as u64;
            data = &data[n..];
        }
        Ok(())
    }

    async fn text(&self, r: &FsResponse) -> Result<(), DlErr> {
        if self.tx.stream_text(r).await {
            Ok(())
        } else {
            Err(DlErr::Gone)
        }
    }
}

async fn run_job(tx: &Tx, t: &Transfer, job: Job) -> Result<(), DlErr> {
    let id = job.id();
    let mut s = Stream { tx, t, acked: t.acked.subscribe(), id, sent: 0 };
    match job {
        Job::Bytes { name, mime, data, .. } => {
            let n = data.len() as u64;
            s.text(&FsResponse::DlBegin { id, name, size: Some(n), total: n, zip: false, files: 1, mime: Some(mime) }).await?;
            s.data(&data).await?;
            s.text(&FsResponse::DlEnd { id, size: n, skipped: vec![] }).await
        }
        Job::Paths { paths, zip_name, .. } => {
            let mut list = Vec::new();
            for p in &paths {
                list.push(clean_path(p).map_err(|e| DlErr::Msg("invalid", e))?);
            }
            if list.is_empty() {
                return Err(DlErr::Msg("invalid", "고른 항목이 없습니다".into()));
            }
            if list.len() == 1 {
                let p = list[0].clone();
                let m = tokio::fs::metadata(&p).await.map_err(|e| {
                    let (c, m) = io_err(&e, &show(&p));
                    DlErr::Msg(c, m)
                })?;
                if !m.is_dir() {
                    return send_file(&mut s, &p, m.len()).await;
                }
            }
            send_zip(&mut s, list, zip_name).await
        }
    }
}

async fn send_file(s: &mut Stream<'_>, p: &Path, size: u64) -> Result<(), DlErr> {
    let id = s.id;
    let mut f = tokio::fs::File::open(p).await.map_err(|e| {
        let (c, m) = io_err(&e, &show(p));
        DlErr::Msg(c, m)
    })?;
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    tracing::info!("내려받기: {} ({size} 바이트)", show(p));
    s.text(&FsResponse::DlBegin { id, name, size: Some(size), total: size, zip: false, files: 1, mime: None }).await?;
    let mut buf = vec![0u8; READ_BLOCK];
    loop {
        s.check()?;
        let n = f.read(&mut buf).await.map_err(|e| DlErr::Msg("", format!("읽기 실패: {e}")))?;
        if n == 0 {
            break;
        }
        s.data(&buf[..n]).await?;
    }
    let sent = s.sent;
    s.text(&FsResponse::DlEnd { id, size: sent, skipped: vec![] }).await
}

async fn send_zip(s: &mut Stream<'_>, list: Vec<PathBuf>, zip_name: Option<String>) -> Result<(), DlErr> {
    let id = s.id;
    let (items, mut skipped, default_name) = tokio::task::spawn_blocking(move || walk(&list)).await.map_err(|_| DlErr::Msg("", "목록 만들기 실패".into()))?;
    let name = zip_name.map(|n| crate::files::sanitize_name(&n)).filter(|n| n != "file").unwrap_or(default_name);
    let name = if name.to_lowercase().ends_with(".zip") { name } else { format!("{name}.zip") };
    let total: u64 = items.iter().map(|i| i.size).sum();
    let files = items.iter().filter(|i| !i.dir).count() as u32;
    tracing::info!("zip 내려받기: {name} (파일 {files}개, {total} 바이트)");
    s.text(&FsResponse::DlBegin { id, name, size: None, total, zip: true, files, mime: Some("application/zip".into()) }).await?;
    let mut z = ZipStream::new();
    let mut buf = vec![0u8; READ_BLOCK];
    for it in items {
        s.check()?;
        if it.dir {
            let h = z.dir(&it.rel, it.mtime);
            s.data(&h).await?;
            continue;
        }
        // 열 수 없으면 헤더를 쓰기 전에 건너뜀
        let mut f = match tokio::fs::File::open(&it.abs).await {
            Ok(f) => f,
            Err(e) => {
                if skipped.len() < MAX_SKIPPED {
                    skipped.push(format!("{} ({})", it.rel, io_err(&e, "열기").1));
                }
                continue;
            }
        };
        let h = z.begin_file(&it.rel, it.size, it.mtime);
        s.data(&h).await?;
        let mut crc = crc32fast::Hasher::new();
        let mut left = it.size;
        let mut problem: Option<String> = None;
        while left > 0 {
            s.check()?;
            let want = (left as usize).min(buf.len());
            let n = match f.read(&mut buf[..want]).await {
                Ok(0) => {
                    problem = Some("읽는 중 크기가 줄어듦".into());
                    0
                }
                Ok(n) => n,
                Err(e) => {
                    problem = Some(format!("읽기 실패: {e}"));
                    0
                }
            };
            if n == 0 {
                // 약속한 크기를 0 으로 채워 zip 구조를 지킨다
                let zeros = vec![0u8; (left as usize).min(buf.len())];
                while left > 0 {
                    let k = (left as usize).min(zeros.len());
                    crc.update(&zeros[..k]);
                    s.data(&zeros[..k]).await?;
                    left -= k as u64;
                }
                break;
            }
            crc.update(&buf[..n]);
            s.data(&buf[..n]).await?;
            left -= n as u64;
        }
        if let Some(p) = problem {
            if skipped.len() < MAX_SKIPPED {
                skipped.push(format!("{} ({p} — 0 으로 채움)", it.rel));
            }
        }
        let d = z.end_file(crc.finalize());
        s.data(&d).await?;
    }
    if !skipped.is_empty() {
        let mut note = String::from("TailDesk 가 zip 에 넣지 못한 항목:\r\n\r\n");
        for x in &skipped {
            note.push_str(x);
            note.push_str("\r\n");
        }
        let b = note.into_bytes();
        let h = z.begin_file(SKIPPED_NOTE, b.len() as u64, Some(proto_now_secs()));
        s.data(&h).await?;
        s.data(&b).await?;
        let d = z.end_file(crc32fast::hash(&b));
        s.data(&d).await?;
    }
    let tail = z.finish();
    s.data(&tail).await?;
    let sent = s.sent;
    s.text(&FsResponse::DlEnd { id, size: sent, skipped }).await
}

fn proto_now_secs() -> i64 {
    (taildesk_proto::now_ms() / 1000) as i64
}

async fn download_worker(tx: Tx, transfers: Transfers, mut jobs: mpsc::UnboundedReceiver<Job>) {
    while let Some(job) = jobs.recv().await {
        let id = job.id();
        let Some(t) = lock(&transfers).get(&id).cloned() else { continue };
        let r = if t.cancel.load(Ordering::Relaxed) { Err(DlErr::Msg("canceled", "취소됨".into())) } else { run_job(&tx, &t, job).await };
        lock(&transfers).remove(&id);
        match r {
            Ok(()) => {}
            Err(DlErr::Gone) => break,
            Err(DlErr::Msg(code, msg)) => {
                if code != "canceled" {
                    tracing::info!("내려받기 {id} 실패: {msg}");
                }
                if !tx.stream_text(&FsResponse::error(id, code, msg)).await {
                    break;
                }
            }
        }
    }
}

/// 클라가 올리는 클립보드 이미지
struct ClipUpload {
    id: u32,
    size: u64,
    buf: Vec<u8>,
}

/// 세션 하나의 fs 채널 처리. 채널 읽기가 끝나면(세션 종료) 돌아온다.
pub async fn fs_task(core: Arc<Core>, session: String, dc: Arc<RTCDataChannel>, mut rx: mpsc::Receiver<FsIn>) {
    let (ptx, prx) = mpsc::unbounded_channel();
    let (btx, brx) = mpsc::channel(16);
    let writer = tokio::spawn(writer(dc, prx, brx));
    let tx = Tx { prio: ptx, bulk: btx };
    let transfers: Transfers = Default::default();
    let (job_tx, job_rx) = mpsc::unbounded_channel::<Job>();
    let worker = tokio::spawn(download_worker(tx.clone(), transfers.clone(), job_rx));
    let mut tasks = tokio::task::JoinSet::new();
    let mut upload: Option<ClipUpload> = None;
    while let Some(m) = rx.recv().await {
        // 끝난 작업 정리
        while tasks.try_join_next().is_some() {}
        match m {
            FsIn::Text(t) => {
                let req = match serde_json::from_slice::<FsRequest>(&t) {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::debug!("fs: 알 수 없는 요청: {e}");
                        continue;
                    }
                };
                handle(&core, &session, &tx, &transfers, &job_tx, &mut tasks, &mut upload, req);
            }
            FsIn::Binary(b) => {
                let Some((id, data)) = fs_unframe(&b) else { continue };
                let Some(up) = upload.as_mut().filter(|u| u.id == id) else { continue };
                up.buf.extend_from_slice(data);
                if up.buf.len() as u64 >= up.size {
                    let up = upload.take().unwrap();
                    if up.buf.len() as u64 != up.size {
                        tx.reply(&FsResponse::error(id, "invalid", "알린 크기보다 많이 받았습니다"));
                    } else if !up.buf.starts_with(b"\x89PNG\r\n\x1a\n") {
                        tx.reply(&FsResponse::error(id, "invalid", "PNG 이미지가 아닙니다"));
                    } else {
                        tracing::info!("클립보드 이미지 받음 ({} 바이트)", up.buf.len());
                        core.send(DesktopCommand::SetClipboardImage { png: up.buf });
                        tx.reply(&FsResponse::Ok { id, path: None, message: Some("원격 클립보드에 이미지를 넣었습니다".into()) });
                    }
                }
            }
        }
    }
    for t in lock(&transfers).values() {
        t.cancel.store(true, Ordering::Relaxed);
    }
    tasks.abort_all();
    worker.abort();
    writer.abort();
}

#[allow(clippy::too_many_arguments)]
fn handle(
    core: &Arc<Core>,
    session: &str,
    tx: &Tx,
    transfers: &Transfers,
    jobs: &mpsc::UnboundedSender<Job>,
    tasks: &mut tokio::task::JoinSet<()>,
    upload: &mut Option<ClipUpload>,
    req: FsRequest,
) {
    let view_only = || core.is_view_only(session);
    let deny = |id: u32| tx.reply(&FsResponse::error(id, "viewOnly", "보기 전용 세션은 원격 파일을 바꿀 수 없습니다"));
    // 동기 파일 작업을 따로 돌리고 결과를 보냄
    let blocking = |tasks: &mut tokio::task::JoinSet<()>, f: Box<dyn FnOnce() -> Vec<FsResponse> + Send>| {
        let tx = tx.clone();
        tasks.spawn(async move {
            if let Ok(rs) = tokio::task::spawn_blocking(f).await {
                for r in rs {
                    tx.reply(&r);
                }
            }
        });
    };
    match req {
        FsRequest::Places { id } => {
            let core = core.clone();
            let tx = tx.clone();
            tasks.spawn(async move {
                let dirs = core.user_dirs().await;
                if let Ok(r) = tokio::task::spawn_blocking(move || places(id, &dirs)).await {
                    tx.reply(&r);
                }
            });
        }
        FsRequest::List { id, path } => blocking(tasks, Box::new(move || list(id, &path))),
        FsRequest::Mkdir { id, dir, name } => {
            if view_only() {
                return deny(id);
            }
            blocking(tasks, Box::new(move || vec![mkdir(id, &dir, &name)]));
        }
        FsRequest::Rename { id, path, name } => {
            if view_only() {
                return deny(id);
            }
            let core = core.clone();
            let tx = tx.clone();
            tasks.spawn(async move {
                let home = core.user_dirs().await.home;
                if let Ok(r) = tokio::task::spawn_blocking(move || rename(id, &path, &name, &home)).await {
                    tx.reply(&r);
                }
            });
        }
        FsRequest::Delete { id, paths, trash } => {
            if view_only() {
                return deny(id);
            }
            let core = core.clone();
            let tx = tx.clone();
            tasks.spawn(async move {
                tx.reply(&delete(&core, id, paths, trash).await);
            });
        }
        FsRequest::Download { id, paths, zip_name } => {
            let (acked, _) = watch::channel(0u64);
            lock(transfers).insert(id, Arc::new(Transfer { cancel: AtomicBool::new(false), acked }));
            let _ = jobs.send(Job::Paths { id, paths, zip_name });
        }
        FsRequest::ClipImage { id, seq } => match core.clip_image(seq) {
            Some(data) => {
                let (acked, _) = watch::channel(0u64);
                lock(transfers).insert(id, Arc::new(Transfer { cancel: AtomicBool::new(false), acked }));
                let _ = jobs.send(Job::Bytes { id, name: "clipboard.png".into(), mime: "image/png".into(), data });
            }
            None => tx.reply(&FsResponse::error(id, "notFound", "원격 클립보드 이미지가 바뀌었거나 없습니다")),
        },
        FsRequest::Ack { id, received } => {
            if let Some(t) = lock(transfers).get(&id) {
                t.acked.send_if_modified(|v| {
                    if received > *v {
                        *v = received;
                        true
                    } else {
                        false
                    }
                });
            }
        }
        FsRequest::Cancel { id } => {
            if let Some(t) = lock(transfers).get(&id) {
                t.cancel.store(true, Ordering::Relaxed);
                // 흐름 제어로 기다리는 중이면 깨움
                t.acked.send_modify(|_| {});
            }
            if upload.as_ref().is_some_and(|u| u.id == id) {
                *upload = None;
                tx.reply(&FsResponse::error(id, "canceled", "취소됨"));
            }
        }
        FsRequest::PutClipImage { id, size } => {
            if view_only() {
                return deny(id);
            }
            if size == 0 || size > MAX_CLIP_IMAGE {
                return tx.reply(&FsResponse::error(id, "invalid", format!("이미지가 너무 큽니다 (최대 {}MB)", MAX_CLIP_IMAGE >> 20)));
            }
            if let Some(old) = upload.take() {
                tx.reply(&FsResponse::error(old.id, "canceled", "새 이미지가 시작되어 취소됨"));
            }
            *upload = Some(ClipUpload { id, size, buf: Vec::with_capacity(size as usize) });
        }
    }
}

async fn delete(core: &Arc<Core>, id: u32, paths: Vec<String>, trash: bool) -> FsResponse {
    let mut list = Vec::new();
    let home = core.user_dirs().await.home;
    for p in &paths {
        match clean_path(p) {
            Ok(p) if protected(&p, &home) => return FsResponse::error(id, "denied", format!("이 폴더는 지울 수 없습니다: {}", show(&p))),
            Ok(p) => list.push(p),
            Err(e) => return FsResponse::error(id, "invalid", e),
        }
    }
    if list.is_empty() {
        return FsResponse::error(id, "invalid", "고른 항목이 없습니다");
    }
    let n = list.len();
    if trash {
        let strs: Vec<String> = list.iter().map(|p| show(p)).collect();
        tracing::info!("휴지통으로: {strs:?}");
        return match core.trash(strs).await {
            Ok(()) => FsResponse::Ok { id, path: None, message: Some(format!("{n}개 항목을 휴지통으로 옮겼습니다")) },
            Err(e) => FsResponse::error(id, "trashUnavailable", e),
        };
    }
    tracing::info!("영구 삭제: {list:?}");
    let failed = tokio::task::spawn_blocking(move || delete_permanent(&list)).await.unwrap_or_else(|_| vec!["삭제 작업 실패".into()]);
    if failed.is_empty() {
        FsResponse::Ok { id, path: None, message: Some(format!("{n}개 항목을 지웠습니다")) }
    } else {
        FsResponse::error(id, "", format!("{}개를 지우지 못했습니다: {}", failed.len(), failed.join(" / ")))
    }
}

/// 휴지통이 없는 플랫폼(가짜 데스크톱 등)용: `dir` 안으로 옮기기 (겹치면 이름 뒤에 번호)
pub fn move_to_dir(paths: &[String], dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    for p in paths {
        let src = PathBuf::from(p);
        let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "item".into());
        let mut dst = dir.join(&name);
        let mut n = 1;
        while dst.exists() {
            dst = dir.join(format!("{name} ({n})"));
            n += 1;
        }
        std::fs::rename(&src, &dst).map_err(|e| format!("{p}: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("taildesk-fsmgr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn paths() {
        #[cfg(not(windows))]
        {
            assert_eq!(clean_path("/a/./b/../c").unwrap(), PathBuf::from("/a/c"));
            assert_eq!(clean_path("/../..").unwrap(), PathBuf::from("/"));
            assert!(clean_path("a/b").is_err());
            assert!(clean_path("").is_err());
            assert!(protected(Path::new("/"), ""));
            assert!(protected(Path::new("/Users/me"), "/Users/me"));
            assert!(protected(Path::new("/Users"), "/Users/me"));
            assert!(!protected(Path::new("/Users/me/Desktop"), "/Users/me"));
        }
        #[cfg(windows)]
        {
            assert_eq!(clean_path("C:").unwrap(), PathBuf::from("C:\\"));
            assert_eq!(clean_path(r"C:\a\..\b").unwrap(), PathBuf::from(r"C:\b"));
            assert_eq!(show(Path::new(r"\\?\C:\x")), r"C:\x");
            assert!(protected(Path::new(r"C:\Windows"), ""));
        }
        assert!(valid_name("a.txt").is_ok());
        assert!(valid_name("새 폴더").is_ok());
        assert!(valid_name("..").is_err());
        assert!(valid_name("a/b").is_err());
        assert!(valid_name("  ").is_err());
    }

    /// 실제 윈도우 PC 에서 읽기만 확인 (`--ignored windows_real_read --nocapture`): 드라이브 목록, C:\ 와 홈 목록,
    /// 정션('Application Data' 같은 고리)이 있는 폴더를 zip 용으로 걸어 보기.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn windows_real_read() {
        let r = roots();
        println!("드라이브: {:?}", r.iter().map(|p| p.path.as_str()).collect::<Vec<_>>());
        assert!(r.iter().any(|p| p.path == "C:\\"));
        let names = |path: &str| -> Vec<FsEntry> {
            list(1, path)
                .into_iter()
                .flat_map(|x| match x {
                    FsResponse::List { entries, .. } => entries,
                    other => panic!("{path}: {other:?}"),
                })
                .collect()
        };
        let c = names("C:");
        assert!(c.iter().any(|e| e.dir && e.name.eq_ignore_ascii_case("Windows")));
        assert!(c.iter().any(|e| e.dir && e.name.eq_ignore_ascii_case("Users")));
        let home = fallback_home();
        let h = names(&home);
        println!("홈 {home}: {}개, 링크 {:?}", h.len(), h.iter().filter(|e| e.link).map(|e| e.name.as_str()).collect::<Vec<_>>());
        assert!(!h.is_empty());
        let FsResponse::Places { places, home: ph, .. } = places(2, &UserDirs::default()) else { panic!() };
        println!("빠른 위치: {ph} {places:?}");
        // 기본 사용자 폴더엔 자기 자신을 가리키는 정션이 있다 → 따라가지 않고 끝나야 함
        let (items, skipped, name) = walk(&[PathBuf::from(r"C:\Users\Default")]);
        println!("C:\\Users\\Default 걷기: {}개 항목, 건너뜀 {}, 이름 {name}", items.len(), skipped.len());
        assert!(items.len() < 200_000);
        let (items, _, name) = walk(&[PathBuf::from(r"C:\Windows\Web")]);
        println!("C:\\Windows\\Web 걷기: {}개 항목, 이름 {name}", items.len());
        assert!(!items.is_empty());
        // 없는 경로·보호 폴더
        assert!(matches!(list(3, r"C:\없는\폴더").last(), Some(FsResponse::Error { code, .. }) if code == "notFound"));
        assert!(protected(Path::new(&home), &home) && protected(Path::new(r"C:\Windows"), &home));
    }

    #[test]
    fn list_mkdir_rename_delete() {
        let d = tmp("ops");
        std::fs::write(d.join("b.txt"), b"hello").unwrap();
        std::fs::write(d.join(".hidden"), b"x").unwrap();
        let ds = show(&d);
        let r = mkdir(1, &ds, "가 폴더");
        let FsResponse::Ok { path: Some(made), .. } = r else { panic!("{r:?}") };
        assert!(Path::new(&made).is_dir());
        assert!(matches!(mkdir(2, &ds, "가 폴더"), FsResponse::Error { ref code, .. } if code == "exists"));
        let parts = list(3, &ds);
        assert_eq!(parts.len(), 1);
        let FsResponse::List { entries, done: true, parent: Some(_), .. } = &parts[0] else { panic!("{parts:?}") };
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["가 폴더", ".hidden", "b.txt"]);
        assert!(entries[0].dir && entries[1].hidden && entries[2].size == 5);
        // 이름 바꾸기 (겹침 → exists)
        std::fs::write(d.join("c.txt"), b"c").unwrap();
        assert!(matches!(rename(4, &show(&d.join("b.txt")), "c.txt", ""), FsResponse::Error { ref code, .. } if code == "exists"));
        assert!(matches!(rename(5, &show(&d.join("b.txt")), "d.txt", ""), FsResponse::Ok { .. }));
        assert!(d.join("d.txt").exists());
        // 지우기 (폴더 포함)
        std::fs::write(Path::new(&made).join("x"), b"1").unwrap();
        assert!(delete_permanent(&[PathBuf::from(&made), d.join("d.txt")]).is_empty());
        assert!(!Path::new(&made).exists() && !d.join("d.txt").exists());
        // 없는 폴더
        assert!(matches!(&list(6, &show(&d.join("없음")))[0], FsResponse::Error { code, .. } if code == "notFound"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn big_list_is_split() {
        let d = tmp("big");
        for i in 0..1500 {
            std::fs::write(d.join(format!("파일-이름이-조금-긴-편-{i:05}.txt")), b"").unwrap();
        }
        let parts = list(1, &show(&d));
        assert!(parts.len() > 1);
        let mut n = 0;
        for (i, p) in parts.iter().enumerate() {
            let s = serde_json::to_string(p).unwrap();
            assert!(s.len() < 60 * 1024, "조각 {i} 너무 큼: {}", s.len());
            let FsResponse::List { entries, done, .. } = p else { panic!() };
            assert_eq!(*done, i == parts.len() - 1);
            n += entries.len();
        }
        assert_eq!(n, 1500);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn walk_skips_dir_links() {
        let d = tmp("walk");
        std::fs::create_dir_all(d.join("top/sub")).unwrap();
        std::fs::write(d.join("top/sub/f.txt"), b"abc").unwrap();
        std::fs::write(d.join("top/g.txt"), b"g").unwrap();
        // 고리: top/sub/loop → top
        std::os::unix::fs::symlink(d.join("top"), d.join("top/sub/loop")).unwrap();
        std::os::unix::fs::symlink(d.join("top/g.txt"), d.join("top/link.txt")).unwrap();
        let (items, skipped, name) = walk(&[d.join("top")]);
        let rels: Vec<&str> = items.iter().map(|i| i.rel.as_str()).collect();
        assert_eq!(rels, vec!["top", "top/g.txt", "top/link.txt", "top/sub", "top/sub/f.txt"]);
        assert!(skipped.iter().any(|s| s.contains("loop")), "{skipped:?}");
        assert_eq!(name, "top.zip");
        let _ = std::fs::remove_dir_all(&d);
    }
}

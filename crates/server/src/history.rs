//! 접속 기록 (누가·어느 기기에·언제·얼마나). 에이전트가 보고한 세션 시작/끝을 JSON lines 로 영구 저장한다.
//!
//! - 파일: `<데이터>/history.jsonl`. 줄 하나 = [`HistoryEntry`] 하나 (같은 기기·세션의 뒤 줄이 앞 줄을 덮는다).
//! - 메모리에는 최근 [`MAX_ENTRIES`] 개만. 파일이 [`COMPACT_BYTES`] 를 넘으면 메모리 내용으로 다시 써서 줄인다(회전).
//! - 쓰기 실패는 경고만 하고 서버는 계속 돈다.

use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use taildesk_proto::server::{HistoryEntry, HistoryResponse};
use taildesk_proto::SessionInfo;

/// 메모리·파일에 남기는 기록 수
pub const MAX_ENTRIES: usize = 5000;
/// 파일이 이보다 커지면 다시 써서 줄인다
pub const COMPACT_BYTES: u64 = 4 * 1024 * 1024;

pub struct History {
    path: PathBuf,
    st: Mutex<State>,
}

struct State {
    /// 오래된 것 → 최근 것
    entries: VecDeque<HistoryEntry>,
    file_bytes: u64,
    /// 마지막으로 다시 쓴 크기 (기록이 커서 정리해도 큰 경우 매번 다시 쓰지 않게)
    compacted_bytes: u64,
}

impl State {
    fn needs_compact(&self) -> bool {
        self.file_bytes > COMPACT_BYTES.max(self.compacted_bytes.saturating_mul(2))
    }
}

/// 접속 대상 기기 (기록에 넣을 값)
pub struct Target<'a> {
    pub id: &'a str,
    pub name: &'a str,
}

fn entry_of(t: &Target, s: &SessionInfo, relayed: bool) -> HistoryEntry {
    HistoryEntry {
        session_id: s.id.clone(),
        device_id: t.id.to_string(),
        device: t.name.to_string(),
        kind: s.kind,
        from_device: s.device.clone(),
        from_user: s.user.clone(),
        addr: s.addr.clone(),
        client: s.client.clone(),
        view_only: s.view_only,
        relayed,
        start: s.since,
        end: None,
        active: false,
    }
}

impl History {
    /// 파일에서 읽어 온다 (없으면 빈 기록).
    pub fn open(path: PathBuf) -> History {
        let mut entries: VecDeque<HistoryEntry> = VecDeque::new();
        let mut file_bytes = 0;
        if let Ok(text) = std::fs::read_to_string(&path) {
            file_bytes = text.len() as u64;
            let mut bad = 0usize;
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                match serde_json::from_str::<HistoryEntry>(line) {
                    Ok(e) => upsert(&mut entries, e),
                    Err(_) => bad += 1,
                }
            }
            if bad > 0 {
                tracing::warn!("접속 기록 {}: 해석할 수 없는 줄 {bad}개는 건너뜀", path.display());
            }
            tracing::info!("접속 기록 {}개 읽음 ({})", entries.len(), path.display());
        }
        let h = History { path, st: Mutex::new(State { entries, file_bytes, compacted_bytes: 0 }) };
        if h.lock().needs_compact() {
            let mut st = h.lock();
            h.compact(&mut st);
        }
        h
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn append(&self, st: &mut State, e: &HistoryEntry) {
        let Ok(mut line) = serde_json::to_string(e) else { return };
        line.push('\n');
        let r = std::fs::OpenOptions::new().create(true).append(true).open(&self.path).and_then(|mut f| f.write_all(line.as_bytes()));
        match r {
            Ok(()) => st.file_bytes += line.len() as u64,
            Err(err) => tracing::warn!("접속 기록을 쓸 수 없습니다 ({}): {err}", self.path.display()),
        }
        if st.needs_compact() {
            self.compact(st);
        }
    }

    /// 메모리 내용으로 파일 다시 쓰기 (임시 파일 → 이름 바꾸기)
    fn compact(&self, st: &mut State) {
        let tmp = self.path.with_extension("jsonl.tmp");
        let mut buf = String::new();
        for e in &st.entries {
            if let Ok(l) = serde_json::to_string(e) {
                buf.push_str(&l);
                buf.push('\n');
            }
        }
        match std::fs::write(&tmp, &buf).and_then(|_| std::fs::rename(&tmp, &self.path)) {
            Ok(()) => {
                tracing::info!("접속 기록 파일 정리: {}개, {} KB", st.entries.len(), buf.len() / 1024);
                st.file_bytes = buf.len() as u64;
                st.compacted_bytes = st.file_bytes;
            }
            Err(err) => tracing::warn!("접속 기록 파일을 정리할 수 없습니다: {err}"),
        }
    }

    /// 세션 시작. 이미 있으면(다시 보낸 보고) 무시.
    pub fn start(&self, t: &Target, s: &SessionInfo, relayed: bool) {
        let mut st = self.lock();
        if find(&st.entries, t.id, &s.id).is_some() {
            return;
        }
        let e = entry_of(t, s, relayed);
        upsert(&mut st.entries, e.clone());
        self.append(&mut st, &e);
    }

    /// 세션 끝. 시작 기록이 없으면(서버가 꺼져 있던 동안 시작) 새로 만든다.
    pub fn end(&self, t: &Target, s: &SessionInfo, at: u64, relayed: bool) {
        let mut st = self.lock();
        let e = match find(&st.entries, t.id, &s.id) {
            Some(i) => {
                let e = &mut st.entries[i];
                e.end = Some(at.max(e.start));
                e.view_only = s.view_only;
                e.relayed |= relayed;
                e.clone()
            }
            None => {
                let mut e = entry_of(t, s, relayed);
                e.end = Some(at.max(e.start));
                upsert(&mut st.entries, e.clone());
                e
            }
        };
        self.append(&mut st, &e);
    }

    /// 서버 경유였음을 나중에 알게 됨
    pub fn mark_relayed(&self, device_id: &str, session_id: &str) {
        let mut st = self.lock();
        if let Some(i) = find(&st.entries, device_id, session_id) {
            if !st.entries[i].relayed {
                st.entries[i].relayed = true;
                let e = st.entries[i].clone();
                self.append(&mut st, &e);
            }
        }
    }

    /// 에이전트가 (다시) 등록할 때: 끝 기록이 없는데 지금 목록에 없는 세션은 `at` 에 끝난 것으로 본다.
    pub fn reconcile(&self, device_id: &str, live: &[String], at: u64) {
        let mut st = self.lock();
        let stale: Vec<usize> =
            st.entries.iter().enumerate().filter(|(_, e)| e.device_id == device_id && e.end.is_none() && !live.contains(&e.session_id)).map(|(i, _)| i).collect();
        for i in stale {
            let e = &mut st.entries[i];
            e.end = Some(at.max(e.start));
            let e = e.clone();
            self.append(&mut st, &e);
        }
    }

    /// 최근 것부터 `limit` 개. `device` 가 있으면 그 기기(id 또는 이름)만. `is_active` 로 진행 중 여부 계산.
    pub fn list(&self, limit: usize, device: Option<&str>, is_active: impl Fn(&HistoryEntry) -> bool) -> HistoryResponse {
        let st = self.lock();
        let total = st.entries.len();
        let entries = st
            .entries
            .iter()
            .rev()
            .filter(|e| device.is_none_or(|d| e.device_id == d || e.device.eq_ignore_ascii_case(d)))
            .take(limit)
            .map(|e| {
                let mut e = e.clone();
                e.active = e.end.is_none() && is_active(&e);
                e
            })
            .collect();
        HistoryResponse { entries, total }
    }

    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }
}

fn find(entries: &VecDeque<HistoryEntry>, device_id: &str, session_id: &str) -> Option<usize> {
    // 최근 기록일 가능성이 높으므로 뒤에서부터
    entries.iter().rposition(|e| e.session_id == session_id && e.device_id == device_id)
}

fn upsert(entries: &mut VecDeque<HistoryEntry>, e: HistoryEntry) {
    if let Some(i) = find(entries, &e.device_id, &e.session_id) {
        entries[i] = e;
        return;
    }
    // 시작 시각 순서를 지키며 넣는다 (보통 맨 뒤)
    let pos = entries.iter().rposition(|x| x.start <= e.start).map(|i| i + 1).unwrap_or(0);
    entries.insert(pos, e);
    while entries.len() > MAX_ENTRIES {
        entries.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sess(id: &str, since: u64) -> SessionInfo {
        SessionInfo { id: id.into(), device: "macbook-pro".into(), user: "me@".into(), addr: "100.127.226.94".into(), since, ..Default::default() }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("taildesk-history-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("history.jsonl")
    }

    #[test]
    fn start_end_persist_reconcile() {
        let p = tmp("a");
        let t = Target { id: "100.126.63.121", name: "hp-windows" };
        {
            let h = History::open(p.clone());
            h.start(&t, &sess("s-1", 1000), false);
            h.start(&t, &sess("s-1", 1000), false); // 중복 보고
            h.end(&t, &sess("s-1", 1000), 5000, false);
            h.start(&t, &sess("s-2", 6000), false);
            h.mark_relayed(t.id, "s-2");
            h.end(&t, &sess("s-0", 500), 700, true); // 시작 기록 없이 끝
            h.start(&t, &sess("s-3", 7000), false);
            assert_eq!(h.len(), 4);
        }
        let h = History::open(p.clone());
        let r = h.list(10, None, |_| false);
        assert_eq!(r.total, 4);
        let ids: Vec<&str> = r.entries.iter().map(|e| e.session_id.as_str()).collect();
        assert_eq!(ids, ["s-3", "s-2", "s-1", "s-0"], "최근 것부터");
        assert_eq!(r.entries[2].end, Some(5000));
        assert!(r.entries[1].relayed && r.entries[3].relayed);
        // 재등록: s-3 만 살아 있음 → s-2 는 끝난 것으로
        h.reconcile(t.id, &["s-3".to_string()], 9000);
        let r = h.list(10, Some("hp-windows"), |e| e.session_id == "s-3");
        assert_eq!(r.entries[1].end, Some(9000));
        assert!(r.entries[0].active && r.entries[0].end.is_none());
        assert!(h.list(10, Some("other"), |_| false).entries.is_empty());
    }

    #[test]
    fn bounded_and_compacted() {
        // 상한: 오래된 것부터 버림
        let p = tmp("b");
        let h = History::open(p.clone());
        let t = Target { id: "x", name: "x" };
        for i in 0..(MAX_ENTRIES as u64 + 300) {
            h.start(&t, &sess(&format!("s-{i}"), i), false);
        }
        assert_eq!(h.len(), MAX_ENTRIES);
        let h2 = History::open(p);
        assert_eq!(h2.len(), MAX_ENTRIES);
        assert_eq!(h2.list(1, None, |_| false).entries[0].session_id, format!("s-{}", MAX_ENTRIES + 299));

        // 회전: 시작·끝 두 줄씩 쌓여 파일이 커지면 한 줄씩으로 다시 쓴다
        let p = tmp("c");
        let h = History::open(p.clone());
        let big = "가".repeat(300);
        let mut written = 0u64;
        for i in 0..3000u64 {
            let mut s = sess(&format!("s-{i}"), i);
            s.client.name = big.clone();
            written += 2 * (serde_json::to_string(&entry_of(&t, &s, false)).unwrap().len() as u64 + 1);
            h.start(&t, &s, false);
            h.end(&t, &s, i + 10, false);
        }
        let size = std::fs::metadata(&p).unwrap().len();
        assert!(written > COMPACT_BYTES && size < written * 3 / 4, "파일이 정리되어야 함: {size} / {written}");
        let h3 = History::open(p);
        assert_eq!(h3.len(), 3000);
        assert!(h3.list(5000, None, |_| false).entries.iter().all(|e| e.end.is_some()));
    }
}

//! 파일 관리자(fs 채널)·채팅·원격 동작·클립보드 이미지 종단 시험 (testdesk ↔ testclient, 같은 프로세스).
//!
//! 가짜 데스크톱의 '콘솔 사용자 홈' 은 임시 폴더(`TAILDESK_TESTDESK_HOME`)라 실제 파일은 건드리지 않는다.

mod common;

use std::time::Duration;

use common::{wait_until, Agent};
use taildesk_agent_core::proto::{ActionKind, AgentControl, ClientControl, FsEntry, FsRequest, FsResponse, RemoteAction};
use taildesk_agent_core::testclient::{self, Options, Report, SendFile, Step};

fn fs(r: FsRequest) -> Step {
    Step::Fs(r)
}

fn list_entries(r: &Report, id: u32) -> Vec<FsEntry> {
    r.fs
        .iter()
        .filter_map(|x| match x {
            FsResponse::List { id: i, entries, .. } if *i == id => Some(entries.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn final_of(r: &Report, id: u32) -> FsResponse {
    r.fs_final(id).cloned().unwrap_or_else(|| panic!("fs 응답 {id} 없음 ({:?})", r.errors))
}

fn err_code(r: &Report, id: u32) -> String {
    match final_of(r, id) {
        FsResponse::Error { code, .. } => code,
        other => panic!("{id}: 오류가 와야 함: {other:?}"),
    }
}

fn assert_ok(r: &Report, id: u32) {
    match final_of(r, id) {
        FsResponse::Ok { .. } => {}
        other => panic!("{id}: ok 가 와야 함: {other:?}"),
    }
}

fn fake_png(w: u32, h: u32, pad: usize) -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    v.extend_from_slice(&w.to_be_bytes());
    v.extend_from_slice(&h.to_be_bytes());
    v.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    v.extend((0..pad).map(|i| (i % 253) as u8));
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_manager_chat_actions_clip_image() {
    common::init_log();
    let home = std::env::temp_dir().join(format!("taildesk-fs-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::env::set_var("TAILDESK_TESTDESK_HOME", &home);
    let home = taildesk_agent_core::testdesk::test_home();
    let docs = home.join("Documents");
    let s = |p: &std::path::Path| p.display().to_string();
    // 큰 파일(흐름 제어·취소 시험)
    let big: Vec<u8> = (0..20_000_000u32).map(|i| (i * 31 + i / 997) as u8).collect();
    std::fs::write(docs.join("big.bin"), &big).unwrap();

    let agent = Agent::start(false).await;
    let png = fake_png(3, 2, 150_000);
    let upload = vec![5u8; 200_000];

    let script = vec![
        fs(FsRequest::Places { id: 1 }),
        fs(FsRequest::List { id: 2, path: s(&docs) }),
        fs(FsRequest::Mkdir { id: 3, dir: s(&docs), name: "새 폴더".into() }),
        fs(FsRequest::Mkdir { id: 4, dir: s(&docs), name: "새 폴더".into() }),
        fs(FsRequest::Mkdir { id: 5, dir: s(&docs), name: "a/b".into() }),
        Step::Upload(SendFile { name: "올림.bin".into(), data: upload.clone(), chunk: 60 * 1024, dir: Some(s(&docs.join("새 폴더"))) }),
        fs(FsRequest::Download { id: 6, paths: vec![s(&docs.join("data.bin"))], zip_name: None }),
        fs(FsRequest::Download { id: 7, paths: vec![s(&docs)], zip_name: None }),
        fs(FsRequest::Download { id: 8, paths: vec![s(&docs.join("big.bin"))], zip_name: None }),
        // 창(8MiB)이 다 차기 전에 취소
        Step::FsNoWait(FsRequest::Download { id: 9, paths: vec![s(&docs.join("big.bin"))], zip_name: None }),
        Step::Sleep(200),
        Step::FsNoWait(FsRequest::Cancel { id: 9 }),
        Step::Wait(9),
        fs(FsRequest::Rename { id: 10, path: s(&docs.join("메모.md")), name: "메모2.md".into() }),
        fs(FsRequest::Delete { id: 11, paths: vec![s(&docs.join("메모2.md"))], trash: true }),
        fs(FsRequest::Delete { id: 12, paths: vec![s(&docs.join("빈 폴더"))], trash: false }),
        fs(FsRequest::Delete { id: 13, paths: vec![s(&home)], trash: false }),
        fs(FsRequest::List { id: 14, path: s(&docs.join("없는 폴더")) }),
        fs(FsRequest::List { id: 15, path: "상대/경로".into() }),
        Step::PutClipImage { id: 16, png: png.clone() },
        Step::Sleep(300),
        fs(FsRequest::ClipImage { id: 17, seq: 1 }),
        fs(FsRequest::ClipImage { id: 18, seq: 99 }),
        Step::Control(ClientControl::Chat { text: "echo 안녕".into() }),
        Step::Control(ClientControl::Action { action: ActionKind::BlockInput }),
        Step::Sleep(800),
    ];
    let r = testclient::run(Options { url: agent.ws(), name: "FS".into(), seconds: 90.0, script, ..Default::default() }).await.unwrap();
    assert!(r.script_done && r.errors.is_empty(), "스크립트 실패: {:?}", r.errors);

    // 1. 빠른 위치: 홈·바탕화면·문서·다운로드 + 최상위
    match final_of(&r, 1) {
        FsResponse::Places { home: h, user, places, roots, .. } => {
            assert_eq!(h, s(&home));
            assert_eq!(user, "testdesk");
            let kinds: Vec<_> = places.iter().map(|p| p.kind.as_str()).collect();
            assert_eq!(kinds, ["home", "desktop", "documents", "downloads"], "{places:?}");
            assert!(!roots.is_empty());
        }
        other => panic!("places: {other:?}"),
    }
    // 2. 목록: 폴더 먼저
    let e = list_entries(&r, 2);
    let names: Vec<_> = e.iter().map(|e| (e.name.as_str(), e.dir)).collect();
    assert_eq!(names.iter().take_while(|(_, d)| *d).count(), 2, "{names:?}");
    let data = e.iter().find(|e| e.name == "data.bin").expect("data.bin");
    assert_eq!(data.size, 300_000);
    assert!(data.mtime > 0);
    // 3~5. 새 폴더, 겹침, 잘못된 이름
    assert_ok(&r, 3);
    assert!(docs.join("새 폴더").is_dir());
    assert_eq!(err_code(&r, 4), "exists");
    assert_eq!(err_code(&r, 5), "invalid");
    // 올리기: 고른 폴더로
    let st = r.control.iter().find_map(|c| match c {
        AgentControl::FileStatus { ok, path, error, .. } => Some((*ok, path.clone(), error.clone())),
        _ => None,
    });
    let (ok, path, error) = st.expect("fileStatus");
    assert!(ok, "올리기 실패: {error:?}");
    assert_eq!(path.as_deref(), Some(s(&docs.join("새 폴더").join("올림.bin")).as_str()));
    assert_eq!(std::fs::read(docs.join("새 폴더/올림.bin")).unwrap(), upload);
    // 6. 파일 하나
    match r.fs.iter().find(|x| matches!(x, FsResponse::DlBegin { id: 6, .. })) {
        Some(FsResponse::DlBegin { name, size, zip, .. }) => {
            assert_eq!(name, "data.bin");
            assert_eq!(*size, Some(300_000));
            assert!(!zip);
        }
        other => panic!("dlBegin 6: {other:?}"),
    }
    assert_eq!(r.downloads[&6], vec![7u8; 300_000]);
    // 7. 폴더 → zip (풀어서 확인)
    match r.fs.iter().find(|x| matches!(x, FsResponse::DlBegin { id: 7, .. })) {
        Some(FsResponse::DlBegin { name, zip, .. }) => {
            assert_eq!(name, "Documents.zip");
            assert!(zip);
        }
        other => panic!("dlBegin 7: {other:?}"),
    }
    match final_of(&r, 7) {
        FsResponse::DlEnd { size, skipped, .. } => {
            assert_eq!(size, r.downloads[&7].len() as u64);
            assert!(skipped.is_empty(), "{skipped:?}");
        }
        other => panic!("dlEnd 7: {other:?}"),
    }
    let tmp = home.with_extension("unzip");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let zpath = tmp.with_extension("zip");
    std::fs::write(&zpath, &r.downloads[&7]).unwrap();
    let st = if cfg!(target_os = "macos") {
        std::process::Command::new("ditto").args(["-x", "-k"]).arg(&zpath).arg(&tmp).status()
    } else {
        std::process::Command::new("unzip").arg("-q").arg(&zpath).arg("-d").arg(&tmp).status()
    };
    if let Ok(st) = st {
        assert!(st.success(), "zip 풀기 실패");
        assert_eq!(std::fs::read(tmp.join("Documents/data.bin")).unwrap(), vec![7u8; 300_000]);
        assert_eq!(std::fs::read(tmp.join("Documents/big.bin")).unwrap().len(), big.len());
        assert!(tmp.join("Documents/사진/README.txt").is_file());
        assert!(tmp.join("Documents/빈 폴더").is_dir());
    }
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = std::fs::remove_file(&zpath);
    // 8. 20MB (창 8MiB 를 넘으므로 ack 흐름 제어를 거침)
    assert!(r.downloads[&8] == big, "big.bin 내용이 다름 ({} 바이트)", r.downloads[&8].len());
    // 9. 취소
    assert_eq!(err_code(&r, 9), "canceled");
    assert!(r.downloads.get(&9).map(|d| d.len()).unwrap_or(0) < big.len());
    // 10~13. 이름 바꾸기, 휴지통, 영구 삭제, 홈은 거절
    assert_ok(&r, 10);
    assert_ok(&r, 11);
    assert!(!docs.join("메모2.md").exists());
    assert!(home.join(".Trash/메모2.md").is_file());
    let probe = agent.probe.clone();
    assert_eq!(probe.stats().trashed, vec![s(&docs.join("메모2.md"))]);
    assert_ok(&r, 12);
    assert!(!docs.join("빈 폴더").exists());
    assert_eq!(err_code(&r, 13), "denied");
    assert!(home.is_dir());
    // 14~15. 없는 경로·상대 경로
    assert_eq!(err_code(&r, 14), "notFound");
    assert_eq!(err_code(&r, 15), "invalid");
    // 16~18. 클립보드 이미지 올리기 → 원격 클립보드 → 알림 → 다시 받기
    assert_ok(&r, 16);
    assert_eq!(probe.stats().clip_image, png);
    let note = r.control.iter().find_map(|c| match c {
        AgentControl::ClipImage { seq, size, width, height } => Some((*seq, *size, *width, *height)),
        _ => None,
    });
    assert_eq!(note, Some((1, png.len() as u64, 3, 2)));
    assert_eq!(r.downloads[&17], png);
    assert_eq!(err_code(&r, 18), "notFound");
    // 채팅: 원격 PC 로 전달 + 에코 답장
    let chats: Vec<_> = r
        .control
        .iter()
        .filter_map(|c| match c {
            AgentControl::Chat { from_id, text, .. } => Some((from_id.clone(), text.clone())),
            _ => None,
        })
        .collect();
    assert!(chats.iter().any(|(_, t)| t == "echo 안녕"), "{chats:?}");
    assert!(chats.contains(&("local".into(), "에코: 안녕".into())), "{chats:?}");
    assert_eq!(probe.stats().chats.len(), 1);
    // 원격 동작: 입력 차단 → 알림
    assert!(r.control.iter().any(|c| matches!(c, AgentControl::InputBlocked { on: true, .. })), "inputBlocked 없음");
    assert!(r.has_control("features"));
    // 시청자가 모두 나가면 차단이 저절로 풀림
    assert!(wait_until(5.0, || !probe.stats().input_blocked).await, "입력 차단이 풀리지 않음");
    assert!(probe.stats().actions.contains(&RemoteAction::BlockInput { on: false }));

    // ── 보기 전용: 목록·내려받기는 되고 바꾸기는 거절 ──
    let script = vec![
        fs(FsRequest::Mkdir { id: 1, dir: s(&docs), name: "보기전용".into() }),
        fs(FsRequest::Delete { id: 2, paths: vec![s(&docs.join("data.bin"))], trash: true }),
        fs(FsRequest::Download { id: 3, paths: vec![s(&docs.join("data.bin"))], zip_name: None }),
        fs(FsRequest::List { id: 4, path: s(&docs) }),
        Step::PutClipImage { id: 5, png: png.clone() },
        Step::Control(ClientControl::Action { action: ActionKind::LockScreen }),
        Step::Sleep(500),
    ];
    let r = testclient::run(Options { url: agent.ws(), name: "VO".into(), view_only: true, seconds: 30.0, script, ..Default::default() }).await.unwrap();
    assert!(r.script_done && r.errors.is_empty(), "스크립트 실패: {:?}", r.errors);
    assert_eq!(err_code(&r, 1), "viewOnly");
    assert_eq!(err_code(&r, 2), "viewOnly");
    assert_eq!(r.downloads[&3], vec![7u8; 300_000]);
    assert!(!list_entries(&r, 4).is_empty());
    assert_eq!(err_code(&r, 5), "viewOnly");
    assert!(!probe.stats().actions.contains(&RemoteAction::LockScreen), "보기 전용은 원격 동작 불가");
    // 앞 세션의 채팅 기록을 접속 때 받음
    assert!(r.control.iter().any(|c| matches!(c, AgentControl::Chat { text, .. } if text == "에코: 안녕")), "채팅 기록");
    assert!(!docs.join("보기전용").exists());

    agent.stop().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = std::fs::remove_dir_all(&home);
}

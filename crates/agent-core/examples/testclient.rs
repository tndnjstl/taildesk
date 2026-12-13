//! 시험용 WebRTC 클라이언트 — 에이전트(진짜·가짜)가 영상·control 을 제대로 보내는지 확인.
//!
//! ```text
//! cargo run -p taildesk-agent-core --example testclient -- --url ws://127.0.0.1:47810/ws --seconds 5
//! cargo run -p taildesk-agent-core --example testclient -- --url ws://127.0.0.1:47810/ws --input-test
//! cargo run -p taildesk-agent-core --example testclient -- --url hp-windows --out hp.h264 -v      # 보기만
//! cargo run -p taildesk-agent-core --example testclient -- --url hp-windows --send-file big.zip
//! cargo run -p taildesk-agent-core --example testclient -- --url 127.0.0.1:47841 --audio --seconds 10      # 소리 수신·레벨
//! cargo run -p taildesk-agent-core --example testclient -- --url hp-windows --chat "안녕하세요" --hold 30   # 채팅 + 답장 기다림
//! cargo run -p taildesk-agent-core --example testclient -- --url 127.0.0.1:47810 --block-input 5          # 입력 차단 5초
//! cargo run -p taildesk-agent-core --example testclient -- --url 127.0.0.1:47841 --seconds 30 --loss 0.1 --loss-start 3 --loss-secs 10
//! # TailDesk 서버 경유 (시그널링 중계) + TURN 릴레이만 (iceTransportPolicy=relay)
//! cargo run -p taildesk-agent-core --example testclient -- --url ws://100.115.34.104:47900/ws/100.127.226.94:47831 \
//!     --ice http://100.115.34.104:47900 --relay
//! ```
//! `--audio` 는 소리를 켜고 Opus 패킷 수·손실·레벨(dBFS)만 잰다 (소리를 파일로 남기지 않음).
//! `--loss` 는 받은 영상 RTP 를 그 비율만큼 버려(이 클라이언트 안에서만) 자동 화질 반응을 본다.
//! `--chat` 은 원격 PC 화면에 채팅 창을 띄운다. `--block-input` 은 원격 PC 앞의 키보드·마우스를 그 초만큼 막았다 푼다
//! (이 클라이언트가 끊겨도 에이전트가 푼다). 받은 채팅·알림·입력 차단 상태는 결과에 나온다.
//! 주의: `--input-test` 는 화면 아무 데나 클릭·키 입력을 하고, `--kick-others` 는 다른 사람의 연결을 끊는다.
//! 이 둘과 `--block-input` 은 상대가 testagent(가짜 데스크톱)가 아니면 `--yes-really` 없이는 거부한다. 사람이 쓰는 PC 에는 쓰지 말 것.
//! 끝나면 받은 프레임·키프레임 수, 해상도, control 메시지 종류를 출력한다.
//! 종료 코드: 0 = 프레임을 받았고 오류 없음, 1 = 실패 (프레임 0개, 연결 실패 …).
//! `--out x.h264` 로 저장한 파일은 `ffplay x.h264` 등으로 볼 수 있다.

use clap::Parser;
use taildesk_media::audio::dbfs;
use taildesk_agent_core::proto::{ActionKind, AgentControl, ClientControl};
use taildesk_agent_core::testclient::{run, LossPlan, Options, SendFile, Step};

#[derive(Parser)]
#[command(name = "testclient", about = "TailDesk 시험용 WebRTC 클라이언트")]
struct Args {
    /// 시그널링 주소 (ws://호스트:포트/ws). 호스트만 주면 47800 으로 간주
    #[arg(long, default_value = "ws://127.0.0.1:47810/ws")]
    url: String,
    /// 받는 시간 (초)
    #[arg(long, default_value_t = 5.0)]
    seconds: f64,
    /// 받은 영상을 Annex-B H.264 로 저장
    #[arg(long)]
    out: Option<std::path::PathBuf>,
    /// 입력 시험: 마우스 이동·왼쪽 클릭·스크롤·키 A·글자("안녕 TailDesk")와 kf/ping 을 보낸다.
    /// 주의: 화면 아무 데나 클릭한다. testagent(가짜 데스크톱)가 아니면 --yes-really 없이는 거부
    #[arg(long)]
    input_test: bool,
    /// testagent 가 아닌 실제 PC 에도 --input-test / --kick-others 를 허용 (사람이 쓰는 PC 에는 쓰지 말 것)
    #[arg(long)]
    yes_really: bool,
    /// 보기 전용으로 접속
    #[arg(long)]
    view_only: bool,
    /// 접속 이름
    #[arg(long, default_value = "testclient")]
    name: String,
    /// 다른 시청자 세션을 모두 끊는다 (kick 시험). testagent 가 아니면 --yes-really 필요
    #[arg(long)]
    kick_others: bool,
    /// control 메시지 등 자세히 출력
    #[arg(short, long)]
    verbose: bool,
    /// 결과를 JSON 으로
    #[arg(long)]
    json: bool,
    /// 연결되면 이 파일을 file 채널로 보낸다 (원격 PC 다운로드 폴더에 저장됨, 결과는 fileStatus)
    #[arg(long)]
    send_file: Option<std::path::PathBuf>,
    /// 파일 보낼 때 바이너리 메시지 하나의 크기 (바이트)
    #[arg(long, default_value_t = taildesk_agent_core::proto::FILE_CHUNK)]
    chunk: usize,
    /// 소리를 켜고 Opus 수신 통계·레벨을 잰다
    #[arg(long)]
    audio: bool,
    /// 받은 영상 RTP 를 이 비율(0~1)로 버린다 — 자동 화질 반응 시험 (NACK 끔)
    #[arg(long)]
    loss: Option<f64>,
    /// 손실 주입 시작 (접속 후 초)
    #[arg(long, default_value_t = 0.0)]
    loss_start: f64,
    /// 손실 주입 시간 (초, 0 = 끝까지)
    #[arg(long, default_value_t = 0.0)]
    loss_secs: f64,
    /// 받은 RTCP 를 이만큼(ms) 늦게 처리해 지연을 흉내 (에이전트가 재는 RTT 가 그만큼 늘어남)
    #[arg(long, default_value_t = 0)]
    rtcp_delay_ms: u64,
    /// 이 TailDesk 서버의 /api/ice (TURN) 를 ICE 서버로 쓴다 (예 http://100.115.34.104:47900)
    #[arg(long, value_name = "서버")]
    ice: Option<String>,
    /// TURN 릴레이 후보만 쓴다 (iceTransportPolicy=relay). --ice 와 함께
    #[arg(long, requires = "ice")]
    relay: bool,
    /// 연결되면 채팅을 보낸다 (여러 번 줄 수 있음). 원격 PC 화면에 채팅 창이 뜬다
    #[arg(long, value_name = "글")]
    chat: Vec<String>,
    /// 원격 PC 앞의 키보드·마우스를 이 초만큼 막았다가 푼다. testagent 가 아니면 --yes-really 필요
    #[arg(long, value_name = "초")]
    block_input: Option<f64>,
    /// --chat·--block-input 이 끝난 뒤 이만큼 더 붙어 있는다 (원격 PC 쪽 답장 받기 등)
    #[arg(long, value_name = "초", default_value_t = 2.0)]
    hold: f64,
}

/// TailDesk 서버의 `/api/ice`
fn fetch_ice(server: &str) -> Result<Vec<taildesk_agent_core::proto::server::IceServer>, String> {
    let s = server.trim().trim_end_matches('/');
    let base = if s.starts_with("http://") || s.starts_with("https://") { s.to_string() } else { format!("http://{s}") };
    let v: taildesk_agent_core::proto::server::IceConfig =
        ureq::get(&format!("{base}/api/ice")).timeout(std::time::Duration::from_secs(5)).call().map_err(|e| e.to_string())?.into_json().map_err(|e| e.to_string())?;
    Ok(v.ice_servers)
}

/// 상대가 testagent(testdesk 가짜 데스크톱)인지 `/api/info` 로 확인. 응답이 없으면 None.
/// (/api/info 는 보기만 하는 요청이라 원격 PC 에 영향 없음)
fn is_testdesk(ws_url: &str) -> Option<bool> {
    let http = ws_url.replacen("wss://", "https://", 1).replacen("ws://", "http://", 1);
    let base = http.strip_suffix("/ws").unwrap_or(&http);
    let v: serde_json::Value = ureq::get(&format!("{base}/api/info")).timeout(std::time::Duration::from_secs(5)).call().ok()?.into_json().ok()?;
    let displays = v["displays"].as_array()?;
    Some(v["state"]["user"] == "testdesk" && !displays.is_empty() && displays.iter().all(|d| d["name"].as_str().unwrap_or("").starts_with("TEST-")))
}

fn normalize_url(u: &str) -> String {
    if u.starts_with("ws://") || u.starts_with("wss://") {
        u.to_string()
    } else if u.contains(':') {
        format!("ws://{u}/ws")
    } else {
        format!("ws://{u}:{}/ws", taildesk_agent_core::proto::DEFAULT_PORT)
    }
}

#[tokio::main]
async fn main() {
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "warn,webrtc=error,webrtc_ice=error,webrtc_sctp=error".into());
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::new(filter)).with_writer(std::io::stderr).init();
    let a = Args::parse();
    let target = normalize_url(&a.url);
    if a.input_test || a.kick_others || a.block_input.is_some() {
        let what = if a.input_test {
            "--input-test 는 원격 PC 에 실제 마우스 이동·클릭·스크롤·키 입력·글자 입력을"
        } else if a.kick_others {
            "--kick-others 는 원격 PC 에 붙은 다른 사람의 연결을 끊는 동작을"
        } else {
            "--block-input 은 원격 PC 앞의 키보드·마우스를 막는 동작을"
        };
        let u = target.clone();
        match tokio::task::spawn_blocking(move || is_testdesk(&u)).await.ok().flatten() {
            Some(true) => {}
            found if !a.yes_really => {
                let why = if found.is_none() { "인지 확인할 수 없습니다 (/api/info 응답 없음)" } else { "가 아닙니다" };
                eprintln!("거부: {what} 보냅니다.");
                eprintln!("  {target} 은(는) testagent(가짜 데스크톱){why}. 사람이 쓰는 PC 라면 하지 마세요.");
                eprintln!("  정말 하려면 --yes-really 를 함께 주세요.");
                std::process::exit(1);
            }
            _ => {
                eprintln!("주의: {what} 실제 PC({target})에 보냅니다. 3초 뒤 시작 (Ctrl+C 로 취소)");
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            }
        }
    }
    let send_file = match &a.send_file {
        Some(p) => match std::fs::read(p) {
            Ok(data) => Some(SendFile { name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file.bin".into()), data, chunk: a.chunk, dir: None }),
            Err(e) => {
                eprintln!("실패: 파일 {} 을(를) 읽을 수 없습니다: {e}", p.display());
                std::process::exit(1);
            }
        },
        None => None,
    };
    let ice_servers = match &a.ice {
        Some(s) => match fetch_ice(s) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("실패: {s} 에서 ICE(TURN) 정보를 가져올 수 없습니다: {e}");
                std::process::exit(1);
            }
        },
        None => vec![],
    };
    let mut script: Vec<Step> = a.chat.iter().map(|text| Step::Control(ClientControl::Chat { text: text.clone() })).collect();
    let block_secs = a.block_input.map(|s| s.clamp(0.0, 600.0));
    if let Some(secs) = block_secs {
        script.push(Step::Control(ClientControl::Action { action: ActionKind::BlockInput }));
        script.push(Step::Sleep((secs * 1000.0) as u64));
        script.push(Step::Control(ClientControl::Action { action: ActionKind::UnblockInput }));
    }
    let hold = a.hold.clamp(0.0, 3600.0);
    if !script.is_empty() && hold > 0.0 {
        script.push(Step::Sleep((hold * 1000.0) as u64));
    }
    // 스크립트가 다 돌 만큼은 붙어 있기 (연결에 쓰는 시간 여유 15초)
    let seconds = if script.is_empty() { a.seconds } else { a.seconds.max(block_secs.unwrap_or(0.0) + hold + 15.0) };
    let opts = Options {
        url: target,
        seconds,
        out: a.out.clone(),
        input_test: a.input_test,
        view_only: a.view_only,
        name: a.name,
        kick_others: a.kick_others,
        verbose: a.verbose,
        stop_after_frames: None,
        send_file,
        audio: a.audio,
        loss: a.loss.map(|rate| LossPlan { rate: rate.clamp(0.0, 1.0), start: a.loss_start, secs: a.loss_secs }),
        rtcp_delay_ms: a.rtcp_delay_ms,
        ice_servers,
        relay_only: a.relay,
        script,
    };
    let url = opts.url.clone();
    let r = match run(opts).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("실패: {url} 에 접속할 수 없습니다: {e:#}");
            std::process::exit(1);
        }
    };
    if a.json {
        let v = serde_json::json!({
            "ok": r.ok(),
            "sessionId": r.session_id,
            "host": r.host_name,
            "you": r.you,
            "connected": r.connected,
            "connectMs": r.connect_ms,
            "firstFrameMs": r.first_frame_ms,
            "frames": r.frames,
            "keyframes": r.keyframes,
            "brokenFrames": r.broken_frames,
            "rtpPackets": r.rtp_packets,
            "lostPackets": r.lost_packets,
            "bytes": r.bytes,
            "resolution": r.resolution.map(|(w, h)| format!("{w}x{h}")),
            "resolutions": r.resolutions.iter().map(|(w, h)| format!("{w}x{h}")).collect::<Vec<_>>(),
            "control": r.control_counts,
            "maxViewersSeen": r.max_viewers_seen,
            "kicked": r.kicked,
            "inputsSent": r.inputs_sent,
            "errors": r.errors,
            "elapsedMs": r.elapsed_ms,
            "audio": {
                "track": r.audio.track,
                "codec": r.audio.codec,
                "rtpPackets": r.audio.rtp_packets,
                "lostPackets": r.audio.lost_packets,
                "bytes": r.audio.bytes,
                "firstPacketMs": r.audio.first_packet_ms,
                "decoded": r.audio.decoded,
                "decodeErrors": r.audio.decode_errors,
                "loudFrames": r.audio.loud_frames,
                "peakDbfs": dbfs(r.audio.peak),
                "rmsDbfs": dbfs(r.audio.rms),
            },
            "injectedDrops": r.injected_drops,
            "media": r.media.last().map(|m| &m.1),
            "targetHistory": r.target_history(),
            "localCandidates": r.local_candidates,
            "relayOnly": a.relay,
            "chats": r.control.iter().filter(|c| matches!(c, AgentControl::Chat { .. })).collect::<Vec<_>>(),
            "notices": r.control.iter().filter(|c| matches!(c, AgentControl::Notice { .. })).collect::<Vec<_>>(),
            "inputBlocked": r.control.iter().filter(|c| matches!(c, AgentControl::InputBlocked { .. })).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&v).unwrap());
    } else {
        let secs = r.elapsed_ms as f64 / 1000.0;
        println!("── testclient 결과 ({url}) ──");
        println!("호스트      : {}  세션 {}", r.host_name, r.session_id);
        if let Some(y) = &r.you {
            println!("나          : {} ({}) {}", y.device, y.user, y.addr);
        }
        println!("연결        : {} (연결 {} ms, 첫 프레임 {} ms)", if r.connected { "됨" } else { "안 됨" }, fmt_opt(r.connect_ms), fmt_opt(r.first_frame_ms));
        println!(
            "영상        : 프레임 {} (키프레임 {}, 깨짐 {}), {:.1} fps, RTP {} (손실 {}), {:.1} KB",
            r.frames,
            r.keyframes,
            r.broken_frames,
            r.frames as f64 / secs.max(0.001),
            r.rtp_packets,
            r.lost_packets,
            r.bytes as f64 / 1024.0
        );
        println!(
            "해상도      : {}",
            if r.resolutions.is_empty() { "모름".into() } else { r.resolutions.iter().map(|(w, h)| format!("{w}x{h}")).collect::<Vec<_>>().join(" → ") }
        );
        if r.audio.track || a.audio {
            let au = &r.audio;
            println!(
                "소리        : {} RTP {} (손실 {}), {:.1} KB, 디코드 {} (오류 {}), 첫 패킷 {} ms, 레벨 최대 {:.1} dBFS · RMS {:.1} dBFS (소리 있는 프레임 {})",
                if au.codec.is_empty() { "트랙 없음".to_string() } else { au.codec.clone() },
                au.rtp_packets,
                au.lost_packets,
                au.bytes as f64 / 1024.0,
                au.decoded,
                au.decode_errors,
                fmt_opt(au.first_packet_ms),
                dbfs(au.peak),
                dbfs(au.rms),
                au.loud_frames
            );
        }
        if let Some((_, m)) = r.media.last() {
            println!(
                "미디어      : 인코더 {}{} · 목표 {} kbps · {} fps{} · 손실 {:.1}% · RTT {} ms · 소리 {}",
                m.video_encoder,
                if m.hardware { " (하드웨어)" } else { "" },
                m.target_bitrate / 1000,
                m.target_fps,
                if m.auto { " (자동)" } else { "" },
                m.loss * 100.0,
                m.rtt_ms,
                if m.audio { m.audio_source.as_str() } else { "없음" }
            );
        }
        let hist = r.target_history();
        if hist.len() > 1 {
            println!("목표 변화   : {}", hist.iter().map(|(t, b)| format!("{:.1}s {}k", *t as f64 / 1000.0, b / 1000)).collect::<Vec<_>>().join(" → "));
        }
        if r.injected_drops > 0 {
            println!("손실 주입   : 영상 RTP {}개 버림", r.injected_drops);
        }
        println!("control     : {}", r.control_counts.iter().map(|(k, v)| format!("{k}×{v}")).collect::<Vec<_>>().join(", "));
        println!("최대 시청자 : {}", r.max_viewers_seen);
        if !r.local_candidates.is_empty() {
            println!("ICE 후보    : {}{}", r.local_candidates.join(", "), if a.relay { " (릴레이만)" } else { "" });
        }
        if r.inputs_sent > 0 {
            println!("입력 보냄   : {}개", r.inputs_sent);
        }
        if let Some(k) = &r.kicked {
            println!("끊김        : {k}");
        }
        for e in &r.errors {
            println!("오류        : {e}");
        }
        if let Some(p) = &a.out {
            println!("저장        : {}", p.display());
        }
        for c in &r.control {
            match c {
                AgentControl::FileStatus { ok, path, error, received, .. } => {
                    if *ok {
                        println!("파일 전송   : 성공 {received} 바이트 → {}", path.as_deref().unwrap_or("?"));
                    } else {
                        println!("파일 전송   : 실패 ({received} 바이트) {}", error.as_deref().unwrap_or(""));
                    }
                }
                AgentControl::Chat { from, from_id, text, .. } => {
                    let side = if from_id == "local" { "원격 PC" } else if *from_id == r.session_id { "나" } else { "다른 시청자" };
                    println!("채팅        : [{side}] {from}: {text}");
                }
                AgentControl::Notice { level, text } => println!("알림        : [{level}] {text}"),
                AgentControl::InputBlocked { on, by } => {
                    println!("입력 차단   : {}{}", if *on { "켜짐" } else { "풀림" }, if by.is_empty() { String::new() } else { format!(" ({by})") });
                }
                _ => {}
            }
        }
        println!("판정        : {}", if r.ok() { "성공" } else { "실패" });
    }
    std::process::exit(if r.ok() { 0 } else { 1 });
}

fn fmt_opt(v: Option<u64>) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| "-".into())
}

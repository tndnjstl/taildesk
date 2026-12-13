//! `taildesk` CLI — 에이전트 HTTP API 로 원격 화면을 보고 조작한다 (ssh·AI 용).
//!
//! 직접 캡처하지 않고 에이전트(`http://호스트:47800/api/…`)만 부르므로 ssh 세션에서도 동작한다.
//! 기기 목록·접속 기록(`devices`·`history`)과 `--host` 이름 찾기(DNS 실패 시)는 TailDesk 서버(`--server`)에 묻는다.
//! 오류는 한국어로 표준 오류에 찍고 종료 코드 1.

use std::io::{IsTerminal, Read, Write};
use std::net::{IpAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{ArgAction, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use serde_json::{json, Value};
use taildesk_proto::server::{DeviceInfo, DevicesResponse, HistoryResponse, DEFAULT_SERVER, SERVER_PORT};
use taildesk_proto::{Action, ApiError, ClipboardBody, HostInfo, InputRequest, MouseButton, PeersResponse, SessionInfo, SessionKind, DEFAULT_PORT};

const USER_AGENT: &str = concat!("taildesk-cli/", env!("CARGO_PKG_VERSION"));

const HELP_TEMPLATE: &str = "{about-with-newline}\n사용법: {usage}\n\n{all-args}{after-help}";

const COORDS_HELP: &str = "\
좌표계:
  좌표는 화면 원본 픽셀이다. 왼쪽 위가 (0, 0), 오른쪽 아래가 (너비-1, 높이-1).
  너비·높이는 `taildesk info` 의 화면 목록이나 `taildesk shot` 출력의 '원본' 크기와 같다.
  스크린샷을 --scale 로 줄여 찍었다면 조작할 때도 같은 --scale 을 주면 그 이미지의 좌표를 그대로 쓸 수 있다.
    taildesk shot --scale 0.5 -o s.png     # 1920x1080 화면 → 960x540 이미지
    taildesk click 480 270 --scale 0.5      # 이미지 (480,270) = 화면 가운데
  모니터가 여럿이면 --display N 으로 고른다 (생략하면 지금 송출 중인 화면). 좌표는 그 화면 기준.

예:
  taildesk --host hp-windows shot -o shot.png
  taildesk --host hp-windows click 100 200
  taildesk key ctrl+c                     # 여러 개: taildesk key ctrl+a ctrl+c
  taildesk type \"안녕하세요\"
  taildesk scroll 3                        # 아래로 3칸 (위로는 -3)
  taildesk clip get
  taildesk input '{\"actions\":[{\"type\":\"click\",\"x\":10,\"y\":20},{\"type\":\"key\",\"combo\":\"enter\"}]}'
  taildesk hosts                           # 테일넷의 다른 TailDesk 기기
  taildesk devices                         # TailDesk 서버의 기기 목록 (서버 연결 여부 포함)
  taildesk history --device hp-windows     # 접속 기록 (누가 언제 붙었나)

호스트: --host (또는 환경 변수 TAILDESK_HOST) 에 테일넷 이름·주소를 준다. \"이름:포트\" 도 된다.
  이름을 DNS 로 못 찾으면 TailDesk 서버의 기기 목록에서 찾는다.
서버: --server (또는 환경 변수 TAILDESK_SERVER). 기본 http://100.115.34.104:47900 (han-ubuntu), \"off\" 면 쓰지 않음.";

#[derive(Parser, Debug)]
#[command(
    name = "taildesk",
    version,
    about = "TailDesk CLI — 테일넷 안의 PC 화면을 터미널(ssh 포함)에서 보고 조작한다",
    help_template = HELP_TEMPLATE,
    override_usage = "taildesk [--host 호스트] [공통 옵션] <명령> [인자…]",
    subcommand_help_heading = "명령",
    subcommand_value_name = "명령",
    disable_help_flag = true,
    disable_version_flag = true,
    disable_help_subcommand = true,
    after_help = "좌표계·예시는 taildesk --help",
    after_long_help = COORDS_HELP
)]
struct Cli {
    /// 에이전트 호스트 (테일넷 이름·IP, "이름:포트" 가능). 기본: 환경 변수 TAILDESK_HOST, 없으면 127.0.0.1
    #[arg(long, global = true, value_name = "호스트", help_heading = "공통 옵션")]
    host: Option<String>,
    /// 에이전트 포트 (기본 47800)
    #[arg(long, global = true, value_name = "포트", default_value_t = DEFAULT_PORT, hide_default_value = true, help_heading = "공통 옵션")]
    port: u16,
    /// TailDesk 서버 (기기 목록·접속 기록·이름 찾기). 기본: 환경 변수 TAILDESK_SERVER, 없으면 han-ubuntu(100.115.34.104:47900). "off" = 안 씀
    #[arg(long, global = true, value_name = "서버", help_heading = "공통 옵션")]
    server: Option<String>,
    /// 결과를 JSON 으로 출력
    #[arg(long, global = true, help_heading = "공통 옵션")]
    json: bool,
    /// 화면 번호 (생략하면 지금 송출 중인 화면)
    #[arg(long, global = true, value_name = "N", help_heading = "공통 옵션")]
    display: Option<u32>,
    /// 배율: shot 은 이미지 크기, 조작 명령은 좌표 해석 (같은 값을 쓰면 스크린샷 좌표 그대로)
    #[arg(long, global = true, value_name = "배율", help_heading = "공통 옵션")]
    scale: Option<f64>,
    /// 도움말 (-h 짧게, --help 자세히)
    #[arg(short = 'h', long = "help", global = true, action = ArgAction::Help, help_heading = "공통 옵션")]
    help: Option<bool>,
    /// 버전
    #[arg(short = 'V', long = "version", action = ArgAction::Version, help_heading = "공통 옵션")]
    version: Option<bool>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Copy, Clone, Debug, ValueEnum)]
enum Btn {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl From<Btn> for MouseButton {
    fn from(b: Btn) -> Self {
        match b {
            Btn::Left => MouseButton::Left,
            Btn::Right => MouseButton::Right,
            Btn::Middle => MouseButton::Middle,
            Btn::Back => MouseButton::Back,
            Btn::Forward => MouseButton::Forward,
        }
    }
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// 스크린샷 (기본 PNG 를 ./shot.png 로 저장)
    #[command(override_usage = "taildesk shot [-o 파일|-] [--scale 배율] [--jpeg [--quality Q]] [--display N] [--base64]")]
    Shot {
        /// 저장할 파일 ("-" 면 표준 출력으로 이미지 바이트). 기본 shot.png / shot.jpg
        #[arg(short = 'o', long = "out", value_name = "파일")]
        out: Option<PathBuf>,
        /// JPEG 로 (PNG 보다 훨씬 작다)
        #[arg(long)]
        jpeg: bool,
        /// JPEG 품질 1~100 (기본 80)
        #[arg(long, value_name = "Q", requires = "jpeg", value_parser = clap::value_parser!(u8).range(1..=100))]
        quality: Option<u8>,
        /// 이미지를 base64 문자열로 표준 출력에 (파일은 -o 를 줄 때만)
        #[arg(long)]
        base64: bool,
    },
    /// 클릭 (X Y 생략 시 지금 위치)
    #[command(override_usage = "taildesk click [X Y] [--button left|right|middle] [--display N] [--scale 배율]")]
    Click {
        /// 가로 좌표 (화면 원본 픽셀)
        x: Option<f64>,
        /// 세로 좌표
        y: Option<f64>,
        /// 버튼: left·right·middle·back·forward (기본 left)
        #[arg(long, value_enum, default_value = "left", value_name = "버튼", hide_default_value = true, hide_possible_values = true)]
        button: Btn,
    },
    /// 더블클릭 (X Y 생략 시 지금 위치)
    #[command(override_usage = "taildesk dclick [X Y]")]
    Dclick {
        /// 가로 좌표 (화면 원본 픽셀)
        x: Option<f64>,
        /// 세로 좌표
        y: Option<f64>,
    },
    /// 오른쪽 클릭 (X Y 생략 시 지금 위치)
    #[command(override_usage = "taildesk rclick [X Y]")]
    Rclick {
        /// 가로 좌표 (화면 원본 픽셀)
        x: Option<f64>,
        /// 세로 좌표
        y: Option<f64>,
    },
    /// 마우스 이동
    #[command(name = "move", override_usage = "taildesk move X Y")]
    Move {
        /// 가로 좌표 (화면 원본 픽셀)
        x: f64,
        /// 세로 좌표
        y: f64,
    },
    /// 끌기 (X1,Y1 에서 눌러 X2,Y2 에서 뗌)
    #[command(override_usage = "taildesk drag X1 Y1 X2 Y2 [--button 버튼]")]
    Drag {
        /// 시작 가로 좌표
        x1: f64,
        /// 시작 세로 좌표
        y1: f64,
        /// 끝 가로 좌표
        x2: f64,
        /// 끝 세로 좌표
        y2: f64,
        /// 버튼: left·right·middle·back·forward (기본 left)
        #[arg(long, value_enum, default_value = "left", value_name = "버튼", hide_default_value = true, hide_possible_values = true)]
        button: Btn,
    },
    /// 스크롤 (DY 양수 = 아래, 음수 = 위, 단위 = 칸)
    #[command(override_usage = "taildesk scroll DY [--dx DX] [--at X Y]")]
    Scroll {
        /// 세로 칸 수 (양수 = 아래, 음수 = 위)
        dy: f64,
        /// 가로 스크롤 (양수 = 오른쪽)
        #[arg(long, default_value_t = 0.0, value_name = "DX")]
        dx: f64,
        /// 이 위치로 옮긴 뒤 스크롤
        #[arg(long, num_args = 2, value_names = ["X", "Y"])]
        at: Option<Vec<f64>>,
    },
    /// 글자 입력 (유니코드·한글 그대로). "-" 면 표준 입력에서 읽음
    #[command(name = "type", override_usage = "taildesk type 텍스트… | taildesk type -")]
    Type {
        /// 입력할 글자 (여러 개면 공백으로 이음)
        #[arg(required = true, value_name = "텍스트")]
        text: Vec<String>,
    },
    /// 조합키 (여러 개면 차례로). 예: ctrl+c, enter, win+r, ctrl+alt+del, alt+f4, cmd+space, hangul
    #[command(override_usage = "taildesk key 조합키…")]
    Key {
        /// "+" 로 이은 키 이름. W3C code(KeyA, F5 …)도 된다
        #[arg(required = true, value_name = "조합키")]
        combos: Vec<String>,
    },
    /// 원격 클립보드 (텍스트)
    #[command(override_usage = "taildesk clip get | taildesk clip set 텍스트… | taildesk clip set -")]
    Clip {
        #[command(subcommand)]
        op: ClipCmd,
    },
    /// 에이전트 정보 (기기·화면·상태·접속 수)
    Info,
    /// 지금 붙어 있는 세션 목록
    Sessions,
    /// 세션 끊기 (AI 세션이면 그 주소를 10분 동안 차단)
    #[command(override_usage = "taildesk kick 세션ID")]
    Kick {
        /// taildesk sessions 의 ID
        #[arg(value_name = "세션ID")]
        id: String,
    },
    /// 테일넷 기기 목록과 TailDesk 실행 여부
    Hosts,
    /// TailDesk 서버의 기기 목록 (에이전트가 서버에 연결됐는지 포함)
    Devices,
    /// TailDesk 서버의 접속 기록 (최근 것부터)
    #[command(override_usage = "taildesk history [--device 기기] [--limit N]")]
    History {
        /// 이 기기만 (기기 id 또는 이름)
        #[arg(long, value_name = "기기")]
        device: Option<String>,
        /// 최대 개수 (기본 30)
        #[arg(long, value_name = "N", default_value_t = 30, hide_default_value = true)]
        limit: usize,
    },
    /// 동작 묶음 JSON(InputRequest)을 그대로 보냄. 생략하거나 "-" 면 표준 입력
    #[command(override_usage = "taildesk input ['{\"actions\":[…]}' | -]")]
    Input {
        /// InputRequest JSON ({"display":0,"scale":1,"actions":[…]}) 또는 동작 배열
        // 필드 이름을 json 으로 하면 공통 --json 과 id 가 겹쳐 --json 을 못 쓴다
        #[arg(value_name = "JSON")]
        request: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum ClipCmd {
    /// 원격 클립보드 읽기
    Get,
    /// 원격 클립보드에 넣기 ("-" 면 표준 입력)
    Set {
        /// 넣을 텍스트 (여러 개면 공백으로 이음)
        #[arg(required = true, value_name = "텍스트")]
        text: Vec<String>,
    },
}

/// clap 명령 트리를 한국어로 다듬는다 (제목·템플릿·음수 허용).
fn command() -> clap::Command {
    fn fix(c: clap::Command, top: bool) -> clap::Command {
        // 같은 옵션을 두 번 주면 뒤의 값 (예: TAILDESK 별칭에 --port 가 이미 있을 때)
        let mut c = c.allow_negative_numbers(true).args_override_self(true);
        if !top {
            c = c.help_template(HELP_TEMPLATE).disable_help_flag(true).disable_help_subcommand(true).subcommand_help_heading("명령").subcommand_value_name("명령");
        }
        let mut order = 0;
        c = c.mut_args(|a| {
            if a.is_positional() {
                // 따로 제목을 붙이면 이름순으로 정렬되므로 정의 순서를 직접 매긴다
                order += 1;
                a.help_heading("인자").display_order(order)
            } else if a.get_help_heading().is_none() {
                a.help_heading("옵션")
            } else {
                a
            }
        });
        c.mut_subcommands(|s| fix(s, false))
    }
    fix(Cli::command(), true)
}

fn parse_args() -> Cli {
    let m = match command().try_get_matches() {
        Ok(m) => m,
        Err(e) => match e.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
                let _ = e.print();
                std::process::exit(if e.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand { 1 } else { 0 });
            }
            _ => {
                eprintln!("오류: {}", usage_error(&e));
                eprintln!("도움말: taildesk --help (명령별: taildesk <명령> --help)");
                std::process::exit(1);
            }
        },
    };
    Cli::from_arg_matches(&m).unwrap_or_else(|e| {
        eprintln!("오류: {}", usage_error(&e));
        std::process::exit(1);
    })
}

/// clap 오류 → 한국어 한 줄
fn usage_error(e: &clap::Error) -> String {
    let ctx = |k: ContextKind| match e.get(k) {
        Some(ContextValue::String(s)) => s.clone(),
        Some(ContextValue::Strings(v)) => v.join(", "),
        Some(v) => v.to_string(),
        None => String::new(),
    };
    let arg = ctx(ContextKind::InvalidArg);
    let val = ctx(ContextKind::InvalidValue);
    match e.kind() {
        ErrorKind::InvalidSubcommand => format!("알 수 없는 명령입니다: {}", ctx(ContextKind::InvalidSubcommand)),
        ErrorKind::UnknownArgument => format!("알 수 없는 옵션·인자입니다: {arg}"),
        ErrorKind::MissingRequiredArgument => format!("필요한 인자가 빠졌습니다: {arg}"),
        ErrorKind::MissingSubcommand => "명령을 주세요 (예: taildesk shot)".into(),
        ErrorKind::InvalidValue | ErrorKind::ValueValidation => {
            let valid = ctx(ContextKind::ValidValue);
            if valid.is_empty() {
                format!("{arg} 의 값이 올바르지 않습니다: '{val}'")
            } else {
                format!("{arg} 의 값이 올바르지 않습니다: '{val}' (가능한 값: {valid})")
            }
        }
        ErrorKind::WrongNumberOfValues | ErrorKind::TooFewValues | ErrorKind::TooManyValues => format!("{arg} 의 값 개수가 맞지 않습니다"),
        ErrorKind::ArgumentConflict => format!("함께 쓸 수 없는 옵션입니다: {arg}"),
        _ => {
            // 그 밖의 경우는 clap 의 설명을 그대로 붙인다
            let s = e.to_string();
            let first = s.lines().next().unwrap_or("").trim_start_matches("error: ").to_string();
            format!("명령줄을 해석할 수 없습니다: {first}")
        }
    }
}

// ───────────────────────── 주소 ─────────────────────────

/// `--host` + `--port` → "http://호스트:포트"
fn base_url(host: &str, port: u16) -> Result<String> {
    let mut h = host.trim();
    for p in ["http://", "https://", "ws://"] {
        if let Some(rest) = h.strip_prefix(p) {
            h = rest;
        }
    }
    let h = h.split('/').next().unwrap_or("").trim();
    if h.is_empty() {
        bail!("호스트가 비어 있습니다 (예: --host hp-windows)");
    }
    // [IPv6]:포트 / [IPv6]
    if let Some(rest) = h.strip_prefix('[') {
        let (ip, after) = rest.split_once(']').ok_or_else(|| anyhow!("호스트 형식이 올바르지 않습니다: {host}"))?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse::<u16>().map_err(|_| anyhow!("포트가 올바르지 않습니다: {p}"))?,
            None if after.is_empty() => port,
            None => bail!("호스트 형식이 올바르지 않습니다: {host}"),
        };
        return Ok(format!("http://[{ip}]:{port}"));
    }
    match h.matches(':').count() {
        0 => Ok(format!("http://{h}:{port}")),
        1 => {
            let (name, p) = h.split_once(':').unwrap();
            let p = p.parse::<u16>().map_err(|_| anyhow!("포트가 올바르지 않습니다: {p}"))?;
            Ok(format!("http://{name}:{p}"))
        }
        // 대괄호 없는 IPv6
        _ => Ok(format!("http://[{h}]:{port}")),
    }
}

// ───────────────────────── HTTP ─────────────────────────

struct Api {
    base: String,
    agent: ureq::Agent,
    /// 오류 문장에 쓸 이름
    what: &'static str,
}

impl Api {
    fn new(base: String) -> Api {
        let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(5)).user_agent(USER_AGENT).build();
        Api { base, agent, what: "에이전트" }
    }

    fn named(mut self, what: &'static str) -> Api {
        self.what = what;
        self
    }

    fn call(&self, method: &str, path: &str, body: Option<&Value>, timeout: Duration) -> Result<ureq::Response> {
        let req = self.agent.request(method, &format!("{}{path}", self.base)).timeout(timeout);
        let res = match body {
            Some(b) => req.send_json(b),
            None => req.call(),
        };
        match res {
            Ok(r) => Ok(r),
            Err(ureq::Error::Status(code, r)) => {
                let text = r.into_string().unwrap_or_default();
                let msg = serde_json::from_str::<ApiError>(&text).map(|e| e.error).unwrap_or_else(|_| text.trim().to_string());
                let msg = if msg.is_empty() { format!("HTTP {code}") } else { msg };
                bail!("{msg} (HTTP {code})")
            }
            Err(ureq::Error::Transport(t)) => {
                let why = match t.kind() {
                    ureq::ErrorKind::Dns => "이름을 찾을 수 없습니다 (테일넷 이름이 맞는지, tailscale 이 켜져 있는지 확인)",
                    ureq::ErrorKind::ConnectionFailed => "연결할 수 없습니다 (꺼져 있거나 포트가 다름)",
                    ureq::ErrorKind::Io => "통신 중 오류 또는 시간 초과",
                    _ => "요청 실패",
                };
                bail!("{}({})에 {why}: {t}", self.what, self.base)
            }
        }
    }

    fn json<T: serde::de::DeserializeOwned>(&self, method: &str, path: &str, body: Option<&Value>, timeout: Duration) -> Result<T> {
        let r = self.call(method, path, body, timeout)?;
        r.into_json::<T>().with_context(|| format!("{} 응답을 해석할 수 없습니다", self.what))
    }
}

// ───────────────────────── 출력 도우미 ─────────────────────────

/// 터미널 표시 너비 (한글·한자 등은 2칸)
fn width(s: &str) -> usize {
    s.chars()
        .map(|c| {
            let u = c as u32;
            let wide = (0x1100..=0x115F).contains(&u)
                || (0x2E80..=0xA4CF).contains(&u)
                || (0xAC00..=0xD7A3).contains(&u)
                || (0xF900..=0xFAFF).contains(&u)
                || (0xFE30..=0xFE4F).contains(&u)
                || (0xFF00..=0xFF60).contains(&u)
                || (0xFFE0..=0xFFE6).contains(&u);
            if wide {
                2
            } else {
                1
            }
        })
        .sum()
}

fn table(head: &[&str], rows: &[Vec<String>]) -> String {
    let n = head.len();
    let mut w: Vec<usize> = head.iter().map(|h| width(h)).collect();
    for r in rows {
        for (i, c) in r.iter().enumerate().take(n) {
            w[i] = w[i].max(width(c));
        }
    }
    let line = |cells: Vec<&str>| {
        let mut s = String::new();
        for (i, c) in cells.iter().enumerate() {
            s.push_str(c);
            if i + 1 < cells.len() {
                s.push_str(&" ".repeat(w[i] - width(c) + 2));
            }
        }
        s.trim_end().to_string()
    };
    let mut out = line(head.to_vec());
    for r in rows {
        out.push('\n');
        out.push_str(&line(r.iter().map(String::as_str).collect()));
    }
    out
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// "3초 전", "12분 전", "2시간 5분 전", "3일 전"
fn ago(ms: u64) -> String {
    let s = now_ms().saturating_sub(ms) / 1000;
    match s {
        0..=59 => format!("{s}초 전"),
        60..=3599 => format!("{}분 전", s / 60),
        3600..=86399 => format!("{}시간 {}분 전", s / 3600, s % 3600 / 60),
        _ => format!("{}일 전", s / 86400),
    }
}

fn who(s: &SessionInfo) -> String {
    if s.user.is_empty() || s.user == s.device {
        s.device.clone()
    } else {
        format!("{}({})", s.device, s.user)
    }
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

fn print_json(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

/// 인자 여러 개를 공백으로 잇기. "-" 하나면 표준 입력 전체.
fn text_arg(parts: &[String]) -> Result<String> {
    if parts.len() == 1 && parts[0] == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s).context("표준 입력을 읽을 수 없습니다")?;
        Ok(s)
    } else {
        Ok(parts.join(" "))
    }
}

fn xy(x: Option<f64>, y: Option<f64>) -> Result<(Option<f64>, Option<f64>)> {
    match (x, y) {
        (Some(_), None) => bail!("좌표는 X Y 두 개를 함께 주세요"),
        v => Ok(v),
    }
}

fn at_text(x: Option<f64>, y: Option<f64>) -> String {
    match (x, y) {
        (Some(x), Some(y)) => format!("({}, {})", fmt_num(x), fmt_num(y)),
        _ => "지금 위치".into(),
    }
}

// ───────────────────────── 명령 ─────────────────────────

/// 동작 명령 → (요청 동작들, 사람용 설명)
fn actions_for(cmd: &Cmd) -> Result<Option<(Vec<Action>, String)>> {
    Ok(Some(match cmd {
        Cmd::Click { x, y, button } => {
            let (x, y) = xy(*x, *y)?;
            (vec![Action::Click { x, y, button: (*button).into(), count: 1 }], format!("클릭 {}", at_text(x, y)))
        }
        Cmd::Dclick { x, y } => {
            let (x, y) = xy(*x, *y)?;
            (vec![Action::Click { x, y, button: MouseButton::Left, count: 2 }], format!("더블클릭 {}", at_text(x, y)))
        }
        Cmd::Rclick { x, y } => {
            let (x, y) = xy(*x, *y)?;
            (vec![Action::Click { x, y, button: MouseButton::Right, count: 1 }], format!("오른쪽 클릭 {}", at_text(x, y)))
        }
        Cmd::Move { x, y } => (vec![Action::Move { x: *x, y: *y }], format!("이동 {}", at_text(Some(*x), Some(*y)))),
        Cmd::Drag { x1, y1, x2, y2, button } => (
            vec![Action::Drag { from_x: *x1, from_y: *y1, to_x: *x2, to_y: *y2, button: (*button).into() }],
            format!("끌기 {} → {}", at_text(Some(*x1), Some(*y1)), at_text(Some(*x2), Some(*y2))),
        ),
        Cmd::Scroll { dy, dx, at } => {
            let (x, y) = match at.as_deref() {
                Some([x, y]) => (Some(*x), Some(*y)),
                _ => (None, None),
            };
            let dir = if *dy > 0.0 {
                format!("아래로 {}칸", fmt_num(*dy))
            } else if *dy < 0.0 {
                format!("위로 {}칸", fmt_num(-dy))
            } else {
                String::new()
            };
            let side = if *dx > 0.0 {
                format!(" 오른쪽으로 {}칸", fmt_num(*dx))
            } else if *dx < 0.0 {
                format!(" 왼쪽으로 {}칸", fmt_num(-dx))
            } else {
                String::new()
            };
            let pos = if x.is_some() { format!(" {}", at_text(x, y)) } else { String::new() };
            (vec![Action::Scroll { x, y, dx: *dx, dy: *dy }], format!("스크롤 {dir}{side}{pos}").replace("  ", " ").trim_end().to_string())
        }
        Cmd::Type { text } => {
            let t = text_arg(text)?;
            if t.is_empty() {
                bail!("입력할 텍스트가 비어 있습니다");
            }
            let n = t.chars().count();
            (vec![Action::Type { text: t }], format!("글자 입력 {n}자"))
        }
        Cmd::Key { combos } => {
            let list: Vec<String> = combos.iter().map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect();
            if list.is_empty() {
                bail!("조합키를 주세요 (예: ctrl+c)");
            }
            let desc = format!("키 {}", list.join(", "));
            (list.into_iter().map(|combo| Action::Key { combo }).collect(), desc)
        }
        _ => return Ok(None),
    }))
}

/// 동작들이 끝날 때까지 걸릴 시간을 넉넉히
fn input_timeout(actions: &[Action]) -> Duration {
    let waits: u64 = actions.iter().map(|a| if let Action::Wait { ms } = a { (*ms).min(10_000) } else { 0 }).sum();
    let text: u64 = actions.iter().map(|a| if let Action::Type { text } = a { text.chars().count() as u64 * 5 } else { 0 }).sum();
    Duration::from_secs(30) + Duration::from_millis(waits + text + actions.len() as u64 * 500)
}

/// `input` 의 JSON: InputRequest 또는 동작 배열만
fn parse_input_json(s: &str, display: Option<u32>, scale: Option<f64>) -> Result<InputRequest> {
    let v: Value = serde_json::from_str(s.trim()).map_err(|e| anyhow!("JSON 을 해석할 수 없습니다: {e}"))?;
    let v = if v.is_array() { json!({ "actions": v }) } else { v };
    let mut req: InputRequest = serde_json::from_value(v).map_err(|e| anyhow!("InputRequest 형식이 아닙니다: {e} (예: {{\"actions\":[{{\"type\":\"click\",\"x\":10,\"y\":20}}]}})"))?;
    if req.actions.is_empty() {
        bail!("actions 가 비어 있습니다");
    }
    if req.display.is_none() {
        req.display = display;
    }
    if req.scale.is_none() {
        req.scale = scale;
    }
    Ok(req)
}

fn send_input(api: &Api, cli: &Cli, req: &InputRequest, desc: &str) -> Result<()> {
    let body = serde_json::to_value(req)?;
    let _: Value = api.json("POST", "/api/input", Some(&body), input_timeout(&req.actions))?;
    if cli.json {
        print_json(&json!({ "ok": true }));
    } else {
        println!("{desc}");
    }
    Ok(())
}

fn shot(api: &Api, cli: &Cli, out: &Option<PathBuf>, jpeg: bool, quality: Option<u8>, b64: bool) -> Result<()> {
    let mut q = vec![format!("format={}", if jpeg { "jpeg" } else { "png" })];
    if let Some(d) = cli.display {
        q.push(format!("display={d}"));
    }
    if let Some(s) = cli.scale {
        q.push(format!("scale={s}"));
    }
    if let Some(v) = quality {
        q.push(format!("quality={v}"));
    }
    let r = api.call("GET", &format!("/api/screenshot?{}", q.join("&")), None, Duration::from_secs(30))?;
    let h = |n: &str| r.header(n).unwrap_or("").to_string();
    let (w, hh, iw, ih, disp, scale) = (h("x-taildesk-width"), h("x-taildesk-height"), h("x-taildesk-image-width"), h("x-taildesk-image-height"), h("x-taildesk-display"), h("x-taildesk-scale"));
    let mut data = Vec::new();
    r.into_reader().take(256 << 20).read_to_end(&mut data).context("스크린샷을 받는 중 끊겼습니다")?;
    let ext = if jpeg { "jpg" } else { "png" };
    let to_stdout = out.as_deref().map(|p| p.as_os_str() == "-").unwrap_or(false);
    let path = match out {
        Some(p) if !to_stdout => Some(p.clone()),
        None if !b64 => Some(PathBuf::from(format!("shot.{ext}"))),
        _ => None,
    };
    if let Some(p) = &path {
        std::fs::write(p, &data).with_context(|| format!("파일 {} 에 쓸 수 없습니다", p.display()))?;
    }
    let num = |s: &str| s.parse::<f64>().ok();
    let meta = json!({
        "path": path.as_ref().map(|p| p.display().to_string()),
        "format": if jpeg { "jpeg" } else { "png" },
        "display": disp.parse::<u32>().ok(),
        "width": num(&w), "height": num(&hh),
        "imageWidth": num(&iw), "imageHeight": num(&ih),
        "scale": num(&scale),
        "bytes": data.len(),
    });
    let b64s = if b64 { Some(base64::engine::general_purpose::STANDARD.encode(&data)) } else { None };
    if to_stdout {
        std::io::stdout().write_all(&data).context("표준 출력에 쓸 수 없습니다")?;
        std::io::stdout().flush().ok();
    }
    let mut summary = format!("이미지 {iw}x{ih} (화면 {disp} 원본 {w}x{hh}, 배율 {scale}, {} KB)", data.len().div_ceil(1024));
    if let Some(p) = &path {
        summary = format!("저장: {}  {summary}", p.display());
    }
    if scale != "1" && !scale.is_empty() {
        summary.push_str(&format!("\n이 이미지 좌표로 조작하려면 같은 --scale {scale} 을 주세요"));
    }
    if cli.json && !to_stdout {
        let mut m = meta;
        if let Some(s) = b64s {
            m["base64"] = Value::String(s);
        }
        print_json(&m);
    } else if let Some(s) = b64s {
        if !to_stdout {
            println!("{s}");
        }
        eprintln!("{summary}");
    } else if to_stdout {
        eprintln!("{summary}");
    } else {
        println!("{summary}");
    }
    Ok(())
}

fn info(api: &Api, cli: &Cli) -> Result<()> {
    let v: Value = api.json("GET", "/api/info", None, Duration::from_secs(15))?;
    if cli.json {
        print_json(&v);
        return Ok(());
    }
    let i: HostInfo = serde_json::from_value(v).context("에이전트 응답을 해석할 수 없습니다")?;
    println!("{}  ({}, {} {})  TailDesk {} / 프로토콜 {}", i.name, i.hostname, i.os, i.os_version, i.version, i.protocol);
    if !i.tailscale_ips.is_empty() || !i.dns_name.is_empty() {
        let dns = if i.dns_name.is_empty() { String::new() } else { format!("  ({})", i.dns_name) };
        println!("테일넷  : {}{dns}", if i.tailscale_ips.is_empty() { "-".into() } else { i.tailscale_ips.join(", ") });
    }
    let st = &i.state;
    let desk = match st.desktop.as_str() {
        "default" => "기본 데스크톱",
        "winlogon" => "보안 화면(winlogon)",
        "screensaver" => "화면 보호기",
        "login" => "로그인 화면",
        _ => "알 수 없음",
    };
    println!(
        "상태    : {desk}, 사용자 {}, {}, {}",
        if st.user.is_empty() { "없음" } else { &st.user },
        if st.locked { "잠김" } else { "잠금 아님" },
        if st.capturing { "송출 중" } else { "송출 안 함" }
    );
    if !st.problems.is_empty() {
        println!("문제    : {}", st.problems.join(", "));
    }
    println!("화면    :");
    let rows: Vec<Vec<String>> = i
        .displays
        .iter()
        .map(|d| {
            vec![
                if d.id == i.current_display { "*".into() } else { String::new() },
                d.id.to_string(),
                d.name.clone(),
                format!("{}x{}", d.width, d.height),
                format!("({}, {})", d.x, d.y),
                format!("배율 {}", d.scale),
                if d.primary { "주 화면".into() } else { String::new() },
            ]
        })
        .collect();
    for l in table(&["", "번호", "이름", "크기", "위치", "", ""], &rows).lines() {
        println!("  {l}");
    }
    println!("접속    : {}개{}", i.sessions.len(), if i.sessions.is_empty() { "" } else { " (taildesk sessions 로 자세히)" });
    Ok(())
}

fn sessions(api: &Api, cli: &Cli) -> Result<()> {
    let v: Value = api.json("GET", "/api/sessions", None, Duration::from_secs(15))?;
    if cli.json {
        print_json(&v);
        return Ok(());
    }
    let list: Vec<SessionInfo> = serde_json::from_value(v).context("에이전트 응답을 해석할 수 없습니다")?;
    if list.is_empty() {
        println!("붙어 있는 세션이 없습니다");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = list
        .iter()
        .map(|s| {
            vec![
                s.id.clone(),
                match s.kind {
                    SessionKind::Viewer => "시청".into(),
                    SessionKind::Ai => "AI".into(),
                },
                who(s),
                s.addr.clone(),
                if s.client.name.is_empty() { s.client.app.clone() } else { format!("{} ({})", s.client.name, s.client.app) },
                ago(s.since),
                ago(s.last_active),
                if s.view_only { "보기 전용".into() } else { String::new() },
            ]
        })
        .collect();
    println!("{}", table(&["ID", "종류", "기기(사용자)", "주소", "앱", "접속", "마지막 활동", ""], &rows));
    Ok(())
}

fn hosts(api: &Api, cli: &Cli) -> Result<()> {
    let v: Value = api.json("GET", "/api/peers", None, Duration::from_secs(20))?;
    if cli.json {
        print_json(&v);
        return Ok(());
    }
    let p: PeersResponse = serde_json::from_value(v).context("에이전트 응답을 해석할 수 없습니다")?;
    if p.peers.is_empty() {
        println!("기기 목록이 없습니다 (에이전트 쪽에 tailscale 이 없거나 꺼져 있음)");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = p
        .peers
        .iter()
        .map(|x| {
            let td = match &x.taildesk {
                Some(h) => format!("{} (화면 {}, 접속 {})", h.version, h.displays.len(), h.sessions.len()),
                None => "-".into(),
            };
            vec![
                if x.is_self { format!("{} *", x.name) } else { x.name.clone() },
                x.ip.clone(),
                x.os.clone(),
                if x.online { "온라인".into() } else { "오프라인".into() },
                td,
            ]
        })
        .collect();
    println!("{}", table(&["이름", "IP", "OS", "상태", "TailDesk"], &rows));
    println!("(* = 응답한 에이전트 자신)  예: taildesk --host <이름> shot");
    Ok(())
}

// ───────────────────────── TailDesk 서버 ─────────────────────────

/// `--server` / TAILDESK_SERVER / 기본값 → "http://호스트:포트". "off"·빈 값이면 None
fn server_url(cli: &Cli) -> Result<Option<String>> {
    let s = cli.server.clone().or_else(|| std::env::var("TAILDESK_SERVER").ok()).unwrap_or_else(|| DEFAULT_SERVER.into());
    let t = s.trim();
    if t.is_empty() || ["off", "none", "no", "0"].contains(&t.to_ascii_lowercase().as_str()) {
        return Ok(None);
    }
    base_url(t, SERVER_PORT).map(Some)
}

fn server_api(cli: &Cli) -> Result<Api> {
    let url = server_url(cli)?.ok_or_else(|| anyhow!("TailDesk 서버를 껐습니다 (--server 또는 TAILDESK_SERVER 로 주소를 주세요)"))?;
    Ok(Api::new(url).named("TailDesk 서버"))
}

/// 서버 기기 목록에서 이름으로 찾기 → (IP, 에이전트 포트)
fn find_device<'a>(devices: &'a [DeviceInfo], name: &str) -> Option<&'a DeviceInfo> {
    let n = name.trim().trim_end_matches('.').to_ascii_lowercase();
    let names = |d: &DeviceInfo| -> Vec<String> {
        let mut v = vec![d.id.clone(), d.name.clone(), d.dns_name.trim_end_matches('.').to_string(), d.dns_name.split('.').next().unwrap_or("").to_string(), d.ip.clone()];
        if let Some(h) = &d.taildesk {
            v.extend([h.name.clone(), h.hostname.clone(), h.dns_name.trim_end_matches('.').to_string()]);
        }
        v.into_iter().filter(|x| !x.is_empty()).map(|x| x.to_ascii_lowercase()).collect()
    };
    let mut found: Vec<&DeviceInfo> = devices.iter().filter(|d| !d.ip.is_empty() && names(d).contains(&n)).collect();
    // 에이전트가 있는 쪽, 기본 포트 쪽을 먼저
    found.sort_by_key(|d| (d.taildesk.is_none(), d.port != DEFAULT_PORT && d.port != 0));
    found.first().copied()
}

/// "호스트[:포트]" → (호스트, 포트). base_url 을 통과한 값만 넣는다.
fn split_host(host: &str) -> (String, Option<u16>) {
    let mut h = host.trim();
    for p in ["http://", "https://", "ws://"] {
        if let Some(rest) = h.strip_prefix(p) {
            h = rest;
        }
    }
    let h = h.split('/').next().unwrap_or("").trim();
    if let Some(rest) = h.strip_prefix('[') {
        let (ip, after) = rest.split_once(']').unwrap_or((rest, ""));
        return (ip.to_string(), after.strip_prefix(':').and_then(|p| p.parse().ok()));
    }
    match h.split_once(':') {
        Some((n, p)) if !p.contains(':') => (n.to_string(), p.parse().ok()),
        _ => (h.to_string(), None),
    }
}

/// `--host` 가 DNS 로 안 풀리는 이름이면 TailDesk 서버의 기기 목록에서 IP(·포트)를 찾는다.
fn resolve_host(cli: &Cli, host: &str) -> Result<String> {
    let base = base_url(host, cli.port)?;
    let (bare, port) = split_host(host);
    if bare.parse::<IpAddr>().is_ok() || (bare.as_str(), port.unwrap_or(cli.port)).to_socket_addrs().is_ok() {
        return Ok(base);
    }
    let Ok(Some(_)) = server_url(cli) else { return Ok(base) };
    let api = server_api(cli)?;
    let Ok(list) = api.json::<DevicesResponse>("GET", "/api/devices", None, Duration::from_secs(8)) else { return Ok(base) };
    let Some(d) = find_device(&list.devices, &bare) else {
        bail!("'{bare}' 을(를) DNS 로도, TailDesk 서버({})의 기기 목록에서도 찾을 수 없습니다 (taildesk devices 로 이름 확인)", api.base);
    };
    // 포트를 따로 안 줬으면 그 기기의 에이전트 포트
    let port = port.or((cli.port != DEFAULT_PORT).then_some(cli.port)).unwrap_or(if d.port == 0 { DEFAULT_PORT } else { d.port });
    if !cli.json {
        eprintln!("({bare} → {}:{port}, TailDesk 서버 기기 목록으로 찾음)", d.ip);
    }
    base_url(&d.ip, port)
}

fn devices(cli: &Cli) -> Result<()> {
    let api = server_api(cli)?;
    let v: Value = api.json("GET", "/api/devices", None, Duration::from_secs(15))?;
    if cli.json {
        print_json(&v);
        return Ok(());
    }
    let r: DevicesResponse = serde_json::from_value(v).context("서버 응답을 해석할 수 없습니다")?;
    let s = &r.server;
    println!(
        "TailDesk 서버 {} v{} ({}) — 에이전트 {}대 연결, TURN {}",
        s.name,
        s.version,
        api.base.trim_start_matches("http://"),
        s.agents,
        if s.turn { "있음" } else { "없음" }
    );
    let rows: Vec<Vec<String>> = r
        .devices
        .iter()
        .map(|d| {
            let mut name = d.name.clone();
            if d.is_server {
                name.push_str(" (서버)");
            }
            if d.is_you {
                name.push_str(" *");
            }
            let td = match &d.taildesk {
                Some(h) => format!("{} · 화면 {} · 접속 {}", h.version, h.displays.len(), h.sessions.len()),
                None => "-".into(),
            };
            vec![
                name,
                d.id.clone(),
                d.os.clone(),
                if d.online { "온라인".into() } else { "오프라인".into() },
                td,
                if d.registered { "연결됨".into() } else if d.taildesk.is_some() { "안 됨".into() } else { String::new() },
                d.problems.join(", "),
            ]
        })
        .collect();
    println!("{}", table(&["이름", "ID", "OS", "상태", "TailDesk", "서버", "문제"], &rows));
    println!("(* = 이 기기)  예: taildesk --host <이름 또는 ID> shot");
    Ok(())
}

fn history(cli: &Cli, device: Option<&str>, limit: usize) -> Result<()> {
    let api = server_api(cli)?;
    let mut q = format!("/api/history?limit={}", limit.clamp(1, 5000));
    if let Some(d) = device {
        q.push_str(&format!("&device={}", encode_path(d)));
    }
    let v: Value = api.json("GET", &q, None, Duration::from_secs(15))?;
    if cli.json {
        print_json(&v);
        return Ok(());
    }
    let r: HistoryResponse = serde_json::from_value(v).context("서버 응답을 해석할 수 없습니다")?;
    if r.entries.is_empty() {
        println!("접속 기록이 없습니다");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = r
        .entries
        .iter()
        .map(|e| {
            let from = if e.from_user.is_empty() || e.from_user == e.from_device || e.from_user == "local" { e.from_device.clone() } else { format!("{}({})", e.from_device, e.from_user) };
            let dur = match (e.active, e.end) {
                (true, _) => format!("진행 중 {}", dur_text(now_ms().saturating_sub(e.start))),
                (false, Some(end)) => dur_text(end.saturating_sub(e.start)),
                (false, None) => "끝 모름".into(),
            };
            let mut how = vec![match e.kind {
                SessionKind::Viewer => if e.client.name.is_empty() { e.client.app.clone() } else { e.client.name.clone() },
                SessionKind::Ai => "AI".into(),
            }];
            if e.relayed {
                how.push("서버 경유".into());
            }
            if e.view_only {
                how.push("보기 전용".into());
            }
            vec![ago(e.start), dur, if e.device.is_empty() { e.device_id.clone() } else { e.device.clone() }, from, e.addr.clone(), how.join(", ")]
        })
        .collect();
    println!("{}", table(&["시작", "기간", "대상 PC", "접속한 기기", "주소", "방식"], &rows));
    println!("(최근 {}건 / 전체 {}건)", r.entries.len(), r.total);
    Ok(())
}

/// "45초", "12분", "2시간 5분"
fn dur_text(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..=59 => format!("{s}초"),
        60..=3599 => format!("{}분", s / 60),
        _ => format!("{}시간 {}분", s / 3600, s % 3600 / 60),
    }
}

fn run(cli: Cli) -> Result<()> {
    match &cli.cmd {
        Cmd::Devices => return devices(&cli),
        Cmd::History { device, limit } => return history(&cli, device.as_deref(), *limit),
        _ => {}
    }
    let host = cli.host.clone().or_else(|| std::env::var("TAILDESK_HOST").ok().filter(|s| !s.trim().is_empty())).unwrap_or_else(|| "127.0.0.1".into());
    if let Some(s) = cli.scale {
        if !s.is_finite() || s <= 0.0 {
            bail!("--scale 은 0 보다 커야 합니다");
        }
    }
    let api = Api::new(resolve_host(&cli, &host)?);
    if let Some((actions, desc)) = actions_for(&cli.cmd)? {
        let req = InputRequest { display: cli.display, scale: cli.scale, actions };
        return send_input(&api, &cli, &req, &desc);
    }
    match &cli.cmd {
        Cmd::Shot { out, jpeg, quality, base64 } => shot(&api, &cli, out, *jpeg, *quality, *base64),
        Cmd::Clip { op: ClipCmd::Get } => {
            let c: ClipboardBody = api.json("GET", "/api/clipboard", None, Duration::from_secs(15))?;
            if cli.json {
                print_json(&json!({ "text": c.text }));
            } else {
                print!("{}", c.text);
                if std::io::stdout().is_terminal() && !c.text.ends_with('\n') {
                    println!();
                }
            }
            Ok(())
        }
        Cmd::Clip { op: ClipCmd::Set { text } } => {
            let t = text_arg(text)?;
            let n = t.chars().count();
            let _: Value = api.json("POST", "/api/clipboard", Some(&json!({ "text": t })), Duration::from_secs(15))?;
            if cli.json {
                print_json(&json!({ "ok": true }));
            } else {
                println!("원격 클립보드에 넣었습니다 ({n}자)");
            }
            Ok(())
        }
        Cmd::Info => info(&api, &cli),
        Cmd::Sessions => sessions(&api, &cli),
        Cmd::Kick { id } => {
            let _: Value = api.json("DELETE", &format!("/api/sessions/{}", encode_path(id)), None, Duration::from_secs(15))?;
            if cli.json {
                print_json(&json!({ "ok": true }));
            } else if id.starts_with("ai-") {
                println!("세션 {id} 을(를) 끊었습니다 (그 주소의 AI·CLI 요청은 10분 동안 차단)");
            } else {
                println!("세션 {id} 을(를) 끊었습니다");
            }
            Ok(())
        }
        Cmd::Hosts => hosts(&api, &cli),
        Cmd::Devices | Cmd::History { .. } => unreachable!("서버 명령은 위에서 처리"),
        Cmd::Input { request } => {
            let s = match request.as_deref() {
                None | Some("-") => {
                    let mut s = String::new();
                    std::io::stdin().read_to_string(&mut s).context("표준 입력을 읽을 수 없습니다")?;
                    s
                }
                Some(s) => s.to_string(),
            };
            let req = parse_input_json(&s, cli.display, cli.scale)?;
            let desc = format!("동작 {}개 실행", req.actions.len());
            send_input(&api, &cli, &req, &desc)
        }
        _ => unreachable!("동작 명령은 위에서 처리"),
    }
}

/// 경로 조각 하나 퍼센트 인코딩
fn encode_path(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn main() {
    let cli = parse_args();
    let json = cli.json;
    if let Err(e) = run(cli) {
        let msg = format!("{e:#}");
        if json {
            print_json(&json!({ "error": msg }));
        }
        eprintln!("오류: {msg}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        let mut v = vec!["taildesk"];
        v.extend_from_slice(args);
        command().try_get_matches_from(v).and_then(|m| Cli::from_arg_matches(&m))
    }

    #[test]
    fn host_parsing() {
        assert_eq!(base_url("hp-windows", 47800).unwrap(), "http://hp-windows:47800");
        assert_eq!(base_url("hp-windows:47810", 47800).unwrap(), "http://hp-windows:47810");
        assert_eq!(base_url("100.64.1.2", 1).unwrap(), "http://100.64.1.2:1");
        assert_eq!(base_url("http://hp-windows:5/api", 47800).unwrap(), "http://hp-windows:5");
        assert_eq!(base_url("fd7a:115c:a1e0::1", 47800).unwrap(), "http://[fd7a:115c:a1e0::1]:47800");
        assert_eq!(base_url("[fd7a::1]:47810", 47800).unwrap(), "http://[fd7a::1]:47810");
        assert_eq!(base_url("[fd7a::1]", 47800).unwrap(), "http://[fd7a::1]:47800");
        assert!(base_url("", 47800).is_err());
        assert!(base_url("host:abc", 47800).is_err());
    }

    #[test]
    fn args() {
        let c = parse(&["scroll", "-3"]).unwrap();
        assert!(matches!(c.cmd, Cmd::Scroll { dy, .. } if dy == -3.0));
        let c = parse(&["--host", "hp", "click", "10", "20", "--scale", "0.5", "--display", "1"]).unwrap();
        assert_eq!(c.host.as_deref(), Some("hp"));
        assert_eq!((c.scale, c.display), (Some(0.5), Some(1)));
        let (a, d) = actions_for(&c.cmd).unwrap().unwrap();
        assert_eq!(a, vec![Action::Click { x: Some(10.0), y: Some(20.0), button: MouseButton::Left, count: 1 }]);
        assert_eq!(d, "클릭 (10, 20)");
        let c = parse(&["drag", "1", "2", "3", "4"]).unwrap();
        assert!(matches!(c.cmd, Cmd::Drag { x1, y1, x2, y2, .. } if (x1, y1, x2, y2) == (1.0, 2.0, 3.0, 4.0)));
        let c = parse(&["key", "ctrl+a", "ctrl+c"]).unwrap();
        assert_eq!(actions_for(&c.cmd).unwrap().unwrap().0.len(), 2);
        let c = parse(&["scroll", "2", "--at", "5", "6", "--dx", "-1"]).unwrap();
        assert_eq!(actions_for(&c.cmd).unwrap().unwrap().0, vec![Action::Scroll { x: Some(5.0), y: Some(6.0), dx: -1.0, dy: 2.0 }]);
        // input 의 JSON 과 공통 --json 을 같이
        let c = parse(&["input", "--json", r#"{"actions":[{"type":"key","combo":"enter"}]}"#]).unwrap();
        assert!(c.json);
        assert!(matches!(&c.cmd, Cmd::Input { request: Some(_) }));
        let c = parse(&["click", "10"]).unwrap();
        assert!(actions_for(&c.cmd).is_err());
        assert!(parse(&["shot", "--quality", "50"]).is_err(), "--quality 는 --jpeg 와 함께");
        assert!(parse(&["nope"]).is_err());
    }

    #[test]
    fn korean_errors_and_help() {
        let e = parse(&["nope"]).unwrap_err();
        assert!(usage_error(&e).contains("알 수 없는 명령"), "{}", usage_error(&e));
        let e = parse(&["move", "1"]).unwrap_err();
        assert!(usage_error(&e).contains("빠졌습니다"), "{}", usage_error(&e));
        let e = parse(&["click", "--button", "foo"]).unwrap_err();
        assert!(usage_error(&e).contains("올바르지 않습니다"), "{}", usage_error(&e));
        let help = command().render_long_help().to_string();
        for k in ["좌표계", "사용법", "명령", "공통 옵션", "--scale", "TAILDESK_HOST"] {
            assert!(help.contains(k), "도움말에 {k} 없음:\n{help}");
        }
        let mut cmd = command();
        let sub = cmd.find_subcommand_mut("drag").unwrap().render_help().to_string();
        assert!(sub.contains("인자") && sub.contains("옵션") && !sub.contains("Options:") && !sub.contains("default"), "{sub}");
        assert!(sub.find("<X1>").unwrap() < sub.find("<Y1>").unwrap() && sub.find("<Y1>").unwrap() < sub.find("<X2>").unwrap(), "{sub}");
    }

    #[test]
    fn input_json() {
        let r = parse_input_json(r#"[{"type":"click","x":1,"y":2}]"#, Some(1), None).unwrap();
        assert_eq!(r.display, Some(1));
        assert_eq!(r.actions.len(), 1);
        let r = parse_input_json(r#"{"display":0,"scale":0.5,"actions":[{"type":"wait","ms":100}]}"#, Some(1), Some(1.0)).unwrap();
        assert_eq!((r.display, r.scale), (Some(0), Some(0.5)));
        assert!(input_timeout(&r.actions) >= Duration::from_millis(30_100));
        assert!(parse_input_json("{", None, None).unwrap_err().to_string().contains("해석할 수 없습니다"));
        assert!(parse_input_json(r#"{"actions":[]}"#, None, None).is_err());
    }

    #[test]
    fn server_helpers() {
        assert_eq!(split_host("hp-windows"), ("hp-windows".into(), None));
        assert_eq!(split_host("http://mac:47831/x"), ("mac".into(), Some(47831)));
        assert_eq!(split_host("[fd7a::1]:5"), ("fd7a::1".into(), Some(5)));
        assert_eq!(split_host("fd7a::1"), ("fd7a::1".into(), None));
        let c = parse(&["--server", "off", "devices"]).unwrap();
        assert_eq!(server_url(&c).unwrap(), None);
        let c = parse(&["--server", "han-ubuntu", "history", "--device", "hp-windows", "--limit", "5"]).unwrap();
        assert_eq!(server_url(&c).unwrap().as_deref(), Some("http://han-ubuntu:47900"));
        assert!(matches!(&c.cmd, Cmd::History { device: Some(d), limit: 5 } if d == "hp-windows"));
        let mk = |id: &str, name: &str, ip: &str, port: u16, agent: bool| DeviceInfo {
            id: id.into(),
            name: name.into(),
            ip: ip.into(),
            dns_name: format!("{name}.tail1234.ts.net."),
            port,
            taildesk: agent.then(HostInfo::default),
            ..Default::default()
        };
        let list = vec![mk("100.64.0.2:47831", "MacBook", "100.64.0.2", 47831, true), mk("100.64.0.2", "macbook", "100.64.0.2", 47800, true), mk("100.64.0.3", "hp-windows", "100.64.0.3", 0, false)];
        assert_eq!(find_device(&list, "MACBOOK").unwrap().id, "100.64.0.2", "기본 포트 먼저");
        assert_eq!(find_device(&list, "hp-windows.tail1234.ts.net.").unwrap().ip, "100.64.0.3");
        assert_eq!(find_device(&list, "100.64.0.2:47831").unwrap().port, 47831);
        assert!(find_device(&list, "nope").is_none());
        assert_eq!(dur_text(61_000), "1분");
    }

    #[test]
    fn widths_and_table() {
        assert_eq!(width("abc"), 3);
        assert_eq!(width("이 PC"), 5);
        let t = table(&["이름", "IP"], &[vec!["가나".into(), "1".into()], vec!["abcdef".into(), "2".into()]]);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(width(lines[1].split('1').next().unwrap()), width(lines[2].split('2').next().unwrap()));
        assert_eq!(encode_path("s-1 2/가"), "s-1%202%2F%EA%B0%80");
    }
}

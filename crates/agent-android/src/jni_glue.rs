//! JNI 내보내기 — Kotlin `com.tndnjstl.taildesk.agent.NativeAgent` (object, `@JvmStatic external fun`) 와 1:1.
//!
//! | Kotlin | 하는 일 |
//! |---|---|
//! | `nativeStart(port: Int, name: String?, osVersion: String?, downloadDir: String?, allowAnyIp: Boolean): String?` | 켜기. null = 성공, 아니면 오류 문구 |
//! | `nativeStop(waitMs: Int): Boolean` | 끄기 (세션 정리까지 기다림 → 메인 스레드에서 부르지 말 것) |
//! | `nativeIsEnabled(): Boolean` | |
//! | `nativePoll(timeoutMs: Int): String?` | 할 일 JSON 하나 (`ops` 모듈), 없으면 null, 멈췄으면 `{"op":"closed"}` |
//! | `nativePushFrame(buf: ByteBuffer, offset: Int, size: Int, flags: Int, ptsUs: Long, width: Int, height: Int)` | MediaCodec 출력 (direct 버퍼) |
//! | `nativeEncoderReset()` | 새 인코더 → 이전 SPS/PPS 잊기 |
//! | `nativeEvent(json: String): String?` | 이벤트 (`events` 모듈). null = 성공 |
//! | `nativeScreenshot(req: Long, data: ByteArray?, jpeg: Boolean, w: Int, h: Int, nativeW: Int, nativeH: Int, error: String?)` | 스크린샷 응답 |
//! | `nativeStatus(): String` / `nativeLogs(maxLines: Int): String` / `nativeVersion(): String` | 앱 화면용 |
//!
//! 모든 함수는 패닉을 잡아서(앱 프로세스가 죽지 않게) 기본값을 돌려준다.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::OnceLock;
use std::time::Duration;

use jni::objects::{JByteArray, JByteBuffer, JClass, JString};
use jni::sys::{jboolean, jint, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;

use crate::agent::{Agent, StartConfig};
use crate::ops::{Op, Polled};

static AGENT: OnceLock<Agent> = OnceLock::new();

fn agent() -> &'static Agent {
    AGENT.get_or_init(Agent::new)
}

fn guard<T>(default: T, f: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(_) => {
            tracing::error!("JNI 호출 중 패닉 (무시하고 계속)");
            default
        }
    }
}

fn get_string(env: &mut JNIEnv, s: &JString) -> Option<String> {
    if s.is_null() {
        return None;
    }
    env.get_string(s).ok().map(Into::into)
}

fn new_string(env: &mut JNIEnv, s: &str) -> jstring {
    env.new_string(s).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

fn opt_string(env: &mut JNIEnv, s: Option<String>) -> jstring {
    match s {
        Some(s) => new_string(env, &s),
        None => std::ptr::null_mut(),
    }
}

fn dim(v: jint) -> u32 {
    v.max(0) as u32
}

#[no_mangle]
pub extern "system" fn Java_com_tndnjstl_taildesk_agent_NativeAgent_nativeStart<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    port: jint,
    name: JString<'l>,
    os_version: JString<'l>,
    download_dir: JString<'l>,
    allow_any_ip: jboolean,
) -> jstring {
    let r = guard(Some("에이전트 시작 중 오류(패닉)".to_string()), || {
        crate::logging::init();
        let port = match u16::try_from(port) {
            Ok(p) if p > 0 => p,
            _ => return Some(format!("잘못된 포트: {port}")),
        };
        let cfg = StartConfig {
            port,
            name: get_string(&mut env, &name),
            os_version: get_string(&mut env, &os_version).unwrap_or_default(),
            download_dir: get_string(&mut env, &download_dir),
            allow_any_ip: allow_any_ip != JNI_FALSE,
            // 안드로이드엔 설정 파일·환경 변수가 없으니 사실상 기본 서버 (taildesk_proto::server::DEFAULT_SERVER)
            server: taildesk_agent_core::settings::server(),
        };
        tracing::info!("TailDesk 안드로이드 에이전트 {} 켜기: 포트 {} / 이름 {:?} / {}", crate::VERSION, cfg.port, cfg.name, cfg.os_version);
        agent().start(cfg).err()
    });
    opt_string(&mut env, r)
}

#[no_mangle]
pub extern "system" fn Java_com_tndnjstl_taildesk_agent_NativeAgent_nativeStop<'l>(_env: JNIEnv<'l>, _class: JClass<'l>, wait_ms: jint) -> jboolean {
    let ok = guard(false, || agent().stop(Duration::from_millis(wait_ms.clamp(0, 30_000) as u64)));
    if ok {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

#[no_mangle]
pub extern "system" fn Java_com_tndnjstl_taildesk_agent_NativeAgent_nativeIsEnabled<'l>(_env: JNIEnv<'l>, _class: JClass<'l>) -> jboolean {
    if guard(false, || agent().is_enabled()) {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

#[no_mangle]
pub extern "system" fn Java_com_tndnjstl_taildesk_agent_NativeAgent_nativePoll<'l>(mut env: JNIEnv<'l>, _class: JClass<'l>, timeout_ms: jint) -> jstring {
    let r = guard(None, || match agent().poll(Duration::from_millis(timeout_ms.clamp(0, 60_000) as u64)) {
        Polled::Op(op) => Some(op.to_json()),
        Polled::Timeout => None,
        Polled::Closed => Some(Op::Closed.to_json()),
    });
    opt_string(&mut env, r)
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_tndnjstl_taildesk_agent_NativeAgent_nativePushFrame<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    buf: JByteBuffer<'l>,
    offset: jint,
    size: jint,
    flags: jint,
    pts_us: jlong,
    width: jint,
    height: jint,
) {
    guard((), || {
        if buf.is_null() || offset < 0 || size <= 0 {
            return;
        }
        let (Ok(ptr), Ok(cap)) = (env.get_direct_buffer_address(&buf), env.get_direct_buffer_capacity(&buf)) else {
            tracing::warn!("direct 버퍼가 아님 — 프레임 버림");
            return;
        };
        let (off, len) = (offset as usize, size as usize);
        if ptr.is_null() || off.checked_add(len).is_none_or(|end| end > cap) {
            tracing::warn!("프레임 범위 오류: offset {off} size {len} capacity {cap}");
            return;
        }
        // SAFETY: Java 쪽 direct 버퍼(용량 cap)는 이 호출 동안 살아 있고, 범위는 위에서 확인했다
        let data = unsafe { std::slice::from_raw_parts(ptr.add(off), len) };
        agent().push_frame(data, flags, pts_us, dim(width), dim(height));
    })
}

#[no_mangle]
pub extern "system" fn Java_com_tndnjstl_taildesk_agent_NativeAgent_nativeEncoderReset<'l>(_env: JNIEnv<'l>, _class: JClass<'l>) {
    guard((), || agent().encoder_reset())
}

#[no_mangle]
pub extern "system" fn Java_com_tndnjstl_taildesk_agent_NativeAgent_nativeEvent<'l>(mut env: JNIEnv<'l>, _class: JClass<'l>, json: JString<'l>) -> jstring {
    let r = guard(Some("이벤트 처리 중 패닉".to_string()), || match get_string(&mut env, &json) {
        Some(j) => agent().push_event_json(&j).err(),
        None => Some("빈 이벤트".into()),
    });
    opt_string(&mut env, r)
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_tndnjstl_taildesk_agent_NativeAgent_nativeScreenshot<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    req: jlong,
    data: JByteArray<'l>,
    jpeg: jboolean,
    w: jint,
    h: jint,
    native_w: jint,
    native_h: jint,
    error: JString<'l>,
) {
    guard((), || {
        let bytes = if data.is_null() { None } else { env.convert_byte_array(&data).ok() };
        let err = get_string(&mut env, &error);
        agent().reply_screenshot(req.max(0) as u64, bytes, jpeg != JNI_FALSE, dim(w), dim(h), dim(native_w), dim(native_h), err);
    })
}

#[no_mangle]
pub extern "system" fn Java_com_tndnjstl_taildesk_agent_NativeAgent_nativeStatus<'l>(mut env: JNIEnv<'l>, _class: JClass<'l>) -> jstring {
    let s = guard("{}".to_string(), || agent().status_json());
    new_string(&mut env, &s)
}

#[no_mangle]
pub extern "system" fn Java_com_tndnjstl_taildesk_agent_NativeAgent_nativeLogs<'l>(mut env: JNIEnv<'l>, _class: JClass<'l>, max_lines: jint) -> jstring {
    let s = guard(String::new(), || crate::logging::recent(max_lines.clamp(0, 1000) as usize).join("\n"));
    new_string(&mut env, &s)
}

#[no_mangle]
pub extern "system" fn Java_com_tndnjstl_taildesk_agent_NativeAgent_nativeVersion<'l>(mut env: JNIEnv<'l>, _class: JClass<'l>) -> jstring {
    new_string(&mut env, crate::VERSION)
}

package com.tndnjstl.taildesk.agent

import android.util.Log
import org.json.JSONObject
import java.nio.ByteBuffer

/**
 * Rust 에이전트(libtaildesk_agent.so, crates/agent-android) JNI 다리.
 * 함수 이름·인자는 crates/agent-android/src/jni_glue.rs 의 `Java_com_tndnjstl_taildesk_agent_NativeAgent_*` 와 1:1.
 *
 * Rust 는 JVM 을 부르지 않는다: 할 일은 [nativePoll] 로 꺼내 가고(JSON), 결과·이벤트는 여기 함수로 넘긴다.
 */
object NativeAgent {
    private const val TAG = "TailDeskAgent"

    /** .so 를 읽지 못한 이유 (32비트 기기, 빌드에 빠짐 등). null 이면 정상 */
    val loadError: String? = try {
        System.loadLibrary("taildesk_agent")
        null
    } catch (e: Throwable) {
        Log.e(TAG, "libtaildesk_agent.so 를 읽지 못함", e)
        e.toString()
    }

    val available: Boolean get() = loadError == null

    /** 켜기. null = 성공, 아니면 오류 문구 */
    @JvmStatic external fun nativeStart(port: Int, name: String?, osVersion: String?, downloadDir: String?, allowAnyIp: Boolean): String?

    /** 끄기 (세션 정리까지 최대 waitMs 기다림 — 메인 스레드에서 부르지 말 것) */
    @JvmStatic external fun nativeStop(waitMs: Int): Boolean

    @JvmStatic external fun nativeIsEnabled(): Boolean

    /** 할 일 JSON 하나. 없으면 null, 에이전트가 멈췄으면 {"op":"closed"} */
    @JvmStatic external fun nativePoll(timeoutMs: Int): String?

    /** MediaCodec 출력 버퍼 (direct ByteBuffer). flags = MediaCodec.BUFFER_FLAG_* */
    @JvmStatic external fun nativePushFrame(buf: ByteBuffer, offset: Int, size: Int, flags: Int, ptsUs: Long, width: Int, height: Int)

    /** 새 인코더를 만들었음 (이전 SPS/PPS 잊기) */
    @JvmStatic external fun nativeEncoderReset()

    /** 이벤트 JSON ({"ev":…}). null = 성공 */
    @JvmStatic external fun nativeEvent(json: String): String?

    @JvmStatic external fun nativeScreenshot(req: Long, data: ByteArray?, jpeg: Boolean, w: Int, h: Int, nativeW: Int, nativeH: Int, error: String?)

    @JvmStatic external fun nativeStatus(): String

    @JvmStatic external fun nativeLogs(maxLines: Int): String

    @JvmStatic external fun nativeVersion(): String

    // ── 편의 함수 (라이브러리가 없으면 조용히 아무것도 안 함) ──

    fun event(o: JSONObject) {
        if (!available) return
        nativeEvent(o.toString())?.let { Log.w(TAG, "이벤트 거절: $it") }
    }

    fun log(level: String, msg: String) {
        event(JSONObject().put("ev", "log").put("level", level).put("msg", msg))
    }

    fun status(): JSONObject = if (available) {
        try {
            JSONObject(nativeStatus())
        } catch (e: Exception) {
            JSONObject()
        }
    } else {
        JSONObject()
    }

    fun isEnabled(): Boolean = available && nativeIsEnabled()

    fun logs(maxLines: Int): String = if (available) nativeLogs(maxLines) else (loadError ?: "")
}

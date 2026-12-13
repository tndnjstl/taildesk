package com.tndnjstl.taildesk.agent

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log

/**
 * 폰 클립보드 ↔ 원격.
 *
 * 안드로이드 10+ 는 앞에 보이는 앱(또는 기본 키보드)만 클립보드를 읽을 수 있다. 그래서:
 * - 원격 → 폰: 그냥 쓴다 (쓰기는 백그라운드에서도 됨)
 * - 폰 → 원격: ① 원격 Ctrl+C/X 는 선택한 글자를 직접 알고 있다 ② 폰의 '복사' 메뉴를 누르면(접근성 이벤트)
 *   투명한 [ClipboardReaderActivity] 를 아주 잠깐 띄워 읽는다 ③ 요청(AI API·접속 직후)에는 읽을 수 있으면 읽고,
 *   아니면 마지막으로 알던 값.
 */
object ClipboardSync {
    private const val TAG = "TailDeskClip"

    /** 마지막으로 알던 폰 클립보드 */
    @Volatile
    var known: String? = null

    /** 폰 클립보드가 바뀜 → 원격에 알림 (AgentService 가 넣음) */
    @Volatile
    var sink: ((String) -> Unit)? = null

    private val main = Handler(Looper.getMainLooper())

    fun changed(text: String) {
        if (text == known) return
        known = text
        sink?.invoke(text)
    }

    /** 지금 읽을 수 있으면 읽기 (앞에 있는 앱일 때) */
    fun tryRead(ctx: Context): String? = try {
        val cm = ctx.getSystemService(ClipboardManager::class.java)
        val clip = cm.primaryClip
        if (clip == null || clip.itemCount == 0) null else clip.getItemAt(0).coerceToText(ctx)?.toString()
    } catch (e: Exception) {
        null
    }

    fun write(ctx: Context, text: String) {
        try {
            ctx.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("TailDesk", text))
            known = text
        } catch (e: Exception) {
            Log.w(TAG, "클립보드 쓰기 실패: $e")
        }
    }

    /** 요청에 대한 답: 읽을 수 있으면 지금 값, 아니면 마지막으로 알던 값 */
    fun current(ctx: Context): String? = tryRead(ctx)?.also { known = it } ?: known

    /** 잠시 뒤 투명 화면을 띄워 읽기 (접근성 서비스가 켜져 있으면 백그라운드에서도 띄울 수 있음) */
    fun readSoon(ctx: Context) {
        if (!NativeAgent.isEnabled()) return
        main.postDelayed({
            try {
                ctx.startActivity(
                    Intent(ctx, ClipboardReaderActivity::class.java).addFlags(
                        Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_NO_ANIMATION or
                            Intent.FLAG_ACTIVITY_EXCLUDE_FROM_RECENTS or Intent.FLAG_ACTIVITY_NO_HISTORY,
                    ),
                )
            } catch (e: Exception) {
                Log.w(TAG, "클립보드 읽기 화면을 띄울 수 없음: $e")
            }
        }, 250)
    }
}

/** 클립보드를 읽으려고 잠깐(수십 ms) 앞에 나오는 투명 화면 */
class ClipboardReaderActivity : Activity() {
    private val main = Handler(Looper.getMainLooper())

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        main.postDelayed({ finishQuietly() }, 1500)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus) return
        ClipboardSync.tryRead(this)?.let { ClipboardSync.changed(it) }
        finishQuietly()
    }

    private fun finishQuietly() {
        if (isFinishing) return
        finish()
        @Suppress("DEPRECATION")
        overridePendingTransition(0, 0)
    }
}

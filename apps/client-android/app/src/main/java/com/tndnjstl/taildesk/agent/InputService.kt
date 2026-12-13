package com.tndnjstl.taildesk.agent

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Path
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import android.util.Log
import android.view.Display
import android.view.View
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import org.json.JSONObject
import java.text.BreakIterator
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min

/**
 * 원격 조작 (접근성 서비스 "TailDesk 원격 조작").
 *
 * - 터치: 원격 왼쪽 버튼 누름/이동/뗌 → 한 손가락. 짧게 눌렀다 떼면 탭 하나로 보내고(가장 확실),
 *   누른 채 움직이거나 [LIVE_AFTER_MS] 넘게 누르고 있으면 `willContinue` 획으로 실시간 끌기·길게 누르기.
 *   이어 그리기가 기기에서 거절되면(취소) 그 뒤로는 뗄 때 전체 경로를 한 번에 보내는 방식으로 바꾼다.
 * - 휠: 그 자리에서 짧게 쓸고 끝에서 잠깐 멈춤 (관성 스크롤 없이 칸만큼)
 * - 뒤로·홈·최근 앱·알림·빠른 설정·전원 메뉴·잠금·스크린샷: performGlobalAction
 * - 글자·편집 키: 포커스된 입력칸에 ACTION_SET_TEXT (커서 자리에 넣기), 비밀번호 칸은 붙여넣기
 * - 스크린샷(안드로이드 11+): takeScreenshot — 화면 공유 동의 없이도 (초당 약 3장 제한)
 */
class InputService : AccessibilityService() {

    companion object {
        private const val TAG = "TailDeskInput"
        /** 이만큼 누르고 있으면 실시간 획 시작 (길게 누르기) */
        private const val LIVE_AFTER_MS = 120L
        private const val SHOT_GAP_MS = 350L
        /** 우리가 바꾼 입력칸 값을 노드보다 믿는 시간 (WebView 접근성 갱신 지연보다 넉넉히) */
        private const val MEMO_MS = 1500L

        @Volatile
        var instance: InputService? = null
            private set

        /** 켜짐·꺼짐 알림 (AgentService 가 상태를 다시 알림) */
        @Volatile
        var onChange: (() -> Unit)? = null

        /** 설정에서 켜져 있는지 (서비스가 아직 안 붙었어도) */
        fun isEnabledInSettings(ctx: Context): Boolean {
            val s = Settings.Secure.getString(ctx.contentResolver, Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES) ?: return false
            val me = ComponentName(ctx, InputService::class.java)
            return s.split(':').any { ComponentName.unflattenFromString(it) == me }
        }
    }

    private val main = Handler(Looper.getMainLooper())
    private val toucher = Toucher()
    private var screen = DeviceInfo.Screen(1080, 1920, 420, 0)

    override fun onServiceConnected() {
        super.onServiceConnected()
        instance = this
        screen = DeviceInfo.screen(this)
        Log.i(TAG, "접근성 서비스 연결됨")
        NativeAgent.log("info", "원격 조작(접근성 서비스) 켜짐")
        onChange?.invoke()
    }

    override fun onUnbind(intent: Intent?): Boolean {
        gone()
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        gone()
        super.onDestroy()
    }

    private fun gone() {
        if (instance === this) {
            instance = null
            Log.i(TAG, "접근성 서비스 끊김")
            NativeAgent.log("warn", "원격 조작(접근성 서비스) 꺼짐")
            onChange?.invoke()
        }
    }

    override fun onInterrupt() {}

    override fun onAccessibilityEvent(e: AccessibilityEvent?) {
        if (e == null) return
        // 폰에서(또는 원격 터치로) 글자 선택 메뉴의 '복사'·'잘라내기'를 누름 → 클립보드를 읽어 원격에 알림
        if (e.eventType == AccessibilityEvent.TYPE_VIEW_CLICKED) {
            val label = (e.text.joinToString(" ") + " " + (e.contentDescription ?: "")).trim()
            if (label in setOf("복사", "잘라내기", "Copy", "Cut", "복사하기") && e.packageName != packageName) {
                ClipboardSync.readSoon(this)
            }
        }
    }

    /** 할 일 하나 (어느 스레드에서든 → 메인 스레드) */
    fun handle(op: JSONObject) {
        main.post {
            try {
                run(op)
            } catch (e: Exception) {
                Log.w(TAG, "입력 처리 실패: $op", e)
            }
        }
    }

    private fun px(nx: Double, ny: Double): Pair<Float, Float> {
        val x = (nx.coerceIn(0.0, 1.0) * (screen.width - 1)).toFloat()
        val y = (ny.coerceIn(0.0, 1.0) * (screen.height - 1)).toFloat()
        return x to y
    }

    private fun run(op: JSONObject) {
        val kind = op.optString("op")
        // 글자·편집 키가 아닌 동작(터치·전역 동작) 뒤에는 앱이 칸을 바꿨을 수 있으니 기억한 값을 버린다
        if (kind != "text" && kind != "key") memo = null
        when (kind) {
            "touch" -> {
                val a = op.optString("a")
                if (a == "down") screen = DeviceInfo.screen(this)
                val (x, y) = px(op.optDouble("x", 0.5), op.optDouble("y", 0.5))
                when (a) {
                    "down" -> toucher.down(x, y)
                    "move" -> toucher.move(x, y)
                    "up" -> toucher.up(x, y)
                    "cancel" -> toucher.cancel()
                }
            }
            "scroll" -> {
                screen = DeviceInfo.screen(this)
                val (x, y) = px(op.optDouble("x", 0.5), op.optDouble("y", 0.5))
                toucher.scroll(x, y, op.optDouble("dx", 0.0), op.optDouble("dy", 0.0))
            }
            "global" -> global(op.optString("a"))
            "text" -> insert(op.optString("s"))
            "key" -> key(op.optString("k"), op.optBoolean("shift"))
        }
    }

    // ── 전역 동작 ───────────────────────────────────────────

    private fun global(a: String) {
        val action = when (a) {
            "back" -> GLOBAL_ACTION_BACK
            "home" -> GLOBAL_ACTION_HOME
            "recents" -> GLOBAL_ACTION_RECENTS
            "notifications" -> GLOBAL_ACTION_NOTIFICATIONS
            "quickSettings" -> GLOBAL_ACTION_QUICK_SETTINGS
            "powerDialog" -> GLOBAL_ACTION_POWER_DIALOG
            "lockScreen" -> if (Build.VERSION.SDK_INT >= 28) GLOBAL_ACTION_LOCK_SCREEN else return
            "screenshot" -> if (Build.VERSION.SDK_INT >= 28) GLOBAL_ACTION_TAKE_SCREENSHOT else return
            else -> return
        }
        if (!performGlobalAction(action)) Log.w(TAG, "전역 동작 실패: $a")
    }

    // ── 터치 ────────────────────────────────────────────────

    private inner class Toucher {
        private val slop get() = 10f * resources.displayMetrics.density
        private var state = 0 // 0 없음, 1 대기(아직 안 보냄), 2 실시간, 3 뗄 때 한 번에
        private var downX = 0f
        private var downY = 0f
        private var downT = 0L
        private var lastX = 0f
        private var lastY = 0f
        private var lastT = 0L
        private val pts = ArrayList<FloatArray>()
        private var stroke: GestureDescription.StrokeDescription? = null
        private var gen = 0
        /** 이어 그리기가 거절된 횟수 (3번이면 이후 '한 번에' 방식만) */
        private var liveFailures = 0
        private val liveOk get() = liveFailures < 3

        private val goLive = Runnable { if (state == 1) startLive() }

        private fun now() = SystemClock.uptimeMillis()

        private fun add(x: Float, y: Float) {
            val l = pts.lastOrNull()
            if (l == null || l[0] != x || l[1] != y) {
                if (pts.size > 2000) pts.removeAt(1)
                pts.add(floatArrayOf(x, y))
            }
        }

        fun down(x: Float, y: Float) {
            if (state != 0) cancel()
            gen++
            state = 1
            downX = x
            downY = y
            downT = now()
            lastX = x
            lastY = y
            lastT = downT
            pts.clear()
            pts.add(floatArrayOf(x, y))
            main.postDelayed(goLive, LIVE_AFTER_MS)
        }

        fun move(x: Float, y: Float) {
            when (state) {
                1 -> {
                    add(x, y)
                    if (hypot(x - downX, y - downY) > slop) {
                        main.removeCallbacks(goLive)
                        startLive()
                    }
                }
                2 -> {
                    add(x, y)
                    continueTo(x, y, false)
                }
                3 -> add(x, y)
            }
        }

        fun up(x: Float, y: Float) {
            main.removeCallbacks(goLive)
            when (state) {
                1 -> {
                    // 짧은 탭: 획 하나 (움직임이 작으면 누른 자리)
                    val d = (now() - downT).coerceIn(30, 300)
                    dispatchOne(Path().apply { moveTo(downX, downY) }, d)
                }
                2 -> continueTo(x, y, true)
                3 -> {
                    add(x, y)
                    dispatchOne(pathOf(pts), (now() - downT).coerceIn(50, 10_000))
                }
            }
            state = 0
            stroke = null
        }

        fun cancel() {
            main.removeCallbacks(goLive)
            if (state == 2) continueTo(lastX, lastY, true)
            state = 0
            stroke = null
        }

        private fun pathOf(list: List<FloatArray>) = Path().apply {
            moveTo(list[0][0], list[0][1])
            for (i in 1 until list.size) lineTo(list[i][0], list[i][1])
        }

        private fun startLive() {
            if (!liveOk) {
                state = 3
                return
            }
            val st = try {
                GestureDescription.StrokeDescription(pathOf(pts), 0, (now() - downT).coerceIn(1, 500), true)
            } catch (e: Exception) {
                Log.w(TAG, "획 만들기 실패: $e")
                state = 3
                return
            }
            state = 2
            stroke = st
            val l = pts.last()
            lastX = l[0]
            lastY = l[1]
            lastT = now()
            dispatchLive(st)
        }

        private fun continueTo(x: Float, y: Float, end: Boolean) {
            val prev = stroke ?: return
            val p = Path().apply {
                moveTo(lastX, lastY)
                lineTo(x, y)
            }
            val st = try {
                prev.continueStroke(p, 0, (now() - lastT).coerceIn(8, 100), !end)
            } catch (e: Exception) {
                Log.w(TAG, "이어 그리기 실패: $e")
                fallBack()
                return
            }
            stroke = if (end) null else st
            lastX = x
            lastY = y
            lastT = now()
            dispatchLive(st)
        }

        private fun fallBack() {
            liveFailures++
            NativeAgent.log("warn", "실시간 끌기가 거절됨 ($liveFailures) → 뗄 때 한 번에 보내기")
            if (state == 2) state = 3
            stroke = null
        }

        private fun dispatchLive(st: GestureDescription.StrokeDescription) {
            val myGen = gen
            val ok = dispatchGesture(GestureDescription.Builder().addStroke(st).build(), object : GestureResultCallback() {
                override fun onCancelled(g: GestureDescription?) {
                    if (myGen == gen && state == 2) fallBack()
                }
            }, main)
            if (!ok && myGen == gen) fallBack()
        }

        private fun dispatchOne(p: Path, durMs: Long) {
            try {
                val d = durMs.coerceAtMost(GestureDescription.getMaxGestureDuration())
                dispatchGesture(GestureDescription.Builder().addStroke(GestureDescription.StrokeDescription(p, 0, max(1, d))).build(), null, null)
            } catch (e: Exception) {
                Log.w(TAG, "제스처 보내기 실패: $e")
            }
        }

        // ── 휠 → 짧은 쓸기 (모아서) ──
        private var sx = 0f
        private var sy = 0f
        private var sdx = 0.0
        private var sdy = 0.0
        private val flush = Runnable { flushScroll() }

        fun scroll(x: Float, y: Float, dx: Double, dy: Double) {
            if (state != 0) return
            sx = x
            sy = y
            sdx += dx
            sdy += dy
            main.removeCallbacks(flush)
            main.postDelayed(flush, 40)
        }

        private fun flushScroll() {
            val w = screen.width.toFloat()
            val h = screen.height.toFloat()
            // 한 칸 = 화면 높이의 8% (가로는 너비의 15%). 손가락은 스크롤 반대 방향으로
            var mx = (-sdx * w * 0.15).toFloat().coerceIn(-w * 0.45f, w * 0.45f)
            var my = (-sdy * h * 0.08).toFloat().coerceIn(-h * 0.45f, h * 0.45f)
            sdx = 0.0
            sdy = 0.0
            if (abs(mx) < 2f && abs(my) < 2f) return
            if (abs(mx) < 2f) mx = 0f
            if (abs(my) < 2f) my = 0f
            val m = 8f * resources.displayMetrics.density
            val x0 = sx.coerceIn(m + max(0f, -mx), w - m - max(0f, mx))
            val y0 = sy.coerceIn(m + max(0f, -my), h - m - max(0f, my))
            val path = Path().apply {
                moveTo(x0, y0)
                lineTo(x0 + mx, y0 + my)
            }
            if (!liveOk) {
                dispatchOne(path, 250)
                return
            }
            try {
                // 쓸고 나서 끝에서 잠깐 멈춤 → 관성(플링) 없이 그만큼만
                val s1 = GestureDescription.StrokeDescription(path, 0, 160, true)
                val hold = Path().apply {
                    moveTo(x0 + mx, y0 + my)
                    lineTo(x0 + mx, y0 + my)
                }
                val s2 = s1.continueStroke(hold, 0, 70, false)
                dispatchGesture(GestureDescription.Builder().addStroke(s1).build(), null, null)
                dispatchGesture(GestureDescription.Builder().addStroke(s2).build(), null, null)
            } catch (e: Exception) {
                dispatchOne(path, 250)
            }
        }
    }

    // ── 글자·편집 ───────────────────────────────────────────

    private class Ed(val node: AccessibilityNodeInfo, val text: String, val a: Int, val b: Int)

    private fun focusedNode(): AccessibilityNodeInfo? =
        findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)

    /**
     * 방금 이 서비스가 바꾼 입력칸 상태. WebView 같은 곳은 접근성 노드의 글자·선택이 수십~수백 ms 늦게 갱신돼서,
     * 잇단 입력(빠른 타자 뒤 지우기, Ctrl+A → 지우기)이 옛 값을 읽고 앞 입력을 덮어쓴다 (실기기 WebView 에서 확인).
     * 노드가 아직 우리가 거쳐 온 값(seen) 중 하나를 보이면 잠깐(MEMO_MS) 이 값을 믿는다. 다른 칸이거나 폰에서 직접 고친 값이면 노드를 믿는다.
     */
    private class Memo(val node: AccessibilityNodeInfo, val text: String, val a: Int, val b: Int, val at: Long, val seen: Set<String>)
    private var memo: Memo? = null

    private fun ed(): Ed? {
        val n = focusedNode()?.takeIf { it.isEditable } ?: return null
        n.refresh()
        val hint = Build.VERSION.SDK_INT >= 26 && n.isShowingHintText
        val t = if (hint) "" else n.text?.toString().orEmpty()
        memo?.let { m ->
            if (SystemClock.uptimeMillis() - m.at < MEMO_MS && m.node == n && t in m.seen) return Ed(n, m.text, m.a, m.b)
        }
        var a = n.textSelectionStart
        var b = n.textSelectionEnd
        if (a < 0 || b < 0 || a > t.length || b > t.length) {
            a = t.length
            b = t.length
        }
        return Ed(n, t, min(a, b), max(a, b))
    }

    /** e 를 읽은 뒤 우리가 text·선택 [a,b] 로 바꿨음을 기억 */
    private fun remember(e: Ed, text: String, a: Int, b: Int) {
        val m = memo
        val now = SystemClock.uptimeMillis()
        val chain = m != null && now - m.at < MEMO_MS && m.node == e.node
        val seen = (if (chain) m!!.seen else emptySet()) + e.text + text
        memo = Memo(e.node, text, a, b, now, if (seen.size > 64) setOf(e.text, text) else seen)
    }

    private fun setText(e: Ed, text: String, cursor: Int): Boolean {
        val ok = e.node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, Bundle().apply {
            putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text)
        })
        if (ok) {
            select(e.node, cursor, cursor)
            remember(e, text, cursor, cursor)
        }
        return ok
    }

    private fun selectIn(e: Ed, a: Int, b: Int) {
        if (select(e.node, a, b)) remember(e, e.text, min(a, b), max(a, b))
    }

    private fun select(n: AccessibilityNodeInfo, a: Int, b: Int): Boolean =
        n.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, Bundle().apply {
            putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, a)
            putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, b)
        })

    private fun pasteText(n: AccessibilityNodeInfo, s: String) {
        val cm = getSystemService(ClipboardManager::class.java)
        cm.setPrimaryClip(ClipData.newPlainText("TailDesk", s))
        ClipboardSync.known = s
        n.performAction(AccessibilityNodeInfo.ACTION_PASTE)
    }

    private fun insert(s: String) {
        if (s.isEmpty()) return
        val e = ed()
        if (e == null) {
            Log.i(TAG, "입력칸이 선택되어 있지 않아 글자를 버림")
            return
        }
        if (e.node.isPassword) {
            pasteText(e.node, s)
            return
        }
        val nt = e.text.substring(0, e.a) + s + e.text.substring(e.b)
        if (!setText(e, nt, e.a + s.length)) pasteText(e.node, s)
    }

    private fun prevBoundary(t: String, i: Int): Int {
        if (i <= 0) return 0
        val it = BreakIterator.getCharacterInstance().apply { setText(t) }
        val p = it.preceding(i)
        return if (p == BreakIterator.DONE) 0 else p
    }

    private fun nextBoundary(t: String, i: Int): Int {
        if (i >= t.length) return t.length
        val it = BreakIterator.getCharacterInstance().apply { setText(t) }
        val n = it.following(i)
        return if (n == BreakIterator.DONE) t.length else n
    }

    private fun largestScrollable(): AccessibilityNodeInfo? {
        val root = rootInActiveWindow ?: return null
        var best: AccessibilityNodeInfo? = null
        var bestArea = 0
        val q = ArrayDeque<AccessibilityNodeInfo>()
        q.add(root)
        var seen = 0
        val r = android.graphics.Rect()
        while (q.isNotEmpty() && seen < 400) {
            val n = q.removeFirst()
            seen++
            if (n.isScrollable && n.isVisibleToUser) {
                n.getBoundsInScreen(r)
                val area = r.width() * r.height()
                if (area > bestArea) {
                    bestArea = area
                    best = n
                }
            }
            for (i in 0 until n.childCount) n.getChild(i)?.let { q.add(it) }
        }
        return best
    }

    private fun key(k: String, shift: Boolean) {
        val e = ed()
        when (k) {
            "enter" -> {
                memo = null // 실행(보내기·검색) 뒤 앱이 칸을 비우거나 바꿀 수 있다
                if (e == null) {
                    focusedNode()?.performAction(AccessibilityNodeInfo.ACTION_CLICK)
                    return
                }
                val imeEnter = Build.VERSION.SDK_INT >= 30 &&
                    e.node.actionList.any { it.id == android.R.id.accessibilityActionImeEnter }
                when {
                    // 여러 줄 칸: Enter = 줄바꿈, Shift+Enter = 키보드의 실행(보내기) 동작
                    e.node.isMultiLine && !(shift && imeEnter) -> insert("\n")
                    // 한 줄 칸: 키보드의 실행 동작 (검색·이동·보내기)
                    imeEnter -> e.node.performAction(android.R.id.accessibilityActionImeEnter)
                }
            }
            "backspace" -> {
                e ?: return
                if (e.a != e.b) setText(e, e.text.removeRange(e.a, e.b), e.a)
                else if (e.a > 0) {
                    val p = prevBoundary(e.text, e.a)
                    setText(e, e.text.removeRange(p, e.a), p)
                }
            }
            "delete" -> {
                e ?: return
                if (e.a != e.b) setText(e, e.text.removeRange(e.a, e.b), e.a)
                else if (e.b < e.text.length) setText(e, e.text.removeRange(e.b, nextBoundary(e.text, e.b)), e.a)
            }
            "left" -> {
                e ?: return
                if (shift) selectIn(e, prevBoundary(e.text, e.a), e.b)
                else {
                    val p = if (e.a != e.b) e.a else prevBoundary(e.text, e.a)
                    selectIn(e, p, p)
                }
            }
            "right" -> {
                e ?: return
                if (shift) selectIn(e, e.a, nextBoundary(e.text, e.b))
                else {
                    val p = if (e.a != e.b) e.b else nextBoundary(e.text, e.b)
                    selectIn(e, p, p)
                }
            }
            "up", "down" -> {
                if (e != null && e.node.isMultiLine) {
                    e.node.performAction(
                        if (k == "up") AccessibilityNodeInfo.ACTION_PREVIOUS_AT_MOVEMENT_GRANULARITY else AccessibilityNodeInfo.ACTION_NEXT_AT_MOVEMENT_GRANULARITY,
                        Bundle().apply {
                            putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_MOVEMENT_GRANULARITY_INT, AccessibilityNodeInfo.MOVEMENT_GRANULARITY_LINE)
                            putBoolean(AccessibilityNodeInfo.ACTION_ARGUMENT_EXTEND_SELECTION_BOOLEAN, shift)
                        },
                    )
                } else {
                    toucher.scroll(screen.width / 2f, screen.height / 2f, 0.0, if (k == "up") -1.0 else 1.0)
                }
            }
            "end" -> {
                e ?: return
                selectIn(e, if (shift) e.a else e.text.length, e.text.length)
            }
            "pageUp", "pageDown" -> {
                val n = largestScrollable()
                val ok = n?.performAction(
                    if (k == "pageUp") AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD else AccessibilityNodeInfo.ACTION_SCROLL_FORWARD,
                ) ?: false
                if (!ok) toucher.scroll(screen.width / 2f, screen.height / 2f, 0.0, if (k == "pageUp") -5.0 else 5.0)
            }
            "tab" -> {
                val n = focusedNode() ?: return
                n.focusSearch(if (shift) View.FOCUS_BACKWARD else View.FOCUS_FORWARD)?.performAction(AccessibilityNodeInfo.ACTION_FOCUS)
            }
            "selectAll" -> e?.let { selectIn(it, 0, it.text.length) }
            "copy", "cut" -> {
                val n = e?.node ?: focusedNode() ?: return
                val copied = if (e != null && !e.node.isPassword && e.a != e.b) e.text.substring(e.a, e.b) else null
                n.performAction(if (k == "copy") AccessibilityNodeInfo.ACTION_COPY else AccessibilityNodeInfo.ACTION_CUT)
                if (copied != null) ClipboardSync.changed(copied) else ClipboardSync.readSoon(this)
            }
            "paste" -> (e?.node ?: focusedNode())?.performAction(AccessibilityNodeInfo.ACTION_PASTE)
        }
    }

    // ── 스크린샷 (안드로이드 11+) ────────────────────────────

    private var lastShotAt = 0L
    private var shotScheduled = false
    private val shotWaiters = ArrayList<(Bitmap?) -> Unit>()

    /**
     * 화면 한 장. [cb] 는 **메인 스레드**에서 불리고, 받은 비트맵(HARDWARE)은 콜백 안에서만 유효하다
     * (그리거나 복사할 것). 여러 요청이 겹치면 한 장을 같이 쓴다. 실패하면 null.
     */
    fun takeShot(cb: (Bitmap?) -> Unit) {
        if (Build.VERSION.SDK_INT < 30) {
            main.post { cb(null) }
            return
        }
        main.post {
            shotWaiters.add(cb)
            if (!shotScheduled) {
                shotScheduled = true
                main.postDelayed({ doShot(0) }, max(0L, lastShotAt + SHOT_GAP_MS - SystemClock.uptimeMillis()))
            }
        }
    }

    private fun deliver(bmp: Bitmap?) {
        val ws = shotWaiters.toList()
        shotWaiters.clear()
        shotScheduled = false
        for (cb in ws) {
            try {
                cb(bmp)
            } catch (e: Exception) {
                Log.w(TAG, "스크린샷 콜백 실패", e)
            }
        }
    }

    private fun doShot(attempt: Int) {
        if (Build.VERSION.SDK_INT < 30) return deliver(null)
        lastShotAt = SystemClock.uptimeMillis()
        try {
            takeScreenshot(Display.DEFAULT_DISPLAY, mainExecutor, object : TakeScreenshotCallback {
                override fun onSuccess(r: ScreenshotResult) {
                    val hb = r.hardwareBuffer
                    val bmp = try {
                        Bitmap.wrapHardwareBuffer(hb, r.colorSpace)
                    } catch (e: Exception) {
                        null
                    }
                    deliver(bmp)
                    bmp?.recycle()
                    hb.close()
                }

                override fun onFailure(code: Int) {
                    if (code == ERROR_TAKE_SCREENSHOT_INTERVAL_TIME_SHORT && attempt < 3) {
                        main.postDelayed({ doShot(attempt + 1) }, SHOT_GAP_MS)
                    } else {
                        Log.w(TAG, "스크린샷 실패 코드 $code")
                        deliver(null)
                    }
                }
            })
        } catch (e: Exception) {
            Log.w(TAG, "스크린샷 요청 실패", e)
            deliver(null)
        }
    }
}

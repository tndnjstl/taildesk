package com.tndnjstl.taildesk.agent

import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.provider.Settings
import android.text.format.DateUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import org.json.JSONObject

/**
 * "이 폰 원격 허용" 설정 화면 (네이티브).
 * 켜기/끄기, 상태·접속자(끊기), 필요한 권한 안내(화면 공유·접근성·알림·배터리), 부팅 후 자동 시작, 최근 로그.
 */
class AgentActivity : Activity() {

    companion object {
        private const val REQ_NOTIFY = 4001
        private val BG = Color.parseColor("#0B0D12")
        private val CARD = Color.parseColor("#151922")
        private val FG = Color.parseColor("#E6E8EE")
        private val SUB = Color.parseColor("#9AA3B2")
        private val OK = Color.parseColor("#3FB950")
        private val WARN = Color.parseColor("#F2A33A")
        private val BAD = Color.parseColor("#F85149")
        private val ACCENT = Color.parseColor("#4C8DFF")
    }

    private val main = Handler(Looper.getMainLooper())
    private lateinit var enableSwitch: Switch
    private lateinit var statusText: TextView
    private lateinit var addrText: TextView
    private lateinit var sessionsBox: LinearLayout
    private lateinit var permBox: LinearLayout
    private lateinit var autostartSwitch: Switch
    private lateinit var askSwitch: Switch
    private lateinit var detailText: TextView
    private lateinit var logText: TextView
    private var showLogs = false
    private var updating = false

    private fun dp(v: Int) = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, v.toFloat(), resources.displayMetrics).toInt()

    private fun text(s: String, size: Float = 15f, color: Int = FG, bold: Boolean = false) = TextView(this).apply {
        text = s
        setTextColor(color)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, size)
        if (bold) typeface = Typeface.DEFAULT_BOLD
        setLineSpacing(0f, 1.15f)
    }

    private fun card(): LinearLayout = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(dp(16), dp(14), dp(16), dp(14))
        background = GradientDrawable().apply {
            setColor(CARD)
            cornerRadius = dp(14).toFloat()
        }
        layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            topMargin = dp(12)
        }
    }

    private fun button(label: String, primary: Boolean = false, onClick: () -> Unit) = Button(this).apply {
        text = label
        isAllCaps = false
        setTextColor(if (primary) Color.WHITE else FG)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
        background = GradientDrawable().apply {
            setColor(if (primary) ACCENT else Color.parseColor("#232836"))
            cornerRadius = dp(10).toFloat()
        }
        minHeight = dp(38)
        minimumHeight = dp(38)
        setPadding(dp(14), 0, dp(14), 0)
        setOnClickListener { onClick() }
    }

    private fun section(title: String) = text(title, 13f, SUB, true).apply { setPadding(0, 0, 0, dp(6)) }

    /** 켜기/끄기 색을 직접 칠한다 — 삼성 One UI 의 기본 스위치는 이 어두운 배경에서 켜짐 상태가 거의 안 보였다 (실기기 확인) */
    private fun Switch.tinted(): Switch = apply {
        val st = arrayOf(intArrayOf(android.R.attr.state_checked), intArrayOf())
        thumbTintList = ColorStateList(st, intArrayOf(Color.WHITE, Color.parseColor("#C9CED8")))
        trackTintList = ColorStateList(st, intArrayOf(ACCENT, Color.parseColor("#3A4150")))
    }

    /**
     * 개발용(디버그 빌드만) 서버 주소 바꾸기. 서버는 테일넷·루프백 주소만 받으므로 에뮬레이터에선 adb reverse 를 쓴다:
     * adb reverse tcp:47866 tcp:47865; adb shell am start -n …/.agent.AgentActivity --es server http://127.0.0.1:47866
     * ("" = 끔, "default" = 기본 서버). 바꾼 뒤 에이전트를 껐다 켜야 적용된다.
     */
    private fun takeServerOverride(i: Intent?) {
        if (!com.tndnjstl.taildesk.BuildConfig.DEBUG) return
        i?.getStringExtra("server")?.let { AgentPrefs.setServerOverride(this, if (it == "default") null else it) }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        takeServerOverride(intent)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        takeServerOverride(intent)
        WindowCompat.setDecorFitsSystemWindows(window, false)
        val scroll = ScrollView(this).apply { setBackgroundColor(BG) }
        val col = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(18), dp(18), dp(18), dp(28))
        }
        scroll.addView(col)
        setContentView(scroll)
        ViewCompat.setOnApplyWindowInsetsListener(scroll) { v, insets ->
            val b = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            v.setPadding(b.left, b.top, b.right, b.bottom)
            WindowInsetsCompat.CONSUMED
        }

        col.addView(text("이 폰 원격 허용", 24f, FG, true))
        col.addView(
            text(
                "내 테일넷의 다른 기기(맥·윈도우의 TailDesk, AI CLI)에서 이 폰 화면을 보고 조작합니다. " +
                    "비밀번호 없이 테일넷 주소에서만 접속을 받고, 누군가 보고 있으면 알림에 표시되며 바로 끊을 수 있습니다.",
                14f, SUB,
            ).apply { setPadding(0, dp(6), 0, dp(4)) },
        )

        // 켜기/끄기 + 상태
        val main1 = card()
        enableSwitch = Switch(this).tinted().apply {
            text = "원격 허용"
            setTextColor(FG)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
            typeface = Typeface.DEFAULT_BOLD
            setOnCheckedChangeListener { _, on -> if (!updating) toggle(on) }
        }
        main1.addView(enableSwitch)
        statusText = text("", 14f, SUB).apply { setPadding(0, dp(8), 0, 0) }
        addrText = text("", 13f, SUB).apply { setTextIsSelectable(true) }
        main1.addView(statusText)
        main1.addView(addrText)
        col.addView(main1)

        // 접속자
        val sc = card()
        sc.addView(section("접속 중"))
        sessionsBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        sc.addView(sessionsBox)
        col.addView(sc)

        // 권한
        val pc = card()
        pc.addView(section("필요한 권한"))
        permBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        pc.addView(permBox)
        col.addView(pc)

        // 옵션
        val oc = card()
        oc.addView(section("옵션"))
        autostartSwitch = Switch(this).tinted().apply {
            text = "부팅 후 자동 시작"
            setTextColor(FG)
            setOnCheckedChangeListener { _, on -> if (!updating) AgentPrefs.setAutostart(this@AgentActivity, on) }
        }
        oc.addView(autostartSwitch)
        oc.addView(
            text(
                "재부팅하면 안드로이드가 화면 공유 동의를 지웁니다. 부팅 뒤 에이전트는 켜지지만, 빠른 화면은 폰에서 [화면 공유 허용]을 " +
                    "한 번 눌러야 합니다. 그동안 접근성 서비스가 켜져 있으면 원격에서 저속 화면(초당 약 2장)으로 보고 조작할 수 있습니다.",
                12f, SUB,
            ).apply { setPadding(0, dp(2), 0, dp(10)) },
        )
        askSwitch = Switch(this).tinted().apply {
            text = "접속하면 화면 공유 허용 창 자동으로 띄우기"
            setTextColor(FG)
            setOnCheckedChangeListener { _, on -> if (!updating) AgentPrefs.setAskProjectionOnConnect(this@AgentActivity, on) }
        }
        oc.addView(askSwitch)
        oc.addView(text("화면 공유가 꺼져 있을 때 원격 시청자가 붙으면 폰에 허용 창을 띄웁니다 (원격에서 저속 화면으로 보고 누를 수 있음).", 12f, SUB))
        col.addView(oc)

        // 자세히 + 로그
        val dc = card()
        dc.addView(section("자세히"))
        detailText = text("", 12f, SUB).apply { typeface = Typeface.MONOSPACE }
        dc.addView(detailText)
        val logBtn = button("최근 로그 보기") {
            showLogs = !showLogs
            refresh()
        }
        dc.addView(logBtn, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(10) })
        logText = text("", 11f, SUB).apply {
            typeface = Typeface.MONOSPACE
            setTextIsSelectable(true)
            visibility = View.GONE
        }
        dc.addView(logText)
        col.addView(dc)
    }

    override fun onResume() {
        super.onResume()
        refresh()
        main.postDelayed(ticker, 1000)
    }

    override fun onPause() {
        main.removeCallbacks(ticker)
        super.onPause()
    }

    private val ticker = object : Runnable {
        override fun run() {
            refresh()
            main.postDelayed(this, 1000)
        }
    }

    private fun toggle(on: Boolean) {
        if (on) {
            AgentService.start(this)
            if (!AgentService.hasProjection) startActivity(Intent(this, ProjectionRequestActivity::class.java))
            askNotificationPermission()
        } else {
            AgentService.stop(this)
        }
        main.postDelayed({ refresh() }, 300)
    }

    private fun askNotificationPermission() {
        if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(android.Manifest.permission.POST_NOTIFICATIONS), REQ_NOTIFY)
        }
    }

    private fun open(i: Intent) {
        try {
            startActivity(i)
        } catch (_: Exception) {
            startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:$packageName")))
        }
    }

    private fun permRow(title: String, ok: Boolean, okText: String, needText: String, desc: String, actions: List<Pair<String, () -> Unit>>) {
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, dp(8), 0, dp(10))
        }
        val head = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        head.addView(text(title, 15f, FG, true), LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        head.addView(text(if (ok) okText else needText, 13f, if (ok) OK else WARN, true))
        row.addView(head)
        row.addView(text(desc, 12f, SUB).apply { setPadding(0, dp(2), 0, 0) })
        if (actions.isNotEmpty()) {
            val btns = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                setPadding(0, dp(6), 0, 0)
            }
            actions.forEachIndexed { i, (label, fn) ->
                btns.addView(
                    button(label, primary = i == 0 && !ok, onClick = fn),
                    LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { marginEnd = dp(8) },
                )
            }
            row.addView(btns)
        }
        permBox.addView(row)
    }

    private var lastPermKey = ""
    private var lastSessKey = ""

    private fun refresh() {
        val st = NativeAgent.status()
        val enabledPref = AgentPrefs.enabled(this)
        updating = true
        enableSwitch.isChecked = enabledPref
        autostartSwitch.isChecked = AgentPrefs.autostart(this)
        askSwitch.isChecked = AgentPrefs.askProjectionOnConnect(this)
        updating = false

        val ips = DeviceInfo.tailnetIps()
        val port = AgentPrefs.port(this)
        val err = AgentService.startError ?: st.optString("error").takeIf { it.isNotEmpty() && it != "null" }
        val (msg, color) = when {
            !NativeAgent.available -> "에이전트 라이브러리를 읽지 못했습니다 (${NativeAgent.loadError})" to BAD
            !enabledPref -> "꺼짐 — 다른 기기에서 이 폰에 접속할 수 없습니다" to SUB
            err != null && !st.optBoolean("listening") -> "오류: $err" to BAD
            st.optBoolean("listening") -> {
                val n = st.optJSONArray("sessions")?.length() ?: 0
                (if (n > 0) "켜짐 — ${n}명이 보고 있음" else "켜짐 — 접속 대기 중") to OK
            }
            else -> "켜는 중…" to WARN
        }
        statusText.text = msg
        statusText.setTextColor(color)
        addrText.text = if (ips.isEmpty()) "테일넷 주소 없음 — Tailscale 앱을 켜세요"
        else ips.joinToString("\n") { if (it.contains(':')) "http://[$it]:$port" else "http://$it:$port" } +
            (AgentPrefs.tailnetName(this)?.let { "\n기기 이름: $it" } ?: "")

        // 접속자
        val arr = st.optJSONArray("sessions")
        val sessKey = arr?.toString() ?: ""
        if (sessKey != lastSessKey) {
            lastSessKey = sessKey
            sessionsBox.removeAllViews()
            if (arr == null || arr.length() == 0) {
                sessionsBox.addView(text("접속한 기기 없음", 14f, SUB))
            } else {
                for (i in 0 until arr.length()) {
                    val s = arr.getJSONObject(i)
                    sessionsBox.addView(sessionRow(s))
                }
            }
        }

        // 권한 (바뀔 때만 다시 그림)
        val proj = AgentService.hasProjection
        val slow = AgentService.isSlowMode
        val a11yOn = InputService.instance != null
        val a11ySetting = InputService.isEnabledInSettings(this)
        val notifyOk = Build.VERSION.SDK_INT < 33 || checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
        val batteryOk = getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(packageName)
        val permKey = listOf(proj, slow, a11yOn, a11ySetting, notifyOk, batteryOk, enabledPref).toString()
        if (permKey != lastPermKey) {
            lastPermKey = permKey
            permBox.removeAllViews()
            permRow(
                "화면 공유", proj, "허용됨", if (slow) "저속 모드" else "필요",
                "원격에서 화면을 보려면 필요합니다. 동의 창에서 '전체 화면'으로 [시작]. 재부팅하거나 공유를 중지하면 다시 눌러야 합니다.",
                if (proj) listOf("공유 중지" to { AgentService.stopProjection(this) })
                else listOf("화면 공유 허용" to {
                    if (!enabledPref) AgentService.start(this)
                    startActivity(Intent(this, ProjectionRequestActivity::class.java))
                }),
            )
            permRow(
                "원격 조작 (접근성 서비스)", a11yOn, "켜짐", if (a11ySetting) "연결 중" else "꺼짐",
                "터치·뒤로·홈·글자 입력에 필요합니다. 설정 > 접근성 > 설치된 앱 > 'TailDesk 원격 조작'을 켜세요. " +
                    "켜기가 회색으로 막혀 있으면 [앱 정보] > 오른쪽 위 ⋮ > '제한된 설정 허용' 후 다시 켜세요.",
                listOf(
                    "접근성 설정 열기" to { open(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)) },
                    "앱 정보" to { open(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:$packageName"))) },
                ),
            )
            permRow(
                "알림", notifyOk, "허용됨", "필요",
                "누가 이 폰을 보고 있는지 알림으로 보여 주고, 알림에서 바로 끊을 수 있습니다.",
                if (notifyOk) emptyList() else listOf("알림 허용" to { askNotificationPermission() }),
            )
            permRow(
                "배터리 최적화 제외 (권장)", batteryOk, "제외됨", "권장",
                "화면이 꺼져 있거나 오래 쓰지 않아도 에이전트가 멈추지 않게 합니다.",
                if (batteryOk) emptyList() else listOf("제외 요청" to {
                    @Suppress("BatteryLife")
                    open(Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:$packageName")))
                }),
            )
        }

        detailText.text = buildString {
            append("버전 ").append(if (NativeAgent.available) NativeAgent.nativeVersion() else "-")
            append(" · 포트 ").append(port)
            append("\n코어 ").append(if (st.optBoolean("running")) "실행 중" else "멈춤")
            append(" · 송출 ").append(if (st.optBoolean("streaming")) "중 ${AgentService.encoderSize}" else "안 함")
            append("\n프레임 ").append(st.optLong("frames")).append(" (키 ").append(st.optLong("keyframes")).append(")")
            append(" · ").append(android.text.format.Formatter.formatShortFileSize(this@AgentActivity, st.optLong("bytes")))
            if (st.optInt("restarts") > 0) append("\n코어 재시작 ").append(st.optInt("restarts")).append("번")
            append("\n서버 ").append(st.optString("server").takeIf { it.isNotEmpty() && it != "null" } ?: "쓰지 않음 (직접 접속만)")
            AgentService.lastCaptureError?.let { append("\n화면: ").append(it) }
            append("\n").append(DeviceInfo.osVersion())
        }
        logText.visibility = if (showLogs) View.VISIBLE else View.GONE
        if (showLogs) logText.text = NativeAgent.logs(80)
    }

    private fun sessionRow(s: JSONObject): View {
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(0, dp(6), 0, dp(6))
        }
        val info = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        val who = AgentService.instance?.who(s) ?: s.optString("device").ifEmpty { s.optString("addr") }
        info.addView(text(who, 15f, FG, true))
        val client = s.optJSONObject("client")
        val app = if (s.optString("kind") == "ai") "CLI/API" else client?.optString("name").orEmpty().ifEmpty { client?.optString("app").orEmpty() }
        val since = s.optLong("since")
        val sub = listOfNotNull(
            app.takeIf { it.isNotEmpty() },
            if (s.optBoolean("viewOnly")) "보기 전용" else null,
            if (since > 0) DateUtils.getRelativeTimeSpanString(since, System.currentTimeMillis(), DateUtils.MINUTE_IN_MILLIS).toString() else null,
            s.optString("addr"),
        ).joinToString(" · ")
        info.addView(text(sub, 12f, SUB))
        row.addView(info, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        row.addView(button("끊기") { AgentService.kick(this, s.optString("id")) })
        return row
    }

    @Deprecated("API 33 미만 호환")
    @Suppress("OVERRIDE_DEPRECATION")
    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        refresh()
    }
}

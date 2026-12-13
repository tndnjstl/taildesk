package com.tndnjstl.taildesk.agent

import android.app.KeyguardManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.RemoteInput
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.hardware.display.DisplayManager
import android.media.AudioManager
import android.media.projection.MediaProjectionManager
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import android.view.KeyEvent
import com.tndnjstl.taildesk.R
import org.json.JSONArray
import org.json.JSONObject
import kotlin.concurrent.thread

/**
 * 안드로이드 에이전트 본체 (포그라운드 서비스).
 *
 * - Rust 코어(포트 47800)를 켜고, 명령 스레드에서 [NativeAgent.nativePoll] 로 할 일을 꺼내
 *   화면([ScreenCapture], 전용 스레드) / 입력([InputService]) / 클립보드 / 알림으로 나눈다.
 * - 알림 = 원격 PC 의 배너 대체: "이 폰을 원격으로 보는 중 — 기기(사용자) [끊기]". 대기 중엔 "에이전트 켜짐 [끄기]".
 * - 포그라운드 유형: 평소 specialUse, 화면 공유 동의를 받으면 mediaProjection 을 더한다
 *   (안드로이드 14+: 동의 전에 mediaProjection 유형으로 시작할 수 없음 → 부팅 직후에도 서비스는 뜬다).
 * - 상태(잠금·화면 꺼짐·권한 문제)와 화면 크기·회전을 코어에 알린다.
 */
class AgentService : Service() {

    companion object {
        private const val TAG = "TailDeskAgent"
        const val ACTION_START = "com.tndnjstl.taildesk.agent.START"
        const val ACTION_STOP = "com.tndnjstl.taildesk.agent.STOP"
        const val ACTION_PROJECTION = "com.tndnjstl.taildesk.agent.PROJECTION"
        const val ACTION_STOP_PROJECTION = "com.tndnjstl.taildesk.agent.STOP_PROJECTION"
        const val ACTION_KICK = "com.tndnjstl.taildesk.agent.KICK"
        const val ACTION_CHAT_REPLY = "com.tndnjstl.taildesk.agent.CHAT_REPLY"
        private const val KEY_CHAT_REPLY = "reply"
        private const val CHAT_NOTIFY_ID = 3
        private const val CH_CHAT = "agent_chat"
        private const val EXTRA_CODE = "resultCode"
        private const val EXTRA_DATA = "resultData"
        private const val EXTRA_ID = "id"
        private const val NOTIFY_ID = 2 // KeepAliveService 가 1
        private const val CH_IDLE = "agent"
        private const val CH_ACTIVE = "agent_active"

        @Volatile
        var instance: AgentService? = null
            private set

        /** '이 폰 원격 허용' 켜기 (앱 화면·부팅·업데이트 뒤) */
        fun start(ctx: Context) {
            AgentPrefs.setEnabled(ctx, true)
            send(ctx, Intent(ctx, AgentService::class.java).setAction(ACTION_START), foreground = true)
        }

        /** 끄기 (사용자) */
        fun stop(ctx: Context) {
            AgentPrefs.setEnabled(ctx, false)
            if (instance != null) send(ctx, Intent(ctx, AgentService::class.java).setAction(ACTION_STOP), foreground = false)
        }

        /** 화면 공유 동의 결과 넘기기 (ProjectionRequestActivity) */
        fun giveProjection(ctx: Context, resultCode: Int, data: Intent) {
            AgentPrefs.setEnabled(ctx, true)
            send(
                ctx,
                Intent(ctx, AgentService::class.java).setAction(ACTION_PROJECTION).putExtra(EXTRA_CODE, resultCode).putExtra(EXTRA_DATA, data),
                foreground = true,
            )
        }

        fun kick(ctx: Context, id: String) {
            send(ctx, Intent(ctx, AgentService::class.java).setAction(ACTION_KICK).putExtra(EXTRA_ID, id), foreground = false)
        }

        fun stopProjection(ctx: Context) {
            send(ctx, Intent(ctx, AgentService::class.java).setAction(ACTION_STOP_PROJECTION), foreground = false)
        }

        private fun send(ctx: Context, i: Intent, foreground: Boolean) {
            try {
                if (foreground) ctx.startForegroundService(i) else ctx.startService(i)
            } catch (e: Exception) {
                Log.w(TAG, "에이전트 서비스 시작 실패 (${i.action}): $e")
            }
        }

        val hasProjection: Boolean get() = instance?.capture?.hasProjection == true
        val isSlowMode: Boolean get() = instance?.capture?.isSlowMode == true
        val encoderSize: String get() = instance?.capture?.encoderSize.orEmpty()
        val lastCaptureError: String? get() = instance?.capture?.lastError
        val startError: String? get() = instance?.startError
    }

    private val main = Handler(Looper.getMainLooper())
    private lateinit var screenThread: HandlerThread
    private lateinit var screen: Handler
    private var capture: ScreenCapture? = null
    @Volatile
    private var polling = false
    private var pollThread: Thread? = null
    private var sessions: List<JSONObject> = emptyList()
    private var lastState = ""
    private var foregroundWithProjection = false
    private var partialLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var lastWake = 0L
    private var askedProjectionAt = 0L
    private var noInputWarned = 0L
    @Volatile
    private var startError: String? = null
    private val names = HashMap<String, String>()

    // ── 수명 ────────────────────────────────────────────────

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        instance = this
        screenThread = HandlerThread("td-screen").apply { start() }
        screen = Handler(screenThread.looper)
        val cap = ScreenCapture(this, screen) {
            main.post {
                publishState()
                updateNotification()
            }
        }
        capture = cap
        registerReceiver(stateReceiver, IntentFilter().apply {
            addAction(Intent.ACTION_SCREEN_ON)
            addAction(Intent.ACTION_SCREEN_OFF)
            addAction(Intent.ACTION_USER_PRESENT)
        })
        getSystemService(DisplayManager::class.java).registerDisplayListener(displayListener, main)
        InputService.onChange = {
            main.post {
                publishState()
                updateNotification()
            }
            screen.post { capture?.refreshSource() }
        }
        ClipboardSync.sink = { text ->
            if (text.length <= 60 * 1024) NativeAgent.event(JSONObject().put("ev", "clipboard").put("text", text))
        }
        getSystemService(ClipboardManager::class.java).addPrimaryClipChangedListener(clipListener)
        main.postDelayed(tick, 2000)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                shutdown()
                return START_NOT_STICKY
            }
            ACTION_PROJECTION -> {
                // 안드로이드 14+: mediaProjection 유형으로 포그라운드가 된 뒤에 getMediaProjection
                if (!goForeground(true)) return START_NOT_STICKY
                ensureAgent()
                val code = intent.getIntExtra(EXTRA_CODE, 0)
                @Suppress("DEPRECATION")
                val data: Intent? = if (Build.VERSION.SDK_INT >= 33) intent.getParcelableExtra(EXTRA_DATA, Intent::class.java) else intent.getParcelableExtra(EXTRA_DATA)
                val mp = try {
                    data?.let { getSystemService(MediaProjectionManager::class.java).getMediaProjection(code, it) }
                } catch (e: Exception) {
                    Log.e(TAG, "MediaProjection 얻기 실패", e)
                    null
                }
                if (mp == null) {
                    NativeAgent.log("error", "화면 공유 허용을 받지 못했습니다")
                    goForeground(false)
                } else {
                    screen.post {
                        val err = capture?.setProjection(mp)
                        if (err != null) {
                            NativeAgent.log("error", err)
                            main.post { goForeground(false) }
                        }
                    }
                }
            }
            ACTION_KICK -> {
                val id = intent.getStringExtra(EXTRA_ID) ?: "*"
                NativeAgent.event(JSONObject().put("ev", "kick").put("id", id))
                if (instance == null || !NativeAgent.isEnabled()) stopSelf()
                return START_STICKY
            }
            ACTION_CHAT_REPLY -> {
                // 채팅 알림의 [답장] → 원격 시청자들에게
                val text = RemoteInput.getResultsFromIntent(intent)?.getCharSequence(KEY_CHAT_REPLY)?.toString()?.trim().orEmpty()
                if (text.isNotEmpty()) {
                    NativeAgent.event(JSONObject().put("ev", "chatReply").put("text", text))
                    showChat("나", text)
                }
                return START_STICKY
            }
            ACTION_STOP_PROJECTION -> {
                screen.post { capture?.stopProjection() }
                main.post { goForeground(false) }
                return START_STICKY
            }
            else -> {
                // ACTION_START 또는 시스템이 다시 띄움(intent == null)
                if (!AgentPrefs.enabled(this)) {
                    stopSelf()
                    return START_NOT_STICKY
                }
                if (!goForeground(capture?.hasProjection == true)) return START_NOT_STICKY
                ensureAgent()
            }
        }
        return START_STICKY
    }

    override fun onDestroy() {
        instance = null
        polling = false
        main.removeCallbacksAndMessages(null)
        try {
            unregisterReceiver(stateReceiver)
        } catch (_: Exception) {
        }
        getSystemService(DisplayManager::class.java).unregisterDisplayListener(displayListener)
        getSystemService(ClipboardManager::class.java).removePrimaryClipChangedListener(clipListener)
        InputService.onChange = null
        ClipboardSync.sink = null
        val cap = capture
        capture = null
        screen.post {
            cap?.release()
            screenThread.quitSafely()
        }
        releaseLocks()
        if (NativeAgent.isEnabled()) thread(name = "td-stop") { NativeAgent.nativeStop(5000) }
        super.onDestroy()
    }

    /** 끄기: 세션에 '끊김'을 알리고 정리 */
    private fun shutdown() {
        polling = false
        getSystemService(NotificationManager::class.java).cancel(CHAT_NOTIFY_ID)
        chatLines.clear()
        screen.post { capture?.release() }
        thread(name = "td-stop") {
            if (NativeAgent.available) NativeAgent.nativeStop(5000)
            main.post {
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
        }
    }

    private fun goForeground(withProjection: Boolean): Boolean {
        ensureChannels()
        return try {
            val n = buildNotification()
            when {
                Build.VERSION.SDK_INT >= 34 -> startForeground(
                    NOTIFY_ID, n,
                    if (withProjection) ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION or ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
                    else ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE,
                )
                Build.VERSION.SDK_INT >= 29 && withProjection -> startForeground(NOTIFY_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
                else -> startForeground(NOTIFY_ID, n)
            }
            foregroundWithProjection = withProjection
            lastNotification = ""
            true
        } catch (e: Exception) {
            // 백그라운드에서 시작이 막힘(안드로이드 12+) 등
            Log.e(TAG, "포그라운드 서비스 시작 실패", e)
            startError = "포그라운드 서비스를 시작할 수 없습니다: ${e.message}"
            stopSelf()
            false
        }
    }

    // ── Rust 코어 ───────────────────────────────────────────

    private fun ensureAgent() {
        if (!NativeAgent.available) {
            startError = "에이전트 라이브러리를 읽지 못했습니다: ${NativeAgent.loadError}"
            return
        }
        publishDisplays()
        publishState()
        if (NativeAgent.nativeIsEnabled()) {
            if (!polling) startPolling()
            return
        }
        thread(name = "td-start") {
            // 테일넷 이름(MagicDNS)을 못 알아내면 폰의 '디바이스 이름' (그래야 info·대시보드에 "localhost" 로 안 나온다)
            val name = DeviceInfo.tailnetName(this) ?: DeviceInfo.deviceName(this)
            // 개발용(디버그 빌드만): 서버 주소 덮어쓰기 → Rust settings::server() 가 TAILDESK_SERVER 를 먼저 본다
            if (com.tndnjstl.taildesk.BuildConfig.DEBUG) {
                val ov = AgentPrefs.serverOverride(this)
                try {
                    if (ov != null) android.system.Os.setenv("TAILDESK_SERVER", ov, true) else android.system.Os.unsetenv("TAILDESK_SERVER")
                } catch (e: Exception) {
                    Log.w(TAG, "TAILDESK_SERVER 설정 실패", e)
                }
            }
            val err = NativeAgent.nativeStart(
                AgentPrefs.port(this), name, DeviceInfo.osVersion(), DeviceInfo.downloadDir(this), AgentPrefs.allowAnyIp(this),
            )
            startError = err
            if (err != null) {
                Log.e(TAG, "에이전트 시작 실패: $err")
            } else {
                Log.i(TAG, "에이전트 켜짐 (이름 $name)")
                main.post { startPolling() }
            }
            main.post { updateNotification() }
        }
    }

    private fun startPolling() {
        if (polling) return
        polling = true
        pollThread = thread(name = "td-cmd", isDaemon = true) {
            while (polling) {
                val s = try {
                    NativeAgent.nativePoll(500)
                } catch (e: Throwable) {
                    Log.e(TAG, "poll 실패", e)
                    null
                } ?: continue
                val op = try {
                    JSONObject(s)
                } catch (e: Exception) {
                    continue
                }
                if (op.optString("op") == "closed") {
                    if (!NativeAgent.nativeIsEnabled()) break
                    SystemClock.sleep(200)
                    continue
                }
                try {
                    dispatch(op)
                } catch (e: Exception) {
                    Log.w(TAG, "할 일 처리 실패: $s", e)
                }
            }
            polling = false
        }
    }

    private fun dispatch(op: JSONObject) {
        when (op.optString("op")) {
            "stream" -> {
                val on = op.optBoolean("on")
                screen.post { capture?.setStreaming(on) }
                if (on) main.post { maybeAskProjection() }
            }
            "keyFrame" -> screen.post { capture?.requestKeyFrame() }
            "encoding" -> {
                val b = op.optInt("bitrate", 8_000_000)
                val f = op.optInt("fps", 30)
                val sc = op.optDouble("scale", 1.0)
                screen.post { capture?.setEncoding(b, f, sc) }
            }
            "display" -> {} // 화면은 하나
            "screenshot" -> {
                val req = op.optLong("req")
                val sc = op.optDouble("scale", 1.0)
                val jpeg = op.optString("format") == "jpeg"
                val q = op.optInt("quality", 80)
                screen.post { capture?.screenshot(req, sc, jpeg, q) }
            }
            "setClip" -> {
                val t = op.optString("text")
                main.post { ClipboardSync.write(this, t) }
            }
            "getClip" -> {
                val req = op.optLong("req")
                main.post {
                    val t = ClipboardSync.current(this)
                    NativeAgent.event(JSONObject().put("ev", "clipboardReply").put("req", req).put("text", t ?: JSONObject.NULL))
                }
            }
            "sessions" -> {
                val arr = op.optJSONArray("list") ?: JSONArray()
                val list = (0 until arr.length()).mapNotNull { arr.optJSONObject(it) }
                main.post {
                    sessions = list
                    resolveNames(list)
                    updateNotification()
                    updateLocks()
                }
            }
            "touch", "scroll", "global", "text", "key" -> {
                main.post { wakeIfNeeded() }
                val svc = InputService.instance
                if (svc != null) {
                    svc.handle(op)
                } else if (SystemClock.elapsedRealtime() - noInputWarned > 30_000) {
                    noInputWarned = SystemClock.elapsedRealtime()
                    NativeAgent.log("warn", "원격 입력을 받았지만 접근성 서비스(TailDesk 원격 조작)가 꺼져 있어 무시합니다")
                }
            }
            "volume" -> {
                val d = op.optInt("d")
                main.post {
                    val am = getSystemService(AudioManager::class.java)
                    val dir = when {
                        d > 0 -> AudioManager.ADJUST_RAISE
                        d < 0 -> AudioManager.ADJUST_LOWER
                        else -> AudioManager.ADJUST_TOGGLE_MUTE
                    }
                    am.adjustStreamVolume(AudioManager.STREAM_MUSIC, dir, AudioManager.FLAG_SHOW_UI)
                }
            }
            "chat" -> {
                val from = op.optString("from")
                val text = op.optString("text")
                main.post { showChat(from, text) }
            }
            "media" -> {
                val code = when (op.optString("k")) {
                    "playPause" -> KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE
                    "next" -> KeyEvent.KEYCODE_MEDIA_NEXT
                    "previous" -> KeyEvent.KEYCODE_MEDIA_PREVIOUS
                    "stop" -> KeyEvent.KEYCODE_MEDIA_STOP
                    else -> return
                }
                main.post {
                    val am = getSystemService(AudioManager::class.java)
                    am.dispatchMediaKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, code))
                    am.dispatchMediaKeyEvent(KeyEvent(KeyEvent.ACTION_UP, code))
                }
            }
        }
    }

    /** 원격 시청자가 붙었는데 화면 공유 동의가 없으면 폰에 허용 창을 띄운다 (원격에서 저속 화면으로 보고 누를 수 있게) */
    private fun maybeAskProjection() {
        val cap = capture ?: return
        if (cap.hasProjection || !AgentPrefs.askProjectionOnConnect(this)) return
        val now = SystemClock.elapsedRealtime()
        if (askedProjectionAt != 0L && now - askedProjectionAt < 60_000) return
        askedProjectionAt = now
        try {
            startActivity(Intent(this, ProjectionRequestActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        } catch (e: Exception) {
            Log.w(TAG, "화면 공유 허용 창을 띄울 수 없음: $e")
        }
    }

    // ── 상태·화면 알리기 ────────────────────────────────────

    private val tick: Runnable = object : Runnable {
        override fun run() {
            publishState()
            main.postDelayed(this, 2000)
        }
    }

    private val stateReceiver = object : BroadcastReceiver() {
        override fun onReceive(c: Context, i: Intent) {
            publishState()
        }
    }

    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(displayId: Int) {}
        override fun onDisplayRemoved(displayId: Int) {}
        override fun onDisplayChanged(displayId: Int) {
            if (displayId != android.view.Display.DEFAULT_DISPLAY) return
            publishDisplays()
            screen.post { capture?.onDisplayChanged() }
        }
    }

    private val clipListener = ClipboardManager.OnPrimaryClipChangedListener {
        // 앞에 있을 때만 읽힌다 (안드로이드 10+)
        ClipboardSync.tryRead(this)?.let { ClipboardSync.changed(it) }
    }

    private var lastDisplays = ""

    private fun publishDisplays() {
        val s = DeviceInfo.screen(this)
        val d = JSONObject()
            .put("id", 0).put("name", DeviceInfo.deviceName(this)).put("x", 0).put("y", 0)
            .put("width", s.width).put("height", s.height).put("scale", s.dpi / 160.0).put("primary", true)
        val j = JSONObject().put("ev", "displays").put("list", JSONArray().put(d)).put("current", 0).toString()
        if (j == lastDisplays) return
        lastDisplays = j
        if (NativeAgent.available) NativeAgent.nativeEvent(j)
    }

    private fun publishState() {
        if (!NativeAgent.available) return
        val km = getSystemService(KeyguardManager::class.java)
        val pm = getSystemService(PowerManager::class.java)
        val cap = capture
        val problems = JSONArray()
        if (cap?.hasProjection != true) {
            if (Build.VERSION.SDK_INT >= 30 && InputService.instance != null) {
                problems.put("저속 화면(초당 약 2장) — 폰에서 화면 공유를 허용하면 빨라집니다")
            } else {
                problems.put("화면 공유 허용 필요 — 폰의 TailDesk 알림에서 [화면 공유 허용]")
            }
        }
        if (InputService.instance == null) problems.put("원격 조작 꺼짐 — 폰 설정 > 접근성 > TailDesk 원격 조작 켜기")
        cap?.lastError?.let { problems.put(it) }
        val st = JSONObject()
            .put("desktop", if (pm.isInteractive) "default" else "screensaver")
            .put("sessionId", 0)
            .put("user", DeviceInfo.deviceName(this))
            .put("locked", km.isKeyguardLocked)
            .put("capturing", cap?.isCapturing == true)
            .put("problems", problems)
        val j = JSONObject().put("ev", "state").put("state", st).toString()
        if (j == lastState) return
        lastState = j
        NativeAgent.nativeEvent(j)
        updateNotification()
    }

    // ── 화면 깨우기·잠금 ────────────────────────────────────

    private fun wakeIfNeeded() {
        val pm = getSystemService(PowerManager::class.java)
        if (pm.isInteractive) return
        val now = SystemClock.elapsedRealtime()
        if (now - lastWake < 2000) return
        lastWake = now
        try {
            @Suppress("DEPRECATION")
            pm.newWakeLock(PowerManager.SCREEN_BRIGHT_WAKE_LOCK or PowerManager.ACQUIRE_CAUSES_WAKEUP, "TailDesk:wake").acquire(3000)
        } catch (e: Exception) {
            Log.w(TAG, "화면 켜기 실패: $e")
        }
    }

    /** 접속자가 있는 동안 CPU·와이파이를 깨워 둔다 (화면이 꺼져도 연결 유지) */
    private fun updateLocks() {
        if (sessions.isEmpty()) {
            releaseLocks()
            return
        }
        if (partialLock?.isHeld != true) {
            partialLock = getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "TailDesk:session").apply {
                setReferenceCounted(false)
                acquire(6 * 60 * 60 * 1000L)
            }
        }
        if (wifiLock?.isHeld != true && Build.VERSION.SDK_INT >= 29) {
            try {
                wifiLock = getSystemService(WifiManager::class.java).createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, "TailDesk:session").apply {
                    setReferenceCounted(false)
                    acquire()
                }
            } catch (e: Exception) {
                Log.w(TAG, "와이파이 잠금 실패: $e")
            }
        }
    }

    private fun releaseLocks() {
        partialLock?.let { if (it.isHeld) it.release() }
        partialLock = null
        wifiLock?.let { if (it.isHeld) it.release() }
        wifiLock = null
    }

    // ── 채팅 (원격 시청자 ↔ 폰) ────────────────────────────

    private val chatLines = ArrayDeque<Pair<String, String>>()

    /** 채팅 알림: 최근 몇 줄 + [답장] (RemoteInput). from = "나" 면 내가 보낸 답장 */
    private fun showChat(from: String, text: String) {
        ensureChannels()
        chatLines.addLast(from to text)
        while (chatLines.size > 6) chatLines.removeFirst()
        val style = Notification.InboxStyle()
        for ((f, t) in chatLines) style.addLine("$f: $t")
        val reply = RemoteInput.Builder(KEY_CHAT_REPLY).setLabel("답장").build()
        val replyIntent = PendingIntent.getService(
            this, 30,
            Intent(this, AgentService::class.java).setAction(ACTION_CHAT_REPLY),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE,
        )
        val n = Notification.Builder(this, CH_CHAT)
            .setSmallIcon(R.drawable.ic_notify)
            .setContentTitle(if (from == "나") "원격 채팅" else "$from 님의 채팅")
            .setContentText(text)
            .setStyle(style)
            .setAutoCancel(false)
            .setOnlyAlertOnce(from == "나")
            .addAction(Notification.Action.Builder(null, "답장", replyIntent).addRemoteInput(reply).build())
            .build()
        try {
            getSystemService(NotificationManager::class.java).notify(CHAT_NOTIFY_ID, n)
        } catch (e: SecurityException) {
            Log.w(TAG, "채팅 알림 실패 (알림 권한 없음)", e)
        }
    }

    // ── 알림 (배너 대체) ────────────────────────────────────

    private fun ensureChannels() {
        val nm = getSystemService(NotificationManager::class.java)
        if (nm.getNotificationChannel(CH_IDLE) == null) {
            nm.createNotificationChannel(NotificationChannel(CH_IDLE, "원격 허용 (대기)", NotificationManager.IMPORTANCE_LOW).apply {
                description = "이 폰 원격 허용이 켜져 있을 때"
                setShowBadge(false)
            })
        }
        if (nm.getNotificationChannel(CH_CHAT) == null) {
            nm.createNotificationChannel(NotificationChannel(CH_CHAT, "원격 채팅", NotificationManager.IMPORTANCE_HIGH).apply {
                description = "원격으로 보는 사람이 보낸 채팅 (알림에서 바로 답장)"
            })
        }
        if (nm.getNotificationChannel(CH_ACTIVE) == null) {
            nm.createNotificationChannel(NotificationChannel(CH_ACTIVE, "원격 접속 중", NotificationManager.IMPORTANCE_DEFAULT).apply {
                description = "누군가 이 폰을 원격으로 보고 있을 때"
                setSound(null, null)
                enableVibration(false)
                setShowBadge(false)
            })
        }
    }

    private fun isIp(s: String) = s.isNotEmpty() && (s[0].isDigit() || s.contains(':'))

    /** 접속자 IP → 테일넷 이름 (역방향 DNS, 백그라운드) */
    private fun resolveNames(list: List<JSONObject>) {
        val ips = list.map { it.optString("addr") }.filter { isIp(it) && it !in names }
        if (ips.isEmpty()) return
        thread(name = "td-names") {
            val found = ips.associateWith { DeviceInfo.reverseName(it) ?: "" }
            main.post {
                names.putAll(found)
                updateNotification()
            }
        }
    }

    fun who(s: JSONObject): String {
        val addr = s.optString("addr")
        var device = s.optString("device")
        if (device.isEmpty() || device == addr) device = names[addr]?.takeIf { it.isNotEmpty() } ?: addr
        val user = s.optString("user")
        val base = if (user.isNotEmpty() && user != device) "$device($user)" else device
        return if (s.optString("kind") == "ai") "$base · AI" else base
    }

    private fun pending(action: String, req: Int, extra: String? = null): PendingIntent =
        PendingIntent.getService(
            this, req,
            Intent(this, AgentService::class.java).setAction(action).apply { if (extra != null) putExtra(EXTRA_ID, extra) },
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )

    private fun buildNotification(): Notification {
        val active = sessions.isNotEmpty()
        val open = PendingIntent.getActivity(
            this, 10,
            Intent(this, AgentActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val b = Notification.Builder(this, if (active) CH_ACTIVE else CH_IDLE)
            .setSmallIcon(R.drawable.ic_notify)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(open)
            .setCategory(Notification.CATEGORY_SERVICE)
            .setVisibility(Notification.VISIBILITY_PUBLIC)
        val hasProj = capture?.hasProjection == true
        if (active) {
            val whos = sessions.map { who(it) }
            b.setContentTitle("이 폰을 원격으로 보는 중")
                .setContentText(whos.joinToString(", "))
                .setStyle(Notification.BigTextStyle().bigText(whos.joinToString("\n")))
                .setShowWhen(true)
            if (sessions.size == 1) {
                b.addAction(Notification.Action.Builder(null, "끊기", pending(ACTION_KICK, 20, sessions[0].optString("id"))).build())
            } else {
                b.addAction(Notification.Action.Builder(null, "모두 끊기", pending(ACTION_KICK, 21, "*")).build())
            }
        } else {
            val ip = DeviceInfo.tailnetIps().firstOrNull()
            val err = startError
            b.setContentTitle(if (err != null) "TailDesk 에이전트 오류" else "이 폰 원격 허용 켜짐")
                .setContentText(
                    err ?: buildString {
                        append(if (ip != null) "테일넷 $ip:${AgentPrefs.port(this@AgentService)} 에서 접속 대기" else "테일넷(Tailscale)이 꺼져 있습니다")
                        if (!hasProj) append(" · 화면 공유 허용 필요")
                    },
                )
                .setShowWhen(false)
        }
        if (!hasProj) {
            val req = PendingIntent.getActivity(
                this, 11,
                Intent(this, ProjectionRequestActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            b.addAction(Notification.Action.Builder(null, "화면 공유 허용", req).build())
        }
        if (!active) b.addAction(Notification.Action.Builder(null, "끄기", pending(ACTION_STOP, 22)).build())
        return b.build()
    }

    private var lastNotification = ""

    private fun updateNotification() {
        if (instance == null) return
        // 화면 공유 유형이 바뀌었으면 포그라운드 유형도 맞춘다
        val hasProj = capture?.hasProjection == true
        if (foregroundWithProjection && !hasProj) {
            goForeground(false)
            return
        }
        val key = listOf(sessions.map { who(it) + it.optString("id") }, hasProj, startError, DeviceInfo.tailnetIps().firstOrNull()).toString()
        if (key == lastNotification) return
        lastNotification = key
        ensureChannels()
        getSystemService(NotificationManager::class.java).notify(NOTIFY_ID, buildNotification())
    }
}

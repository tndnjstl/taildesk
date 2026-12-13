package com.tndnjstl.taildesk

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder

/**
 * 원격 화면을 보는 동안 앱을 '포그라운드 서비스'로 유지한다.
 *
 * 안드로이드는 다른 앱으로 전환하면 백그라운드 앱 프로세스를 몇 초 안에 얼리거나(cached app freezer) 정리한다.
 * 그러면 WebRTC·WebSocket 이 끊겨 원격 연결이 끊긴다. 뷰어에 있는 동안 이 서비스를 띄워 두면
 * 앱을 잠깐 다른 앱으로 바꿔도 연결이 유지된다. 알림에서 [연결 끊기] 를 누르면 대시보드로 돌아간다.
 */
class KeepAliveService : Service() {

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopForegroundCompat()
            stopSelf()
            return START_NOT_STICKY
        }
        val host = intent?.getStringExtra(EXTRA_HOST).orEmpty()
        ensureChannel()

        val open = PendingIntent.getActivity(
            this, 0,
            Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val disconnect = PendingIntent.getActivity(
            this, 1,
            Intent(this, MainActivity::class.java)
                .setAction(MainActivity.ACTION_DISCONNECT)
                .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val n = Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_notify)
            .setContentTitle(if (host.isNotEmpty()) "$host 원격 연결 중" else "원격 연결 중")
            .setContentText("다른 앱을 써도 연결이 유지됩니다")
            .setContentIntent(open)
            .setOngoing(true)
            .setShowWhen(true)
            .setCategory(Notification.CATEGORY_SERVICE)
            .addAction(Notification.Action.Builder(null, "연결 끊기", disconnect).build())
            .build()

        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(NOTIFY_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else {
            startForeground(NOTIFY_ID, n)
        }
        return START_NOT_STICKY
    }

    /** 사용자가 최근 앱 목록에서 앱을 밀어 없애면 서비스도 끝낸다 */
    override fun onTaskRemoved(rootIntent: Intent?) {
        stopForegroundCompat()
        stopSelf()
        super.onTaskRemoved(rootIntent)
    }

    private fun stopForegroundCompat() {
        if (Build.VERSION.SDK_INT >= 24) stopForeground(STOP_FOREGROUND_REMOVE) else @Suppress("DEPRECATION") stopForeground(true)
    }

    private fun ensureChannel() {
        val nm = getSystemService(NotificationManager::class.java)
        if (nm.getNotificationChannel(CHANNEL) == null) {
            nm.createNotificationChannel(
                NotificationChannel(CHANNEL, "원격 연결 유지", NotificationManager.IMPORTANCE_LOW).apply {
                    description = "원격 화면을 보는 동안 연결을 유지합니다"
                    setShowBadge(false)
                },
            )
        }
    }

    companion object {
        private const val CHANNEL = "keepalive"
        private const val NOTIFY_ID = 1
        private const val EXTRA_HOST = "host"
        private const val ACTION_STOP = "com.tndnjstl.taildesk.KEEPALIVE_STOP"

        fun start(ctx: Context, host: String) {
            val i = Intent(ctx, KeepAliveService::class.java).putExtra(EXTRA_HOST, host)
            try {
                if (Build.VERSION.SDK_INT >= 26) ctx.startForegroundService(i) else ctx.startService(i)
            } catch (e: Exception) {
                // 백그라운드에서 시작이 막히는 경우 등 — 연결 유지만 못 할 뿐 앱은 정상 동작
                android.util.Log.w("TailDesk", "연결 유지 서비스 시작 실패: $e")
            }
        }

        fun stop(ctx: Context) {
            try {
                ctx.startService(Intent(ctx, KeepAliveService::class.java).setAction(ACTION_STOP))
            } catch (_: Exception) {
                ctx.stopService(Intent(ctx, KeepAliveService::class.java))
            }
        }
    }
}

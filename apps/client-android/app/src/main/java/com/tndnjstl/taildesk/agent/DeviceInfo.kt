package com.tndnjstl.taildesk.agent

import android.content.Context
import android.hardware.display.DisplayManager
import android.os.Build
import android.os.Environment
import android.provider.Settings
import android.util.DisplayMetrics
import android.view.Display
import java.io.File
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress
import java.net.NetworkInterface
import java.util.concurrent.ConcurrentHashMap

/** 기기 정보: 이름, 테일넷 주소, 화면 크기, 다운로드 폴더 */
object DeviceInfo {

    data class Screen(val width: Int, val height: Int, val dpi: Int, val rotation: Int)

    /** 사용자가 정한 기기 이름 (설정 > 휴대전화 정보의 '디바이스 이름'), 없으면 모델명 */
    fun deviceName(ctx: Context): String =
        Settings.Global.getString(ctx.contentResolver, Settings.Global.DEVICE_NAME)?.takeIf { it.isNotBlank() } ?: Build.MODEL

    fun osVersion(): String = "Android ${Build.VERSION.RELEASE} (SDK ${Build.VERSION.SDK_INT}) · ${Build.MANUFACTURER} ${Build.MODEL}"

    private fun isTailnet(a: InetAddress): Boolean {
        val b = a.address
        return when (a) {
            is Inet4Address -> (b[0].toInt() and 0xff) == 100 && (b[1].toInt() and 0xc0) == 64
            is Inet6Address -> (b[0].toInt() and 0xff) == 0xfd && (b[1].toInt() and 0xff) == 0x7a &&
                (b[2].toInt() and 0xff) == 0x11 && (b[3].toInt() and 0xff) == 0x5c &&
                (b[4].toInt() and 0xff) == 0xa1 && (b[5].toInt() and 0xff) == 0xe0
            else -> false
        }
    }

    /** 이 폰의 테일넷 주소들 (Tailscale VPN 인터페이스). IPv4 먼저 */
    fun tailnetAddrs(): List<InetAddress> = try {
        NetworkInterface.getNetworkInterfaces()?.toList().orEmpty()
            .filter { it.isUp }
            .flatMap { it.inetAddresses.toList() }
            .filter { isTailnet(it) }
            .sortedBy { if (it is Inet4Address) 0 else 1 }
    } catch (e: Exception) {
        emptyList()
    }

    fun tailnetIps(): List<String> = tailnetAddrs().map { (it.hostAddress ?: "").substringBefore('%') }.filter { it.isNotEmpty() }

    private val names = ConcurrentHashMap<String, Pair<Long, String>>()

    /**
     * 테일넷 주소 → MagicDNS 이름 첫 부분 (역방향 DNS; Tailscale 앱의 'Tailscale DNS 사용'이 켜져 있으면 됨).
     * 네트워크를 쓰므로 메인 스레드에서 부르지 말 것. 실패하면 null. 10분 캐시.
     */
    fun reverseName(ip: String): String? {
        val now = System.currentTimeMillis()
        names[ip]?.let { (at, n) -> if (now - at < 10 * 60_000) return n.ifEmpty { null } }
        val n = try {
            val host = InetAddress.getByName(ip).canonicalHostName
            if (host != ip && host.contains('.') && !host[0].isDigit()) host.substringBefore('.') else ""
        } catch (e: Exception) {
            ""
        }
        names[ip] = now to n
        return n.ifEmpty { null }
    }

    /** 이 폰의 테일넷 기기 이름 (역방향 DNS) — 메인 스레드 금지 */
    fun tailnetName(ctx: Context): String? {
        val ip = tailnetAddrs().firstOrNull { it is Inet4Address }?.hostAddress
        val n = ip?.let { reverseName(it) }
        if (n != null) {
            AgentPrefs.setTailnetName(ctx, n)
            return n
        }
        return AgentPrefs.tailnetName(ctx)
    }

    /** 기본 화면의 실제 크기 (시스템 바 포함, 지금 방향) */
    fun screen(ctx: Context): Screen {
        val dm = ctx.getSystemService(DisplayManager::class.java)
        val d = dm.getDisplay(Display.DEFAULT_DISPLAY)
        val m = DisplayMetrics()
        @Suppress("DEPRECATION")
        d.getRealMetrics(m)
        return Screen(m.widthPixels, m.heightPixels, m.densityDpi, d.rotation)
    }

    /** 받은 파일 저장 폴더: 공용 '다운로드/TailDesk' (안 되면 앱 전용 폴더) */
    fun downloadDir(ctx: Context): String {
        @Suppress("DEPRECATION")
        val pub = File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "TailDesk")
        try {
            if (pub.isDirectory || pub.mkdirs()) {
                val probe = File(pub, ".taildesk-probe")
                if (probe.exists() || probe.createNewFile()) {
                    probe.delete()
                    return pub.absolutePath
                }
            }
        } catch (_: Exception) {
        }
        val own = ctx.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: File(ctx.filesDir, "Download")
        own.mkdirs()
        return own.absolutePath
    }
}

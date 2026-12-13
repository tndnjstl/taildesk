package com.tndnjstl.taildesk.agent

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Paint
import android.graphics.PixelFormat
import android.graphics.Rect
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.ImageReader
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.SystemClock
import android.util.Log
import android.view.Surface
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.util.concurrent.Executors
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.roundToInt
import org.json.JSONObject

/**
 * 화면 → H.264 (하드웨어 MediaCodec, Surface 입력) → [NativeAgent.nativePushFrame].
 *
 * - 빠른 모드: MediaProjection → VirtualDisplay(AUTO_MIRROR) → 인코더 입력 Surface.
 *   안드로이드 14+ 는 MediaProjection 하나에 VirtualDisplay 를 한 번만 만들 수 있어서, VirtualDisplay 는 유지하고
 *   인코더를 바꿀 때(해상도·회전·fps)는 `resize` + `setSurface` 만 한다. 송출 중지 = Surface 떼기 (동의는 유지).
 * - 저속 모드: 화면 공유 동의가 없지만 접근성 서비스가 켜져 있으면(안드로이드 11+) 접근성 스크린샷(초당 약 2.5장)을
 *   같은 인코더 Surface 에 그린다. 부팅 직후·잠금으로 공유가 끊긴 뒤에도 원격으로 보고 다시 허용할 수 있게.
 * - 화면 변화가 없어도 `KEY_REPEAT_PREVIOUS_FRAME_AFTER` 로 마지막 화면을 다시 인코딩 → 키프레임 요청이 바로 처리됨.
 * - 스크린샷: 접근성 스크린샷(송출을 방해하지 않음) → 안 되면 VirtualDisplay 에 ImageReader 를 잠깐 붙여 한 장.
 *
 * 모든 메서드는 [handler] 스레드에서 부를 것.
 */
class ScreenCapture(
    private val ctx: Context,
    private val handler: Handler,
    /** 송출·공유 상태가 바뀜 (상태·알림 다시 알리기) */
    private val onChanged: () -> Unit,
) {
    companion object {
        private const val TAG = "TailDeskCapture"
        private const val MIME = MediaFormat.MIMETYPE_VIDEO_AVC
        /** 긴 변 상한 (배율 1.0 이어도) — QHD+ 폰에서도 대역폭·인코더 부담을 줄임 */
        const val MAX_LONG_SIDE = 2400
        private const val REPEAT_AFTER_US = 100_000L
        private const val SLOW_INTERVAL_MS = 400L
        private const val WATCHDOG_MS = 3_000L
        private const val STALL_MS = 8_000L
    }

    private var projection: MediaProjection? = null
    private var vd: VirtualDisplay? = null
    private var codec: MediaCodec? = null
    // 아래 셋과 slowRunning 은 접근성 스크린샷 콜백(메인 스레드)에서도 읽는다
    @Volatile private var surface: Surface? = null
    @Volatile private var encW = 0
    @Volatile private var encH = 0
    private var streaming = false
    private var bitrate = 8_000_000
    private var fps = 30
    private var scale = 1.0
    private var screen = DeviceInfo.screen(ctx)
    @Volatile private var slowRunning = false
    private var lastOutputAt = 0L
    private var shotBusy = false
    private val shotExec = Executors.newSingleThreadExecutor { r -> Thread(r, "td-shot") }
    private var directCopy: ByteBuffer? = null
    /** 마지막 인코더 오류 (상태 문구용) */
    var lastError: String? = null
        private set

    val hasProjection: Boolean get() = projection != null
    val isStreaming: Boolean get() = streaming
    val isSlowMode: Boolean get() = slowRunning
    val isCapturing: Boolean get() = streaming && codec != null && (projection != null || slowRunning)
    val encoderSize: String get() = if (codec != null) "${encW}x$encH" else ""

    private fun slowAvailable() = Build.VERSION.SDK_INT >= 30 && InputService.instance != null

    // ── MediaProjection ─────────────────────────────────────

    private val projCallback = object : MediaProjection.Callback() {
        override fun onStop() {
            handler.post { onProjectionStopped() }
        }
    }

    /** 새 화면 공유 동의. 실패하면 오류 문구 */
    fun setProjection(p: MediaProjection): String? {
        releaseProjection()
        try {
            p.registerCallback(projCallback, handler)
            screen = DeviceInfo.screen(ctx)
            val d = p.createVirtualDisplay(
                "TailDesk", screen.width, screen.height, screen.dpi,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, null, null, handler,
            ) ?: throw IllegalStateException("VirtualDisplay 를 만들 수 없음")
            projection = p
            vd = d
        } catch (e: Exception) {
            Log.e(TAG, "화면 공유 시작 실패", e)
            try {
                p.stop()
            } catch (_: Exception) {
            }
            projection = null
            vd = null
            return "화면 공유를 시작하지 못했습니다: ${e.message}"
        }
        NativeAgent.log("info", "화면 공유 허용됨 (${screen.width}x${screen.height})")
        if (streaming) startEncoder()
        onChanged()
        return null
    }

    private fun onProjectionStopped() {
        if (projection == null) return
        Log.i(TAG, "화면 공유가 끝남 (사용자 중지·잠금 등)")
        NativeAgent.log("warn", "화면 공유가 끝났습니다 — 폰에서 다시 허용해야 빠른 화면으로 돌아옵니다")
        vd?.release()
        vd = null
        projection = null
        if (streaming) startEncoder() // 저속 모드로 (가능하면)
        onChanged()
    }

    private fun releaseProjection() {
        val p = projection ?: return
        projection = null
        vd?.release()
        vd = null
        try {
            p.unregisterCallback(projCallback)
            p.stop()
        } catch (_: Exception) {
        }
    }

    /** 사용자가 공유를 끔 */
    fun stopProjection() {
        releaseProjection()
        if (streaming) startEncoder()
        onChanged()
    }

    // ── 송출 ────────────────────────────────────────────────

    fun setStreaming(on: Boolean) {
        if (on == streaming) {
            if (on && codec == null) startEncoder()
            return
        }
        streaming = on
        if (on) {
            startEncoder()
            handler.removeCallbacks(watchdog)
            handler.postDelayed(watchdog, WATCHDOG_MS)
        } else {
            stopEncoder()
            handler.removeCallbacks(watchdog)
        }
        onChanged()
    }

    /** 접근성 서비스가 켜지거나 꺼짐 → 송출 중인데 인코더가 없으면 다시 */
    fun refreshSource() {
        if (streaming && projection == null && (codec == null) == slowAvailable()) startEncoder()
    }

    fun requestKeyFrame() {
        val c = codec ?: return
        try {
            c.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) })
        } catch (e: Exception) {
            Log.w(TAG, "키프레임 요청 실패: $e")
        }
        if (slowRunning) {
            handler.removeCallbacks(slowTick)
            handler.post(slowTick)
        }
    }

    fun setEncoding(b: Int, f: Int, s: Double) {
        val nb = b.coerceIn(200_000, 50_000_000)
        val nf = f.coerceIn(1, 60)
        val ns = if (s.isFinite()) s.coerceIn(0.25, 1.0) else 1.0
        val restart = nf != fps || abs(ns - scale) > 0.01
        val bChanged = nb != bitrate
        bitrate = nb
        fps = nf
        scale = ns
        val c = codec ?: return
        if (restart) {
            startEncoder()
        } else if (bChanged) {
            try {
                c.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, nb) })
            } catch (e: Exception) {
                Log.w(TAG, "비트레이트 바꾸기 실패: $e")
            }
        }
    }

    /** 화면 회전·해상도 변경 */
    fun onDisplayChanged() {
        val s = DeviceInfo.screen(ctx)
        if (s.width == screen.width && s.height == screen.height && s.dpi == screen.dpi) return
        screen = s
        Log.i(TAG, "화면 크기 바뀜 → ${s.width}x${s.height}")
        if (streaming && codec != null) {
            startEncoder()
        } else {
            try {
                vd?.resize(s.width, s.height, s.dpi)
            } catch (_: Exception) {
            }
        }
    }

    private fun align(v: Int, a: Int): Int = max(a, v / a * a)

    /** 인코더에 맞는 크기 후보들 (큰 것부터) */
    private fun sizeCandidates(caps: MediaCodecInfo.VideoCapabilities?): List<Pair<Int, Int>> {
        var w = screen.width * scale
        var h = screen.height * scale
        val long = max(w, h)
        if (long > MAX_LONG_SIDE) {
            val f = MAX_LONG_SIDE / long
            w *= f
            h *= f
        }
        val wa = max(8, caps?.widthAlignment ?: 2)
        val ha = max(8, caps?.heightAlignment ?: 2)
        val out = ArrayList<Pair<Int, Int>>()
        var f = 1.0
        while (out.size < 5 && f > 0.2) {
            val cw = align((w * f).roundToInt(), wa)
            val ch = align((h * f).roundToInt(), ha)
            val ok = caps == null || caps.isSizeSupported(cw, ch) || caps.isSizeSupported(ch, cw)
            if (ok && out.none { it.first == cw && it.second == ch }) out.add(cw to ch)
            f *= 0.85
        }
        if (out.isEmpty()) out.add(align(w.roundToInt() / 2, 8) to align(h.roundToInt() / 2, 8))
        return out
    }

    /** tier 2 = 전체, 1 = KEY_PREPEND_HEADER_TO_SYNC_FRAMES 빼고 (일부 소프트웨어 인코더가 거부. SPS/PPS 는 Rust 가 붙인다), 0 = 최소 */
    private fun format(w: Int, h: Int, caps: MediaCodecInfo.CodecCapabilities?, tier: Int): MediaFormat =
        MediaFormat.createVideoFormat(MIME, w, h).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 10)
            setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, REPEAT_AFTER_US)
            if (tier == 0) return@apply
            val pls = caps?.profileLevels.orEmpty()
            // 브라우저 공통: Constrained Baseline (없으면 Baseline). 레벨은 그 프로파일의 최고 → 어떤 크기든 허용
            val pick = pls.filter { it.profile == MediaCodecInfo.CodecProfileLevel.AVCProfileConstrainedBaseline }.maxByOrNull { it.level }
                ?: pls.filter { it.profile == MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline }.maxByOrNull { it.level }
            if (pick != null) {
                setInteger(MediaFormat.KEY_PROFILE, pick.profile)
                setInteger(MediaFormat.KEY_LEVEL, pick.level)
            }
            if (caps?.encoderCapabilities?.isBitrateModeSupported(MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR) == true) {
                setInteger(MediaFormat.KEY_BITRATE_MODE, MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR)
            }
            setInteger(MediaFormat.KEY_PRIORITY, 0) // 실시간
            setInteger(MediaFormat.KEY_LATENCY, 1)
            if (Build.VERSION.SDK_INT >= 29) {
                setFloat(MediaFormat.KEY_MAX_FPS_TO_ENCODER, fps.toFloat())
                if (tier >= 2) setInteger(MediaFormat.KEY_PREPEND_HEADER_TO_SYNC_FRAMES, 1)
            }
        }

    /** 고른 인코더를 코어에 알림 → 접속한 쪽 통계·`/api/info` 의 media */
    private fun reportEncoder(info: MediaCodecInfo) {
        val hw = if (Build.VERSION.SDK_INT >= 29) info.isHardwareAccelerated
        else !info.name.startsWith("OMX.google.") && !info.name.startsWith("c2.android.")
        NativeAgent.event(JSONObject().put("ev", "media").put("videoEncoder", "MediaCodec ${info.name}").put("hardware", hw))
    }

    private fun encoders(): List<MediaCodecInfo> {
        val all = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.filter { info ->
            info.isEncoder && info.supportedTypes.any { it.equals(MIME, ignoreCase = true) }
        }
        fun hw(i: MediaCodecInfo) = if (Build.VERSION.SDK_INT >= 29) i.isHardwareAccelerated
        else !i.name.startsWith("OMX.google.") && !i.name.startsWith("c2.android.")
        return all.sortedBy { if (hw(it)) 0 else 1 }
    }

    /** 인코더 만들기 (콜백은 configure 전에). 하드웨어 → 소프트웨어, 전체 설정 → 최소 설정, 큰 크기 → 작은 크기 순으로 시도 */
    private fun createCodec(): MediaCodec? {
        for (info in encoders()) {
            val caps = try {
                info.getCapabilitiesForType(MIME)
            } catch (e: Exception) {
                null
            }
            for ((w, h) in sizeCandidates(caps?.videoCapabilities)) {
                for (tier in intArrayOf(2, 1, 0)) {
                    var c: MediaCodec? = null
                    try {
                        c = MediaCodec.createByCodecName(info.name)
                        c.setCallback(codecCallback, handler)
                        c.configure(format(w, h, caps, tier), null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                        encW = w
                        encH = h
                        Log.i(TAG, "인코더 ${info.name} ${w}x$h ${bitrate / 1000}kbps ${fps}fps (${arrayOf("최소", "헤더 반복 없이", "전체")[tier]} 설정)")
                        reportEncoder(info)
                        return c
                    } catch (e: Exception) {
                        Log.w(TAG, "인코더 ${info.name} ${w}x$h 실패: $e")
                        try {
                            c?.release()
                        } catch (_: Exception) {
                        }
                    }
                }
            }
        }
        return null
    }

    private fun startEncoder() {
        stopEncoder()
        screen = DeviceInfo.screen(ctx)
        if (projection == null && !slowAvailable()) {
            Log.w(TAG, "송출할 화면 없음 (화면 공유 동의·접근성 서비스 모두 없음)")
            onChanged()
            return
        }
        val c = createCodec()
        if (c == null) {
            lastError = "H.264 인코더를 만들 수 없습니다"
            NativeAgent.log("error", lastError!!)
            onChanged()
            return
        }
        try {
            val s = c.createInputSurface()
            c.start()
            codec = c
            surface = s
            lastError = null
        } catch (e: Exception) {
            Log.e(TAG, "인코더 시작 실패", e)
            lastError = "인코더 시작 실패: ${e.message}"
            try {
                c.release()
            } catch (_: Exception) {
            }
            onChanged()
            return
        }
        NativeAgent.nativeEncoderReset()
        lastOutputAt = SystemClock.elapsedRealtime()
        val d = vd
        if (projection != null && d != null) {
            try {
                d.resize(encW, encH, screen.dpi)
                d.surface = surface
            } catch (e: Exception) {
                Log.e(TAG, "VirtualDisplay 연결 실패", e)
            }
        } else {
            slowRunning = true
            handler.removeCallbacks(slowTick)
            handler.post(slowTick)
        }
        NativeAgent.log("info", "송출: ${encW}x$encH ${if (projection != null) "화면 공유" else "저속(접근성 스크린샷)"}")
        onChanged()
    }

    private fun stopEncoder() {
        slowRunning = false
        handler.removeCallbacks(slowTick)
        try {
            vd?.surface = null
        } catch (_: Exception) {
        }
        val c = codec
        codec = null
        if (c != null) {
            try {
                c.stop()
            } catch (_: Exception) {
            }
            try {
                c.release()
            } catch (_: Exception) {
            }
        }
        surface?.release()
        surface = null
    }

    private val codecCallback = object : MediaCodec.Callback() {
        override fun onInputBufferAvailable(c: MediaCodec, index: Int) {}

        override fun onOutputBufferAvailable(c: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
            if (c !== codec) {
                try {
                    c.releaseOutputBuffer(index, false)
                } catch (_: Exception) {
                }
                return
            }
            try {
                if (info.size > 0) {
                    val buf = c.getOutputBuffer(index)
                    if (buf != null) push(buf, info.offset, info.size, info.flags, info.presentationTimeUs)
                }
                lastOutputAt = SystemClock.elapsedRealtime()
                c.releaseOutputBuffer(index, false)
            } catch (e: IllegalStateException) {
                // 인코더를 막 멈춤
            }
        }

        override fun onError(c: MediaCodec, e: MediaCodec.CodecException) {
            Log.e(TAG, "인코더 오류", e)
            if (c !== codec) return
            lastError = "인코더 오류: ${e.diagnosticInfo}"
            NativeAgent.log("error", lastError!!)
            stopEncoder()
            if (streaming) handler.postDelayed({ if (streaming && codec == null) startEncoder() }, 500)
        }

        override fun onOutputFormatChanged(c: MediaCodec, format: MediaFormat) {
            // SPS/PPS 는 보통 CODEC_CONFIG 버퍼로도 오지만, 형식에만 있는 기기를 위해 여기서도 넘긴다
            val parts = listOf("csd-0", "csd-1").mapNotNull { format.getByteBuffer(it) }
            if (parts.isEmpty()) return
            val total = parts.sumOf { it.remaining() }
            val b = ByteBuffer.allocateDirect(total)
            parts.forEach { b.put(it.duplicate()) }
            NativeAgent.nativePushFrame(b, 0, total, MediaCodec.BUFFER_FLAG_CODEC_CONFIG, 0, encW, encH)
        }
    }

    private fun push(buf: ByteBuffer, offset: Int, size: Int, flags: Int, pts: Long) {
        if (buf.isDirect) {
            NativeAgent.nativePushFrame(buf, offset, size, flags, pts, encW, encH)
            return
        }
        var d = directCopy
        if (d == null || d.capacity() < size) {
            d = ByteBuffer.allocateDirect(max(size, 256 * 1024))
            directCopy = d
        }
        d!!.clear()
        val src = buf.duplicate()
        src.limit(offset + size)
        src.position(offset)
        d.put(src)
        NativeAgent.nativePushFrame(d, 0, size, flags, pts, encW, encH)
    }

    private val watchdog: Runnable = object : Runnable {
        override fun run() {
            if (!streaming) return
            val idle = SystemClock.elapsedRealtime() - lastOutputAt
            if (codec != null && !slowRunning && idle > STALL_MS) {
                Log.w(TAG, "인코더 출력이 ${idle}ms 없음 → 다시 만들기")
                startEncoder()
            } else if (codec == null && (projection != null || slowAvailable())) {
                startEncoder()
            }
            handler.postDelayed(this, WATCHDOG_MS)
        }
    }

    // ── 저속 모드 (접근성 스크린샷) ──────────────────────────

    private val paint = Paint(Paint.FILTER_BITMAP_FLAG)

    private val slowTick: Runnable = object : Runnable {
        override fun run() {
            if (!slowRunning || projection != null || codec == null) return
            val svc = InputService.instance
            if (svc == null) {
                // 접근성 서비스가 꺼짐 → 송출할 것이 없음
                stopEncoder()
                onChanged()
                return
            }
            // 콜백은 메인 스레드: 비트맵이 유효한 동안 바로 인코더 Surface 에 그린다 (Surface 는 스레드 안전)
            svc.takeShot { bmp ->
                val s = surface
                if (bmp != null && s != null && slowRunning) {
                    try {
                        val canvas = s.lockHardwareCanvas()
                        try {
                            canvas.drawBitmap(bmp, null, Rect(0, 0, encW, encH), paint)
                        } finally {
                            s.unlockCanvasAndPost(canvas)
                        }
                    } catch (e: Exception) {
                        Log.w(TAG, "저속 화면 그리기 실패: $e")
                    }
                }
            }
            handler.postDelayed(this, SLOW_INTERVAL_MS)
        }
    }

    // ── 스크린샷 ────────────────────────────────────────────

    fun screenshot(req: Long, scaleReq: Double, jpeg: Boolean, quality: Int) {
        val s = DeviceInfo.screen(ctx)
        val svc = InputService.instance
        if (Build.VERSION.SDK_INT >= 30 && svc != null) {
            svc.takeShot { bmp ->
                if (bmp == null) {
                    handler.post {
                        if (!imageReaderShot(req, scaleReq, jpeg, quality, s)) reply(req, null, jpeg, 0, 0, s, "접근성 스크린샷 실패")
                    }
                } else {
                    val soft = try {
                        bmp.copy(Bitmap.Config.ARGB_8888, false)
                    } catch (e: Exception) {
                        null
                    }
                    if (soft == null) reply(req, null, jpeg, 0, 0, s, "스크린샷 변환 실패") else encodeAndReply(req, soft, scaleReq, jpeg, quality, s)
                }
            }
            return
        }
        if (!imageReaderShot(req, scaleReq, jpeg, quality, s)) {
            reply(req, null, jpeg, 0, 0, s, "화면을 찍을 수 없습니다 — 폰에서 화면 공유를 허용하거나 접근성 서비스(TailDesk 원격 조작)를 켜세요")
        }
    }

    /** VirtualDisplay 에 ImageReader 를 잠깐 붙여 한 장. 공유가 없거나 이미 찍는 중이면 false */
    private fun imageReaderShot(req: Long, scaleReq: Double, jpeg: Boolean, quality: Int, s: DeviceInfo.Screen): Boolean {
        val d = vd ?: return false
        if (shotBusy) return false
        shotBusy = true
        val reader = ImageReader.newInstance(s.width, s.height, PixelFormat.RGBA_8888, 2)
        var done = false
        fun restore() {
            try {
                if (streaming && codec != null) {
                    d.resize(encW, encH, s.dpi)
                    d.surface = surface
                    requestKeyFrame()
                } else {
                    d.surface = null
                }
            } catch (_: Exception) {
            }
            reader.close()
            shotBusy = false
        }
        val timeout = Runnable {
            if (!done) {
                done = true
                restore()
                reply(req, null, jpeg, 0, 0, s, "화면에서 새 그림이 오지 않았습니다 (2초)")
            }
        }
        reader.setOnImageAvailableListener({ r ->
            if (done) return@setOnImageAvailableListener
            val img = try {
                r.acquireLatestImage()
            } catch (e: Exception) {
                null
            } ?: return@setOnImageAvailableListener
            done = true
            handler.removeCallbacks(timeout)
            val bmp = try {
                val plane = img.planes[0]
                val full = Bitmap.createBitmap(plane.rowStride / plane.pixelStride, img.height, Bitmap.Config.ARGB_8888)
                full.copyPixelsFromBuffer(plane.buffer)
                if (full.width == img.width) full else Bitmap.createBitmap(full, 0, 0, img.width, img.height)
            } catch (e: Exception) {
                null
            } finally {
                img.close()
            }
            restore()
            if (bmp == null) reply(req, null, jpeg, 0, 0, s, "스크린샷 변환 실패") else encodeAndReply(req, bmp, scaleReq, jpeg, quality, s)
        }, handler)
        try {
            d.resize(s.width, s.height, s.dpi)
            d.surface = reader.surface
        } catch (e: Exception) {
            done = true
            restore()
            return false
        }
        handler.postDelayed(timeout, 2000)
        return true
    }

    private fun encodeAndReply(req: Long, bmp: Bitmap, scaleReq: Double, jpeg: Boolean, quality: Int, s: DeviceInfo.Screen) {
        shotExec.execute {
            try {
                val f = if (scaleReq.isFinite()) scaleReq.coerceIn(0.05, 1.0) else 1.0
                val tw = max(1, (s.width * f).roundToInt())
                val th = max(1, (s.height * f).roundToInt())
                val out = if (tw == bmp.width && th == bmp.height) bmp else Bitmap.createScaledBitmap(bmp, tw, th, true)
                val bos = ByteArrayOutputStream(256 * 1024)
                out.compress(if (jpeg) Bitmap.CompressFormat.JPEG else Bitmap.CompressFormat.PNG, quality.coerceIn(1, 100), bos)
                reply(req, bos.toByteArray(), jpeg, out.width, out.height, s, null)
            } catch (e: Exception) {
                reply(req, null, jpeg, 0, 0, s, "스크린샷 인코딩 실패: ${e.message}")
            }
        }
    }

    private fun reply(req: Long, data: ByteArray?, jpeg: Boolean, w: Int, h: Int, s: DeviceInfo.Screen, error: String?) {
        NativeAgent.nativeScreenshot(req, data, jpeg, w, h, s.width, s.height, error)
    }

    /** 모두 정리 (에이전트 끄기) */
    fun release() {
        streaming = false
        handler.removeCallbacks(watchdog)
        stopEncoder()
        releaseProjection()
        shotExec.shutdown()
    }
}

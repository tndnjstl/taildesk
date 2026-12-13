package com.tndnjstl.taildesk

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.util.Base64
import android.util.Log
import android.webkit.MimeTypeMap
import android.widget.Toast
import org.json.JSONObject
import java.io.BufferedOutputStream
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.OutputStream
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong

/**
 * 웹 클라이언트가 내려받은 파일(원격 파일 관리자, 세션 녹화, 클립보드 이미지)을 휴대폰 '다운로드' 폴더에 저장한다.
 *
 * WebView 는 `blob:` 다운로드(`<a download>`)를 스스로 저장하지 못하므로, JS 다리가 Blob 을 조각(base64)으로 넘기고
 * 여기서 바로 흘려 쓴다 → 큰 파일도 메모리에 다 모으지 않는다.
 * - 안드로이드 10+: MediaStore.Downloads (권한 필요 없음). 쓰는 동안은 IS_PENDING 으로 숨겨 둔다.
 * - 안드로이드 8~9: 앱 전용 다운로드 폴더 (Android/data/<패키지>/files/Download, 권한 필요 없음).
 */
class DownloadSaver(context: Context) {

    companion object {
        private const val TAG = "TailDesk"
    }

    private class Out(val uri: Uri?, val file: File?, val stream: OutputStream, val name: String) {
        var bytes = 0L
    }

    private val ctx = context.applicationContext
    private val outs = ConcurrentHashMap<String, Out>()
    private val seq = AtomicLong()
    private val main = Handler(Looper.getMainLooper())

    private fun toast(msg: String, long: Boolean = false) {
        main.post { Toast.makeText(ctx, msg, if (long) Toast.LENGTH_LONG else Toast.LENGTH_SHORT).show() }
    }

    private fun cleanName(raw: String): String {
        val s = raw.replace(Regex("[\\\\/:*?\"<>|\\u0000-\\u001f]"), "_").trim().trimStart('.')
        return s.ifEmpty { "TailDesk 파일" }.take(200)
    }

    private fun mimeFor(name: String, raw: String): String {
        val m = raw.substringBefore(';').trim()
        if (m.isNotEmpty() && m != "application/octet-stream") return m
        val ext = name.substringAfterLast('.', "").lowercase()
        return MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext) ?: "application/octet-stream"
    }

    private fun uniqueFile(dir: File, name: String): File {
        var f = File(dir, name)
        if (!f.exists()) return f
        val base = name.substringBeforeLast('.', name)
        val ext = if (name.contains('.')) "." + name.substringAfterLast('.') else ""
        var i = 1
        while (f.exists()) f = File(dir, "$base ($i)$ext").also { i++ }
        return f
    }

    /** 저장 시작. 실패하면 null (토스트로 알림) */
    fun begin(rawName: String, rawMime: String): String? {
        val name = cleanName(rawName)
        val mime = mimeFor(name, rawMime)
        return try {
            val out = if (Build.VERSION.SDK_INT >= 29) {
                val cr = ctx.contentResolver
                val cv = ContentValues().apply {
                    put(MediaStore.MediaColumns.DISPLAY_NAME, name)
                    put(MediaStore.MediaColumns.MIME_TYPE, mime)
                    put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS)
                    put(MediaStore.MediaColumns.IS_PENDING, 1)
                }
                val uri = cr.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, cv) ?: throw IOException("다운로드 폴더에 항목을 만들지 못했습니다")
                val os = try {
                    cr.openOutputStream(uri, "w")
                } catch (e: Exception) {
                    null
                } ?: run {
                    cr.delete(uri, null, null)
                    throw IOException("다운로드 폴더 파일을 열지 못했습니다")
                }
                Out(uri, null, BufferedOutputStream(os, 256 * 1024), name)
            } else {
                val dir = ctx.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: File(ctx.filesDir, "Download")
                dir.mkdirs()
                val f = uniqueFile(dir, name)
                Out(null, f, BufferedOutputStream(FileOutputStream(f), 256 * 1024), f.name)
            }
            val id = "s" + seq.incrementAndGet()
            outs[id] = out
            id
        } catch (e: Exception) {
            Log.w(TAG, "저장 시작 실패 ($name)", e)
            toast("파일을 저장하지 못했습니다: ${e.message}", long = true)
            null
        }
    }

    /** base64 조각 하나 쓰기 */
    fun write(id: String, b64: String): Boolean {
        val o = outs[id] ?: return false
        return try {
            val bytes = Base64.decode(b64, Base64.DEFAULT)
            o.stream.write(bytes)
            o.bytes += bytes.size
            true
        } catch (e: Exception) {
            Log.w(TAG, "저장 쓰기 실패 (${o.name})", e)
            false
        }
    }

    /** 끝: 파일을 보이게 하고 "다운로드 폴더에 저장됨" 토스트. 결과 = {ok, name, bytes} 또는 {ok:false, error} */
    fun end(id: String, rawName: String): JSONObject {
        val o = outs.remove(id) ?: return JSONObject().put("ok", false).put("error", "모르는 저장 작업입니다")
        return try {
            o.stream.close()
            var finalName = o.name
            if (o.uri != null) {
                val cv = ContentValues().apply {
                    put(MediaStore.MediaColumns.IS_PENDING, 0)
                    if (rawName.isNotBlank()) {
                        val n = cleanName(rawName)
                        if (n != o.name) put(MediaStore.MediaColumns.DISPLAY_NAME, n)
                    }
                }
                ctx.contentResolver.update(o.uri, cv, null, null)
                // 같은 이름이 있으면 MediaStore 가 "이름 (1).확장자" 로 바꾼다 → 실제 이름
                ctx.contentResolver.query(o.uri, arrayOf(MediaStore.MediaColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                    if (c.moveToFirst()) c.getString(0)?.let { finalName = it }
                }
                toast("다운로드 폴더에 저장됨: $finalName", long = true)
            } else if (o.file != null) {
                var f: File = o.file
                if (rawName.isNotBlank() && cleanName(rawName) != f.name) {
                    val t = uniqueFile(f.parentFile ?: f, cleanName(rawName))
                    if (f.renameTo(t)) f = t
                }
                finalName = f.name
                toast("앱 다운로드 폴더에 저장됨: ${f.absolutePath}", long = true)
            }
            JSONObject().put("ok", true).put("name", finalName).put("bytes", o.bytes)
        } catch (e: Exception) {
            Log.w(TAG, "저장 마무리 실패 (${o.name})", e)
            discard(o)
            toast("파일을 저장하지 못했습니다: ${e.message}", long = true)
            JSONObject().put("ok", false).put("error", e.message ?: e.toString())
        }
    }

    /** 취소·실패: 쓰던 파일 지우기 */
    fun abort(id: String) {
        outs.remove(id)?.let { discard(it) }
    }

    private fun discard(o: Out) {
        try {
            o.stream.close()
        } catch (_: Exception) {
        }
        try {
            if (o.uri != null) ctx.contentResolver.delete(o.uri, null, null)
            o.file?.delete()
        } catch (e: Exception) {
            Log.w(TAG, "쓰던 파일 지우기 실패", e)
        }
    }

    /** `data:` URL 다운로드 (DownloadListener) */
    fun saveDataUrl(url: String, name: String) {
        Thread({
            try {
                val comma = url.indexOf(',')
                if (comma < 0) throw IOException("잘못된 data URL")
                val meta = url.substring(5, comma)
                val payload = url.substring(comma + 1)
                val bytes = if (meta.endsWith(";base64")) Base64.decode(payload, Base64.DEFAULT) else Uri.decode(payload).toByteArray()
                val id = begin(name, meta.substringBefore(';')) ?: return@Thread
                val o = outs[id] ?: return@Thread
                o.stream.write(bytes)
                o.bytes += bytes.size
                end(id, "")
            } catch (e: Exception) {
                Log.w(TAG, "data URL 저장 실패", e)
                toast("파일을 저장하지 못했습니다: ${e.message}", long = true)
            }
        }, "td-save").start()
    }

    fun failed(msg: String) {
        toast("파일을 저장하지 못했습니다: $msg", long = true)
    }

    /** 액티비티가 사라질 때 끝나지 않은 저장 정리 */
    fun abortAll() {
        for (id in outs.keys.toList()) abort(id)
    }
}

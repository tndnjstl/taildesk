package com.tndnjstl.taildesk.agent

import android.app.Activity
import android.content.Intent
import android.media.projection.MediaProjectionConfig
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.widget.Toast

/**
 * 화면 공유(MediaProjection) 동의 창을 띄우고 결과를 [AgentService] 에 넘기는 투명 화면.
 * 안드로이드 14+ 는 '전체 화면'만 고를 수 있게 한다 (앱 하나만 공유하면 원격 조작이 안 맞음).
 * 동의는 한 번 쓰면 끝이라 재부팅·화면 잠금(안드로이드 15 일부)·사용자 중지 뒤엔 다시 받아야 한다.
 */
class ProjectionRequestActivity : Activity() {
    companion object {
        private const val REQ = 3001
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState != null) return // 회전 등으로 다시 만들어짐 → 결과만 기다림
        if (AgentService.hasProjection) {
            finish()
            return
        }
        val mpm = getSystemService(MediaProjectionManager::class.java)
        val i = if (Build.VERSION.SDK_INT >= 34) {
            mpm.createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay())
        } else {
            mpm.createScreenCaptureIntent()
        }
        try {
            @Suppress("DEPRECATION")
            startActivityForResult(i, REQ)
        } catch (e: Exception) {
            Log.e("TailDeskAgent", "화면 공유 동의 창을 열 수 없음", e)
            Toast.makeText(this, "화면 공유 동의 창을 열 수 없습니다", Toast.LENGTH_LONG).show()
            finish()
        }
    }

    @Deprecated("startActivityForResult 결과")
    @Suppress("OVERRIDE_DEPRECATION")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        if (requestCode != REQ) {
            super.onActivityResult(requestCode, resultCode, data)
            return
        }
        if (resultCode == RESULT_OK && data != null) {
            AgentService.giveProjection(this, resultCode, data)
        } else {
            val msg = if (InputService.instance != null) "화면 공유를 허용하지 않았습니다 — 원격에서는 저속 화면(초당 약 2장)만 보입니다"
            else "화면 공유를 허용하지 않았습니다 — 원격에서 화면이 보이지 않습니다"
            Toast.makeText(this, msg, Toast.LENGTH_LONG).show()
        }
        finish()
    }
}

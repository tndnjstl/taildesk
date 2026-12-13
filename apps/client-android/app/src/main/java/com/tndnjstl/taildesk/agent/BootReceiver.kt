package com.tndnjstl.taildesk.agent

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log

/**
 * 부팅 뒤 자동 시작(선택) / 앱 업데이트 뒤 다시 켜기.
 * 부팅 직후엔 화면 공유 동의가 없으므로 서비스는 '대기 + 저속 화면(접근성)'으로 뜨고, 알림에 [화면 공유 허용]이 나온다.
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(ctx: Context, intent: Intent) {
        val start = when (intent.action) {
            Intent.ACTION_BOOT_COMPLETED -> AgentPrefs.enabled(ctx) && AgentPrefs.autostart(ctx)
            Intent.ACTION_MY_PACKAGE_REPLACED -> AgentPrefs.enabled(ctx)
            else -> false
        }
        if (start) {
            Log.i("TailDeskAgent", "${intent.action} → 에이전트 켜기")
            AgentService.start(ctx)
        }
    }
}

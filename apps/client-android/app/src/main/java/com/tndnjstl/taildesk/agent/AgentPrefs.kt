package com.tndnjstl.taildesk.agent

import android.content.Context
import android.content.SharedPreferences

/** 에이전트 설정 (앱 저장소 taildesk_agent.xml) */
object AgentPrefs {
    private const val FILE = "taildesk_agent"
    const val DEFAULT_PORT = 47800

    private fun p(ctx: Context): SharedPreferences = ctx.getSharedPreferences(FILE, Context.MODE_PRIVATE)

    /** 사용자가 '이 폰 원격 허용'을 켰다 (서비스가 죽어도 다시 켤 대상) */
    fun enabled(ctx: Context) = p(ctx).getBoolean("enabled", false)
    fun setEnabled(ctx: Context, on: Boolean) = p(ctx).edit().putBoolean("enabled", on).apply()

    /** 부팅 뒤 자동 시작 (선택) */
    fun autostart(ctx: Context) = p(ctx).getBoolean("autostart", false)
    fun setAutostart(ctx: Context, on: Boolean) = p(ctx).edit().putBoolean("autostart", on).apply()

    /** 원격 시청자가 붙었는데 화면 공유 허용이 없으면 폰에 허용 창을 자동으로 띄우기 */
    fun askProjectionOnConnect(ctx: Context) = p(ctx).getBoolean("askProjection", true)
    fun setAskProjectionOnConnect(ctx: Context, on: Boolean) = p(ctx).edit().putBoolean("askProjection", on).apply()

    fun port(ctx: Context) = p(ctx).getInt("port", DEFAULT_PORT)

    /** 개발용: 테일넷이 아닌 주소도 허용 (adb 로만 켤 수 있음) */
    fun allowAnyIp(ctx: Context) = p(ctx).getBoolean("allowAnyIp", false)
    fun setAllowAnyIp(ctx: Context, on: Boolean) = p(ctx).edit().putBoolean("allowAnyIp", on).apply()

    /** 개발용(디버그 빌드만): TailDesk 서버 주소 덮어쓰기. "" = 서버 끔, null = 기본 서버 */
    fun serverOverride(ctx: Context): String? = p(ctx).getString("serverOverride", null)
    fun setServerOverride(ctx: Context, v: String?) = p(ctx).edit().apply { if (v == null) remove("serverOverride") else putString("serverOverride", v) }.apply()

    /** 마지막으로 알아낸 테일넷 기기 이름 (역방향 DNS 실패 때 씀) */
    fun tailnetName(ctx: Context): String? = p(ctx).getString("tailnetName", null)
    fun setTailnetName(ctx: Context, name: String) = p(ctx).edit().putString("tailnetName", name).apply()
}

package com.tndnjstl.taildesk

import android.annotation.SuppressLint
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.graphics.Bitmap
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.inputmethod.InputMethodManager
import android.webkit.ConsoleMessage
import android.webkit.JavascriptInterface
import android.webkit.PermissionRequest
import android.webkit.RenderProcessGoneDetail
import android.webkit.URLUtil
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import android.widget.TextView
import android.window.OnBackInvokedCallback
import android.window.OnBackInvokedDispatcher
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.webkit.WebViewAssetLoader
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import com.tndnjstl.taildesk.agent.AgentActivity
import com.tndnjstl.taildesk.agent.AgentPrefs
import com.tndnjstl.taildesk.agent.NativeAgent
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit

/**
 * TailDesk 안드로이드 클라이언트: 웹 클라이언트(client/dist, assets 에 번들)를 WebView 로 띄운다.
 *
 * - https://appassets.androidplatform.net/assets/index.html (WebViewAssetLoader)
 * - 테일넷 에이전트에 http/ws 로 접속 → 혼합 콘텐츠 허용 + 평문 허용
 * - window.taildeskNative (docs/PROTOCOL.md 5장): addJavascriptInterface + Promise 로 감싼 JS 주입
 * - 뷰어(#/view/…)일 때 몰입형 전체 화면 + 화면 켜짐 유지
 * - 뒤로 가기: 뷰어면 웹 history back, 대시보드면 종료
 * - 대시보드 오른쪽 아래 '이 폰 원격' 칩 → AgentActivity (이 폰을 원격으로 열어 주는 에이전트 설정)
 * - 내려받기(blob:/data:): WebView 가 스스로 저장하지 못하므로 JS 다리로 조각을 받아 '다운로드' 폴더에 저장 (DownloadSaver)
 *
 * adb 로 시험할 때 쓸 수 있는 인텐트 값:
 *   --es seedHosts "hp-windows,100.126.63.121"   기본 호스트 목록 바꾸기 (저장됨, "default" 면 기본값으로)
 *   --es route "#/view/100.127.226.94:47810"      시작 화면
 */
class MainActivity : Activity() {

    companion object {
        /** 연결 유지 알림의 [연결 끊기] */
        const val ACTION_DISCONNECT = "com.tndnjstl.taildesk.DISCONNECT"
        private const val REQ_NOTIFY = 1002
        private const val TAG = "TailDesk"
        private const val APP_HOST = "appassets.androidplatform.net"
        private const val START_URL = "https://$APP_HOST/assets/index.html"
        private const val PREFS = "taildesk"
        private const val KEY_SEEDS = "seedHosts"
        private const val REQ_FILE = 1001
        private const val BG = 0xFF0B0D12.toInt()
        private val DEFAULT_SEEDS = listOf(
            "hp-windows", "100.126.63.121",
            "macbook-pro", "100.127.226.94",
            "macmini", "100.65.72.73",
        )

        /** window.taildeskNative — 동기 자바 메서드를 Promise 모양으로 감싼다 */
        private val BRIDGE_JS = """
            (function () {
              "use strict";
              if (window.taildeskNative || !window.TaildeskAndroid) return;
              var A = window.TaildeskAndroid;
              function call(f) {
                return new Promise(function (resolve, reject) { try { resolve(f()); } catch (e) { reject(e); } });
              }
              // ── 파일 저장: Blob 을 1MB 조각(base64)으로 네이티브에 넘겨 '다운로드' 폴더에 바로 흘려 쓴다 ──
              var PIECE = 1024 * 1024;
              function b64(blob) {
                return new Promise(function (resolve, reject) {
                  var r = new FileReader();
                  r.onload = function () { var s = String(r.result); resolve(s.substring(s.indexOf(",") + 1)); };
                  r.onerror = function () { reject(r.error || new Error("읽기 실패")); };
                  r.readAsDataURL(blob);
                });
              }
              function saveStream(name, mime) {
                var id = A.saveBegin(String(name || ""), String(mime || ""));
                if (!id) throw new Error("다운로드 폴더에 파일을 만들지 못했습니다");
                var chain = Promise.resolve();
                var failed = null;
                var closed = false;
                function writeBlob(blob) {
                  var off = 0;
                  function next() {
                    if (off >= blob.size) return Promise.resolve();
                    var part = blob.slice(off, off + PIECE);
                    off += PIECE;
                    return b64(part).then(function (s) {
                      if (!A.saveWrite(id, s)) throw new Error("다운로드 폴더에 쓰지 못했습니다");
                      return next();
                    });
                  }
                  return next();
                }
                return {
                  write: function (data) {
                    var blob = data instanceof Blob ? data : new Blob([data]);
                    chain = chain.then(function () {
                      if (failed) throw failed;
                      return writeBlob(blob);
                    }).catch(function (e) { failed = failed || e; throw e; });
                    return chain;
                  },
                  close: function (finalName) {
                    return chain.then(function () {
                      closed = true;
                      var r = JSON.parse(A.saveEnd(id, String(finalName || "")));
                      if (!r.ok) throw new Error(r.error || "저장 실패");
                      return String(r.name);
                    });
                  },
                  abort: function () {
                    return chain.catch(function () {}).then(function () { if (!closed) { closed = true; A.saveAbort(id); } });
                  }
                };
              }
              function failed(e) { A.saveFailed(String((e && e.message) || e)); }
              // 파일 만들기·마무리 실패는 네이티브가 토스트로 알리고, 쓰기·읽기 실패는 여기서 알린다
              function saveBlob(blob, name) {
                var s;
                try { s = saveStream(name, blob.type); } catch (e) { return Promise.reject(e); }
                return s.write(blob).then(function () { return s.close(name); }, function (e) { s.abort(); failed(e); throw e; });
              }
              function saveUrl(url, name) {
                return fetch(url).then(function (r) { return r.blob(); }, function (e) { failed(e); throw e; })
                  .then(function (b) { return saveBlob(b, name); });
              }
              // 페이지가 직접 <a download href="blob:…"> 를 누르는 경우도 가로채 저장
              document.addEventListener("click", function (e) {
                var t = e.target;
                var a = t && t.closest ? t.closest("a[download]") : null;
                if (!a || !/^(blob|data):/.test(a.href)) return;
                e.preventDefault();
                saveUrl(a.href, a.getAttribute("download") || "").catch(function () {});
              }, true);
              window.taildeskNative = {
                platform: "android",
                app: "android-app",
                peers: function () { return Promise.resolve(null); },
                seedHosts: function () { return call(function () { return JSON.parse(A.seedHosts()); }); },
                clipboardRead: function () { return call(function () { return String(A.clipboardRead()); }); },
                clipboardWrite: function (text) {
                  return call(function () { A.clipboardWrite(text == null ? "" : String(text)); });
                },
                // 파일 저장 ('다운로드' 폴더): saveStream 은 조각을 흘려 쓰고, saveBlob/saveUrl 은 한 번에
                saveStream: saveStream,
                saveBlob: saveBlob,
                saveUrl: saveUrl,
                // 소프트 키보드: 웹이 숨은 입력칸에 focus() 한 뒤 부르면 확실히 뜬다 (WebView 포커스 + InputMethodManager)
                keyboard: {
                  show: function () { return call(function () { A.showKeyboard(); }); },
                  hide: function () { return call(function () { A.hideKeyboard(); }); }
                },
                // 이 폰 원격 허용 (안드로이드 에이전트): 상태 조회와 설정 화면 열기
                agent: {
                  status: function () { return call(function () { return JSON.parse(A.agentStatus()); }); },
                  open: function () { return call(function () { A.openAgentSettings(); }); }
                }
              };
            })();
        """.trimIndent()
    }

    private lateinit var root: FrameLayout
    private lateinit var webView: WebView
    private lateinit var assetLoader: WebViewAssetLoader
    private var documentStartScript = false
    private var customView: View? = null
    private var customViewCallback: WebChromeClient.CustomViewCallback? = null
    private var fileCallback: ValueCallback<Array<Uri>>? = null
    private var inViewer = false
    private var startRoute = ""
    private var backCallback: Any? = null
    private val main = Handler(Looper.getMainLooper())
    private lateinit var agentChip: TextView
    private lateinit var saver: DownloadSaver
    private var imeVisible = false

    // ── 수명 ────────────────────────────────────────────────

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        handleIntent(intent)

        WindowCompat.setDecorFitsSystemWindows(window, false)
        if (Build.VERSION.SDK_INT >= 28) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }

        root = FrameLayout(this).apply { setBackgroundColor(BG) }
        setContentView(root)
        // 시스템 바·노치·소프트 키보드만큼 안쪽 여백 → 키보드가 뜨면 웹뷰가 줄어든다 (adjustResize 역할)
        ViewCompat.setOnApplyWindowInsetsListener(root) { v, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            val ime = insets.getInsets(WindowInsetsCompat.Type.ime())
            v.setPadding(bars.left, bars.top, bars.right, maxOf(bars.bottom, ime.bottom))
            imeVisible = insets.isVisible(WindowInsetsCompat.Type.ime())
            updateAgentChip()
            WindowInsetsCompat.CONSUMED
        }

        WebView.setWebContentsDebuggingEnabled((applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0)
        saver = DownloadSaver(this)
        createWebView()
        createAgentChip()
        registerBack()
        loadStart()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (intent.action == ACTION_DISCONNECT) {
            // 뷰어를 떠나면 웹 클라이언트가 세션을 정리(bye)하고, onUrlChanged 가 연결 유지 서비스를 끈다
            webView.evaluateJavascript("location.hash = '#/'", null)
            KeepAliveService.stop(this)
            return
        }
        setIntent(intent)
        val hadRoute = handleIntent(intent)
        if (hadRoute) loadStart()
    }

    override fun onResume() {
        super.onResume()
        webView.onResume()
        if (inViewer) applyViewerMode()
        // 다른 화면(설정·파일 선택)에서 돌아와도 웹뷰가 포커스를 가져야 웹의 입력칸 focus() 로 키보드가 뜬다
        if (customView == null) webView.requestFocus()
        main.post(chipTicker)
    }

    override fun onPause() {
        main.removeCallbacks(chipTicker)
        webView.onPause()
        super.onPause()
    }

    override fun onDestroy() {
        if (Build.VERSION.SDK_INT >= 33) {
            (backCallback as? OnBackInvokedCallback)?.let { onBackInvokedDispatcher.unregisterOnBackInvokedCallback(it) }
        }
        KeepAliveService.stop(this)
        saver.abortAll()
        root.removeView(webView)
        webView.destroy()
        super.onDestroy()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus && inViewer) applyViewerMode()
    }

    /** 인텐트 값 처리. 시작 화면(route)이 있으면 true */
    private fun handleIntent(intent: Intent?): Boolean {
        intent ?: return false
        intent.getStringExtra("seedHosts")?.let { s ->
            val prefs = getSharedPreferences(PREFS, MODE_PRIVATE).edit()
            if (s.isBlank() || s == "default") prefs.remove(KEY_SEEDS)
            else prefs.putString(KEY_SEEDS, JSONArray(s.split(',').map { it.trim() }.filter { it.isNotEmpty() }).toString())
            prefs.apply()
        }
        val route = intent.getStringExtra("route") ?: return false
        startRoute = if (route.isEmpty() || route.startsWith("#")) route else "#$route"
        return true
    }

    // ── 웹뷰 ────────────────────────────────────────────────

    @SuppressLint("SetJavaScriptEnabled")
    private fun createWebView() {
        webView = WebView(this)
        // 앱이 백그라운드여도 웹뷰 렌더러 프로세스를 중요하게 유지 (원격 연결이 렌더러 안에서 돈다)
        webView.setRendererPriorityPolicy(WebView.RENDERER_PRIORITY_IMPORTANT, false)
        root.addView(webView, 0, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        webView.setBackgroundColor(BG)
        webView.isFocusable = true
        webView.isFocusableInTouchMode = true
        webView.requestFocus()
        webView.overScrollMode = View.OVER_SCROLL_NEVER
        webView.isHorizontalScrollBarEnabled = false
        webView.isVerticalScrollBarEnabled = false

        with(webView.settings) {
            javaScriptEnabled = true
            domStorageEnabled = true
            mediaPlaybackRequiresUserGesture = false
            mixedContentMode = WebSettings.MIXED_CONTENT_ALWAYS_ALLOW
            // 확대·축소는 웹 클라이언트가 처리
            setSupportZoom(false)
            builtInZoomControls = false
            displayZoomControls = false
            useWideViewPort = true
            loadWithOverviewMode = false
            textZoom = 100
            allowFileAccess = false
            allowContentAccess = false
            javaScriptCanOpenWindowsAutomatically = false
            setSupportMultipleWindows(false)
        }

        assetLoader = WebViewAssetLoader.Builder()
            .setDomain(APP_HOST)
            .addPathHandler("/assets/", WebViewAssetLoader.AssetsPathHandler(this))
            .build()

        webView.addJavascriptInterface(Bridge(), "TaildeskAndroid")
        documentStartScript = WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)
        if (documentStartScript) {
            WebViewCompat.addDocumentStartJavaScript(webView, BRIDGE_JS, setOf("https://$APP_HOST"))
        }

        webView.webViewClient = object : WebViewClient() {
            override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? =
                assetLoader.shouldInterceptRequest(request.url)

            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                val url = request.url
                if (url.host == APP_HOST || !request.isForMainFrame) return false
                openExternal(url)
                return true
            }

            override fun onPageStarted(view: WebView, url: String?, favicon: Bitmap?) {
                // 문서 시작 스크립트를 못 쓰는 오래된 WebView 용 (중복 실행은 스크립트가 막는다)
                view.evaluateJavascript(BRIDGE_JS, null)
                onUrlChanged(url)
            }

            override fun onPageFinished(view: WebView, url: String?) {
                view.evaluateJavascript(BRIDGE_JS, null)
                onUrlChanged(url)
            }

            override fun doUpdateVisitedHistory(view: WebView, url: String?, isReload: Boolean) {
                onUrlChanged(url)
            }

            override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                Log.w(TAG, "렌더러 종료 (crash=${detail.didCrash()}) → 웹뷰 다시 만들기")
                root.removeView(webView)
                webView.destroy()
                createWebView()
                loadStart()
                return true
            }
        }

        // <a download> 등 내려받기: blob: 은 JS 다리로 읽어 저장 (보통은 위 클릭 가로채기가 먼저 처리), data: 는 바로 저장
        webView.setDownloadListener { url, _, contentDisposition, mimetype, _ ->
            val name = URLUtil.guessFileName(url, contentDisposition, mimetype)
            when {
                url.startsWith("blob:") -> webView.evaluateJavascript(
                    "window.taildeskNative && window.taildeskNative.saveUrl && " +
                        "window.taildeskNative.saveUrl(${JSONObject.quote(url)}, ${JSONObject.quote(name)}).catch(function(){})",
                    null,
                )
                url.startsWith("data:") -> saver.saveDataUrl(url, name)
                else -> openExternal(Uri.parse(url))
            }
        }

        webView.webChromeClient = object : WebChromeClient() {
            override fun onShowFileChooser(
                view: WebView, callback: ValueCallback<Array<Uri>>, params: FileChooserParams,
            ): Boolean {
                fileCallback?.onReceiveValue(null)
                fileCallback = callback
                val pick = Intent(Intent.ACTION_GET_CONTENT).apply {
                    addCategory(Intent.CATEGORY_OPENABLE)
                    type = "*/*"
                    if (params.mode == FileChooserParams.MODE_OPEN_MULTIPLE) putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
                }
                return try {
                    startActivityForResult(Intent.createChooser(pick, getString(R.string.choose_file)), REQ_FILE)
                    true
                } catch (e: ActivityNotFoundException) {
                    fileCallback = null
                    callback.onReceiveValue(null)
                    false
                }
            }

            // 웹의 전체 화면(Fullscreen API)
            override fun onShowCustomView(view: View, callback: CustomViewCallback) {
                if (customView != null) {
                    callback.onCustomViewHidden()
                    return
                }
                customView = view
                customViewCallback = callback
                view.setBackgroundColor(BG)
                root.addView(view, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
                applyViewerMode()
                updateAgentChip()
            }

            override fun onHideCustomView() {
                hideCustomView()
            }

            // 카메라·마이크는 쓰지 않는다. 그 밖의 요청(최신 WebView 의 로컬 네트워크 접근 등)은 우리 페이지에만 허용
            override fun onPermissionRequest(request: PermissionRequest) {
                if (request.origin.host != APP_HOST) {
                    request.deny()
                    return
                }
                val ok = request.resources.filter {
                    it != PermissionRequest.RESOURCE_VIDEO_CAPTURE && it != PermissionRequest.RESOURCE_AUDIO_CAPTURE
                }
                if (ok.isEmpty()) request.deny() else request.grant(ok.toTypedArray())
            }

            override fun onConsoleMessage(m: ConsoleMessage): Boolean {
                Log.d(TAG, "[웹] ${m.message()} (${m.sourceId()}:${m.lineNumber()})")
                return true
            }

            // <video> 의 기본 회색 재생 아이콘 포스터 대신 투명
            override fun getDefaultVideoPoster(): Bitmap = Bitmap.createBitmap(1, 1, Bitmap.Config.ARGB_8888)
        }
    }

    private fun hideCustomView() {
        val v = customView ?: return
        root.removeView(v)
        customView = null
        customViewCallback?.onCustomViewHidden()
        customViewCallback = null
        if (!inViewer) applyNormalMode()
        updateAgentChip()
    }

    private fun loadStart() {
        val hasIndex = try {
            assets.open("index.html").close()
            true
        } catch (e: Exception) {
            false
        }
        if (!hasIndex) {
            webView.loadDataWithBaseURL(
                null,
                "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width'>" +
                    "<body style='font-family:sans-serif;background:#0b0d12;color:#ccd;padding:1.5em'>" +
                    "<h2>TailDesk</h2><p>앱에 웹 클라이언트(client/dist)가 들어 있지 않습니다. " +
                    "apps/client-android/build.sh 로 다시 빌드하세요.</p>",
                "text/html", "utf-8", null,
            )
            return
        }
        webView.loadUrl(START_URL + startRoute)
        startRoute = ""
    }

    private fun openExternal(url: Uri) {
        try {
            startActivity(Intent(Intent.ACTION_VIEW, url).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        } catch (e: ActivityNotFoundException) {
            Log.w(TAG, "열 수 있는 앱이 없음: $url")
        }
    }

    @Deprecated("API 33 미만용")
    @Suppress("OVERRIDE_DEPRECATION")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        if (requestCode != REQ_FILE) {
            super.onActivityResult(requestCode, resultCode, data)
            return
        }
        val cb = fileCallback ?: return
        fileCallback = null
        if (resultCode != RESULT_OK || data == null) {
            cb.onReceiveValue(null)
            return
        }
        val uris = mutableListOf<Uri>()
        data.clipData?.let { clip -> for (i in 0 until clip.itemCount) uris.add(clip.getItemAt(i).uri) }
        if (uris.isEmpty()) data.data?.let { uris.add(it) }
        cb.onReceiveValue(if (uris.isEmpty()) null else uris.toTypedArray())
    }

    // ── 뷰어 모드 (몰입형 전체 화면 + 화면 켜짐) ─────────────

    private fun onUrlChanged(url: String?) {
        val frag = url?.let { Uri.parse(it).fragment } ?: ""
        val viewer = frag.startsWith("/view/") || frag.startsWith("view/")
        if (viewer == inViewer) return
        inViewer = viewer
        updateAgentChip()
        if (viewer) applyViewerMode() else if (customView == null) applyNormalMode()
        // 뷰어에 있는 동안만 포그라운드 서비스로 연결 유지 (다른 앱으로 전환해도 끊기지 않게)
        if (viewer) {
            val host = frag.substringAfter("view/").substringBefore('?').let { Uri.decode(it) }
            askNotificationPermissionOnce()
            KeepAliveService.start(this, host)
        } else {
            KeepAliveService.stop(this)
        }
    }

    /** 안드로이드 13+: 연결 유지 알림을 보이려면 알림 권한 필요 (거부해도 연결 유지는 동작) */
    private fun askNotificationPermissionOnce() {
        if (Build.VERSION.SDK_INT < 33) return
        if (checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) == android.content.pm.PackageManager.PERMISSION_GRANTED) return
        val prefs = getSharedPreferences(PREFS, MODE_PRIVATE)
        if (prefs.getBoolean("askedNotify", false)) return
        prefs.edit().putBoolean("askedNotify", true).apply()
        requestPermissions(arrayOf(android.Manifest.permission.POST_NOTIFICATIONS), REQ_NOTIFY)
    }

    private fun applyViewerMode() {
        val c = WindowCompat.getInsetsController(window, window.decorView)
        c.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        c.hide(WindowInsetsCompat.Type.systemBars())
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
    }

    private fun applyNormalMode() {
        val c = WindowCompat.getInsetsController(window, window.decorView)
        c.show(WindowInsetsCompat.Type.systemBars())
        window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
    }

    // ── '이 폰 원격' 칩 (대시보드에서만) ─────────────────────

    private fun dp(v: Int) = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, v.toFloat(), resources.displayMetrics).toInt()

    private fun createAgentChip() {
        agentChip = TextView(this).apply {
            setTextColor(0xFFE6E8EE.toInt())
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f)
            typeface = Typeface.DEFAULT_BOLD
            setPadding(dp(14), dp(9), dp(14), dp(9))
            background = GradientDrawable().apply {
                setColor(0xF0151922.toInt())
                setStroke(dp(1), 0xFF2A3040.toInt())
                cornerRadius = dp(20).toFloat()
            }
            elevation = dp(6).toFloat()
            contentDescription = "이 폰 원격 허용 설정"
            setOnClickListener { openAgentSettings() }
        }
        root.addView(
            agentChip,
            FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM or Gravity.END).apply {
                setMargins(dp(16), dp(16), dp(16), dp(16))
            },
        )
        updateAgentChip()
    }

    private val chipTicker = object : Runnable {
        override fun run() {
            updateAgentChip()
            main.postDelayed(this, 2000)
        }
    }

    private fun updateAgentChip() {
        if (!::agentChip.isInitialized) return
        val show = !inViewer && customView == null && !imeVisible
        agentChip.visibility = if (show) View.VISIBLE else View.GONE
        if (!show) return
        val st = agentStatusJson()
        val on = st.optBoolean("enabled")
        val n = st.optJSONArray("sessions")?.length() ?: 0
        val (dot, label) = when {
            !on -> 0xFF6B7280.toInt() to "꺼짐"
            n > 0 -> 0xFFF2A33A.toInt() to "${n}명 보는 중"
            st.optBoolean("listening") -> 0xFF3FB950.toInt() to "켜짐"
            else -> 0xFFF2A33A.toInt() to "켜는 중"
        }
        val text = android.text.SpannableString("●  이 폰 원격 · $label")
        text.setSpan(android.text.style.ForegroundColorSpan(dot), 0, 1, 0)
        agentChip.text = text
    }

    /** 칩·웹 다리용 상태: 네이티브 상태 + 사용자가 켰는지 */
    private fun agentStatusJson(): JSONObject {
        val st = NativeAgent.status()
        st.put("enabled", AgentPrefs.enabled(this))
        st.put("available", NativeAgent.available)
        return st
    }

    private fun openAgentSettings() {
        startActivity(Intent(this, AgentActivity::class.java))
    }

    // ── 뒤로 가기 ───────────────────────────────────────────

    private fun registerBack() {
        if (Build.VERSION.SDK_INT >= 33) {
            val cb = OnBackInvokedCallback { handleBack() }
            onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT, cb)
            backCallback = cb
        }
    }

    @Deprecated("API 33 미만용")
    @Suppress("OVERRIDE_DEPRECATION")
    override fun onBackPressed() {
        handleBack()
    }

    private fun handleBack() {
        when {
            customView != null -> {
                webView.evaluateJavascript("document.fullscreenElement && document.exitFullscreen()", null)
                main.postDelayed({ hideCustomView() }, 300)
            }
            inViewer && webView.canGoBack() -> webView.goBack()
            inViewer -> webView.evaluateJavascript("location.hash = '#/'", null)
            else -> finish()
        }
    }

    // ── 소프트 키보드 ───────────────────────────────────────

    private fun showKeyboard() {
        if (customView != null) return
        webView.requestFocus()
        val imm = getSystemService(InputMethodManager::class.java)
        if (Build.VERSION.SDK_INT >= 30) {
            webView.windowInsetsController?.show(android.view.WindowInsets.Type.ime())
        }
        imm.showSoftInput(webView, InputMethodManager.SHOW_IMPLICIT)
        // 웹의 focus() 와 입력 연결이 같은 프레임에 안 잡히는 경우가 있어 한 번 더
        main.postDelayed({
            if (!imeVisible) imm.showSoftInput(webView, InputMethodManager.SHOW_IMPLICIT)
        }, 150)
    }

    private fun hideKeyboard() {
        val imm = getSystemService(InputMethodManager::class.java)
        imm.hideSoftInputFromWindow(webView.windowToken, 0)
    }

    // ── 네이티브 다리 ───────────────────────────────────────

    private fun seedHosts(): List<String> {
        val saved = getSharedPreferences(PREFS, MODE_PRIVATE).getString(KEY_SEEDS, null) ?: return DEFAULT_SEEDS
        return try {
            val arr = JSONArray(saved)
            (0 until arr.length()).map { arr.getString(it) }
        } catch (e: Exception) {
            DEFAULT_SEEDS
        }
    }

    /** 자바스크립트 다리 스레드에서 불리므로 UI 관련 일은 메인 스레드에서 */
    private fun <T> onMain(block: () -> T): T? {
        if (Looper.myLooper() == Looper.getMainLooper()) return block()
        val task = FutureTask(block)
        main.post(task)
        return try {
            task.get(3, TimeUnit.SECONDS)
        } catch (e: Exception) {
            Log.w(TAG, "메인 스레드 작업 실패", e)
            null
        }
    }

    private inner class Bridge {
        @JavascriptInterface
        fun seedHosts(): String = JSONArray(this@MainActivity.seedHosts()).toString()

        @JavascriptInterface
        fun clipboardRead(): String = onMain {
            val cm = getSystemService(CLIPBOARD_SERVICE) as ClipboardManager
            val clip = cm.primaryClip
            if (clip == null || clip.itemCount == 0) "" else clip.getItemAt(0).coerceToText(this@MainActivity)?.toString() ?: ""
        } ?: ""

        @JavascriptInterface
        fun clipboardWrite(text: String?) {
            onMain {
                val cm = getSystemService(CLIPBOARD_SERVICE) as ClipboardManager
                cm.setPrimaryClip(ClipData.newPlainText("TailDesk", text ?: ""))
            }
        }

        // ── 파일 저장 (DownloadSaver). 자바스크립트 다리 스레드에서 차례로 불린다 ──
        @JavascriptInterface
        fun saveBegin(name: String?, mime: String?): String = saver.begin(name ?: "", mime ?: "") ?: ""

        @JavascriptInterface
        fun saveWrite(id: String?, b64: String?): Boolean = saver.write(id ?: "", b64 ?: "")

        @JavascriptInterface
        fun saveEnd(id: String?, name: String?): String = saver.end(id ?: "", name ?: "").toString()

        @JavascriptInterface
        fun saveAbort(id: String?) = saver.abort(id ?: "")

        @JavascriptInterface
        fun saveFailed(msg: String?) = saver.failed(msg ?: "")

        @JavascriptInterface
        fun showKeyboard() {
            main.post { this@MainActivity.showKeyboard() }
        }

        @JavascriptInterface
        fun hideKeyboard() {
            main.post { this@MainActivity.hideKeyboard() }
        }

        @JavascriptInterface
        fun agentStatus(): String = agentStatusJson().toString()

        @JavascriptInterface
        fun openAgentSettings() {
            main.post { this@MainActivity.openAgentSettings() }
        }
    }
}

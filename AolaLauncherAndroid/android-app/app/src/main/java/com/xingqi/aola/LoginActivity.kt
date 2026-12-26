package com.xingqi.aola

import android.annotation.SuppressLint
import android.app.ActivityManager
import android.app.AlertDialog
import android.app.ApplicationExitInfo
import android.app.Dialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Color
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.Uri
import android.net.http.SslError
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.Message
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.webkit.CookieManager
import android.webkit.SslErrorHandler
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import java.io.File

class LoginActivity : AppCompatActivity() {

    private lateinit var webView: WebView
    private lateinit var launchingOverlay: LinearLayout
    private lateinit var launchingText: TextView
    private lateinit var quickResumeBanner: LinearLayout
    private lateinit var statusLabel: TextView
    private lateinit var stageLabel: TextView
    private lateinit var progressBar: ProgressBar
    private lateinit var btnUaMode: Button
    private lateinit var btnCopyDiag: Button

    private val mainHandler = Handler(Looper.getMainLooper())
    private var loadTimeoutRunnable: Runnable? = null
    private var popupDialog: Dialog? = null
    private var popupWebView: WebView? = null

    private var launched = false
    private var pendingPlay: Uri? = null
    private var failed = false
    private var desktopUaMode = true
    private var defaultMobileUa: String = ""
    private var currentStage = 1
    private var lastErrorCode = "NONE"
    private var lastErrorDetail = ""
    private var lastLoadedHost = ""

    private var h5Recovery = false
    private var loginGeneration = 0
    private var currentLogin = LOGIN_URL

    companion object {
        internal var nextOfficialLogin: String? = null
        internal fun checkedLogin(raw: String): String {
            return try {
                val url = java.net.URI(OFFICIAL_PLAY_URL).resolve(raw)
                if (url.scheme !in listOf("http", "https") || url.host != ACCOUNT_HOST ||
                    url.userInfo != null || url.port !in listOf(-1, 443) ||
                    url.rawPath != "/game/auth/login.html") return LOGIN_URL
                val page = Uri.parse(url.toASCIIString()).buildUpon().scheme("https").build()
                val redirects = page.getQueryParameters("redirect")
                if (redirects.size != 1 || page.getQueryParameter("gameName") != "aola") return LOGIN_URL
                val dest = java.net.URI(redirects.single())
                if (dest.scheme != "https" || dest.host != CALLBACK_HOST || dest.userInfo != null ||
                    dest.port !in listOf(-1, 443) || dest.rawPath != "/play/play.html") LOGIN_URL
                else page.toString()
            } catch (_: Exception) { LOGIN_URL }
        }

        private const val LOGIN_URL =
            "https://account.100bt.com/game/auth/login.html?gameName=aola&redirect=https%3A%2F%2Faola.100bt.com%2Fplay%2Fplay.html%3FwebLogin_src%3D%26webLogin_site%3D&action=login&platform=100bt&showReturn=false"
        private const val OFFICIAL_PLAY_URL = "https://aola.100bt.com/play/play.html"
        private const val CALLBACK_HOST = "aola.100bt.com"
        private const val ACCOUNT_HOST = "account.100bt.com"
        private const val DESKTOP_CHROME_124_UA =
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36"
        private const val LOAD_TIMEOUT_MS = 20_000L

        const val EXTRA_MODE = "xingqi_mode"
        const val EXTRA_ENTRY_URL = "xingqi_url"
        const val EXTRA_SCOPED_COOKIES = "xingqi_scoped_cookies"
        const val EXTRA_SESSION_ID = "xingqi_session_id"
        const val EXTRA_CLEAR_ACCOUNT = "xingqi_clear_account"

        private const val MOBILE_LOGIN_ADAPT_JS = """
            (function() {
                if (location.hostname !== 'account.100bt.com' ||
                    location.pathname.indexOf('/game/auth/') !== 0) {
                    return;
                }
                if (window.__xingqiLoginAdapted) {
                    if (typeof window.__xingqiRefit === 'function') window.__xingqiRefit(false);
                    return;
                }
                window.__xingqiLoginAdapted = true;

                var vp = document.querySelector('meta[name="viewport"]');
                if (!vp) {
                    vp = document.createElement('meta');
                    vp.name = 'viewport';
                    (document.head || document.documentElement).appendChild(vp);
                }
                vp.content = 'width=device-width, initial-scale=1.0, maximum-scale=2.0, viewport-fit=cover';

                var style = document.createElement('style');
                style.id = 'xingqi-mobile-adapt-style';
                style.textContent = [
                    'object#myFlash, embed#myFlash, #myFlash, .flash-bg { display: none !important; visibility: hidden !important; }',
                    'html, body { margin: 0 !important; padding: 0 !important; background: #0F1624 !important; overflow-x: hidden !important; overflow-y: auto !important; min-height: 100vh !important; }',
                    'body { display: flex !important; justify-content: center !important; align-items: flex-start !important; box-sizing: border-box !important; }',
                    '.xingqi-login-stage { transform-origin: top center !important; margin: 0 auto !important; transition: none !important; }',
                    'input, button, select { touch-action: manipulation; }'
                ].join('\n');
                (document.head || document.documentElement).appendChild(style);

                var lastBaseWidth = window.innerWidth;
                var lastBaseHeight = window.innerHeight;
                var keyboardOpen = false;

                function findLoginRoot() {
                    var selectors = [
                        '#loginBox', '.login-box', '.login_box', '.login-wrap', '.login-container',
                        '#btWebLogin', '.bt-login', 'form', '#main', '.main', '.wrap'
                    ];
                    for (var i = 0; i < selectors.length; i++) {
                        var el = document.querySelector(selectors[i]);
                        if (el && el.offsetWidth > 180 && el.offsetHeight > 140) return el;
                    }
                    var children = document.body ? document.body.children : [];
                    for (var j = 0; j < children.length; j++) {
                        var c = children[j];
                        if (c.tagName !== 'SCRIPT' && c.tagName !== 'STYLE' && c.offsetWidth > 180) {
                            return c;
                        }
                    }
                    return document.body;
                }

                window.__xingqiRefit = function(isKeyboardEvent) {
                    try {
                        var target = findLoginRoot();
                        if (!target || target === document.body) return;
                        target.classList.add('xingqi-login-stage');

                        var vw = window.innerWidth || document.documentElement.clientWidth || 360;
                        var vh = window.innerHeight || document.documentElement.clientHeight || 640;
                        if (isKeyboardEvent && Math.abs(vw - lastBaseWidth) < 20) return;
                        if (!keyboardOpen) { lastBaseWidth = vw; lastBaseHeight = vh; }

                        target.style.transform = 'none';
                        var rect = target.getBoundingClientRect();
                        var naturalW = Math.max(rect.width || target.scrollWidth || 420, 300);
                        var naturalH = Math.max(rect.height || target.scrollHeight || 360, 260);
                        var scale = Math.min((vw - 24) / naturalW, (vh - 16) / naturalH, 1.35);
                        if (scale < 0.55) scale = Math.max((vw - 24) / naturalW, 0.55);

                        target.style.transform = 'scale(' + scale.toFixed(3) + ')';
                        target.style.marginTop = Math.max(8, Math.floor((vh - naturalH * scale) * 0.35)) + 'px';
                    } catch (e) {}
                };

                document.addEventListener('focusin', function(ev) {
                    var el = ev.target;
                    if (el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA')) {
                        setTimeout(function() { try { el.scrollIntoView({ behavior: 'smooth', block: 'center' }); } catch (e) {} }, 260);
                    }
                }, true);

                if (window.visualViewport) {
                    window.visualViewport.addEventListener('resize', function() {
                        keyboardOpen = (window.visualViewport.height / Math.max(lastBaseHeight, 1)) < 0.78;
                        if (keyboardOpen) {
                            var active = document.activeElement;
                            if (active && (active.tagName === 'INPUT' || active.tagName === 'TEXTAREA')) {
                                setTimeout(function() { try { active.scrollIntoView({ behavior: 'smooth', block: 'center' }); } catch (e) {} }, 120);
                            }
                        } else {
                            window.__xingqiRefit(false);
                        }
                    });
                }

                window.addEventListener('resize', function() { window.__xingqiRefit(keyboardOpen); });
                var moTimer = null;
                var mo = new MutationObserver(function() {
                    if (moTimer) clearTimeout(moTimer);
                    moTimer = setTimeout(function() { window.__xingqiRefit(keyboardOpen); }, 180);
                });
                if (document.body) mo.observe(document.body, { childList: true, subtree: true });
                setTimeout(function() { window.__xingqiRefit(false); }, 120);
                setTimeout(function() { window.__xingqiRefit(false); }, 600);
            })();
        """
    }

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        @Suppress("DEPRECATION")
        window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)

        File(filesDir, "launch_config.json").delete()
        File(filesDir, "request_login.flag").delete()
        copyBenchAsset()

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.parseColor("#0F1624"))
            layoutParams = ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
        }
        ViewCompat.setOnApplyWindowInsetsListener(root) { v, insets ->
            val sys = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime())
            v.setPadding(sys.left, sys.top, sys.right, sys.bottom)
            insets
        }

        val topBarWrap = HorizontalScrollView(this).apply {
            isHorizontalScrollBarEnabled = false
            setBackgroundColor(Color.parseColor("#182236"))
        }
        val topBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(12, 6, 12, 6)
        }

        statusLabel = TextView(this).apply {
            text = "星启 v0.8.0 · 官方登录"
            setTextColor(Color.WHITE)
            textSize = 13f
            setPadding(4, 0, 12, 0)
        }

        val btnBack = makeBarButton("返回") { if (webView.canGoBack()) webView.goBack() else loadLoginPage() }
        val btnRefresh = makeBarButton("刷新") {
            failed = false; pendingPlay = null; loginGeneration++; launched = false
            launchingOverlay.visibility = View.GONE
            if (webView.url.isNullOrBlank()) loadLoginPage() else webView.reload()
        }
        val btnRelogin = makeBarButton("重新登录") { loadLoginPage() }
        val btnSwitchAccount = makeBarButton("切换账号") { clearCookiesAndRelogin() }
        btnUaMode = makeBarButton("桌面UA") { desktopUaMode = !desktopUaMode; applyUaMode(); loadLoginPage() }
        val btnDirect = makeBarButton("进入游戏") { launchOnlineSession(pendingPlay?.toString() ?: OFFICIAL_PLAY_URL) }
        val btnBench = makeBarButton("离线测试") { launchOfflineBench() }
        btnCopyDiag = makeBarButton("复制诊断") { copySanitizedDiagnostics() }

        topBar.addView(statusLabel); topBar.addView(btnBack); topBar.addView(btnRefresh); topBar.addView(btnRelogin)
        topBar.addView(btnSwitchAccount); topBar.addView(btnUaMode); topBar.addView(btnDirect); topBar.addView(btnBench); topBar.addView(btnCopyDiag)
        topBarWrap.addView(topBar)
        root.addView(topBarWrap)

        val stageStrip = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.parseColor("#121B2E"))
            setPadding(14, 4, 14, 4)
        }
        stageLabel = TextView(this).apply {
            text = "[1/10] 初始化运行环境…"
            setTextColor(Color.parseColor("#93C5FD"))
            textSize = 11.5f
        }
        progressBar = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 100; progress = 10
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 8)
        }
        stageStrip.addView(stageLabel); stageStrip.addView(progressBar)
        root.addView(stageStrip)

        quickResumeBanner = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(Color.parseColor("#14532D"))
            setPadding(16, 8, 16, 8)
            visibility = View.GONE
            val tip = TextView(this@LoginActivity).apply {
                text = "检测到已保存的百田登录态，可一键继续游戏"
                setTextColor(Color.parseColor("#DCFCE7"))
                textSize = 12.5f
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            }
            val btnGo = Button(this@LoginActivity).apply {
                text = "继续上次账号进入游戏"
                textSize = 12f
                isAllCaps = false
                setTextColor(Color.WHITE)
                setBackgroundColor(Color.parseColor("#16A34A"))
                setPadding(24, 6, 24, 6)
                setOnClickListener { launchOnlineSession(pendingPlay?.toString() ?: OFFICIAL_PLAY_URL) }
            }
            val btnSwitch = Button(this@LoginActivity).apply {
                text = "切换账号"
                textSize = 11.5f
                isAllCaps = false
                setTextColor(Color.parseColor("#E2E8F0"))
                setBackgroundColor(Color.parseColor("#334155"))
                setPadding(18, 6, 18, 6)
                layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                    marginStart = 10
                }
                setOnClickListener { clearCookiesAndRelogin() }
            }
            addView(tip); addView(btnGo); addView(btnSwitch)
        }
        root.addView(quickResumeBanner)

        webView = WebView(this).apply {
            layoutParams = FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
            setBackgroundColor(Color.parseColor("#0F1624"))
            defaultMobileUa = settings.userAgentString
            configureWebSettings(settings)
            webChromeClient = createWebChromeClient()
            webViewClient = createWebViewClient()
        }
        applyUaMode()

        CookieManager.getInstance().setAcceptCookie(true)
        CookieManager.getInstance().setAcceptThirdPartyCookies(webView, true)

        val webHost = FrameLayout(this).apply {
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f)
        }
        launchingText = TextView(this).apply {
            text = "登录成功，正在启动星启 Flash 客户端…"
            setTextColor(Color.WHITE)
            textSize = 15f
            gravity = Gravity.CENTER
            setPadding(24, 16, 24, 16)
        }
        launchingOverlay = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setBackgroundColor(Color.parseColor("#F20F1624"))
            visibility = View.GONE
            isClickable = true
            layoutParams = FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
            addView(ProgressBar(this@LoginActivity))
            addView(launchingText)
        }
        webHost.addView(webView)
        webHost.addView(launchingOverlay)
        root.addView(webHost)
        setContentView(root)

        currentLogin = nextOfficialLogin ?: LOGIN_URL
        nextOfficialLogin = null
        updateStage(1, "初始化运行环境完成")
        if (!isNetworkAvailable()) {
            updateStage(2, "未检测到可用网络连接，请检查 Wi-Fi 或移动数据", "E_NO_NETWORK")
        } else {
            updateStage(2, "网络连接正常")
        }

        if (intent?.getBooleanExtra(EXTRA_CLEAR_ACCOUNT, false) == true) {
            clearCookiesAndRelogin()
        } else {
            loadLoginPage()
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        launched = false; failed = false; pendingPlay = null
        if (intent.getBooleanExtra(EXTRA_CLEAR_ACCOUNT, false)) clearCookiesAndRelogin() else loadLoginPage()
    }

    override fun onResume() {
        super.onResume()
        launched = false
        launchingOverlay.visibility = View.GONE
        webView.onResume()
        val traceFile = File(filesDir, "last_engine_trace.txt")
        if (traceFile.exists()) {
            val txt = runCatching { traceFile.readText().trim() }.getOrDefault("")
            if (txt.contains("PANIC:") || txt.contains("gpu_fail=")) {
                val summary = txt.lines().lastOrNull { it.startsWith("PANIC:") || it.startsWith("gpu_fail=") } ?: txt.lines().lastOrNull().orEmpty()
                updateStage(8, "游戏引擎上次启动异常：$summary（请点击「复制诊断」）", "E_ENGINE_CRASH")
            } else {
                val exitHint = getRecentAbnormalExitSummary()
                if (exitHint != null) {
                    updateStage(8, "游戏进程上次异常退出：$exitHint（请点击「复制诊断」）", "E_PROCESS_EXIT")
                }
            }
        }
    }

    override fun onPause() { webView.onPause(); super.onPause() }

    override fun onDestroy() {
        cancelLoadTimeout(); dismissPopup()
        try { webView.stopLoading(); webView.destroy() } catch (_: Exception) {}
        super.onDestroy()
    }

    private fun makeBarButton(label: String, onClick: () -> Unit): Button = Button(this).apply {
        text = label; textSize = 11.5f; isAllCaps = false; minWidth = 0; minimumWidth = 0
        setPadding(16, 4, 16, 4); setOnClickListener { onClick() }
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun configureWebSettings(s: WebSettings) {
        s.javaScriptEnabled = true; s.domStorageEnabled = true; s.databaseEnabled = true
        s.useWideViewPort = true; s.loadWithOverviewMode = true
        s.setSupportZoom(true); s.builtInZoomControls = true; s.displayZoomControls = false
        s.javaScriptCanOpenWindowsAutomatically = true; s.setSupportMultipleWindows(true)
        s.mixedContentMode = WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE
    }

    private fun applyUaMode() {
        webView.settings.userAgentString = if (desktopUaMode) DESKTOP_CHROME_124_UA else defaultMobileUa
        btnUaMode.text = if (desktopUaMode) "桌面UA" else "移动UA"
    }

    private fun updateStage(stage: Int, msg: String, errorCode: String? = null) {
        currentStage = stage
        progressBar.progress = (stage * 10).coerceIn(5, 100)
        if (errorCode != null) {
            lastErrorCode = errorCode; lastErrorDetail = msg
            stageLabel.setTextColor(Color.parseColor("#FCA5A5"))
            stageLabel.text = "[$stage/10] 异常($errorCode)：$msg"
            statusLabel.text = msg
        } else {
            stageLabel.setTextColor(Color.parseColor("#93C5FD"))
            stageLabel.text = "[$stage/10] $msg"
            statusLabel.text = msg
        }
    }

    private fun loadLoginPage() {
        loginGeneration++; h5Recovery = false; launched = false; failed = false; pendingPlay = null
        lastErrorCode = "NONE"; lastErrorDetail = ""
        launchingOverlay.visibility = View.GONE
        webView.stopLoading()
        updateStage(3, "正在加载百田官方登录页面…")
        scheduleLoadTimeout()
        webView.loadUrl(currentLogin)
    }

    private fun clearCookiesAndRelogin() {
        loginGeneration++; currentLogin = LOGIN_URL; h5Recovery = false; launched = false; failed = false; pendingPlay = null
        launchingOverlay.visibility = View.GONE
        quickResumeBanner.visibility = View.GONE
        dismissPopup()
        webView.stopLoading()
        val cm = CookieManager.getInstance()
        cm.removeAllCookies {
            cm.flush(); webView.clearCache(true); webView.clearHistory()
            updateStage(3, "已清除旧账号登录态，请登录新账号")
            scheduleLoadTimeout()
            webView.loadUrl(currentLogin)
        }
    }

    private fun scheduleLoadTimeout() {
        cancelLoadTimeout()
        val r = Runnable {
            if (!launched && currentStage <= 3) {
                updateStage(3, "登录页加载超时（20秒），可点击「刷新」或切换「移动UA」重试", "E_LOGIN_TIMEOUT")
            }
        }
        loadTimeoutRunnable = r
        mainHandler.postDelayed(r, LOAD_TIMEOUT_MS)
    }

    private fun cancelLoadTimeout() {
        loadTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        loadTimeoutRunnable = null
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun createWebChromeClient(): WebChromeClient = object : WebChromeClient() {
        override fun onProgressChanged(view: WebView?, newProgress: Int) {
            if (currentStage == 3 && newProgress in 1..99) progressBar.progress = 20 + (newProgress * 20 / 100)
        }

        override fun onCreateWindow(view: WebView, isDialog: Boolean, isUserGesture: Boolean, resultMsg: Message?): Boolean {
            val transport = resultMsg?.obj as? WebView.WebViewTransport ?: return false
            dismissPopup()
            val child = WebView(this@LoginActivity).apply {
                configureWebSettings(settings)
                settings.userAgentString = webView.settings.userAgentString
                CookieManager.getInstance().setAcceptCookie(true)
                CookieManager.getInstance().setAcceptThirdPartyCookies(this, true)
                webViewClient = createWebViewClient()
                webChromeClient = object : WebChromeClient() {
                    override fun onCloseWindow(window: WebView?) { dismissPopup() }
                }
            }
            val container = FrameLayout(this@LoginActivity).apply {
                addView(child, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
            }
            val dlg = Dialog(this@LoginActivity, android.R.style.Theme_Black_NoTitleBar_Fullscreen).apply {
                setContentView(container)
                setOnDismissListener {
                    try { child.stopLoading(); child.destroy() } catch (_: Exception) {}
                    if (popupWebView === child) popupWebView = null
                    if (popupDialog === this) popupDialog = null
                }
            }
            popupWebView = child; popupDialog = dlg; dlg.show()
            transport.webView = child
            resultMsg.sendToTarget()
            return true
        }

        override fun onCloseWindow(window: WebView?) { dismissPopup() }
    }

    private fun dismissPopup() {
        try { popupDialog?.dismiss() } catch (_: Exception) {}
        popupDialog = null; popupWebView = null
    }

    private fun createWebViewClient(): WebViewClient = object : WebViewClient() {
        override fun onPageStarted(view: WebView, url: String, icon: Bitmap?) {
            failed = false
            val uri = Uri.parse(url)
            lastLoadedHost = uri.host ?: ""
            if (isTrustedCallback(uri)) {
                pendingPlay = uri
                launchingText.text = "登录成功，正在同步会话并启动 Flash 客户端…"
                launchingOverlay.visibility = View.VISIBLE
                updateStage(5, "正在接收百田登录会话与 Cookie…")
            } else if (currentStage < 4) {
                updateStage(3, "正在加载官方登录页面…")
            }
        }

        override fun onReceivedError(view: WebView, req: WebResourceRequest, error: WebResourceError) {
            if (!req.isForMainFrame) return
            cancelLoadTimeout(); failed = true; pendingPlay = null; launchingOverlay.visibility = View.GONE
            updateStage(3, "页面加载失败 (${error.errorCode}: ${error.description})，请点击「刷新」重试", "E_WEB_${error.errorCode}")
        }

        override fun onReceivedHttpError(view: WebView, req: WebResourceRequest, res: WebResourceResponse) {
            if (!req.isForMainFrame) return
            if (res.statusCode >= 400) {
                cancelLoadTimeout(); failed = true; pendingPlay = null; launchingOverlay.visibility = View.GONE
                updateStage(3, "服务器返回 HTTP ${res.statusCode}，请点击「刷新」重试", "E_HTTP_${res.statusCode}")
            }
        }

        override fun onReceivedSslError(view: WebView, handler: SslErrorHandler, error: SslError) {
            handler.cancel()
            cancelLoadTimeout(); failed = true; pendingPlay = null; launchingOverlay.visibility = View.GONE
            updateStage(3, "HTTPS 证书校验失败 (${error.primaryError})，已拒绝不安全连接", "E_SSL_${error.primaryError}")
        }

        override fun onPageFinished(view: WebView, url: String) {
            cancelLoadTimeout()
            if (failed || launched) return
            val uri = Uri.parse(url)
            if (isTrustedCallback(uri)) {
                launchingText.text = "登录成功，正在启动星启 Flash 客户端…"
                launchingOverlay.visibility = View.VISIBLE
                launchOnlineSession(url)
            } else {
                if (ACCOUNT_HOST.equals(uri.host, ignoreCase = true) && uri.path?.startsWith("/game/auth/") == true) {
                    view.evaluateJavascript(MOBILE_LOGIN_ADAPT_JS, null)
                }
                val cm = CookieManager.getInstance()
            val cached = listOf(
                cm.getCookie(OFFICIAL_PLAY_URL).orEmpty(),
                cm.getCookie("https://aola.100bt.com/").orEmpty(),
                cm.getCookie("https://100bt.com/").orEmpty()
            ).joinToString("; ")
            val hasCachedAuth = cached.contains("btst_f_sessionstr=") ||
                cached.contains("game_auth_sid=") ||
                cached.contains("btst_uuid=")
            if (hasCachedAuth) {
                quickResumeBanner.visibility = View.VISIBLE
                updateStage(4, "检测到已有登录态，可直接点「继续上次账号进入游戏」或「切换账号」")
            } else {
                quickResumeBanner.visibility = View.GONE
                updateStage(4, "请登录百田账号，完成后将自动进入游戏")
            }
            }
        }

        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
            if (!request.isForMainFrame) return false
            val uri = request.url
            val scheme = uri.scheme?.lowercase() ?: ""
            val host = uri.host?.lowercase() ?: ""
            val path = uri.path ?: ""

            val callback = pendingPlay
            if (callback != null && CALLBACK_HOST.equals(host, true) &&
                (scheme == "http" || scheme == "https") && (path == "/h5" || path.startsWith("/h5/"))) {
                launchOnlineSession(callback.toString())
                return true
            }

            if (CALLBACK_HOST.equals(host, true) && (path == "/h5" || path.startsWith("/h5/"))) {
                if (view === webView && !failed && pendingPlay == null && !h5Recovery) {
                    h5Recovery = true
                    val play = Uri.parse(OFFICIAL_PLAY_URL).buildUpon().encodedQuery(uri.encodedQuery).build()
                    pendingPlay = play
                    view.loadUrl(play.toString())
                } else {
                    updateStage(5, "未收到官方游戏页回跳，请重新登录", "E_H5_ONLY")
                }
                return true
            }

            if (scheme == "http" && (host == "100bt.com" || host.endsWith(".100bt.com"))) {
                val upgraded = uri.buildUpon().scheme("https").build()
                if (isTrustedCallback(upgraded)) pendingPlay = upgraded
                view.loadUrl(upgraded.toString())
                return true
            }

            if (scheme == "https") {
                if (isTrustedCallback(uri)) {
                    pendingPlay = uri
                    launchingOverlay.visibility = View.VISIBLE
                    updateStage(5, "检测到官方登录回跳，正在同步会话…")
                }
                return false
            }

            updateStage(4, "已拦截非网页跳转 ($scheme)，请使用百田账号直接登录", "E_SCHEME")
            return true
        }
    }

    private fun copyBenchAsset() {
        val dst = File(filesDir, "bench_motion.swf")
        if (!dst.exists()) {
            try { assets.open("bench_motion.swf").use { i -> dst.outputStream().use { o -> i.copyTo(o) } } } catch (_: Exception) {}
        }
    }

    private fun collectScopedCookies(entryUrl: String): String? {
        val cm = CookieManager.getInstance()
        cm.flush()
        val origins = listOf(
            "https://aola.100bt.com/play/play.html",
            "https://aola.100bt.com/",
            "https://100bt.com/",
            "https://account.100bt.com/game/auth/",
            "https://www.100bt.com/"
        )
        val sb = StringBuilder("@SCOPED_COOKIES_V1\n")
        var any = false
        for (origin in origins) {
            val raw = cm.getCookie(if (origin == OFFICIAL_PLAY_URL) entryUrl else origin)?.trim() ?: continue
            if (raw.isNotEmpty()) {
                sb.append(origin).append('\t').append(raw).append('\n')
                any = true
            }
        }
        return if (any) sb.toString() else null
    }

    private fun isTrustedCallback(uri: Uri): Boolean {
        if (!"https".equals(uri.scheme, ignoreCase = true)) return false
        val auth = uri.encodedAuthority ?: return false
        if (!CALLBACK_HOST.equals(auth, true) && !"$CALLBACK_HOST:443".equals(auth, true)) return false
        val path = uri.path ?: return false
        return path == "/play/play.html" || path == "/play/"
    }

    private fun launchOnlineSession(entryUrl: String) {
        if (launched) return
        val parsed = Uri.parse(entryUrl)
        if (!isTrustedCallback(parsed)) {
            updateStage(5, "回跳地址不是官方入口，已拦截", "E_UNTRUSTED_CB")
            return
        }
        pendingPlay = null
        cancelLoadTimeout()
        val generation = ++loginGeneration
        launched = true
        updateStage(5, "正在确认游戏站登录信息…")
        fun hasRealAuthCookie(cookieStr: String): Boolean {
            return cookieStr.contains("btst_f_sessionstr=") ||
                cookieStr.contains("game_auth_sid=") ||
                cookieStr.contains("btst_uuid=")
        }
        fun collect(attempt: Int) {
            if (generation != loginGeneration || isDestroyed || isFinishing) return
            val cm = CookieManager.getInstance()
            cm.flush()
            val raw = listOf(
                cm.getCookie(entryUrl).orEmpty(),
                cm.getCookie("https://aola.100bt.com/").orEmpty(),
                cm.getCookie("https://100bt.com/").orEmpty()
            ).filter { it.isNotBlank() }.joinToString("; ")
            val hasAuth = hasRealAuthCookie(raw) || !parsed.getQueryParameter("code").isNullOrBlank()
            if (!hasAuth && attempt < 12) {
                mainHandler.postDelayed({ collect(attempt + 1) }, 250)
                return
            }
            if (!hasAuth) {
                failed = true; launched = false; launchingOverlay.visibility = View.GONE
                updateStage(5, "未获取到百田认证 Cookie (btst_f_sessionstr/game_auth_sid)，请重新登录或切换账号", "E_NO_AUTH_COOKIE")
                return
            }
            dismissPopup()
            val session = collectScopedCookies(entryUrl)
            updateStage(6, "已提交登录信息，等待游戏确认…")
            startActivity(Intent(this, XingQiGameActivity::class.java).apply {
                putExtra(EXTRA_MODE, "online")
                putExtra(EXTRA_ENTRY_URL, entryUrl)
                putExtra(EXTRA_SCOPED_COOKIES, session ?: "")
                putExtra(EXTRA_SESSION_ID, System.nanoTime())
            })
        }
        mainHandler.postDelayed({ collect(0) }, 300)
    }

    private fun launchOfflineBench() {
        loginGeneration++
        val benchFile = File(filesDir, "bench_motion.swf")
        startActivity(Intent(this, XingQiGameActivity::class.java).apply {
            putExtra(EXTRA_MODE, "bench")
            putExtra(EXTRA_ENTRY_URL, Uri.fromFile(benchFile).toString())
            putExtra(EXTRA_SCOPED_COOKIES, "")
            putExtra(EXTRA_SESSION_ID, System.nanoTime())
        })
    }

    private fun isNetworkAvailable(): Boolean = try {
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        val net = cm.activeNetwork ?: return false
        val caps = cm.getNetworkCapabilities(net) ?: return false
        caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
    } catch (_: Exception) { true }

    private fun getWebViewVersion(): String = try {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) WebView.getCurrentWebViewPackage()?.versionName ?: "unknown" else "legacy"
    } catch (_: Exception) { "unknown" }

    private fun exitReasonName(reason: Int): String = when (reason) {
        ApplicationExitInfo.REASON_CRASH -> "JAVA_CRASH"
        ApplicationExitInfo.REASON_CRASH_NATIVE -> "NATIVE_CRASH"
        ApplicationExitInfo.REASON_ANR -> "ANR"
        ApplicationExitInfo.REASON_LOW_MEMORY -> "LOW_MEMORY_OOM"
        ApplicationExitInfo.REASON_SIGNALED -> "SIGNALED"
        ApplicationExitInfo.REASON_EXIT_SELF -> "EXIT_SELF"
        ApplicationExitInfo.REASON_USER_REQUESTED -> "USER_REQUESTED"
        ApplicationExitInfo.REASON_EXCESSIVE_RESOURCE_USAGE -> "EXCESSIVE_RESOURCE"
        else -> "CODE_$reason"
    }

    private fun getRecentAbnormalExitSummary(): String? {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return null
        return try {
            val am = getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
            val list = am.getHistoricalProcessExitReasons(packageName, 0, 3)
            val now = System.currentTimeMillis()
            val recent = list.firstOrNull { info ->
                (now - info.timestamp) < 120_000L && info.reason in setOf(
                    ApplicationExitInfo.REASON_CRASH,
                    ApplicationExitInfo.REASON_CRASH_NATIVE,
                    ApplicationExitInfo.REASON_LOW_MEMORY,
                    ApplicationExitInfo.REASON_ANR,
                    ApplicationExitInfo.REASON_SIGNALED,
                    ApplicationExitInfo.REASON_EXCESSIVE_RESOURCE_USAGE
                )
            } ?: return null
            val rssMb = recent.rss / 1024L
            val desc = recent.description?.take(120).orEmpty()
            "${exitReasonName(recent.reason)} sig=${recent.status} rss=${rssMb}MB $desc".trim()
        } catch (_: Exception) { null }
    }

    private fun collectExitHistoryBlock(): String {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return ""
        return try {
            val am = getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
            val list = am.getHistoricalProcessExitReasons(packageName, 0, 3)
            if (list.isEmpty()) return ""
            buildString {
                appendLine("--- 系统进程退出记录(API ${Build.VERSION.SDK_INT}) ---")
                for (info in list) {
                    val ageSec = ((System.currentTimeMillis() - info.timestamp) / 1000L).coerceAtLeast(0L)
                    val pssMb = info.pss / 1024L
                    val rssMb = info.rss / 1024L
                    val desc = info.description?.take(160)?.replace('\n', ' ').orEmpty()
                    appendLine("${ageSec}s前: ${exitReasonName(info.reason)} status=${info.status} pss=${pssMb}MB rss=${rssMb}MB $desc".trim())
                    if (info.reason == ApplicationExitInfo.REASON_CRASH_NATIVE) {
                        val excerpt = extractNativeTombstoneExcerpt(info)
                        if (excerpt.isNotBlank()) {
                            appendLine("--- 原生崩溃栈摘要 ---")
                            appendLine(excerpt)
                        }
                    }
                }
            }
        } catch (_: Exception) { "" }
    }

    private fun extractNativeTombstoneExcerpt(info: ApplicationExitInfo): String {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return ""
        return try {
            val stream = info.traceInputStream ?: return ""
            stream.bufferedReader().use { br ->
                val out = StringBuilder()
                var frames = 0
                var linesRead = 0
                while (linesRead < 400) {
                    val line = br.readLine() ?: break
                    linesRead++
                    val trimmed = line.trim()
                    if (trimmed.startsWith("signal ") ||
                        trimmed.startsWith("Cause:") ||
                        trimmed.startsWith("Abort message:") ||
                        trimmed.startsWith("backtrace:")
                    ) {
                        out.appendLine(trimmed.take(180))
                    } else if (trimmed.startsWith("#") && frames < 14) {
                        out.appendLine(trimmed.take(180))
                        frames++
                    }
                }
                out.toString().trim()
            }
        } catch (_: Exception) { "" }
    }

    private fun copySanitizedDiagnostics() {
        val report = buildString {
            appendLine("=== 星启 Android 诊断报告（已脱敏） ===")
            appendLine("版本: 0.8.0 (Android ARM64)")
            appendLine("设备型号: ${Build.MANUFACTURER} ${Build.MODEL}")
            appendLine("Android 版本: ${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})")
            appendLine("WebView 版本: ${getWebViewVersion()}")
            appendLine("UA 模式: ${if (desktopUaMode) "Desktop Chrome 124" else "Mobile WebView"}")
            appendLine("网络状态: ${if (isNetworkAvailable()) "已连接" else "未连接"}")
            appendLine("当前阶段: $currentStage/10")
            appendLine("最近域名: ${lastLoadedHost.ifBlank { "无" }}")
            appendLine("错误代码: $lastErrorCode")
            appendLine("错误说明: ${lastErrorDetail.ifBlank { "无" }}")
            val traceFile = File(filesDir, "last_engine_trace.txt")
            if (traceFile.exists()) {
                appendLine("--- 引擎追踪(已脱敏) ---")
                appendLine(runCatching { traceFile.readText().take(1200) }.getOrDefault(""))
            }
            val exits = collectExitHistoryBlock()
            if (exits.isNotBlank()) append(exits)
        }
        val clipboard = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        clipboard.setPrimaryClip(ClipData.newPlainText("XingQiDiagnostics", report))
        Toast.makeText(this, "已复制脱敏诊断报告到剪贴板", Toast.LENGTH_SHORT).show()
        AlertDialog.Builder(this).setTitle("脱敏诊断报告（已复制）").setMessage(report).setPositiveButton("确定", null).show()
    }
}

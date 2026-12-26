package com.xingqi.aola

import android.annotation.SuppressLint
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.hardware.display.DisplayManager
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.text.InputType
import android.view.Choreographer
import android.view.Display
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.webkit.WebView
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.activity.OnBackPressedCallback
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.google.androidgamesdk.GameActivity
import org.json.JSONObject
import java.io.File
import kotlin.math.abs

/**
 * Transparent 1x1 IME proxy view anchored inside GameActivity (mirrors My助手Pro's directImeView).
 * Tapping any Flash TextField raises the system Chinese keyboard directly over the game
 * without fullscreen extract UI or modal popups, forwarding composing/committed text & keys
 * straight to Ruffle via JNI.
 */
private class DirectImeView(
    context: Context,
    private val onCommit: (String, Boolean) -> Unit,
    private val onPreedit: (String) -> Unit,
    private val onKeyControl: (Int) -> Unit,
    private val onHideRequest: () -> Unit,
) : View(context) {
    init {
        isFocusable = true
        isFocusableInTouchMode = true
        isClickable = false
        isLongClickable = false
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    override fun onCheckIsTextEditor(): Boolean = true

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        outAttrs.imeOptions = EditorInfo.IME_ACTION_DONE or
            EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_FULLSCREEN
        return object : BaseInputConnection(this, false) {
            override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
                onPreedit("")
                val s = text?.toString().orEmpty()
                if (s.isNotEmpty()) onCommit(s, false)
                return true
            }

            override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
                onPreedit(text?.toString().orEmpty())
                return true
            }

            override fun finishComposingText(): Boolean {
                onPreedit("")
                return true
            }

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                onPreedit("")
                val count = beforeLength.coerceIn(0, 16)
                repeat(count) { onKeyControl(0) } // 0 = Backspace
                val fwd = afterLength.coerceIn(0, 16)
                repeat(fwd) { onKeyControl(1) } // 1 = Delete
                return true
            }

            override fun sendKeyEvent(event: KeyEvent): Boolean {
                if (event.action == KeyEvent.ACTION_DOWN) {
                    when (event.keyCode) {
                        KeyEvent.KEYCODE_DEL -> { onPreedit(""); onKeyControl(0); return true }
                        KeyEvent.KEYCODE_FORWARD_DEL -> { onPreedit(""); onKeyControl(1); return true }
                        KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> {
                            onPreedit(""); onKeyControl(2); return true
                        }
                    }
                }
                return super.sendKeyEvent(event)
            }

            override fun performEditorAction(editorAction: Int): Boolean {
                onPreedit("")
                if (editorAction == EditorInfo.IME_ACTION_DONE ||
                    editorAction == EditorInfo.IME_ACTION_SEND ||
                    editorAction == EditorInfo.IME_ACTION_GO ||
                    editorAction == EditorInfo.IME_ACTION_SEARCH
                ) {
                    onKeyControl(2) // Enter
                    onHideRequest()
                    return true
                }
                return super.performEditorAction(editorAction)
            }
        }
    }
}

class XingQiGameActivity : GameActivity() {

    private val mainHandler = Handler(Looper.getMainLooper())
    private var choreographerRunning = false
    private var thermalListener: PowerManager.OnThermalStatusChangedListener? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private var displayListener: DisplayManager.DisplayListener? = null
    private var touchModeIdx = 0 // 0=Direct, 1=VirtualCursor, 2=SmartHybrid
    private var lastRequestedFps = 60

    private var directImeView: DirectImeView? = null
    private var overlayRoot: FrameLayout? = null
    private var floatBall: TextView? = null
    private var modePill: TextView? = null
    private var cursorDrawerBtn: Button? = null
    private var drawerBackdrop: FrameLayout? = null
    private var drawerStatusText: TextView? = null
    private var quickButtons: QuickButtonsManager? = null
    private var floatingHidden = false
    private var autoFadeRunnable: Runnable? = null
    private var lastRequestedSession: Long? = null
    private var lastBackPressMs: Long = 0L
    private var safeInsetLeft: Int = 0
    private var safeInsetTop: Int = 0
    private var safeInsetRight: Int = 0
    private var safeInsetBottom: Int = 0

    private val vsyncCallback = object : Choreographer.FrameCallback {
        override fun doFrame(frameTimeNanos: Long) {
            if (!choreographerRunning) return
            nativeVsyncTick(frameTimeNanos)
            Choreographer.getInstance().postFrameCallback(this)
        }
    }

    companion object {
        init { System.loadLibrary("xingqi_android") }

        private const val PREF_OVERLAY = "xingqi_overlay_prefs"
        private const val KEY_BALL_X = "ball_x_ratio"
        private const val KEY_BALL_Y = "ball_y_ratio"

        @Volatile
        private var activeInstance: XingQiGameActivity? = null

        @JvmStatic external fun nativeSetSession(mode: String, entryUrl: String, scopedCookies: String, sessionId: Long)
        @JvmStatic external fun nativeVsyncTick(frameTimeNanos: Long)
        @JvmStatic external fun nativeUpdateDisplayRefresh(currentHz: Float, maxHz: Float, supportedCsv: String)
        @JvmStatic external fun nativeSetPaused(paused: Boolean)
        @JvmStatic external fun nativeSetBackground(background: Boolean)
        @JvmStatic external fun nativeSetOverlayOccluded(occluded: Boolean)
        @JvmStatic external fun nativeMemoryPressure(level: Int)
        @JvmStatic external fun nativeSetThermalState(status: Int)
        @JvmStatic external fun nativeNetworkChanged(available: Boolean)
        @JvmStatic external fun nativeReload()
        @JvmStatic external fun nativeProbeNetwork()
        @JvmStatic external fun nativeApplyQuickSetting(key: String, value: String)
        @JvmStatic external fun nativeCommitText(text: String, pressEnter: Boolean)
        @JvmStatic external fun nativeImePreedit(text: String)
        @JvmStatic external fun nativeKeyControl(code: Int)
        @JvmStatic external fun nativeGetStatusJson(): String

        @JvmStatic
        fun requestRefreshRateFromNative(targetFps: Int) {
            val act = activeInstance ?: return
            act.runOnUiThread { act.applyPreferredRefreshRate(targetFps) }
        }

        @JvmStatic
        fun setSoftKeyboardFromNative(show: Boolean) {
            val act = activeInstance ?: return
            act.runOnUiThread { act.setDirectSoftKeyboard(show) }
        }

        @JvmStatic
        fun openLoginFromNative(clearAccount: Boolean) {
            val act = activeInstance ?: return
            act.runOnUiThread {
                act.startActivity(Intent(act, LoginActivity::class.java).apply {
                    addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
                    putExtra(LoginActivity.EXTRA_CLEAR_ACCOUNT, clearAccount)
                })
            }
        }

        @JvmStatic
        fun copyToClipboardFromNative(text: String) {
            val act = activeInstance ?: return
            act.runOnUiThread {
                val enriched = buildString {
                    appendLine(text)
                    appendLine("设备型号: ${Build.MANUFACTURER} ${Build.MODEL}")
                    appendLine("Android 版本: ${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})")
                    val wv = try {
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) WebView.getCurrentWebViewPackage()?.versionName ?: "unknown" else "legacy"
                    } catch (_: Exception) { "unknown" }
                    appendLine("WebView 版本: $wv")
                }
                val cm = act.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                cm.setPrimaryClip(ClipData.newPlainText("XingQiDiagnostics", enriched))
                Toast.makeText(act, "已复制脱敏诊断报告到剪贴板", Toast.LENGTH_SHORT).show()
            }
        }
    }

    @Suppress("unused")
    fun onGameLoginRequest(id: Long, target: String, flags: Int) {
        runOnUiThread {
            if (isFinishing || isDestroyed || activeInstance !== this ||
                intent.getLongExtra(LoginActivity.EXTRA_SESSION_ID, -1L) != id ||
                lastRequestedSession == id) return@runOnUiThread
            lastRequestedSession = id
            val state = when (flags) {
                1 -> "读取成功"
                2 -> "未找到所需项"
                3 -> "部分缺失"
                else -> "未请求"
            }
            val detail = "游戏要求重新登录。游戏读取登录信息的结果为$state。若重复出现，请选择切换账号，或反馈代码 E_GAME_LOGIN_$flags。"
            android.app.AlertDialog.Builder(this)
                .setTitle("游戏尚未确认登录")
                .setMessage(detail)
                .setPositiveButton("按游戏请求登录") { _, _ ->
                    LoginActivity.nextOfficialLogin = LoginActivity.checkedLogin(target)
                    startActivity(Intent(this, LoginActivity::class.java))
                }
                .setNeutralButton("切换账号") { _, _ ->
                    startActivity(Intent(this, LoginActivity::class.java).putExtra(LoginActivity.EXTRA_CLEAR_ACCOUNT, true))
                }
                .setNegativeButton("留在当前画面", null)
                .show()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        activeInstance = this
        deliverSessionToNative(intent)
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                if (drawerBackdrop?.visibility == View.VISIBLE) {
                    toggleNativeDrawer(false)
                    return
                }
                val now = System.currentTimeMillis()
                if (now - lastBackPressMs < 2000L) {
                    isEnabled = false
                    finish()
                } else {
                    lastBackPressMs = now
                    Toast.makeText(this@XingQiGameActivity, "再按一次返回将退出游戏回到登录页", Toast.LENGTH_SHORT).show()
                }
            }
        })
        ensureBenchAsset()
        enterImmersiveMode()
        registerThermalListener()
        registerNetworkMonitor()
        registerDisplayRefreshListener()
        mainHandler.post {
            reportDisplayRefreshToNative()
            installNativeFloatingControls()
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        mainHandler.post { reportDisplayRefreshToNative() }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        deliverSessionToNative(intent)
    }

    override fun onResume() {
        super.onResume()
        nativeSetBackground(false); nativeSetPaused(false)
        reportDisplayRefreshToNative()
        applyPreferredRefreshRate(lastRequestedFps)
        startChoreographer(); enterImmersiveMode()
    }

    override fun onPause() { stopChoreographer(); nativeSetPaused(true); super.onPause() }
    override fun onStop() { stopChoreographer(); nativeSetBackground(true); super.onStop() }

    override fun onDestroy() {
        runCatching { File(filesDir, "last_engine_trace.txt").appendText("activity_destroyed finishing=$isFinishing\n") }
        stopChoreographer(); unregisterThermalListener(); unregisterNetworkMonitor(); unregisterDisplayRefreshListener(); cancelAutoFade()
        quickButtons?.destroy(); quickButtons = null
        if (activeInstance === this) activeInstance = null
        super.onDestroy()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        nativeSetOverlayOccluded(!hasFocus)
        if (hasFocus) enterImmersiveMode()
    }

    @Suppress("DEPRECATION")
    override fun onTrimMemory(level: Int) { super.onTrimMemory(level); nativeMemoryPressure(level) }
    override fun onLowMemory() { super.onLowMemory(); nativeMemoryPressure(15) }

    private fun startChoreographer() {
        if (choreographerRunning) return
        choreographerRunning = true
        Choreographer.getInstance().postFrameCallback(vsyncCallback)
    }

    private fun stopChoreographer() {
        if (!choreographerRunning) return
        choreographerRunning = false
        Choreographer.getInstance().removeFrameCallback(vsyncCallback)
    }

    private fun registerThermalListener() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            try {
                val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
                nativeSetThermalState(pm.currentThermalStatus)
                val listener = PowerManager.OnThermalStatusChangedListener { status -> nativeSetThermalState(status) }
                pm.addThermalStatusListener(listener)
                thermalListener = listener
            } catch (_: Exception) {}
        }
    }

    private fun unregisterThermalListener() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val l = thermalListener ?: return
            try { (getSystemService(Context.POWER_SERVICE) as PowerManager).removeThermalStatusListener(l) } catch (_: Exception) {}
            thermalListener = null
        }
    }

    private fun registerNetworkMonitor() {
        try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
            val cb = object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    nativeNetworkChanged(true)
                }

                override fun onLost(network: Network) {
                    val stillOnline = cm.activeNetwork != null
                    nativeNetworkChanged(stillOnline)
                }
            }
            cm.registerDefaultNetworkCallback(cb)
            networkCallback = cb
        } catch (_: Exception) {}
    }

    private fun unregisterNetworkMonitor() {
        val cb = networkCallback ?: return
        try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
            cm.unregisterNetworkCallback(cb)
        } catch (_: Exception) {}
        networkCallback = null
    }

    private fun activeDisplay(): Display? {
        return try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                display
            } else {
                @Suppress("DEPRECATION")
                windowManager.defaultDisplay
            }
        } catch (_: Exception) {
            null
        }
    }

    private fun registerDisplayRefreshListener() {
        if (displayListener != null) return
        try {
            val dm = getSystemService(Context.DISPLAY_SERVICE) as DisplayManager
            val listener = object : DisplayManager.DisplayListener {
                override fun onDisplayAdded(displayId: Int) { reportDisplayRefreshToNative() }
                override fun onDisplayRemoved(displayId: Int) { reportDisplayRefreshToNative() }
                override fun onDisplayChanged(displayId: Int) { reportDisplayRefreshToNative() }
            }
            dm.registerDisplayListener(listener, mainHandler)
            displayListener = listener
        } catch (_: Exception) {}
    }

    private fun unregisterDisplayRefreshListener() {
        val l = displayListener ?: return
        try {
            val dm = getSystemService(Context.DISPLAY_SERVICE) as DisplayManager
            dm.unregisterDisplayListener(l)
        } catch (_: Exception) {}
        displayListener = null
    }

    private fun reportDisplayRefreshToNative() {
        try {
            val d = activeDisplay() ?: return
            val curHz = d.refreshRate.takeIf { it.isFinite() && it >= 24f } ?: 60f
            val rates = linkedSetOf<Int>()
            rates.add(kotlin.math.round(curHz).toInt())
            var maxHz = curHz
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                val activeMode = d.mode
                for (m in d.supportedModes) {
                    // Only consider modes matching the active physical resolution to avoid bogus scales.
                    if (m.physicalWidth == activeMode.physicalWidth && m.physicalHeight == activeMode.physicalHeight) {
                        val r = m.refreshRate
                        if (r.isFinite() && r >= 24f && r <= 360f) {
                            rates.add(kotlin.math.round(r).toInt())
                            if (r > maxHz) maxHz = r
                        }
                    }
                }
            }
            val csv = rates.sorted().joinToString(",")
            nativeUpdateDisplayRefresh(curHz, maxHz, csv)
        } catch (_: Exception) {}
    }

    private fun findGameSurfaceView(root: View?): SurfaceView? {
        if (root is SurfaceView) return root
        if (root is ViewGroup) {
            for (i in 0 until root.childCount) {
                val found = findGameSurfaceView(root.getChildAt(i))
                if (found != null) return found
            }
        }
        return null
    }

    private fun applyPreferredRefreshRate(targetFps: Int) {
        lastRequestedFps = targetFps
        try {
            val d = activeDisplay() ?: return
            val lp = window.attributes
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                val curMode = d.mode
                val sameRes = d.supportedModes.filter {
                    it.physicalWidth == curMode.physicalWidth && it.physicalHeight == curMode.physicalHeight
                }
                val chosenMode: Display.Mode? = when {
                    targetFps < 0 -> sameRes.maxByOrNull { it.refreshRate } // Follow display highest
                    targetFps == 0 -> null // Native logic: let OS manage
                    else -> sameRes.filter { it.refreshRate >= targetFps - 1.5f }.minByOrNull { it.refreshRate }
                        ?: sameRes.maxByOrNull { it.refreshRate }
                }
                lp.preferredDisplayModeId = chosenMode?.modeId ?: 0
                lp.preferredRefreshRate = chosenMode?.refreshRate ?: 0f
                window.attributes = lp
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                val sv = findGameSurfaceView(window.decorView)
                val surf = sv?.holder?.surface
                if (surf != null && surf.isValid) {
                    val reqRate = when {
                        targetFps < 0 -> d.supportedModes.maxOfOrNull { it.refreshRate } ?: d.refreshRate
                        targetFps == 0 -> 0f
                        else -> targetFps.toFloat()
                    }
                    surf.setFrameRate(reqRate, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT)
                }
            }
            mainHandler.postDelayed({ reportDisplayRefreshToNative() }, 120L)
        } catch (_: Exception) {}
    }

    private fun deliverSessionToNative(intent: Intent?) {
        val mode = intent?.getStringExtra(LoginActivity.EXTRA_MODE) ?: "bench"
        val url = intent?.getStringExtra(LoginActivity.EXTRA_ENTRY_URL) ?: ""
        val cookies = intent?.getStringExtra(LoginActivity.EXTRA_SCOPED_COOKIES) ?: ""
        val sessionId = intent?.getLongExtra(LoginActivity.EXTRA_SESSION_ID, 0L) ?: 0L
        nativeSetSession(mode, url, cookies, sessionId)
    }

    private fun ensureBenchAsset() {
        val dst = File(filesDir, "bench_motion.swf")
        if (!dst.exists()) {
            try { assets.open("bench_motion.swf").use { i -> dst.outputStream().use { o -> i.copyTo(o) } } } catch (_: Exception) {}
        }
    }

    private fun enterImmersiveMode() {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        val controller = WindowInsetsControllerCompat(window, window.decorView)
        controller.hide(WindowInsetsCompat.Type.systemBars())
        controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    }

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()

    @SuppressLint("ClickableViewAccessibility")
    private fun installNativeFloatingControls() {
        if (overlayRoot != null || isFinishing) return
        val content = findViewById<ViewGroup>(android.R.id.content) ?: return

        val container = FrameLayout(this).apply {
            layoutParams = FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
            isClickable = false; isFocusable = false
        }
        val imeProxy = DirectImeView(
            context = this,
            onCommit = { txt, enter -> nativeCommitText(txt, enter) },
            onPreedit = { pre -> nativeImePreedit(pre) },
            onKeyControl = { code -> nativeKeyControl(code) },
            onHideRequest = { setDirectSoftKeyboard(false) },
        ).apply {
            layoutParams = FrameLayout.LayoutParams(1, 1)
        }
        directImeView = imeProxy
        container.addView(imeProxy)
        ViewCompat.setOnApplyWindowInsetsListener(container) { _, insets ->
            val cut = insets.getInsets(WindowInsetsCompat.Type.displayCutout())
            safeInsetLeft = cut.left
            safeInsetTop = cut.top
            safeInsetRight = cut.right
            safeInsetBottom = cut.bottom
            insets
        }

        val ballSize = dp(44)
        val ball = TextView(this).apply {
            text = "星启"; textSize = 11.5f; setTextColor(Color.WHITE); gravity = Gravity.CENTER
            background = GradientDrawable().apply {
                shape = GradientDrawable.OVAL
                setColor(Color.parseColor("#CC1D4ED8"))
                setStroke(dp(1), Color.parseColor("#93C5FD"))
            }
            elevation = dp(6).toFloat()
            layoutParams = FrameLayout.LayoutParams(ballSize, ballSize)
        }

        val pill = TextView(this).apply {
            text = "直触"; textSize = 10.5f; setTextColor(Color.WHITE); gravity = Gravity.CENTER
            background = GradientDrawable().apply {
                cornerRadius = dp(14).toFloat()
                setColor(Color.parseColor("#B81E293B"))
                setStroke(dp(1), Color.parseColor("#64748B"))
            }
            elevation = dp(5).toFloat()
            layoutParams = FrameLayout.LayoutParams(dp(44), dp(24))
            setOnClickListener { toggleCursorMode() }
        }
        modePill = pill

        val prefs = getSharedPreferences(PREF_OVERLAY, Context.MODE_PRIVATE)
        val savedX = prefs.getFloat(KEY_BALL_X, 0.02f)
        val savedY = prefs.getFloat(KEY_BALL_Y, 0.18f)
        container.post {
            val maxW = (container.width - ballSize).coerceAtLeast(1)
            val maxH = (container.height - ballSize).coerceAtLeast(1)
            ball.x = (savedX * maxW).coerceIn(0f, maxW.toFloat())
            ball.y = (savedY * maxH).coerceIn(0f, maxH.toFloat())
            syncPillPosition(ball, pill, container.height)
            touchModeIdx = runCatching { JSONObject(nativeGetStatusJson()).optInt("touch_mode", 0) }.getOrDefault(0).coerceIn(0, 2)
            updateBallStyle()
            scheduleAutoFade()
        }

        var downRawX = 0f; var downRawY = 0f; var startX = 0f; var startY = 0f; var moved = false
        ball.setOnTouchListener { v, ev ->
            when (ev.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    cancelAutoFade(); v.alpha = 1.0f; pill.alpha = 1.0f
                    downRawX = ev.rawX; downRawY = ev.rawY; startX = v.x; startY = v.y; moved = false; true
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = ev.rawX - downRawX; val dy = ev.rawY - downRawY
                    if (abs(dx) > dp(6) || abs(dy) > dp(6)) moved = true
                    val maxW = (container.width - v.width).coerceAtLeast(1).toFloat()
                    val maxH = (container.height - v.height).coerceAtLeast(1).toFloat()
                    v.x = (startX + dx).coerceIn(0f, maxW); v.y = (startY + dy).coerceIn(0f, maxH)
                    syncPillPosition(v, pill, container.height)
                    true
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                    if (!moved && ev.actionMasked == MotionEvent.ACTION_UP) {
                        toggleNativeDrawer(true)
                    } else {
                        val maxW = (container.width - v.width).coerceAtLeast(1).toFloat()
                        val maxH = (container.height - v.height).coerceAtLeast(1).toFloat()
                        val targetX = if (v.x + v.width / 2f < container.width / 2f) dp(6).toFloat() else (maxW - dp(6))
                        v.animate().x(targetX).setDuration(140).withEndAction {
                            syncPillPosition(v, pill, container.height)
                        }.start()
                        prefs.edit().putFloat(KEY_BALL_X, (targetX / maxW).coerceIn(0f, 1f)).putFloat(KEY_BALL_Y, (v.y / maxH).coerceIn(0f, 1f)).apply()
                    }
                    scheduleAutoFade(); true
                }
                else -> false
            }
        }

        val backdrop = FrameLayout(this).apply {
            visibility = View.GONE; setBackgroundColor(Color.parseColor("#77000000"))
            isClickable = true; isFocusable = true
            layoutParams = FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
            setOnClickListener { toggleNativeDrawer(false) }
        }

        val drawerCard = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL; setBackgroundColor(Color.parseColor("#F0111827"))
            setPadding(dp(14), dp(12), dp(14), dp(12)); isClickable = true
            layoutParams = FrameLayout.LayoutParams(dp(320), ViewGroup.LayoutParams.MATCH_PARENT, Gravity.START)
        }

        val headerRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL }
        val title = TextView(this).apply {
            text = "星启 Android v0.8.0"; setTextColor(Color.WHITE); textSize = 15f
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        headerRow.addView(title); headerRow.addView(makeDrawerBtn("收起") { toggleNativeDrawer(false) })
        drawerCard.addView(headerRow)

        val statusTv = TextView(this).apply {
            text = "状态读取中…"; setTextColor(Color.parseColor("#93C5FD")); textSize = 11.5f; setPadding(0, dp(6), 0, dp(8))
        }
        drawerStatusText = statusTv
        drawerCard.addView(statusTv)

        val scroll = ScrollView(this).apply { layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f) }
        val body = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        body.addView(sectionHeader("快捷操作"))
        body.addView(btnRow(
            makeDrawerBtn("刷新游戏") { nativeReload(); toggleNativeDrawer(false) },
            makeDrawerBtn("返回登录") { toggleNativeDrawer(false); openLoginFromNative(false) },
            makeDrawerBtn("切换账号") { toggleNativeDrawer(false); openLoginFromNative(true) }
        ))
        body.addView(btnRow(
            makeDrawerBtn("形象改模") { nativeApplyQuickSetting("mod_ui", "1"); toggleNativeDrawer(false) },
            makeDrawerBtn("控制面板") { nativeApplyQuickSetting("panel", "1"); toggleNativeDrawer(false) },
            makeDrawerBtn("操作与手势") { nativeApplyQuickSetting("controls_tab", "1"); toggleNativeDrawer(false) }
        ))
        val cBtn = makeDrawerBtn("模式:直触") {
            cycleTouchMode()
            refreshDrawerStatus()
        }
        cursorDrawerBtn = cBtn
        body.addView(btnRow(
            cBtn,
            makeDrawerBtn("呼出键盘") { toggleNativeDrawer(false); setDirectSoftKeyboard(true) },
            makeDrawerBtn("还原视野") { nativeApplyQuickSetting("zoom_reset", "1"); toggleNativeDrawer(false) }
        ))
        body.addView(btnRow(
            makeDrawerBtn("直触模式") { setTouchMode(0); refreshDrawerStatus() },
            makeDrawerBtn("虚拟鼠标") { setTouchMode(1); refreshDrawerStatus() },
            makeDrawerBtn("智能混合") { setTouchMode(2); refreshDrawerStatus() }
        ))
        body.addView(btnRow(
            makeDrawerBtn("屏蔽行动动画") { nativeApplyQuickSetting("toggle_skip_anim", "1"); refreshDrawerStatus() },
            makeDrawerBtn("大扣血优化") { nativeApplyQuickSetting("toggle_big_bleed", "1"); refreshDrawerStatus() },
            makeDrawerBtn("垂直同步") { nativeApplyQuickSetting("toggle_vsync", "1"); refreshDrawerStatus() }
        ))
        body.addView(TextView(this).apply {
            text = "手势提示：双指捏合锚点缩放、双指平行滚动、双指双击还原视野（绝不误触点击）；单指长按触发悬停查看技能说明，智能混合模式长按微移呼出 GPU 放大镜。"
            setTextColor(Color.parseColor("#94A3B8"))
            textSize = 10.5f
            setPadding(0, dp(2), 0, dp(4))
        })

        body.addView(sectionHeader("自定义手机快捷按钮（可选，默认关闭）"))
        val qbm = QuickButtonsManager(
            context = this,
            container = container,
            onAction = { k, v -> nativeApplyQuickSetting(k, v) },
            onHideAllFloating = { hidden ->
                floatingHidden = hidden
                floatBall?.visibility = if (hidden) View.GONE else View.VISIBLE
                modePill?.visibility = if (hidden) View.GONE else View.VISIBLE
                if (hidden) {
                    Toast.makeText(this, "已隐藏全部悬浮控件，点击右上角「显」可一键恢复", Toast.LENGTH_SHORT).show()
                }
            },
            onCycleTouchMode = { cycleTouchMode() },
        )
        quickButtons = qbm
        val qbMasterBtn = makeDrawerBtn(if (qbm.masterEnabled) "快捷按钮:开" else "快捷按钮:关") {}
        qbMasterBtn.setOnClickListener {
            qbm.masterEnabled = !qbm.masterEnabled
            qbMasterBtn.text = if (qbm.masterEnabled) "快捷按钮:开" else "快捷按钮:关"
        }
        val qbLockBtn = makeDrawerBtn(if (qbm.locked) "位置:已锁" else "位置:可拖") {}
        qbLockBtn.setOnClickListener {
            qbm.locked = !qbm.locked
            qbLockBtn.text = if (qbm.locked) "位置:已锁" else "位置:可拖"
        }
        body.addView(btnRow(
            qbMasterBtn,
            qbLockBtn,
            makeDrawerBtn("隐藏浮窗") { toggleNativeDrawer(false); qbm.setHiddenAll(true) }
        ))
        body.addView(btnRow(
            makeDrawerBtn("左手布局") { qbm.leftHandLayout = true; Toast.makeText(this, "已切换左手快捷布局", Toast.LENGTH_SHORT).show() },
            makeDrawerBtn("右手布局") { qbm.leftHandLayout = false; Toast.makeText(this, "已切换右手快捷布局", Toast.LENGTH_SHORT).show() },
            makeDrawerBtn("重置布局") { qbm.resetLayout(); Toast.makeText(this, "已恢复默认按钮布局", Toast.LENGTH_SHORT).show() }
        ))
        body.addView(btnRow(
            makeDrawerBtn("小按钮") { qbm.sizeDp = 36 },
            makeDrawerBtn("中按钮") { qbm.sizeDp = 42 },
            makeDrawerBtn("大按钮") { qbm.sizeDp = 50 },
            makeDrawerBtn("淡透明") { qbm.alphaPct = 55 },
            makeDrawerBtn("高清晰") { qbm.alphaPct = 92 }
        ))
        // Individual toggles for all 12 quick buttons (3 rows x 4 buttons)
        QuickButtonsManager.ALL_SPECS.chunked(4).forEach { chunk ->
            val rowBtns = chunk.map { spec ->
                val b = makeDrawerBtn(if (qbm.isButtonEnabled(spec.id)) "✓${spec.label}" else spec.label) {}
                b.setOnClickListener {
                    val next = !qbm.isButtonEnabled(spec.id)
                    qbm.setButtonEnabled(spec.id, next)
                    b.text = if (next) "✓${spec.label}" else spec.label
                }
                b
            }
            body.addView(btnRow(*rowBtns.toTypedArray()))
        }

        body.addView(sectionHeader("独立变速（不影响刷新率）"))
        body.addView(btnRow(
            makeDrawerBtn("0.5x") { nativeApplyQuickSetting("speed", "0.5"); refreshDrawerStatus() },
            makeDrawerBtn("1.0x") { nativeApplyQuickSetting("speed", "1.0"); refreshDrawerStatus() },
            makeDrawerBtn("1.5x") { nativeApplyQuickSetting("speed", "1.5"); refreshDrawerStatus() },
            makeDrawerBtn("2.0x") { nativeApplyQuickSetting("speed", "2.0"); refreshDrawerStatus() },
            makeDrawerBtn("3.0x") { nativeApplyQuickSetting("speed", "3.0"); refreshDrawerStatus() }
        ))

        body.addView(sectionHeader("显示帧率（真实屏幕刷新率同步）"))
        body.addView(btnRow(
            makeDrawerBtn("原生") { nativeApplyQuickSetting("fps", "0"); refreshDrawerStatus() },
            makeDrawerBtn("30") { nativeApplyQuickSetting("fps", "30"); refreshDrawerStatus() },
            makeDrawerBtn("45") { nativeApplyQuickSetting("fps", "45"); refreshDrawerStatus() },
            makeDrawerBtn("60") { nativeApplyQuickSetting("fps", "60"); refreshDrawerStatus() }
        ))
        body.addView(btnRow(
            makeDrawerBtn("90") { nativeApplyQuickSetting("fps", "90"); refreshDrawerStatus() },
            makeDrawerBtn("120") { nativeApplyQuickSetting("fps", "120"); refreshDrawerStatus() },
            makeDrawerBtn("144") { nativeApplyQuickSetting("fps", "144"); refreshDrawerStatus() },
            makeDrawerBtn("跟随") { nativeApplyQuickSetting("fps", "4294967295"); refreshDrawerStatus() }
        ))

        body.addView(sectionHeader("GPU 延迟队列与渲染比例"))
        body.addView(btnRow(
            makeDrawerBtn("低延迟1") { nativeApplyQuickSetting("gpu_latency", "1"); refreshDrawerStatus() },
            makeDrawerBtn("均衡2") { nativeApplyQuickSetting("gpu_latency", "2"); refreshDrawerStatus() },
            makeDrawerBtn("稳定3") { nativeApplyQuickSetting("gpu_latency", "3"); refreshDrawerStatus() }
        ))
        body.addView(btnRow(
            makeDrawerBtn("75%") { nativeApplyQuickSetting("render_scale", "75"); refreshDrawerStatus() },
            makeDrawerBtn("100%") { nativeApplyQuickSetting("render_scale", "100"); refreshDrawerStatus() },
            makeDrawerBtn("125%") { nativeApplyQuickSetting("render_scale", "125"); refreshDrawerStatus() },
            makeDrawerBtn("保持比例") { nativeApplyQuickSetting("aspect", "0"); refreshDrawerStatus() },
            makeDrawerBtn("全屏") { nativeApplyQuickSetting("aspect", "1"); refreshDrawerStatus() }
        ))

        body.addView(sectionHeader("性能预设（不降低画质与分辨率）"))
        body.addView(btnRow(
            makeDrawerBtn("省电30") { nativeApplyQuickSetting("perf_mode", "2"); refreshDrawerStatus() },
            makeDrawerBtn("均衡60") { nativeApplyQuickSetting("perf_mode", "0"); refreshDrawerStatus() },
            makeDrawerBtn("极致流畅") { nativeApplyQuickSetting("perf_mode", "1"); refreshDrawerStatus() }
        ))

        body.addView(sectionHeader("音量、内存与故障诊断"))
        body.addView(btnRow(
            makeDrawerBtn("静音") { nativeApplyQuickSetting("mute", "1"); refreshDrawerStatus() },
            makeDrawerBtn("恢复声音") { nativeApplyQuickSetting("mute", "0"); refreshDrawerStatus() },
            makeDrawerBtn("性能浮层") {
                val cur = runCatching { JSONObject(nativeGetStatusJson()).optBoolean("perf_hud", false) }.getOrDefault(false)
                nativeApplyQuickSetting("perf_hud", if (cur) "0" else "1"); refreshDrawerStatus()
            }
        ))
        body.addView(btnRow(
            makeDrawerBtn("释放缓存") { nativeApplyQuickSetting("release_mem", "1"); refreshDrawerStatus() },
            makeDrawerBtn("清转圈") { nativeApplyQuickSetting("clear_loading", "1"); toggleNativeDrawer(false) }
        ))
        body.addView(btnRow(
            makeDrawerBtn("网络诊断") { nativeProbeNetwork(); nativeApplyQuickSetting("diagnostics", "1"); toggleNativeDrawer(false) },
            makeDrawerBtn("复制诊断报告") { nativeApplyQuickSetting("copy_diag", "1") }
        ))

        scroll.addView(body); drawerCard.addView(scroll); backdrop.addView(drawerCard)
        container.addView(backdrop); container.addView(ball); container.addView(pill); content.addView(container)
        qbm.rebuild()
        overlayRoot = container; floatBall = ball; drawerBackdrop = backdrop
    }

    private fun sectionHeader(title: String): TextView = TextView(this).apply {
        text = title; setTextColor(Color.parseColor("#CBD5E1")); textSize = 11.5f; setPadding(0, dp(8), 0, dp(4))
    }

    private fun btnRow(vararg buttons: Button): LinearLayout = LinearLayout(this).apply {
        orientation = LinearLayout.HORIZONTAL
        layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { bottomMargin = dp(4) }
        for (b in buttons) {
            b.layoutParams = LinearLayout.LayoutParams(0, dp(34), 1f).apply { marginEnd = dp(4) }
            addView(b)
        }
    }

    private fun makeDrawerBtn(label: String, onClick: () -> Unit): Button = Button(this).apply {
        text = label; textSize = 11f; isAllCaps = false; setTextColor(Color.WHITE); setPadding(dp(4), 0, dp(4), 0)
        background = GradientDrawable().apply {
            cornerRadius = dp(6).toFloat()
            setColor(Color.parseColor("#1E293B"))
            setStroke(1, Color.parseColor("#334155"))
        }
        setOnClickListener { onClick() }
    }

    private fun syncPillPosition(ball: View, pill: View, containerHeight: Int) {
        val below = ball.y + ball.height + dp(4)
        pill.x = ball.x
        pill.y = if (below + dp(24) <= containerHeight) below else (ball.y - dp(28)).coerceAtLeast(0f)
    }

    private fun setTouchMode(mode: Int) {
        touchModeIdx = mode.coerceIn(0, 2)
        updateBallStyle()
        nativeApplyQuickSetting("touch_mode", touchModeIdx.toString())
        val msg = when (touchModeIdx) {
            1 -> "已切换为虚拟鼠标（触控板移光标，轻触点击）"
            2 -> "已切换为智能混合（轻点点击，长按悬停/放大镜，双指滚动/缩放）"
            else -> "已切换为直触模式"
        }
        Toast.makeText(this, msg, Toast.LENGTH_SHORT).show()
    }

    private fun cycleTouchMode() {
        setTouchMode((touchModeIdx + 1) % 3)
    }

    private fun toggleCursorMode() {
        cycleTouchMode()
    }

    private fun updateBallStyle() {
        val (ballColor, pillText, pillColor, drawerText) = when (touchModeIdx) {
            1 -> listOf("#CC0284C7", "鼠标", "#CC0369A1", "模式:鼠标")
            2 -> listOf("#CC0D9488", "混合", "#CC0F766E", "模式:混合")
            else -> listOf("#CC1D4ED8", "直触", "#B81E293B", "模式:直触")
        }
        floatBall?.let { ball ->
            ball.text = "星启"
            ball.background = GradientDrawable().apply {
                shape = GradientDrawable.OVAL
                setColor(Color.parseColor(ballColor))
                setStroke(dp(1), Color.parseColor("#93C5FD"))
            }
        }
        modePill?.let { p ->
            p.text = pillText
            p.background = GradientDrawable().apply {
                cornerRadius = dp(14).toFloat()
                setColor(Color.parseColor(pillColor))
                setStroke(dp(1), Color.parseColor("#7DD3FC"))
            }
        }
        cursorDrawerBtn?.text = drawerText
    }

    private fun setDirectSoftKeyboard(show: Boolean) {
        val view = directImeView ?: return
        val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager ?: return
        if (show) {
            view.requestFocus()
            view.post {
                view.requestFocus()
                imm.showSoftInput(view, InputMethodManager.SHOW_IMPLICIT)
            }
        } else {
            imm.hideSoftInputFromWindow(view.windowToken, 0)
            view.clearFocus()
            enterImmersiveMode()
        }
    }

    private fun toggleNativeDrawer(show: Boolean) {
        drawerBackdrop?.visibility = if (show) View.VISIBLE else View.GONE
        if (!floatingHidden) {
            floatBall?.visibility = if (show) View.GONE else View.VISIBLE
            modePill?.visibility = if (show) View.GONE else View.VISIBLE
        }
        quickButtons?.setDrawerVisible(show)
        if (show) {
            (drawerBackdrop?.getChildAt(0) as? View)?.setPadding(
                dp(14) + safeInsetLeft,
                dp(12) + safeInsetTop,
                dp(14),
                dp(12) + safeInsetBottom
            )
            refreshDrawerStatus()
        } else {
            scheduleAutoFade()
        }
    }

    private fun refreshDrawerStatus() {
        try {
            val j = JSONObject(nativeGetStatusJson())
            touchModeIdx = j.optInt("touch_mode", touchModeIdx).coerceIn(0, 2)
            updateBallStyle()
            drawerStatusText?.text = "屏幕:${j.optDouble("display_hz", 60.0).toInt()}Hz(最高${j.optDouble("display_max_hz", 60.0).toInt()}Hz) | 逻辑:${j.optDouble("logic_fps")} 渲染:${j.optDouble("game_render_fps")} 呈现:${j.optDouble("present_fps")}FPS\n变速:${j.optDouble("speed")}x | 队列:${j.optInt("gpu_latency", 2)} | 比例:${j.optInt("render_scale_pct", 100)}% | 内存:${j.optLong("rss_mb")}MB | 限帧:${j.optString("limit_reason")}"
        } catch (_: Exception) {}
    }

    private fun scheduleAutoFade() {
        cancelAutoFade()
        val r = Runnable {
            floatBall?.animate()?.alpha(0.45f)?.setDuration(300)?.start()
            modePill?.animate()?.alpha(0.45f)?.setDuration(300)?.start()
        }
        autoFadeRunnable = r
        mainHandler.postDelayed(r, 4000L)
    }

    private fun cancelAutoFade() { autoFadeRunnable?.let { mainHandler.removeCallbacks(it) }; autoFadeRunnable = null }
}

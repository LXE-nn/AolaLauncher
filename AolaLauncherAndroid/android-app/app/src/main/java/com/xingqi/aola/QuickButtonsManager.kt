package com.xingqi.aola

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.TextView
import kotlin.math.abs

/**
 * Optional, in-app floating Quick Action Buttons for mobile play (v0.8.0).
 *
 * Clean by default (disabled until user turns on desired buttons).
 * Supports free drag, edge snap, position lock, size & opacity presets, left/right-hand presets,
 * individual button visibility toggles, layout persistence, and temporary hide-all + restore handle.
 * Strictly maps single manual actions (never auto-clicks or automates gameplay).
 */
class QuickButtonsManager(
    private val context: Context,
    private val container: FrameLayout,
    private val onAction: (key: String, value: String) -> Unit,
    private val onHideAllFloating: (hidden: Boolean) -> Unit,
    private val onCycleTouchMode: () -> Unit,
) {
    data class Spec(
        val id: String,
        val label: String,
        val isToggle: Boolean = false,
        val defaultEnabled: Boolean = false,
    )

    companion object {
        private const val PREF_NAME = "xingqi_quick_buttons_v1"
        val ALL_SPECS = listOf(
            Spec("lmb_click", "左键", false, true),
            Spec("lmb_hold", "按住", true, false),
            Spec("wheel_up", "滚轮↑", false, true),
            Spec("wheel_down", "滚轮↓", false, true),
            Spec("key_esc", "Esc", false, false),
            Spec("key_enter", "Enter", false, false),
            Spec("keyboard", "键盘", false, false),
            Spec("hover_toggle", "悬停", true, true),
            Spec("loupe_toggle", "放大镜", true, true),
            Spec("zoom_reset", "还原", false, false),
            Spec("touch_mode", "切模式", false, false),
            Spec("hide_all", "隐藏", false, false),
        )
    }

    private val prefs = context.getSharedPreferences(PREF_NAME, Context.MODE_PRIVATE)
    private val views = LinkedHashMap<String, TextView>()
    private val toggleState = HashMap<String, Boolean>()
    private var restoreHandle: TextView? = null
    private var allHidden = false

    var masterEnabled: Boolean
        get() = prefs.getBoolean("master_enabled", false)
        set(value) {
            prefs.edit().putBoolean("master_enabled", value).apply()
            rebuild()
        }

    var locked: Boolean
        get() = prefs.getBoolean("locked", false)
        set(value) {
            prefs.edit().putBoolean("locked", value).apply()
        }

    var sizeDp: Int
        get() = prefs.getInt("size_dp", 42).coerceIn(32, 60)
        set(value) {
            prefs.edit().putInt("size_dp", value.coerceIn(32, 60)).apply()
            rebuild()
        }

    var alphaPct: Int
        get() = prefs.getInt("alpha_pct", 78).coerceIn(35, 100)
        set(value) {
            prefs.edit().putInt("alpha_pct", value.coerceIn(35, 100)).apply()
            applyStyleToAll()
        }

    var leftHandLayout: Boolean
        get() = prefs.getBoolean("left_hand", false)
        set(value) {
            prefs.edit().putBoolean("left_hand", value).apply()
            applyHandPreset(value)
        }

    fun isButtonEnabled(id: String): Boolean {
        val def = ALL_SPECS.find { it.id == id }?.defaultEnabled ?: false
        return prefs.getBoolean("btn_on_$id", def)
    }

    fun setButtonEnabled(id: String, enabled: Boolean) {
        prefs.edit().putBoolean("btn_on_$id", enabled).apply()
        rebuild()
    }

    fun resetLayout() {
        val ed = prefs.edit()
        for (s in ALL_SPECS) {
            ed.remove("pos_x_${s.id}")
            ed.remove("pos_y_${s.id}")
        }
        ed.apply()
        applyHandPreset(leftHandLayout)
    }

    fun setHiddenAll(hidden: Boolean) {
        allHidden = hidden
        for (v in views.values) {
            v.visibility = if (hidden) View.GONE else View.VISIBLE
        }
        restoreHandle?.visibility = if (hidden) View.VISIBLE else View.GONE
        onHideAllFloating(hidden)
    }

    fun setDrawerVisible(drawerOpen: Boolean) {
        if (allHidden) return
        val vis = if (drawerOpen) View.GONE else View.VISIBLE
        for (v in views.values) {
            v.visibility = vis
        }
    }

    private fun dp(v: Int): Int = (v * context.resources.displayMetrics.density).toInt()

    private fun applyHandPreset(leftHand: Boolean) {
        val ed = prefs.edit()
        val enabledSpecs = ALL_SPECS.filter { isButtonEnabled(it.id) }
        val cols = 2
        val baseX = if (leftHand) 0.04f else 0.86f
        val colStep = if (leftHand) 0.08f else -0.08f
        enabledSpecs.forEachIndexed { idx, spec ->
            val col = idx % cols
            val row = idx / cols
            val rx = (baseX + col * colStep).coerceIn(0.02f, 0.94f)
            val ry = (0.20f + row * 0.14f).coerceIn(0.08f, 0.88f)
            ed.putFloat("pos_x_${spec.id}", rx)
            ed.putFloat("pos_y_${spec.id}", ry)
        }
        ed.apply()
        rebuild()
    }

    private fun makeBg(active: Boolean): GradientDrawable = GradientDrawable().apply {
        cornerRadius = dp(sizeDp / 2).toFloat()
        setColor(Color.parseColor(if (active) "#D90284C7" else "#B81E293B"))
        setStroke(dp(1), Color.parseColor(if (active) "#7DD3FC" else "#64748B"))
    }

    private fun applyStyleToAll() {
        val alphaF = alphaPct / 100f
        for ((id, v) in views) {
            v.alpha = alphaF
            v.background = makeBg(toggleState[id] == true)
        }
    }

    @SuppressLint("ClickableViewAccessibility")
    fun rebuild() {
        for (v in views.values) {
            container.removeView(v)
        }
        views.clear()

        if (restoreHandle == null) {
            val h = TextView(context).apply {
                text = "显"
                textSize = 10f
                setTextColor(Color.WHITE)
                gravity = Gravity.CENTER
                alpha = 0.55f
                visibility = View.GONE
                background = GradientDrawable().apply {
                    cornerRadius = dp(12).toFloat()
                    setColor(Color.parseColor("#AA1D4ED8"))
                }
                layoutParams = FrameLayout.LayoutParams(dp(26), dp(26), Gravity.TOP or Gravity.END).apply {
                    topMargin = dp(8)
                    marginEnd = dp(6)
                }
                setOnClickListener { setHiddenAll(false) }
            }
            restoreHandle = h
            container.addView(h)
        }

        if (!masterEnabled) return

        val szPx = dp(sizeDp)
        val alphaF = alphaPct / 100f
        val enabledSpecs = ALL_SPECS.filter { isButtonEnabled(it.id) }

        enabledSpecs.forEachIndexed { idx, spec ->
            val tv = TextView(context).apply {
                text = spec.label
                textSize = (sizeDp * 0.24f).coerceIn(9.5f, 13f)
                setTextColor(Color.WHITE)
                gravity = Gravity.CENTER
                alpha = alphaF
                elevation = dp(4).toFloat()
                background = makeBg(toggleState[spec.id] == true)
                layoutParams = FrameLayout.LayoutParams(szPx, szPx)
                visibility = if (allHidden) View.GONE else View.VISIBLE
            }

            val defaultX = if (leftHandLayout) 0.04f + (idx % 2) * 0.08f else 0.90f - (idx % 2) * 0.08f
            val defaultY = (0.20f + (idx / 2) * 0.14f).coerceIn(0.08f, 0.88f)
            val rx = prefs.getFloat("pos_x_${spec.id}", defaultX)
            val ry = prefs.getFloat("pos_y_${spec.id}", defaultY)

            container.addView(tv)
            views[spec.id] = tv

            container.post {
                val maxW = (container.width - szPx).coerceAtLeast(1).toFloat()
                val maxH = (container.height - szPx).coerceAtLeast(1).toFloat()
                tv.x = (rx * maxW).coerceIn(0f, maxW)
                tv.y = (ry * maxH).coerceIn(0f, maxH)
            }

            var downRawX = 0f
            var downRawY = 0f
            var startX = 0f
            var startY = 0f
            var moved = false

            tv.setOnTouchListener { v, ev ->
                when (ev.actionMasked) {
                    MotionEvent.ACTION_DOWN -> {
                        downRawX = ev.rawX
                        downRawY = ev.rawY
                        startX = v.x
                        startY = v.y
                        moved = false
                        v.alpha = 1.0f
                        true
                    }
                    MotionEvent.ACTION_MOVE -> {
                        if (!locked) {
                            val dx = ev.rawX - downRawX
                            val dy = ev.rawY - downRawY
                            if (abs(dx) > dp(6) || abs(dy) > dp(6)) moved = true
                            if (moved) {
                                val maxW = (container.width - v.width).coerceAtLeast(1).toFloat()
                                val maxH = (container.height - v.height).coerceAtLeast(1).toFloat()
                                v.x = (startX + dx).coerceIn(0f, maxW)
                                v.y = (startY + dy).coerceIn(0f, maxH)
                            }
                        }
                        true
                    }
                    MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                        v.alpha = alphaPct / 100f
                        if (!moved && ev.actionMasked == MotionEvent.ACTION_UP) {
                            triggerButton(spec, tv)
                        } else if (moved) {
                            val maxW = (container.width - v.width).coerceAtLeast(1).toFloat()
                            val maxH = (container.height - v.height).coerceAtLeast(1).toFloat()
                            // Snap lightly to nearest side edge if within 24dp of margin
                            var fx = v.x
                            if (fx < dp(24)) fx = dp(4).toFloat()
                            else if (maxW - fx < dp(24)) fx = (maxW - dp(4)).coerceAtLeast(0f)
                            v.x = fx
                            prefs.edit()
                                .putFloat("pos_x_${spec.id}", (fx / maxW).coerceIn(0f, 1f))
                                .putFloat("pos_y_${spec.id}", (v.y / maxH).coerceIn(0f, 1f))
                                .apply()
                        }
                        true
                    }
                    else -> false
                }
            }
        }
    }

    private fun triggerButton(spec: Spec, tv: TextView) {
        when (spec.id) {
            "hide_all" -> setHiddenAll(true)
            "touch_mode" -> onCycleTouchMode()
            else -> {
                if (spec.isToggle) {
                    val next = !(toggleState[spec.id] ?: false)
                    toggleState[spec.id] = next
                    tv.background = makeBg(next)
                    onAction(spec.id, if (next) "1" else "0")
                } else {
                    onAction(spec.id, "1")
                }
            }
        }
    }

    fun destroy() {
        for (v in views.values) {
            container.removeView(v)
        }
        views.clear()
        restoreHandle?.let { container.removeView(it) }
        restoreHandle = null
    }
}

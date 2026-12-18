package io.github.muness.androidnaa

import android.app.Activity
import android.app.AlertDialog
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import androidx.window.layout.WindowInfoTracker
import com.openhorizonlabs.hiphi.dj.Hinge
import com.openhorizonlabs.hiphi.dj.hinge
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

// The upstream host uses android.app.Activity, not a LifecycleOwner.
private fun View.trackFold(activity: Activity, change: (Hinge?) -> Unit) {
    addOnAttachStateChangeListener(object : View.OnAttachStateChangeListener {
        private var job: Job? = null
        override fun onViewAttachedToWindow(view: View) {
            change(activity.hinge(null))
            job = CoroutineScope(Dispatchers.Main.immediate).launch {
                WindowInfoTracker.getOrCreate(activity).windowLayoutInfo(activity).collect { change(activity.hinge(it)) }
            }
        }
        override fun onViewDetachedFromWindow(view: View) { job?.cancel() }
    })
}

/** Keep the same views and listeners when folding, including any unsaved name edit. */
internal class EndpointPanels(
    activity: Activity, private val page: ScrollView, private val more: LinearLayout, private val toggle: Button,
) : FrameLayout(activity) {
    private val root = page.getChildAt(0) as LinearLayout
    private val settings = ScrollView(activity)
    private val origin = IntArray(2)
    private var fold: Hinge? = null
    private var expanded = false

    init {
        page.fitsSystemWindows = false
        fitsSystemWindows = true
        addView(page)
        settings.setPadding(root.paddingLeft, root.paddingTop, root.paddingRight, root.paddingBottom)
        settings.visibility = GONE
        addView(settings)
        trackFold(activity) { hinge ->
            if (hinge != fold) {
                fold = hinge
                arrange()
            }
        }
        // The native action bar puts the content origin below the window origin.
        addOnLayoutChangeListener { _, l, t, r, b, oldL, oldT, oldR, oldB ->
            if (l != oldL || t != oldT || r != oldR || b != oldB) arrange()
        }
    }

    private fun arrange() {
        if (width == 0 || height == 0) return
        getLocationInWindow(origin)
        val gap = fold
        val split = gap != null
        if (!split && settings.visibility != VISIBLE) return
        if (split != (settings.visibility == VISIBLE)) {
            if (split) {
                expanded = more.visibility == VISIBLE
                root.removeView(more)
                settings.addView(more, LayoutParams(MATCH_PARENT, LayoutParams.WRAP_CONTENT))
                more.visibility = VISIBLE
                toggle.visibility = GONE
                settings.visibility = VISIBLE
            } else {
                settings.removeView(more)
                root.addView(more, LinearLayout.LayoutParams(MATCH_PARENT, LayoutParams.WRAP_CONTENT))
                more.visibility = if (expanded) VISIBLE else GONE
                toggle.text = if (expanded) "Less" else "More"
                toggle.visibility = VISIBLE
                settings.visibility = GONE
            }
        }
        val first = LayoutParams(MATCH_PARENT, MATCH_PARENT)
        val second = LayoutParams(MATCH_PARENT, MATCH_PARENT)
        if (gap != null && gap.vertical) {
            first.rightMargin = width + origin[0] - paddingRight - gap.start
            second.leftMargin = gap.end - origin[0] - paddingLeft
        } else if (gap != null) {
            first.bottomMargin = height + origin[1] - paddingBottom - gap.start
            second.topMargin = gap.end - origin[1] - paddingTop
        }
        page.layoutParams = first
        settings.layoutParams = second
    }
}

/** Setup and diagnostics approvals are separate windows. Keep them on the first screen too. */
internal class PanelDialog : AlertDialog.Builder {
    private val activity: Activity
    constructor(host: Activity) : super(host) { activity = host }
    constructor(host: Activity, theme: Int) : super(host, theme) { activity = host }

    override fun create(): AlertDialog = super.create().also { dialog ->
        val window = requireNotNull(dialog.window)
        val original = window.attributes
        val width = original.width
        val height = original.height
        val gravity = original.gravity
        window.decorView.trackFold(activity) { fold ->
            window.setGravity(when {
                fold == null -> gravity
                fold.vertical -> Gravity.LEFT or Gravity.CENTER_VERTICAL
                else -> Gravity.TOP or Gravity.CENTER_HORIZONTAL
            })
            window.setLayout(if (fold?.vertical == true) fold.start else width,
                if (fold?.vertical == false) fold.start else height)
        }
    }
}

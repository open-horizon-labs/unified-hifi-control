package com.openhorizonlabs.hiphi.dj

import android.app.Activity
import android.content.Context
import android.graphics.Rect
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowLayoutInfo
import androidx.window.layout.WindowMetricsCalculator

internal data class Hinge(val vertical: Boolean, val start: Int, val end: Int)

/** A mask is display-relative. Both panes must actually be inside this app window. */
internal fun Hinge.inWindow(origin: Int, extent: Int): Hinge? =
    if (start > origin && end > start && end < origin + extent) copy(start = start - origin, end = end - origin)
    else null

internal fun Activity.hinge(layout: WindowLayoutInfo?): Hinge? {
    val fold = layout?.displayFeatures?.firstOrNull { it is FoldingFeature && it.isSeparating } as? FoldingFeature
    val reported = fold?.bounds?.let {
        if (fold.orientation == FoldingFeature.Orientation.VERTICAL) Hinge(true, it.left, it.right)
        else Hinge(false, it.top, it.bottom)
    }
    return if (reported != null && reported.end > reported.start) reported else displayMask() ?: reported
}

/** Some Duo ROMs publish a flat, zero-width fold through WindowManager. Microsoft's
 * optional system library reports the actual occluded pixels, including rotation. */
private fun Activity.displayMask(): Hinge? {
    if (!packageManager.hasSystemFeature("com.microsoft.device.display.displaymask")) return null
    val rotation = window.decorView.display?.rotation ?: return null
    val bounds = WindowMetricsCalculator.getOrCreate().computeCurrentWindowMetrics(this).bounds
    val masks = try {
        val type = Class.forName("com.microsoft.device.display.DisplayMask")
        val mask = type.getMethod("fromResourcesRectApproximation", Context::class.java).invoke(null, this) ?: return null
        type.getMethod("getBoundingRectsForRotation", Integer.TYPE).invoke(mask, rotation) as? List<*>
    } catch (_: ReflectiveOperationException) {
        return null
    }
    return masks?.filterIsInstance<Rect>()?.firstNotNullOfOrNull { rect ->
        when {
            rect.top <= bounds.top && rect.bottom >= bounds.bottom ->
                Hinge(true, rect.left, rect.right).inWindow(bounds.left, bounds.width())
            rect.left <= bounds.left && rect.right >= bounds.right ->
                Hinge(false, rect.top, rect.bottom).inWindow(bounds.top, bounds.height())
            else -> null
        }
    }
}

package com.openhorizonlabs.hiphi.dj

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.absolutePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.sizeIn
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.Popup
import androidx.compose.ui.window.PopupPositionProvider
import androidx.compose.ui.window.PopupProperties

internal val LocalHinge = staticCompositionLocalOf<Hinge?> { null }
internal val LocalMenuBounds = compositionLocalOf<IntRect?> { null }

// Material dropdowns fit the entire window, not the physical panel containing the anchor.
private class PanelPosition(private val panel: IntRect) : PopupPositionProvider {
    override fun calculatePosition(
        anchorBounds: IntRect, windowSize: IntSize, layoutDirection: LayoutDirection, popupContentSize: IntSize,
    ): IntOffset {
        val (width, height) = popupContentSize
        val x = if (layoutDirection == LayoutDirection.Ltr) anchorBounds.left else anchorBounds.right - width
        val y = if (anchorBounds.bottom + height <= panel.bottom) anchorBounds.bottom else anchorBounds.top - height
        return IntOffset(
            x.coerceIn(panel.left, maxOf(panel.left, panel.right - width)),
            y.coerceIn(panel.top, maxOf(panel.top, panel.bottom - height)),
        )
    }
}

@Composable
internal fun PaneMenu(expanded: Boolean, onDismissRequest: () -> Unit, content: @Composable ColumnScope.() -> Unit) {
    val panel = LocalMenuBounds.current
    if (panel == null) {
        DropdownMenu(expanded, onDismissRequest, content = content)
    } else if (expanded) {
        val density = LocalDensity.current
        Popup(remember(panel) { PanelPosition(panel) }, onDismissRequest, PopupProperties(focusable = true)) {
            Surface(
                modifier = with(density) { Modifier.sizeIn(maxWidth = panel.width.toDp(), maxHeight = panel.height.toDp()) },
                shape = MaterialTheme.shapes.extraSmall,
                color = MaterialTheme.colorScheme.surfaceContainer,
                shadowElevation = 3.dp,
            ) {
                Column(Modifier.width(IntrinsicSize.Max).verticalScroll(rememberScrollState()).padding(vertical = 8.dp), content = content)
            }
        }
    }
}

// Dialogs and sheets open on the detail panel, leaving the deck in view.
@Composable
internal fun detailOverlay(): Modifier {
    val hinge = LocalHinge.current ?: return Modifier
    val inset = with(LocalDensity.current) { hinge.end.toDp() }
    return if (hinge.vertical) Modifier.absolutePadding(left = inset) else Modifier.absolutePadding(top = inset)
}

@Composable
internal fun PaneAlert(
    onDismissRequest: () -> Unit,
    title: @Composable () -> Unit,
    text: @Composable () -> Unit,
    confirmButton: @Composable () -> Unit,
    dismissButton: (@Composable () -> Unit)? = null,
) {
    AlertDialog(
        onDismissRequest = onDismissRequest, title = title, text = text,
        confirmButton = confirmButton, dismissButton = dismissButton,
        modifier = detailOverlay(), properties = DialogProperties(usePlatformDefaultWidth = LocalHinge.current == null),
    )
}

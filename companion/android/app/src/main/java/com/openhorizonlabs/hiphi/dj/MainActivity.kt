package com.openhorizonlabs.hiphi.dj

import android.app.Application
import android.content.Context
import android.graphics.Rect
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.foundation.Image
import androidx.compose.foundation.clickable
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.roundToIntRect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import androidx.window.layout.WindowMetricsCalculator
import com.openhorizonlabs.hiphi.DJEngine
import org.json.JSONObject

class HiPhi : Application() {
    var engineError: String? = null
        private set

    override fun onCreate() {
        super.onCreate()
        try {
            DJEngine.initialize(this)
        } catch (_: LinkageError) {
            engineError = "The player engine couldn’t load. Install the ARM64 build of HiPhi DJ."
        } catch (_: Exception) {
            engineError = "The player couldn’t open its private storage. Check available space and reopen HiPhi DJ."
        }
    }
}

class MainActivity : ComponentActivity() {
    private val dj by viewModels<DJSession>()
    private val engineError get() = (application as HiPhi).engineError

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        val layouts = WindowInfoTracker.getOrCreate(this).windowLayoutInfo(this)
        setContent {
            val layout by layouts.collectAsStateWithLifecycle(initialValue = null)
            val hinge = remember(layout, LocalConfiguration.current) {
                val fold = layout?.displayFeatures?.filterIsInstance<FoldingFeature>()?.firstOrNull { it.isSeparating }
                val reported = fold?.bounds?.let {
                    if (fold.orientation == FoldingFeature.Orientation.VERTICAL) Hinge(true, it.left, it.right)
                    else Hinge(false, it.top, it.bottom)
                }
                if (reported != null && reported.end > reported.start) reported
                else displayMask() ?: reported
            }
            MaterialTheme(colorScheme = if (isSystemInDarkTheme()) night else day) {
                Surface(Modifier.fillMaxSize()) {
                    val error = engineError
                    if (error == null) CompositionLocalProvider(LocalHinge provides hinge) {
                        DJApp(dj)
                    } else Text(error, Modifier.safeDrawingPadding().padding(24.dp))
                }
            }
        }
    }

    override fun onStart() {
        super.onStart()
        if (engineError == null) dj.foreground()
    }

    override fun onStop() {
        if (!isChangingConfigurations && engineError == null) dj.background()
        super.onStop()
    }
}

private val navy = Color(0xff071a2e)
private val cyan = Color(0xff00c8f0)
private val paper = Color(0xfff8fafb)
private val night = darkColorScheme(
    primary = cyan, onPrimary = navy, primaryContainer = Color(0xff074961), onPrimaryContainer = paper,
    secondary = Color(0xff92deed), onSecondary = navy, secondaryContainer = Color(0xff164359),
    onSecondaryContainer = paper, tertiary = Color(0xffa7e4cf),
    background = navy, surface = navy, onBackground = paper, onSurface = paper,
    surfaceVariant = Color(0xff16344b), onSurfaceVariant = Color(0xffb6cbda),
    surfaceContainer = Color(0xff0e273d), surfaceContainerLow = Color(0xff0c2237),
    surfaceContainerHigh = Color(0xff132f47), surfaceContainerHighest = Color(0xff193851),
    outline = Color(0xff829fb2), outlineVariant = Color(0xff365369),
)
private val day = lightColorScheme(
    primary = Color(0xff006980), onPrimary = Color.White, primaryContainer = Color(0xffc0f1fa), onPrimaryContainer = navy,
    secondary = Color(0xff355c70), onSecondary = Color.White, secondaryContainer = Color(0xffd6eef4),
    onSecondaryContainer = navy, tertiary = Color(0xff196957),
    background = paper, surface = paper, onBackground = navy, onSurface = navy,
    surfaceVariant = Color(0xffe2edf2), onSurfaceVariant = Color(0xff455f70),
    surfaceContainer = Color(0xffedf3f6), surfaceContainerLow = Color(0xfff0f6f9),
    surfaceContainerHigh = Color(0xffe4eef2), surfaceContainerHighest = Color(0xffd8e8ee),
    outline = Color(0xff647d8a), outlineVariant = Color(0xffc1d2d9),
)

enum class Page(val label: String) {
    Deck("HiPhi DJ"), Controls("Controls"), Players("Players"), Library("Roon library"), Search("Search"),
    Queue("Queue"), Details("Track details"), Lyrics("Lyrics"), History("Listening history"),
    Profile("Listening preferences"), Models("Models"), Diagnostics("Diagnostics"), HQPlayer("HQPlayer"),
    Bridge("Unified Hi-Fi Control"),
}

@Composable fun Section(text: String) {
    Text(text, Modifier.padding(top = 12.dp).semantics { heading() },
        style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
}

@Composable fun Hint(text: String) {
    Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

internal data class Hinge(val vertical: Boolean, val start: Int, val end: Int)

/** A mask is display-relative. Both panes must actually be inside this app window. */
internal fun Hinge.inWindow(origin: Int, extent: Int): Hinge? =
    if (start > origin && end > start && end < origin + extent) copy(start = start - origin, end = end - origin)
    else null

/** Some Duo ROMs publish a flat, zero-width fold through WindowManager. Microsoft's
 * optional system library reports the actual occluded pixels, including rotation. */
private fun MainActivity.displayMask(): Hinge? {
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

@Composable
private fun DJApp(dj: DJSession) {
    val hinge = LocalHinge.current
    val page = dj.page
    BackHandler(page != Page.Deck) { dj.back() }
    val density = LocalDensity.current
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val split = hinge?.vertical ?: (maxWidth >= 840.dp)
        val first = with(density) { hinge?.start?.toDp() }
        val last = with(density) { hinge?.end?.toDp() }
        if (split || hinge != null) {
            // Coordinates are window-relative. Keep both panes and every touch target off the hinge.
            val other = if (page == Page.Deck) {
                if (dj.room == null) Page.Players else Page.Controls
            } else page
            if (split) Row(Modifier.fillMaxSize()) {
                Pane(dj, Page.Deck, Modifier.width(first ?: (this@BoxWithConstraints.maxWidth * 0.45f)).fillMaxHeight(),
                    true, WindowInsetsSides.Left + WindowInsetsSides.Vertical)
                if (last != null && first != null) Spacer(Modifier.width(last - first)) else VerticalDivider()
                Pane(dj, other, Modifier.weight(1f).fillMaxHeight(), false, WindowInsetsSides.Right + WindowInsetsSides.Vertical)
            } else Column(Modifier.fillMaxSize()) {
                Pane(dj, Page.Deck, Modifier.height(first!!).fillMaxWidth(), true, WindowInsetsSides.Top + WindowInsetsSides.Horizontal)
                Spacer(Modifier.height(last!! - first))
                Pane(dj, other, Modifier.weight(1f).fillMaxWidth(), false, WindowInsetsSides.Bottom + WindowInsetsSides.Horizontal)
            }
        } else Pane(dj, page, Modifier.fillMaxSize(), true)
    }
    if (dj.confirmation.isNotBlank()) PaneAlert(
        onDismissRequest = dj::end, title = { Text("Keep the next song?") },
        text = { Text(dj.confirmation, Modifier.verticalScroll(rememberScrollState())) },
        confirmButton = { TextButton({ dj.cue("accept") }, enabled = !dj.busy) { Text("Add to end") } },
        dismissButton = { TextButton(dj::end) { Text("Cancel") } },
    )
}

@Composable
private fun Pane(dj: DJSession, page: Page, modifier: Modifier, primary: Boolean, edges: WindowInsetsSides? = null) {
    var bounds by remember { mutableStateOf<IntRect?>(null) }
    val spanned = LocalHinge.current != null
    val measure = if (spanned) Modifier.onGloballyPositioned {
        bounds = it.boundsInWindow().roundToIntRect()
    } else Modifier
    CompositionLocalProvider(LocalMenuBounds provides if (spanned) bounds else null) {
        PaneContents(dj, page, modifier, primary, edges, measure)
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun PaneContents(dj: DJSession, page: Page, modifier: Modifier, primary: Boolean, edges: WindowInsetsSides?, measure: Modifier) {
    val side = edges != null
    val navigation = (page == Page.Deck || page == Page.Controls || page == Page.Search) &&
        (!side || (!primary && dj.room?.optBoolean("canSearch") == true)) && !WindowInsets.isImeVisible
    val safe = WindowInsets.safeDrawing
    val insets = if (edges == null) safe else safe.only(edges)
    // Let the bar paint through the gesture area, but keep its buttons above it.
    val outer = if (navigation) insets.only(WindowInsetsSides.Horizontal + WindowInsetsSides.Top) else insets
    Column(modifier.windowInsetsPadding(outer).then(measure)) {
        Header(dj, page, primary)
        if (primary && dj.busy) LinearProgressIndicator(Modifier.fillMaxWidth())
        BoxWithConstraints(Modifier.fillMaxWidth().weight(1f)) {
            Column(Modifier.fillMaxSize()) {
                if (primary) {
                    val playersVisible = dj.page == Page.Players || (side && dj.page == Page.Deck && dj.room == null)
                    // Bound a long notice without reserving space for a short one.
                    Status(dj, playersVisible, Modifier.heightIn(max = this@BoxWithConstraints.maxHeight / 3))
                }
                Box(Modifier.fillMaxWidth().weight(1f)) {
                    when (page) {
                        Page.Deck -> Deck(dj)
                        Page.Controls -> Controls(dj, !side)
                        Page.Players -> Players(dj)
                        Page.Library -> Library(dj)
                        Page.Search -> Search(dj)
                        Page.Queue -> Queue(dj)
                        Page.Details, Page.Lyrics -> Record(dj, page == Page.Lyrics)
                        Page.History -> History(dj)
                        Page.Profile -> Profile(dj)
                        Page.Models -> ModelSettings(dj)
                        Page.Diagnostics -> Diagnostics(dj)
                        Page.HQPlayer -> HQPlayer(dj)
                        Page.Bridge -> Bridge(dj)
                    }
                }
            }
            if (primary) SnackbarHost(dj.acknowledgements, Modifier.align(Alignment.BottomCenter))
        }
        if (navigation) {
            NavigationBar(windowInsets = insets.only(WindowInsetsSides.Bottom)) {
                for (target in listOf(Page.Deck, Page.Search, Page.Controls)) {
                    if (side && target == Page.Deck) continue
                    if (target == Page.Search && dj.room?.optBoolean("canSearch") != true) continue
                    NavigationBarItem(selected = page == target, onClick = { dj.open(target) },
                        icon = { Icon(when (target) {
                            Page.Deck -> Icons.Filled.Album
                            Page.Search -> Icons.Filled.Search
                            else -> Icons.Filled.Tune
                        }, null) }, label = { Text(if (target == Page.Deck) "DJ" else target.label) })
                }
            }
        }
    }
}

@Composable
private fun Header(dj: DJSession, page: Page, primary: Boolean) {
    var choosing by remember { mutableStateOf(false) }
    var more by remember { mutableStateOf(false) }
    Row(Modifier.fillMaxWidth().heightIn(min = 56.dp).padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        if (page != Page.Deck && dj.page != Page.Deck) IconButton(dj::back) {
            Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back")
        } else Image(painterResource(R.drawable.hiphi), null, Modifier.padding(horizontal = 10.dp).size(32.dp).clip(RoundedCornerShape(7.dp)))
        Text(page.label, Modifier.weight(1f).semantics { heading() }, style = MaterialTheme.typography.titleLarge,
            fontWeight = FontWeight.SemiBold, maxLines = 2, overflow = TextOverflow.Ellipsis)
        if (primary && (dj.room != null || dj.rooms.isNotEmpty())) Box {
            TextButton({ choosing = true }, Modifier.widthIn(max = 148.dp)) {
                Icon(Icons.Filled.PushPin, "Pin room", Modifier.size(16.dp))
                Spacer(Modifier.width(6.dp))
                Text(dj.room?.str("name") ?: "Rooms", maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
            PaneMenu(choosing, { choosing = false }) {
                for (room in dj.rooms) DropdownMenuItem(
                    text = { Text(roomLabel(room)) },
                    onClick = { choosing = false; dj.pin(room.str("id")) },
                    trailingIcon = { if (room.str("id") == dj.roomId) Icon(Icons.Filled.Check, "Pinned") },
                )
                DropdownMenuItem(text = { Text("Refresh rooms") }, onClick = { choosing = false; dj.refresh() })
            }
        }
        if (primary) Box {
            IconButton({ more = true }) { Icon(Icons.Filled.MoreVert, "More options") }
            PaneMenu(more, { more = false }) {
                for (target in listOf(Page.Players, Page.Library, Page.HQPlayer, Page.History, Page.Profile, Page.Models, Page.Diagnostics, Page.Bridge)) {
                    if (target == Page.Library && !dj.roomId.startsWith("roon:")) continue
                    if (target == Page.HQPlayer && dj.room?.str("hqpTarget").isNullOrBlank()) continue
                    DropdownMenuItem(text = { Text(target.label) }, onClick = { more = false; dj.open(target) })
                }
            }
        }
    }
}

private fun roomLabel(room: JSONObject) = "${room.str("name")} · ${room.str("provider")}"

@Composable
private fun Status(dj: DJSession, playersVisible: Boolean, modifier: Modifier) {
    val connection = dj.connection
    val direct = connection.directRoon()
    val approval = !playersVisible && connection.str("state") == "authorizing" && direct != DirectRoon.Ready
    if (!approval && dj.notice.isBlank()) return
    Surface(color = MaterialTheme.colorScheme.surfaceContainerHigh, modifier = modifier.fillMaxWidth()) {
        Column(Modifier.verticalScroll(rememberScrollState()).padding(start = 16.dp, end = 6.dp, top = 4.dp, bottom = 4.dp)
            .semantics { liveRegion = LiveRegionMode.Polite }) {
            if (approval) {
                val extension = LanSettings.extensionName(connection)
                Text(LanSettings.roonHeadline(connection, extension), style = MaterialTheme.typography.bodyMedium)
                if (direct != null) {
                    Text("Recommended: Enable $extension in Roon → Settings → Extensions.", style = MaterialTheme.typography.bodyMedium)
                    DirectRoonButton(dj, connection, !dj.busy)
                }
                if (direct?.optedIn != true) {
                    TextButton(dj::retryApproval, enabled = !dj.busy) { Text("Request approval again") }
                }
            }
            if (dj.notice.isNotBlank()) Row(verticalAlignment = Alignment.CenterVertically) {
                Text(dj.notice, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
                IconButton({ dj.tell("") }) { Icon(Icons.Filled.Close, "Dismiss message") }
            }
        }
    }
}

@Composable
fun Controls(dj: DJSession, showTransport: Boolean = true) {
    Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(horizontal = 16.dp, vertical = 8.dp)) {
        val room = dj.room
        if (room != null && showTransport) {
            val track = room.optJSONObject("current")
            Row(Modifier.fillMaxWidth().padding(vertical = 12.dp), verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(14.dp)) {
                Art(track, dj, Modifier.size(72.dp).clip(RoundedCornerShape(6.dp)))
                Column(Modifier.weight(1f)) {
                    Text(track?.str("title") ?: room.str("name"), style = MaterialTheme.typography.titleLarge)
                    Hint(track?.str("artist") ?: room.str("state"))
                }
            }
            Transport(dj)
        }
        Section("Rooms")
        if (dj.rooms.isEmpty()) Hint("Connect a player on your Wi-Fi to pin a room.")
        for (zone in dj.rooms) {
            val pinned = zone.str("id") == dj.roomId
            Row(Modifier.fillMaxWidth().clickable { dj.pin(zone.str("id")) }.heightIn(min = 58.dp),
                verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text(roomLabel(zone), style = MaterialTheme.typography.titleMedium)
                    Hint(zone.optJSONObject("current")?.str("title") ?: zone.str("state"))
                }
                if (pinned) Icon(Icons.Filled.PushPin, "Pinned room", tint = MaterialTheme.colorScheme.primary)
            }
        }
        TextButton(dj::refresh, enabled = dj.running) { Text("Refresh rooms") }
        HorizontalDivider()
        for (target in listOf(Page.Players, Page.HQPlayer, Page.Library, Page.History, Page.Profile, Page.Models, Page.Bridge, Page.Diagnostics)) {
            if (target == Page.Library && !dj.roomId.startsWith("roon:")) continue
            if (target == Page.HQPlayer && room?.str("hqpTarget").isNullOrBlank()) continue
            Row(Modifier.fillMaxWidth().clickable { dj.open(target) }.heightIn(min = 54.dp),
                verticalAlignment = Alignment.CenterVertically) {
                Text(target.label, Modifier.weight(1f))
                if (target == Page.Models) Hint(dj.models.label)
                Icon(Icons.Filled.ChevronRight, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
        OutputPicker()
    }
}

package com.openhorizonlabs.hiphi.dj

import android.os.SystemClock
import androidx.compose.foundation.clickable
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.QueueMusic
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Favorite
import androidx.compose.material.icons.filled.FavoriteBorder
import androidx.compose.material.icons.filled.GraphicEq
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Lyrics
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.PauseCircle
import androidx.compose.material.icons.filled.Person
import androidx.compose.material.icons.filled.PlayCircle
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Remove
import androidx.compose.material.icons.filled.SkipNext
import androidx.compose.material.icons.filled.SkipPrevious
import androidx.compose.material.icons.filled.ThumbDown
import androidx.compose.material.icons.filled.ThumbUp
import androidx.compose.material.icons.filled.ThumbsUpDown
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Slider
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.max as dpMax
import kotlinx.coroutines.delay
import org.json.JSONObject
import kotlin.math.max
import kotlin.math.min

private val wideDeck = 600.dp
private val touch = 48.dp

/** Home player: now playing, transport, quick DJ steers and the music request field. */
@Composable
fun Deck(dj: DJSession) {
    val room = dj.room
    BoxWithConstraints(Modifier.fillMaxWidth()) {
        val wide = maxWidth >= wideDeck
        val shallow = maxHeight < 400.dp
        val compact = maxHeight < 680.dp && maxWidth >= 300.dp
        val scroll = rememberScrollState()
        // Reveal the player on a new cue, not on refills, questions or previews.
        LaunchedEffect(dj.sendingMusic) {
            if (dj.sendingMusic && dj.director.draft.isEmpty()) scroll.scrollTo(0)
        }
        Column(
            Modifier.fillMaxWidth().verticalScroll(scroll).padding(horizontal = 16.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            if (room == null) {
                Idle(dj)
            } else if (wide) {
                Row(horizontalArrangement = Arrangement.spacedBy(28.dp)) {
                    Column(if (shallow) Modifier.weight(1f) else Modifier.width(280.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        if (shallow) {
                            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                                if (room.optJSONObject("current") != null) Cover(dj, room, 72.dp)
                                Titles(room, center = false)
                            }
                        } else Cover(dj, room, 280.dp)
                        Places(dj, room)
                    }
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(14.dp)) {
                        if (!shallow) Titles(room, center = false)
                        Transport(dj)
                        Request(dj, room)
                    }
                }
            } else {
                if (room.optJSONObject("current") == null) {
                    Titles(room, center = true)
                } else if (compact) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                        Cover(dj, room, 104.dp)
                        Titles(room, center = false)
                    }
                } else {
                    val side = (this@BoxWithConstraints.maxWidth - 32.dp).coerceIn(0.dp, 192.dp)
                    Cover(dj, room, side, Modifier.align(Alignment.CenterHorizontally))
                    Titles(room, center = true)
                }
                Transport(dj)
                Request(dj, room)
                Places(dj, room)
            }
        }
    }
}

@Composable
private fun Idle(dj: DJSession) {
    Column(Modifier.fillMaxWidth().padding(top = 24.dp), horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(8.dp)) {
        val rooms = dj.rooms
        if (rooms.isEmpty() && dj.connection.str("state") == "authorizing" && dj.connection.directRoon() != DirectRoon.Ready) {
            Text("No rooms yet", style = MaterialTheme.typography.titleLarge)
            Hint("Keep HiPhi DJ open while you wait for rooms.")
            return@Column
        }
        Text(
            if (rooms.isNotEmpty()) "Choose a player" else "No player yet",
            style = MaterialTheme.typography.titleLarge, textAlign = TextAlign.Center,
        )
        if (rooms.isEmpty()) {
            Hint(if (dj.running) "Connect a music system or refresh to look for rooms."
                else "Connect a music system on your local network.")
            Button(onClick = { dj.open(Page.Players) }, Modifier.heightIn(min = touch)) {
                Text(if (dj.running) "Player settings" else "Connect local players")
            }
            if (dj.running) TextButton(onClick = { dj.refresh() }, enabled = !dj.busy, modifier = Modifier.heightIn(min = touch)) {
                Text("Refresh rooms")
            }
        }
        rooms.forEach { found ->
            val id = found.str("id")
            Button(
                onClick = { dj.pin(id) }, enabled = id.isNotEmpty() && !dj.busy,
                modifier = Modifier.fillMaxWidth().heightIn(min = touch),
            ) { Text(found.str("name", id), maxLines = 2) }
        }
        if (rooms.isNotEmpty()) OutlinedButton(onClick = { dj.open(Page.Players) }, Modifier.heightIn(min = touch)) {
            Text("Player settings")
        }
    }
}

@Composable
private fun Cover(dj: DJSession, room: JSONObject, side: Dp, modifier: Modifier = Modifier) {
    val track = room.optJSONObject("current")
    val epoch = dj.epoch
    Box(
        modifier.size(side).clip(RoundedCornerShape(8.dp)).then(
            if (track != null) Modifier.clickable(
                onClickLabel = "Open track details", role = Role.Button,
            ) {
                if (dj.epoch == epoch && track.sameRecording(dj.room?.optJSONObject("current"))) dj.open(Page.Details)
            } else Modifier,
        ),
    ) { Art(track, dj, Modifier.size(side)) }
}

@Composable
private fun Titles(room: JSONObject, center: Boolean) {
    val track = room.optJSONObject("current")
    val align = if (center) TextAlign.Center else TextAlign.Start
    Column(
        Modifier.fillMaxWidth().semantics(mergeDescendants = true) {},
        horizontalAlignment = if (center) Alignment.CenterHorizontally else Alignment.Start,
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        if (track == null) {
            Text(
                if (room.optBoolean("playing")) "Track details unavailable" else "Nothing playing",
                style = MaterialTheme.typography.titleLarge, textAlign = align,
            )
            Text(room.str("name"), style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = align)
        } else {
            Text(track.str("title").ifBlank { "Untitled" }, style = MaterialTheme.typography.headlineSmall, textAlign = align)
            val artist = track.str("artist")
            if (artist.isNotEmpty()) Text(artist, style = MaterialTheme.typography.titleMedium, textAlign = align)
            val album = track.str("album")
            if (album.isNotEmpty()) Text(album, style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = align)
        }
    }
}

/** Info, lyrics and discovery from the current track. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Places(dj: DJSession, room: JSONObject) {
    val track = room.optJSONObject("current") ?: return
    val roon = room.str("id").startsWith("roon:")
    var more by remember(dj.epoch, trackKey(track)) { mutableStateOf(false) }
    val artist = track.str("artist")
    val album = track.str("album")
    val title = track.str("title")
    fun find(term: String, page: Page = Page.Search) { dj.searchSeed = term; dj.open(page) }
    FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.Center) {
        TextButton(onClick = { dj.open(Page.Details) }, modifier = Modifier.heightIn(min = touch)) {
            Icon(Icons.Filled.Info, null); Spacer(Modifier.width(6.dp)); Text("Info")
        }
        if (roon) TextButton(onClick = { dj.open(Page.Lyrics) }, modifier = Modifier.heightIn(min = touch)) {
            Icon(Icons.Filled.Lyrics, null); Spacer(Modifier.width(6.dp)); Text("Lyrics")
        }
        if (room.optBoolean("canSearch") && (roon || artist.isNotBlank() || album.isNotBlank())) Box {
            TextButton(onClick = { more = true }, modifier = Modifier.heightIn(min = touch)) {
                Icon(Icons.Filled.MoreVert, null); Spacer(Modifier.width(6.dp)); Text("More")
            }
            PaneMenu(expanded = more, onDismissRequest = { more = false }) {
                if (artist.isNotBlank()) {
                    DropdownMenuItem(text = { Text("Search for $artist") }, onClick = { more = false; find(artist) })
                    DropdownMenuItem(text = { Text("Mix from this artist") }, onClick = { more = false; dj.openMix(artist) })
                }
                if (album.isNotBlank()) {
                    DropdownMenuItem(text = { Text("Find this album") }, onClick = { more = false; find(album) })
                }
                if (roon) {
                    DropdownMenuItem(text = { Text("Favorites and Listen Later") },
                        onClick = { more = false; find("", Page.Library) })
                    if (title.isNotBlank()) DropdownMenuItem(text = { Text("Find this track in Roon") },
                        onClick = { more = false; find(title, Page.Library) })
                }
            }
        }
    }
}

/** Reusable progress, transport, feedback and volume for the pinned room. */
@Composable
fun Transport(dj: DJSession) {
    val room = dj.room ?: return
    val track = room.optJSONObject("current")
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (track != null) Progress(dj, room, track)
        Buttons(dj, room)
        Volume(dj, room)
    }
}

internal fun trackKey(track: JSONObject): List<Any?> =
    listOf(track.str("title"), track.str("artist"), track.str("album"), track.str("artworkKey"), track.num("duration"))

/** Shared clock for the deck and Lyrics. Only a new player sample changes the anchor. */
@Composable
internal fun projectedPosition(dj: DJSession, room: JSONObject, duration: Double?, every: Long): Double? {
    val seek = room.num("seekPosition") ?: return null
    val playing = room.optBoolean("playing")
    val sample = dj.positionSampleMillis
    var now by remember(sample) { mutableLongStateOf(SystemClock.elapsedRealtime()) }
    LaunchedEffect(sample, playing) {
        while (playing) {
            delay(every)
            now = SystemClock.elapsedRealtime()
        }
    }
    return RecordModel.position(seek, playing, now - sample, duration)
}

@Composable
private fun Progress(dj: DJSession, room: JSONObject, track: JSONObject) {
    val duration = track.num("duration")?.takeIf { it > 0 } ?: return
    val position = projectedPosition(dj, room, duration, every = 1000) ?: return
    val roomId = room.str("id")
    val epoch = dj.epoch
    val canSeek = room.optBoolean("canSeek")
    val recording = trackKey(track)
    val blocked = dj.busy || dj.transportPending
    var scrub by remember(roomId, epoch, recording, canSeek, blocked) { mutableStateOf<Float?>(null) }
    val shown = scrub?.toDouble() ?: position
    Column {
        val describe = "${clock(shown)} of ${clock(duration)}"
        if (canSeek) {
            key(roomId, epoch, recording) {
                Slider(
                    value = shown.toFloat(), onValueChange = { scrub = it },
                    valueRange = 0f..duration.toFloat(),
                    enabled = !blocked,
                    onValueChangeFinished = {
                        val target = scrub
                        scrub = null
                        val latest = dj.room
                        if (target != null && !dj.busy && !dj.transportPending && dj.epoch == epoch && dj.roomId == roomId &&
                            latest?.optBoolean("canSeek") == true && track.sameRecording(latest.optJSONObject("current"))
                        ) dj.seek(track, RecordModel.seekTarget(target.toDouble(), duration))
                    },
                    modifier = Modifier.fillMaxWidth().semantics {
                        contentDescription = "Track position"; stateDescription = describe
                    },
                )
            }
        } else {
            LinearProgressIndicator(
                progress = { (shown / duration).toFloat().coerceIn(0f, 1f) },
                modifier = Modifier.fillMaxWidth().padding(vertical = 12.dp).semantics {
                    contentDescription = "Track position"; stateDescription = describe
                },
            )
        }
        Row(Modifier.fillMaxWidth().padding(horizontal = 4.dp).clearAndSetSemantics {}) {
            Text(clock(shown), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Spacer(Modifier.weight(1f))
            Text(clock(duration), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}

@Composable
private fun Buttons(dj: DJSession, room: JSONObject) {
    val playing = room.optBoolean("playing")
    val skip = room.optBoolean("canSkip")
    val blocked = !dj.running || dj.transportPending
    val roomId = room.str("id")
    val epoch = dj.epoch
    fun transport(action: String) {
        if (dj.roomId == roomId && dj.epoch == epoch) dj.transport(action)
    }
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        dj.trackFeedback?.let { target -> key(target) { Feedback(dj, target, Modifier.weight(1f)) } }
        Control(Icons.Filled.SkipPrevious, "Previous", !skip || blocked, Modifier.weight(1f)) { transport("previous") }
        Control(
            if (playing) Icons.Filled.PauseCircle else Icons.Filled.PlayCircle,
            if (playing) "Pause" else "Play", blocked, Modifier.weight(1.4f), size = 64.dp,
        ) { transport(if (playing) "pause" else "play") }
        Control(Icons.Filled.SkipNext, "Next", !skip || blocked, Modifier.weight(1f)) { transport("next") }
        if (room.optBoolean("canReadQueue")) {
            Control(Icons.AutoMirrored.Filled.QueueMusic, "Queue", false, Modifier.weight(1f)) { dj.open(Page.Queue) }
        }
    }
}

@Composable
private fun Control(
    icon: ImageVector, label: String, disabled: Boolean, modifier: Modifier,
    size: Dp = touch, onClick: () -> Unit,
) {
    Box(modifier, contentAlignment = Alignment.Center) {
        IconButton(onClick = onClick, enabled = !disabled, modifier = Modifier.size(dpMax(size, touch))) {
            Icon(icon, label, Modifier.size(if (size > touch) size else 28.dp))
        }
    }
}

internal val Favorite?.icon: ImageVector
    get() = when (this?.action) {
        "profile" -> Icons.Filled.Person
        "retry" -> Icons.Filled.Refresh
        "unlike" -> Icons.Filled.Favorite
        else -> if (this == null) Icons.Filled.ThumbUp else Icons.Filled.FavoriteBorder
    }

@Composable
private fun Feedback(dj: DJSession, target: TrackFeedback, modifier: Modifier) {
    var open by remember { mutableStateOf(false) }
    val favorite = target.favorite
    val action = if (favorite == null) "like" else favorite.action
    fun send(value: String) {
        open = false
        dj.feedback(target, favorite, value)
    }
    Box(modifier, contentAlignment = Alignment.Center) {
        IconButton(onClick = { open = true }, modifier = Modifier.size(touch).semantics {
            if (favorite != null) stateDescription = favorite.issue.ifBlank { favorite.label }
        }) {
            when (favorite?.saved) {
                true -> Icon(Icons.Filled.Favorite, "DJ feedback", Modifier.size(24.dp), tint = MaterialTheme.colorScheme.primary)
                false -> Icon(Icons.Filled.FavoriteBorder, "DJ feedback", Modifier.size(24.dp))
                null -> Icon(Icons.Filled.ThumbsUpDown, "DJ feedback", Modifier.size(24.dp))
            }
        }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            if (favorite != null && favorite.issue.isNotBlank() && action != "profile") Text(
                favorite.issue, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error,
                modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp).width(220.dp),
            )
            DropdownMenuItem(
                text = { Text(favorite?.label ?: "Like in DJ") }, leadingIcon = { Icon(favorite.icon, null) },
                enabled = !dj.busy && action != null, onClick = { if (action != null) send(action) },
            )
            if (favorite?.service == "Roon" && action == "retry") DropdownMenuItem(
                text = { Text("Choose a Roon profile") }, leadingIcon = { Icon(Icons.Filled.Person, null) },
                enabled = !dj.busy, onClick = { send("profile") },
            )
            DropdownMenuItem(
                text = { Text("Dislike in DJ") }, leadingIcon = { Icon(Icons.Filled.ThumbDown, null) },
                enabled = !dj.busy, onClick = { send("dislike") },
            )
            DropdownMenuItem(
                text = { Text("Mark as skipped in DJ") }, leadingIcon = { Icon(Icons.Filled.SkipNext, null) },
                enabled = !dj.busy, onClick = { send("skip") },
            )
            Text(
                when (favorite?.service) {
                    "LMS" -> "LMS Favorites are shared. DJ feedback stays on this device."
                    "Roon" -> "Likes use your Roon profile. DJ feedback stays on this device."
                    else -> "Saved on this device only."
                },
                style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp).width(220.dp),
            )
        }
    }
}

@Composable
private fun Volume(dj: DJSession, room: JSONObject) {
    val range = remember(room) { VolumeRange.of(room) } ?: return
    val level = dj.pendingLevel ?: range.value
    val roomId = room.str("id")
    val epoch = dj.epoch
    val output = listOf(roomId, epoch, range.output, range.low, range.high, range.step, range.scale)
    var target by remember(output) { mutableStateOf<Double?>(null) }
    val text = volumeText(range.clamp(target ?: level), range.scale)
    fun currentOutput(): Boolean {
        if (!dj.running || dj.roomId != roomId || dj.epoch != epoch) return false
        val current = dj.room
        return current === room || VolumeRange.of(current)?.let { range.sameOutput(it) } == true
    }
    Column {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text("Volume", style = MaterialTheme.typography.labelLarge, modifier = Modifier.weight(1f))
            Text(text, style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.primary)
        }
        key(output) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                HoldStep(-1, "Volume down", Icons.Filled.Remove) { if (currentOutput()) dj.volume(it) }
                Slider(
                    value = range.clamp(target ?: level).toFloat(),
                    onValueChange = {
                        // Slider emits Float bounds; restore the exact device ceiling.
                        target = if (it == range.high.toFloat()) range.high else range.snap(it.toDouble())
                    },
                    valueRange = range.low.toFloat()..range.high.toFloat(),
                    onValueChangeFinished = {
                        val value = target
                        target = null
                        if (value != null && currentOutput()) dj.level(value)
                    },
                    modifier = Modifier.weight(1f).semantics {
                        contentDescription = "Volume"; stateDescription = text
                    },
                )
                HoldStep(1, "Volume up", Icons.Filled.Add) { if (currentOutput()) dj.volume(it) }
            }
        }
    }
}

/** A cancelled tap never changes volume; after a confirmed hold, repeat until release. */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun HoldStep(delta: Int, label: String, icon: ImageVector, onStep: (Int) -> Unit) {
    val step by rememberUpdatedState(onStep)
    var touching by remember { mutableStateOf(false) }
    var repeating by remember { mutableStateOf(false) }
    LaunchedEffect(repeating) {
        while (repeating) {
            delay(110)
            if (repeating) step(delta)
        }
    }
    Box(
        Modifier.size(touch).clip(CircleShape)
            .pointerInput(Unit) {
                // Observe only; combinedClickable owns the click, keyboard and long-press semantics.
                awaitEachGesture {
                    val first = awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
                    touching = true
                    try {
                        do {
                            val changes = awaitPointerEvent(PointerEventPass.Initial).changes
                            val finger = changes.firstOrNull { it.id == first.id }
                            val position = finger?.position
                            if (finger?.pressed != true || position == null ||
                                position.x !in 0f..size.width.toFloat() || position.y !in 0f..size.height.toFloat() ||
                                changes.count { it.pressed } > 1
                            ) break
                        } while (true)
                    } finally {
                        touching = false
                        repeating = false
                    }
                }
            }
            .combinedClickable(
                role = Role.Button,
                onLongClickLabel = "Hold to repeat",
                onLongClick = { step(delta); repeating = touching },
                onClick = { step(delta) },
            ),
        contentAlignment = Alignment.Center,
    ) { Icon(icon, label, Modifier.size(24.dp)) }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Request(dj: DJSession, room: JSONObject) {
    val director = dj.director
    val term = director.draft.trim()
    val model = dj.models.available
    val hasTrack = room.optJSONObject("current") != null
    val hqp = room.str("hqpTarget").isNotEmpty()
    val searchable = room.optBoolean("canSearch")
    val toHqp = hqp && model && DirectorRules.addressesHqp(term)
    val canRequest = searchable || (hqp && model)
    val focus = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    // A quick send can clear focus before Android delivers the IME's show request.
    // Dismiss that keyboard when it arrives, never the next editor's.
    var dismissKeyboard by remember(dj.page) { mutableStateOf(false) }
    if (dismissKeyboard && WindowInsets.isImeVisible) {
        LaunchedEffect(Unit) {
            keyboard?.hide()
            dismissKeyboard = false
        }
    }

    fun send(preview: Boolean) {
        if (term.isNotEmpty()) {
            director.submit(if (!searchable && hqp && !toHqp) "HQPlayer: $term" else term,
                preview, searchOnly = !model)
            if (director.draft.isEmpty()) {
                dismissKeyboard = true
                focus.clearFocus()
            }
        }
    }

    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        if (searchable || dj.active) FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (searchable) {
                if (hasTrack) AssistChip(onClick = { director.submit("More like this") }, enabled = !dj.busy,
                    label = { Text("More like this") }, modifier = Modifier.heightIn(min = touch))
                AssistChip(onClick = { director.submit("Surprise me") }, enabled = !dj.busy,
                    label = { Text("Surprise me") }, modifier = Modifier.heightIn(min = touch))
                if (hasTrack) AssistChip(onClick = { director.submit("Not this") }, enabled = !dj.busy,
                    label = { Text("Not this") }, modifier = Modifier.heightIn(min = touch))
            }
            if (dj.active) AssistChip(onClick = { dj.end() },
                label = { Text("End set") }, modifier = Modifier.heightIn(min = touch))
        }
        if (canRequest) OutlinedTextField(
            value = director.draft, onValueChange = { director.draft = it },
            modifier = Modifier.fillMaxWidth().onFocusChanged { if (it.isFocused) dismissKeyboard = false },
            maxLines = 4,
            label = { Text(if (!searchable) "Ask about HQPlayer" else if (model) "Music request" else "Search music") },
            placeholder = { Text(if (!searchable) "Question for HQPlayer" else if (model) "Song, artist or mood" else "Song, artist or album") },
            shape = RoundedCornerShape(12.dp),
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
            keyboardActions = KeyboardActions(onSend = { send(false) }),
            trailingIcon = {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    if (term.isEmpty()) Dictate { director.draft = it }
                    else {
                        IconButton(onClick = { director.draft = "" }, modifier = Modifier.size(touch)) {
                            Icon(Icons.Filled.Close, "Clear request")
                        }
                        IconButton(onClick = { send(false) }, modifier = Modifier.size(touch)) {
                            Icon(Icons.AutoMirrored.Filled.Send,
                                if (toHqp) "Ask about HQPlayer" else if (model) "Play request" else "Search")
                        }
                    }
                }
            },
        )
        if (term.isNotEmpty() && searchable) FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (model && !toHqp) AssistChip(
                onClick = { send(true) }, enabled = !dj.busy,
                leadingIcon = { Icon(Icons.Filled.Visibility, null) }, label = { Text("Preview without playing") },
                modifier = Modifier.heightIn(min = touch),
            )
            if (hqp && model && !toHqp) AssistChip(
                onClick = { director.submit("HQPlayer: $term") }, enabled = !dj.busy,
                leadingIcon = { Icon(Icons.Filled.GraphicEq, null) }, label = { Text("Ask about HQPlayer") },
                modifier = Modifier.heightIn(min = touch),
            )
        }
        if (!model && searchable) Hint("Search your music without a model. Choose one in Models to ask for moods or ideas.")
        if (director.working) Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
            Text("The DJ is working…", Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
            TextButton(onClick = { director.cancel() }, modifier = Modifier.heightIn(min = touch)) { Text("Cancel") }
        }
        if (director.answer.isNotEmpty()) Text(
            director.answer, style = MaterialTheme.typography.bodyMedium,
            modifier = Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Polite },
        )
        if (dj.preview.isNotEmpty()) TextButton(onClick = { dj.open(Page.Search) }, modifier = Modifier.heightIn(min = touch)) {
            Text(if (dj.preview.size == 1) "Review pick" else "Review ${dj.preview.size} picks")
        }
    }
}

/** Position now: the projected seek position plus time since it was sampled while playing. */
internal fun playbackPosition(seek: Double, playing: Boolean, elapsed: Double, duration: Double): Double =
    min(duration, max(0.0, seek + if (playing) max(0.0, elapsed) else 0.0))

internal fun snapVolume(value: Double, low: Double, high: Double, step: Double): Double =
    (low + Math.round((value - low) / step) * step).coerceIn(low, high)

internal fun volumeText(value: Double, scale: String): String {
    val shown = java.math.BigDecimal(value).setScale(2, java.math.RoundingMode.HALF_UP).stripTrailingZeros().toPlainString()
    return shown + when (scale) { "decibel" -> " dB"; "percentage" -> "%"; else -> "" }
}


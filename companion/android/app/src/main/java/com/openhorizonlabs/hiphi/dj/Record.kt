package com.openhorizonlabs.hiphi.dj

import android.provider.Settings
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.DragInteraction
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.MusicNote
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Tab
import androidx.compose.material3.TabRow
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.ensureActive
import org.json.JSONObject

private enum class RecordTab(val label: String) { Info("Info"), Lyrics("Lyrics"), Ask("Ask") }

private data class DetailRead(
    val details: JSONObject? = null,
    val failure: String? = null,
    val loading: Boolean = true,
)

/** Track details, timed lyrics and questions about the recording the user opened. Read-only apart from lyric seeks. */
@Composable
fun Record(dj: DJSession, lyrics: Boolean) {
    val room = dj.room
    val roomId = dj.roomId
    val live = room?.optJSONObject("current")
    var shown by remember(roomId) { mutableStateOf(live) }
    LaunchedEffect(roomId, live != null) { if (shown == null) shown = live }
    val track = shown ?: live
    val active = track != null && live != null && live.sameRecording(track)
    val isRoon = roomId.startsWith("roon:")
    val canAsk = dj.models.available && track?.str("title")?.isNotBlank() == true

    var picked by rememberSaveable(lyrics) { mutableStateOf(-1) }
    val wanted = RecordTab.entries.getOrNull(picked) ?: if (lyrics) RecordTab.Lyrics else RecordTab.Info
    val tab = when {
        wanted == RecordTab.Lyrics && !isRoon -> RecordTab.Info
        else -> wanted
    }
    val tabs = buildList {
        add(RecordTab.Info)
        if (isRoon) add(RecordTab.Lyrics)
        if (canAsk || tab == RecordTab.Ask) add(RecordTab.Ask)
    }

    val epoch = dj.epoch
    val libraryStatus = dj.libraryStatus
    val key = track?.let(::trackKey)
    val reason = if (isRoon) libraryReason(libraryStatus, dj.connection.str("extension", "HiPhi DJ (Android)")) else null
    val shouldRead = active && isRoon && dj.running && reason == null
    var reload by remember(roomId, epoch, key) { mutableIntStateOf(0) }
    var read by remember(roomId, epoch, key, shouldRead, libraryStatus, reload) {
        mutableStateOf(DetailRead(loading = shouldRead))
    }
    LaunchedEffect(roomId, epoch, key, shouldRead, libraryStatus, reload) {
        if (!shouldRead) return@LaunchedEffect
        try {
            val result = dj.call("details", "room" to roomId) as? JSONObject
            ensureActive()
            if (dj.epoch != epoch || dj.roomId != roomId || !track.sameRecording(dj.room?.optJSONObject("current"))) {
                return@LaunchedEffect
            }
            read = if (RecordModel.sameDetailsTrack(result, track)) DetailRead(result, loading = false)
            else DetailRead(failure = "Track details aren’t ready yet. Try again in a moment.", loading = false)
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            if (dj.epoch == epoch && dj.roomId == roomId && track.sameRecording(dj.room?.optJSONObject("current"))) {
                read = DetailRead(failure = "Couldn’t read track details. Check your player and try again.", loading = false)
            }
        }
    }
    val details = read.details
    val lrc = details?.optJSONObject("lyrics")?.str("lrc").orEmpty()
    val timed = remember(lrc) { RecordModel.parseLyrics(lrc) }
    val synced = active && tab == RecordTab.Lyrics && timed.isNotEmpty() && room.num("seekPosition") != null

    var question by rememberSaveable(roomId, key) { mutableStateOf("") }
    val inquiry = remember(roomId, epoch, key, active, tab, canAsk) { mutableStateOf<(() -> Unit)?>(null) }
    DisposableEffect(inquiry) {
        onDispose { inquiry.value?.invoke() }
    }

    Column(Modifier.fillMaxSize()) {
        if (tabs.size > 1) {
            TabRow(selectedTabIndex = tabs.indexOf(tab).coerceAtLeast(0)) {
                tabs.forEach { item ->
                    Tab(selected = item == tab, onClick = { picked = item.ordinal }, text = { Text(item.label) })
                }
            }
        }
        when {
            room == null -> Message("The pinned room isn’t available.")
            track == null -> Message("Nothing is playing in this room.")
            !active -> Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("The track changed", style = MaterialTheme.typography.titleMedium)
                Hint("Show what’s playing now to see its details.")
                Button(onClick = { shown = live }, enabled = live != null) { Text("Show current track") }
            }
            synced -> SyncedLyrics(dj, room, track, timed, RecordModel.attribution(details), details)
            else -> Details(dj, track, details, tab, isRoon, read, timed, onReload = { reload += 1 }) {
                AskTrack(dj, track, canAsk, question, onQuestionChange = { question = it },
                    asking = inquiry.value != null && dj.director.working,
                    onAsk = {
                        if (dj.epoch == epoch && dj.roomId == roomId && track.sameRecording(dj.room?.optJSONObject("current"))) {
                            inquiry.value = dj.director.ask(question.trim(), RecordModel.askContext(track, details))
                        }
                    })
            }
        }
    }
}

@Composable
private fun Message(text: String) {
    Column(Modifier.padding(16.dp)) { Hint(text) }
}

@Composable
private fun Details(
    dj: DJSession,
    track: JSONObject,
    details: JSONObject?,
    tab: RecordTab,
    isRoon: Boolean,
    read: DetailRead,
    timed: List<LyricLine>,
    onReload: () -> Unit,
    ask: @Composable () -> Unit,
) {
    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (tab == RecordTab.Info) item {
            Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                Art(track, dj, Modifier.widthIn(max = 320.dp).fillMaxWidth().aspectRatio(1f))
            }
        }
        item {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(track.str("title").ifBlank { "Untitled" }, style = MaterialTheme.typography.headlineSmall)
                track.str("artist").takeIf { it.isNotBlank() }?.let { Text(it, style = MaterialTheme.typography.titleMedium) }
                track.str("album").takeIf { it.isNotBlank() }?.let {
                    Text(it, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
        }
        if (read.loading) item {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                Text("Reading track details…")
            }
        }
        val failure = read.failure
        if (failure != null) item {
            Column {
                Text(failure, color = MaterialTheme.colorScheme.onSurfaceVariant)
                TextButton(onClick = onReload) { Text("Try again") }
            }
        }
        when (tab) {
            RecordTab.Info -> info(dj, track, details, isRoon, read, onReload)
            RecordTab.Lyrics -> lyricsText(dj, details, read, timed, onReload)
            RecordTab.Ask -> item { ask() }
        }
    }
}

private fun LazyListScope.info(
    dj: DJSession,
    track: JSONObject,
    details: JSONObject?,
    isRoon: Boolean,
    read: DetailRead,
    onReload: () -> Unit,
) {
    val facts = RecordModel.facts(track, details)
    if (facts.isNotEmpty()) {
        item { HorizontalDivider() }
        itemsIndexed(facts) { _, fact ->
            Row(
                Modifier.fillMaxWidth().heightIn(min = 32.dp).semantics(mergeDescendants = true) {},
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Text(fact.label, Modifier.weight(0.4f), color = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(fact.value, Modifier.weight(0.6f))
            }
        }
    }
    val names = RecordModel.credits(details)
    if (names.isNotEmpty()) {
        item { HorizontalDivider() }
        item {
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Section("Credits")
                SelectionContainer { Text(names.joinToString(", ")) }
            }
        }
    }
    if (isRoon && !read.loading && read.failure == null && details?.optBoolean("hasRoonDetails") != true) {
        item { Recovery(dj, details, lyrics = false, onReload = onReload) }
    }
}

private fun LazyListScope.lyricsText(
    dj: DJSession,
    details: JSONObject?,
    read: DetailRead,
    timed: List<LyricLine>,
    onReload: () -> Unit,
) {
    val body = RecordModel.lyricBody(details, timed)
    if (body != null) {
        item {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                SelectionContainer {
                    Text(body, style = MaterialTheme.typography.titleMedium)
                }
                RecordModel.attribution(details).takeIf { it.isNotEmpty() }?.let {
                    Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
        }
    } else if (!read.loading && read.failure == null) {
        item { Recovery(dj, details, lyrics = true, onReload = onReload) }
    }
}

@Composable
private fun Recovery(dj: DJSession, details: JSONObject?, lyrics: Boolean, onReload: () -> Unit) {
    val reason = libraryReason(dj.libraryStatus, dj.connection.str("extension", "HiPhi DJ (Android)"))
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        when {
            reason != null && dj.libraryStatus == "connecting" -> Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                Text(reason)
            }
            reason != null -> {
                Text(reason, color = MaterialTheme.colorScheme.onSurfaceVariant)
                TextButton(onClick = { dj.open(Page.Players) }) { Text("Player settings") }
            }
            else -> {
                val why = details?.str("lyricsUnavailable").orEmpty()
                Hint(why.ifBlank { if (lyrics) "No lyrics for this track." else "No additional details for this track." })
                TextButton(onClick = onReload) { Text(if (lyrics) "Refresh lyrics" else "Refresh details") }
            }
        }
    }
}

@Composable
private fun AskTrack(
    dj: DJSession,
    track: JSONObject,
    available: Boolean,
    question: String,
    onQuestionChange: (String) -> Unit,
    asking: Boolean,
    onAsk: () -> Unit,
) {
    val director = dj.director
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        if (!available) {
            Hint(if (dj.models.available) "Track information isn’t available." else dj.models.status)
            if (!dj.models.available) TextButton(onClick = { dj.open(Page.Models) }) { Text("Model settings") }
            return@Column
        }
        Row(verticalAlignment = Alignment.Top, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
            OutlinedTextField(
                value = question,
                onValueChange = onQuestionChange,
                modifier = Modifier.weight(1f),
                label = { Text("Ask about this track") },
                minLines = 2,
            )
            Dictate(onResult = onQuestionChange)
        }
        Button(
            onClick = onAsk,
            enabled = !director.working && question.isNotBlank(),
        ) { Text("Ask") }
        if (asking) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                Text("Thinking…")
            }
        }
        val answer = director.trackQuestionAnswer(track)
        if (answer.isNotBlank()) SelectionContainer { Text(answer) }
        Hint("AI can make mistakes. Asking won’t change playback.")
    }
}

@Composable
private fun SyncedLyrics(
    dj: DJSession,
    room: JSONObject,
    track: JSONObject,
    lines: List<LyricLine>,
    attribution: String,
    details: JSONObject?,
) {
    val duration = track.num("duration") ?: details?.optJSONObject("track")?.num("duration")
    val position = projectedPosition(dj, room, duration, every = 500) ?: return
    val current = RecordModel.currentLine(lines, position)
    val canSeek = room.optBoolean("canSeek") && !dj.busy && !dj.transportPending
    val epoch = dj.epoch
    val roomId = dj.roomId
    val state = rememberLazyListState()
    var follow by remember { mutableStateOf(true) }
    val context = LocalContext.current
    val animate = remember {
        Settings.Global.getFloat(context.contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) != 0f
    }

    suspend fun centre(index: Int) {
        val offset = -state.layoutInfo.viewportSize.height / 3
        if (animate) state.animateScrollToItem(index, offset) else state.scrollToItem(index, offset)
    }
    LaunchedEffect(current, follow) {
        if (follow && current != null) centre(current)
    }

    LaunchedEffect(state) {
        state.interactionSource.interactions.collect { if (it is DragInteraction.Start) follow = false }
    }

    Column(Modifier.fillMaxSize()) {
        LazyColumn(
            state = state,
            modifier = Modifier.fillMaxWidth().weight(1f),
            contentPadding = PaddingValues(16.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            itemsIndexed(lines) { index, line ->
                val isCurrent = index == current
                val target = RecordModel.seekTarget(line.time, duration)
                val colour = if (isCurrent) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant
                Row(
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)
                        .then(if (canSeek) Modifier.clickable(onClickLabel = "Seek to ${clock(target.toDouble())}") {
                            val latest = dj.room
                            if (!dj.busy && !dj.transportPending && dj.epoch == epoch && dj.roomId == roomId &&
                                latest?.optBoolean("canSeek") == true &&
                                track.sameRecording(latest.optJSONObject("current"))
                            ) {
                                follow = true
                                dj.seek(track, target)
                            }
                        } else Modifier)
                        .semantics(mergeDescendants = true) {
                            if (isCurrent) stateDescription = "Current lyric"
                            if (line.text.isEmpty()) contentDescription = "Instrumental break"
                        },
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (line.text.isEmpty()) Icon(Icons.Filled.MusicNote, null, tint = colour)
                    else Text(line.text, style = MaterialTheme.typography.titleLarge, color = colour,
                        fontWeight = if (isCurrent) FontWeight.Bold else FontWeight.Normal)
                }
            }
            if (attribution.isNotEmpty()) item {
                Text(attribution, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
        if (!follow) {
            Button(
                onClick = { follow = true },
                modifier = Modifier.align(Alignment.CenterHorizontally).padding(16.dp),
            ) { Text("Follow lyrics") }
        }
    }
}

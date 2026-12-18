package com.openhorizonlabs.hiphi.dj

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.SkipNext
import androidx.compose.material.icons.filled.ThumbDown
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.semantics.toggleableState
import androidx.compose.ui.state.ToggleableState
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import org.json.JSONArray
import org.json.JSONObject
import java.text.DateFormat
import java.time.DayOfWeek
import java.time.LocalDate
import java.time.format.TextStyle
import java.util.Date
import java.util.Locale

private val tap = 48.dp

/**
 * Listening and feedback from the shared Rust journal, merged with what the players report.
 * The engine applies every filter except feedback, which each event carries.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun History(dj: DJSession) {
    val roomId = dj.roomId
    val running = dj.running
    var draft by remember { mutableStateOf(HistoryFilter()) }
    var applied by remember { mutableStateOf(HistoryFilter()) }
    var pinned by remember { mutableStateOf(false) }
    var pinnedApplied by remember { mutableStateOf(false) }
    var filtersOpen by remember { mutableStateOf(false) }
    var round by remember { mutableIntStateOf(0) }
    var confirming by remember { mutableStateOf(false) }
    var openingDuringCommand by remember { mutableStateOf(dj.busy) }
    var clearJob by remember { mutableStateOf<Job?>(null) }
    val request = applied.copy(room = if (pinnedApplied) roomId else "")
    val epoch = dj.epoch
    // A vote from the other pane also changes this journal.
    val readingRound = round + dj.feedbackRevision
    val clearing = clearJob != null
    val needsPin = pinnedApplied && roomId.isEmpty()
    var rows by remember(request, epoch, readingRound, clearing) { mutableStateOf<List<JSONObject>?>(null) }
    var failure by remember(request, epoch, readingRound, clearing) { mutableStateOf("") }
    val loaded = rows
    val loading = running && !needsPin && loaded == null && failure.isEmpty()

    LaunchedEffect(dj.busy) {
        if (!dj.busy) openingDuringCommand = false
    }

    LaunchedEffect(request, running, epoch, readingRound, clearing, needsPin, openingDuringCommand) {
        fun current() = dj.page == Page.History && dj.running && dj.epoch == epoch && round + dj.feedbackRevision == readingRound &&
            clearJob == null && request == applied.copy(room = if (pinnedApplied) dj.roomId else "")
        if (!running || clearing || needsPin || openingDuringCommand || !current()) return@LaunchedEffect
        try {
            val found = dj.call("journal", *request.fields()) as? JSONArray ?: error("The player didn’t return listening history.")
            if (current()) rows = found.rows()
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            if (current()) failure = e.message ?: "Couldn’t read listening history."
        }
    }

    // A short command can finish between compositions; join the actual job before reading back.
    LaunchedEffect(clearJob) {
        val write = clearJob ?: return@LaunchedEffect
        write.join()
        round++
        clearJob = null
    }

    val shown = remember(loaded, request.feedback) {
        if (request.feedback.isEmpty()) loaded.orEmpty() else loaded.orEmpty().filter(request::shows)
    }
    val counts = remember(shown) { voteCounts(shown) }
    val format = remember { DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT) }
    fun roomName(id: String) = dj.rooms.firstOrNull { it.str("id") == id }?.str("name").orEmpty()

    LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (!running) {
            item {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Hint("Connect local players to see listening history here.")
                    OutlinedButton(onClick = { dj.open(Page.Players) }, modifier = Modifier.heightIn(min = tap)) { Text("Players") }
                }
            }
            return@LazyColumn
        }
        item { Hint("DJ feedback stays on this device. History also includes plays from your players.") }
        if (!openingDuringCommand) dj.trackFeedback?.let { target ->
            item { NowPlayingVote(dj, target, readingRound, locked = clearing || dj.busy) }
        }
        item {
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                TextButton(onClick = { round++ }, enabled = !loading, modifier = Modifier.heightIn(min = tap)) { Text("Refresh") }
                TextButton(onClick = { filtersOpen = !filtersOpen }, modifier = Modifier.heightIn(min = tap).semantics {
                    stateDescription = if (applied.active || pinnedApplied) "Filters are active" else ""
                }) { Text(if (filtersOpen) "Hide filters" else "Filter listening") }
                if (applied.active || pinnedApplied || draft.active || pinned) TextButton(onClick = {
                    draft = HistoryFilter(); applied = HistoryFilter(); pinned = false; pinnedApplied = false
                }, modifier = Modifier.heightIn(min = tap)) { Text("Clear filters") }
            }
        }
        if (filtersOpen) item {
            Filters(dj, draft, pinned, roomName(roomId), onDraft = { draft = it }, onPinned = { pinned = it }, onApply = {
                applied = draft; pinnedApplied = pinned && roomId.isNotEmpty(); filtersOpen = false
            })
        }
        if (needsPin) item { Hint("Pin a room to use this listening history filter.") }
        if (failure.isNotEmpty()) item {
            Column {
                Text(failure, color = MaterialTheme.colorScheme.error, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
                TextButton(onClick = { round++ }, enabled = !loading, modifier = Modifier.heightIn(min = tap)) { Text("Try again") }
            }
        }
        if (loading) item {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                Text(if (clearing) "Clearing this device’s history…" else "Loading history…")
            }
        }
        if (!loaded.isNullOrEmpty()) item {
            Text(
                "${shown.size} ${if (shown.size == 1) "track" else "tracks"} · ${counts.like} liked · ${counts.dislike} disliked · ${counts.skip} skipped",
                style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        if (loaded != null && shown.isEmpty()) item {
            Text(if (applied.active || pinnedApplied) "No tracks match these filters." else "Play music with HiPhi DJ open to see your history here.")
        }
        itemsIndexed(shown) { _, event ->
            HistoryRow(event, roomName(event.str("roomID")).ifEmpty { event.str("roomID") }, format)
        }
        if (loaded != null && (loaded.isNotEmpty() || applied.active || pinnedApplied)) item {
            Column(Modifier.padding(top = 12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                HorizontalDivider()
                if (!confirming) TextButton(onClick = { confirming = true }, enabled = !dj.busy,
                    modifier = Modifier.heightIn(min = tap)) {
                    Text("Clear history and feedback", color = MaterialTheme.colorScheme.error)
                } else {
                    Section("Clear this device’s history and feedback?")
                    Text("This ends the DJ set and clears all listens and feedback saved here, even those hidden by filters. Your players keep their favorites and history. Their history can reappear when you reconnect.")
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(onClick = {
                            if (clearJob == null && !dj.busy) {
                                confirming = false
                                clearJob = dj.clearHistory()
                            }
                        }, enabled = !dj.busy, modifier = Modifier.heightIn(min = tap)) { Text("Clear") }
                        TextButton(onClick = { confirming = false }, modifier = Modifier.heightIn(min = tap)) { Text("Cancel") }
                    }
                }
            }
        }
    }
}

/**
 * The vote this device holds for the song playing now, read back from the journal after every change.
 * Votes apply only to the song still playing, so a stale one is refused by the engine.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun NowPlayingVote(
    dj: DJSession, target: TrackFeedback, round: Int, locked: Boolean,
) {
    val roomId = dj.roomId
    val track = target.track
    val favorite = target.favorite
    val title = track.str("title")
    val artist = track.str("artist")
    var vote by remember(target, round) { mutableStateOf<String?>(null) }
    var failed by remember(target, round) { mutableStateOf(false) }
    fun currentTrack() = dj.page == Page.History && dj.trackFeedback === target

    LaunchedEffect(target, round) {
        try {
            val rows = dj.call("journal", "room" to roomId, "query" to title) as? JSONArray
                ?: error("The player didn’t return feedback.")
            if (currentTrack()) vote = recalledVote(rows.rows(), roomId, track)
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            if (currentTrack()) failed = true
        }
    }
    fun send(value: String) {
        if (!locked && currentTrack()) dj.feedback(target, favorite, value)
    }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Section("Playing now")
        Text(listOf(title, artist).filter { it.isNotBlank() }.joinToString(" · "), maxLines = 2, overflow = TextOverflow.Ellipsis)
        val current = vote
        Text(
            when {
                locked -> "Waiting for the player…"
                failed -> "Couldn’t check your feedback. Refresh to try again."
                current == null -> "Checking your feedback…"
                current.isEmpty() -> "No DJ feedback for this song."
                else -> "${voteLabel(current)} on this device."
            },
            style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
        )
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            val action = if (favorite == null) {
                if (current == "like") "clear" else "like"
            } else favorite.action
            FilterChip(
                selected = if (favorite == null) current == "like" else favorite.saved == true,
                enabled = !locked && action != null && (favorite != null || current != null || failed),
                onClick = { if (action != null) send(action) },
                label = { Text(favorite?.label ?: "Like in DJ") },
                leadingIcon = { Icon(favorite.icon, null, Modifier.size(18.dp)) },
                modifier = Modifier.heightIn(min = tap),
            )
            for ((label, value, icon) in listOf<Triple<String, String, ImageVector>>(
                Triple("Dislike in DJ", "dislike", Icons.Filled.ThumbDown),
                Triple("Skipped in DJ", "skip", Icons.Filled.SkipNext),
            )) {
                val selected = current == value
                FilterChip(
                    selected = selected, enabled = !locked && (current != null || failed),
                    onClick = { send(if (selected) "clear" else value) },
                    label = { Text(label) }, leadingIcon = { Icon(icon, null, Modifier.size(18.dp)) },
                    modifier = Modifier.heightIn(min = tap),
                )
            }
            if (!current.isNullOrEmpty()) TextButton(onClick = { send("clear") }, enabled = !locked,
                modifier = Modifier.heightIn(min = tap)) { Text("Clear DJ feedback") }
        }
        if (favorite != null && favorite.issue.isNotEmpty() && favorite.action != "profile") {
            Text(favorite.issue, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error,
                modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
            if (favorite.service == "Roon") TextButton(onClick = { send("profile") }, enabled = !locked,
                modifier = Modifier.heightIn(min = tap)) { Text("Choose a Roon profile") }
        } else if (favorite?.service == "LMS") {
            Hint("LMS Favorites are shared.")
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Filters(
    dj: DJSession, draft: HistoryFilter, pinned: Boolean, roomName: String,
    onDraft: (HistoryFilter) -> Unit, onPinned: (Boolean) -> Unit, onApply: () -> Unit,
) {
    var byDay by remember { mutableStateOf(draft.date.isNotEmpty()) }
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (dj.roomId.isNotEmpty()) Toggle(if (roomName.isNotEmpty()) "Only $roomName" else "Pinned room only", pinned, onPinned)
        Toggle("Choose a date", byDay) {
            byDay = it
            onDraft(draft.copy(date = if (it) LocalDate.now().toString() else ""))
        }
        if (byDay) Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Box(Modifier.weight(1f)) {
                Field("Date (YYYY-MM-DD)", draft.date, draft.dateProblem, KeyboardType.Ascii) { onDraft(draft.copy(date = it)) }
            }
            TextButton(onClick = { onDraft(draft.copy(date = LocalDate.now().toString())) }, modifier = Modifier.heightIn(min = tap)) {
                Text("Today")
            }
        }
        val weekdays = listOf("Any") + (1..7).map { DayOfWeek.of(it).getDisplayName(TextStyle.FULL, Locale.getDefault()) }
        Choice("Weekday", weekdays, draft.weekday.coerceIn(0, 7)) { onDraft(draft.copy(weekday = it)) }
        val votes = listOf("" to "Any", "any" to "Any feedback", "like" to "Liked", "dislike" to "Disliked", "skip" to "Skipped")
        Choice("Feedback", votes.map { it.second }, votes.indexOfFirst { it.first == draft.feedback }.coerceAtLeast(0)) {
            onDraft(draft.copy(feedback = votes[it].first))
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Box(Modifier.weight(1f)) {
                Field("From", draft.from, draft.fromProblem, KeyboardType.Ascii, placeholder = "00:00") { onDraft(draft.copy(from = it)) }
            }
            Box(Modifier.weight(1f)) {
                Field("Until", draft.until, draft.untilProblem, KeyboardType.Ascii, placeholder = "24:00") { onDraft(draft.copy(until = it)) }
            }
        }
        if (draft.overnight) Hint("The start is after the end, so this covers overnight listening.")
        Field("Search", draft.query, "") { onDraft(draft.copy(query = it)) }
        Field("Artist", draft.artist, "") { onDraft(draft.copy(artist = it)) }
        Field("Album", draft.album, "") { onDraft(draft.copy(album = it)) }
        Field("Genre", draft.genre, "") { onDraft(draft.copy(genre = it)) }
        Button(onClick = onApply, enabled = draft.valid, modifier = Modifier.heightIn(min = tap)) { Text("Apply filters") }
    }
}

@Composable
private fun Toggle(label: String, checked: Boolean, onChange: (Boolean) -> Unit) {
    Row(
        Modifier.fillMaxWidth().heightIn(min = tap).clickable(role = Role.Switch) { onChange(!checked) }
            .semantics { toggleableState = ToggleableState(checked) },
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(label, Modifier.weight(1f))
        Switch(checked = checked, onCheckedChange = null)
    }
}

@Composable
private fun Field(
    label: String, value: String, error: String, type: KeyboardType = KeyboardType.Text,
    placeholder: String = "", onChange: (String) -> Unit,
) {
    OutlinedTextField(
        value = value, onValueChange = onChange, singleLine = true, modifier = Modifier.fillMaxWidth(),
        label = { Text(label) }, isError = error.isNotEmpty(),
        placeholder = placeholder.takeIf { it.isNotEmpty() }?.let { hint -> @Composable { Text(hint) } },
        supportingText = error.takeIf { it.isNotEmpty() }?.let { problem -> @Composable { Text(problem) } },
        shape = RoundedCornerShape(12.dp),
        keyboardOptions = KeyboardOptions(keyboardType = type, imeAction = ImeAction.Next),
    )
}

@Composable
private fun Choice(label: String, options: List<String>, selected: Int, onPick: (Int) -> Unit) {
    var open by remember { mutableStateOf(false) }
    Box {
        OutlinedButton(onClick = { open = true }, modifier = Modifier.fillMaxWidth().heightIn(min = tap)) {
            Text("$label: ${options[selected]}", Modifier.weight(1f))
            Icon(Icons.Filled.ArrowDropDown, null)
        }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            options.forEachIndexed { index, option ->
                DropdownMenuItem(text = { Text(option) }, onClick = { open = false; onPick(index) })
            }
        }
    }
}

@Composable
private fun HistoryRow(event: JSONObject, room: String, format: DateFormat) {
    var open by remember(event) { mutableStateOf(false) }
    val title = event.str("title")
    val byline = listOf(event.str("artist"), event.str("album")).filter { it.isNotBlank() }.joinToString(" · ")
    val stamp = event.num("startedAt")?.let { format.format(Date((it * 1000).toLong())) }.orEmpty()
    val vote = event.str("feedback")
    val detail = if (vote.isNotEmpty()) voteLabel(vote) else "Playback · ${span(event.num("observedSeconds"))}"
    Column(
        Modifier.fillMaxWidth().heightIn(min = tap)
            .clickable(onClickLabel = if (open) "Show less" else "Show details", role = Role.Button) { open = !open }
            .padding(vertical = 6.dp),
    ) {
        Text(title, fontWeight = FontWeight.SemiBold, maxLines = if (open) 4 else 1, overflow = TextOverflow.Ellipsis)
        if (byline.isNotEmpty()) Text(byline, style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = if (open) 4 else 1, overflow = TextOverflow.Ellipsis)
        Text(listOf(stamp, detail).filter { it.isNotBlank() }.joinToString(" · "), style = MaterialTheme.typography.bodySmall,
            color = if (vote.isNotEmpty()) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant)
        if (open) {
            val muted = MaterialTheme.colorScheme.onSurfaceVariant
            if (room.isNotEmpty()) Text("Room: $room", style = MaterialTheme.typography.bodySmall, color = muted)
            event.str("genre").takeIf { it.isNotBlank() }?.let { Text("Genre: $it", style = MaterialTheme.typography.bodySmall, color = muted) }
            event.num("observedSeconds")?.takeIf { it > 0 }?.let {
                Text("Observed playing for ${span(it)}", style = MaterialTheme.typography.bodySmall, color = muted)
            }
            when (event.str("source")) {
                "local" -> "Saved on this device"
                "aggregator" -> "Seen live on your players"
                else -> ""
            }.takeIf { it.isNotEmpty() }?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = muted) }
        }
        HorizontalDivider(Modifier.padding(top = 6.dp))
    }
}

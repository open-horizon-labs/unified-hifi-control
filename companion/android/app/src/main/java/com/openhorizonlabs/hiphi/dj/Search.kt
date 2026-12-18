package com.openhorizonlabs.hiphi.dj

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.LibraryBooks
import androidx.compose.material.icons.automirrored.filled.PlaylistAdd
import androidx.compose.material.icons.filled.ArrowDownward
import androidx.compose.material.icons.filled.ArrowUpward
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.RemoveCircleOutline
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Shuffle
import androidx.compose.material.icons.filled.SkipNext
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.isActive
import org.json.JSONArray
import org.json.JSONObject

private val target = 48.dp

private class SearchRequest(val text: String, val mix: Boolean, val previousPreview: List<JSONObject>)

// Keep mode and user text in one pending seed, rather than a process-wide flag.
internal const val mixSeedPrefix = "\u0000mix:"

/** Open Search and build a listening-history mix from these names (";" separates several). No model needed. */
fun DJSession.openMix(names: String) {
    val term = names.trim()
    if (term.isEmpty()) return
    searchSeed = mixSeedPrefix + term
    open(Page.Search)
}

/**
 * Exact search results and history mixes for the pinned room, plus any preview the DJ prepared.
 * Nothing reaches the player until Play now, Add to end or Play after current.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun Search(dj: DJSession) {
    val room = dj.room
    val roomId = dj.roomId
    val name = room?.str("name").orEmpty().ifBlank { "this room" }
    val canSearch = dj.running && room?.optBoolean("canSearch") == true
    val canQueue = dj.running && room?.optBoolean("canQueue") == true
    val hasTrack = room?.optJSONObject("current")?.str("title")?.isNotBlank() == true
    val epoch = dj.epoch
    var query by remember(roomId) { mutableStateOf("") }
    var request by remember(roomId, epoch) { mutableStateOf<SearchRequest?>(null) }
    var failure by remember(roomId, epoch) { mutableStateOf("") }
    var searchPreview by remember(roomId, epoch) { mutableStateOf<List<JSONObject>?>(null) }
    val preview = dj.preview
    val pending = request
    val loading = pending != null
    val idle = !dj.busy && !loading
    val writable = canQueue && idle && dj.confirmation.isBlank()
    val scope = rememberCoroutineScope()

    fun live() = scope.isActive && dj.page == Page.Search && dj.epoch == epoch && dj.roomId == roomId && dj.running
    fun changeQuery(text: String) {
        if (text.trim() != query.trim()) {
            request = null
            failure = ""
            if (live() && dj.preview === searchPreview) dj.showPreview(emptyList())
            searchPreview = null
        }
        query = text
    }

    fun find(term: String, mix: Boolean) {
        val text = term.trim()
        if (!live() || dj.room?.optBoolean("canSearch") != true || dj.busy || (!mix && text.isEmpty())) return
        // showPreview supersedes a Director turn before the explicit search takes ownership.
        dj.showPreview(emptyList())
        searchPreview = null
        failure = ""
        request = SearchRequest(text, mix, dj.preview)
    }

    LaunchedEffect(pending, canSearch) {
        val wanted = pending ?: return@LaunchedEffect
        fun current() = request === wanted && live() && dj.room?.optBoolean("canSearch") == true &&
            !dj.director.working && dj.preview === wanted.previousPreview
        try {
            if (!canSearch || !current()) return@LaunchedEffect
            val reply = if (wanted.mix) dj.call("mix", "room" to roomId, "query" to wanted.text.ifEmpty { null })
            else dj.call("search", "room" to roomId, "query" to wanted.text)
            if (!current()) return@LaunchedEffect
            val rows = (reply as? JSONArray ?: error("The player didn’t return search results.")).rows()
            dj.showPreview(rows)
            searchPreview = dj.preview
            if (rows.isEmpty()) failure = "No playable matches in $name. Try another artist or title."
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            if (current()) failure = e.message ?: "Search failed. Try again."
        } finally {
            if (request === wanted) request = null
        }
    }

    // Deck, Library and track pages pass a term explicitly. Opening Search otherwise keeps the
    // current preview and never takes the DJ request someone is still writing.
    val seed = dj.searchSeed
    LaunchedEffect(seed, epoch, canSearch, dj.busy) {
        if (seed.isBlank() || !live() || !canSearch || dj.busy || dj.searchSeed != seed) return@LaunchedEffect
        dj.searchSeed = ""
        val term = seed.removePrefix(mixSeedPrefix).trim()
        changeQuery(term)
        find(term, mix = seed.startsWith(mixSeedPrefix))
    }

    fun replacePreview(rows: List<JSONObject>) {
        if (!live() || dj.preview !== preview || dj.busy) return
        request = null
        failure = ""
        val wasSearch = preview === searchPreview
        dj.showPreview(rows)
        if (wasSearch) searchPreview = dj.preview
    }

    fun send(action: String, tracks: List<JSONObject>) {
        if (!live() || dj.preview !== preview || request != null || tracks.isEmpty() || dj.busy || dj.confirmation.isNotBlank()) return
        val pinned = dj.room ?: return
        if (!pinned.optBoolean("canQueue") && (action != "play" || tracks.size != 1)) return
        if (action == "afterCurrent" && pinned.optJSONObject("current")?.str("title").isNullOrBlank()) return
        dj.cue(action, tracks)
    }

    LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        when {
            room == null -> item { Hint("Pin a room to search its music.") }
            !dj.running -> item {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Hint("Local players are stopped. Reconnect in Players.")
                    OutlinedButton(onClick = { dj.open(Page.Players) }, Modifier.heightIn(min = target)) { Text("Players") }
                }
            }
            !canSearch -> item { Hint("HiPhi DJ can’t search $name. Pin another room, or play from its own app.") }
            else -> item {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        value = query, onValueChange = { text ->
                            if (live()) {
                                dj.searchSeed = ""
                                changeQuery(text)
                            }
                        },
                        modifier = Modifier.fillMaxWidth(), singleLine = true,
                        label = { Text("Song, artist or album") },
                        supportingText = { Text("Separate names with semicolons to mix several.") },
                        shape = RoundedCornerShape(12.dp),
                        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                        keyboardActions = KeyboardActions(onSearch = { find(query, mix = false) }),
                        trailingIcon = {
                            if (query.isEmpty()) Dictate { if (live() && query.isEmpty()) { changeQuery(it); find(it, mix = false) } }
                            else IconButton(onClick = { changeQuery("") }, Modifier.size(target)) {
                                Icon(Icons.Filled.Close, "Clear search text")
                            }
                        },
                    )
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(onClick = { find(query, mix = false) }, enabled = idle && query.isNotBlank(),
                            modifier = Modifier.heightIn(min = target)) {
                            Icon(Icons.Filled.Search, null); Spacer(Modifier.width(6.dp)); Text("Search")
                        }
                        OutlinedButton(onClick = { find(query, mix = true) }, enabled = idle,
                            modifier = Modifier.heightIn(min = target)) {
                            Icon(Icons.Filled.Shuffle, null); Spacer(Modifier.width(6.dp))
                            Text(if (query.isBlank()) "Mix from history" else "Mix")
                        }
                        if (roomId.startsWith("roon:")) OutlinedButton(
                            onClick = { if (live()) { dj.searchSeed = query.trim(); dj.open(Page.Library) } },
                            modifier = Modifier.heightIn(min = target),
                        ) {
                            Icon(Icons.AutoMirrored.Filled.LibraryBooks, null); Spacer(Modifier.width(6.dp))
                            Text(if (query.isBlank()) "Roon library" else "Find in Roon library")
                        }
                    }
                    Hint(if (query.isBlank()) "Mix uses this room’s listening history and your likes."
                        else "Mix searches each name and leaves out songs you’ve heard or skipped.")
                }
            }
        }
        if (room != null && canSearch) {
            if (loading || dj.busy) item {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                    Text(if (loading) "Searching $name…" else "Working…", Modifier.weight(1f))
                    if (dj.busy) TextButton(onClick = { dj.cue("end") }, Modifier.heightIn(min = target)) { Text("Stop") }
                }
            }
            if (failure.isNotEmpty()) item {
                Text(failure, color = MaterialTheme.colorScheme.error,
                    modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
            }
            if (preview.isEmpty() && !loading && failure.isEmpty()) item {
                Hint("Search for exact tracks or build a mix, review the list, then play it.")
            }
        }
        if (room != null && canQueue && canSearch) item {
            Steer(dj, hasTrack, beforeSteering = {
                if (!live() || dj.busy || dj.confirmation.isNotBlank()) false
                else {
                    request = null
                    failure = ""
                    true
                }
            })
        }
        if (room != null && canSearch && preview.isNotEmpty()) {
            item {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Section("Preview for $name · ${preview.size}")
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(onClick = { send("play", preview) },
                            enabled = writable || (canSearch && preview.size == 1 && idle && dj.confirmation.isBlank()),
                            modifier = Modifier.heightIn(min = target)) {
                            Icon(Icons.Filled.PlayArrow, null); Spacer(Modifier.width(6.dp)); Text("Play now")
                        }
                        OutlinedButton(onClick = { send("append", preview) }, enabled = writable,
                            modifier = Modifier.heightIn(min = target)) {
                            Icon(Icons.AutoMirrored.Filled.PlaylistAdd, null); Spacer(Modifier.width(6.dp)); Text("Add to end")
                        }
                        OutlinedButton(onClick = { send("afterCurrent", preview) }, enabled = writable && hasTrack,
                            modifier = Modifier.heightIn(min = target)) {
                            Icon(Icons.Filled.SkipNext, null); Spacer(Modifier.width(6.dp)); Text("Play after current")
                        }
                        TextButton(onClick = { replacePreview(emptyList()) }, enabled = !dj.busy,
                            modifier = Modifier.heightIn(min = target)) { Text("Clear preview") }
                    }
                    if (!canQueue) Hint("$name plays one track at a time. Choose Play now from a track’s menu.")
                }
            }
            itemsIndexed(preview, key = { index, track -> track.str("id").ifEmpty { "row$index" } + "#$index" }) { index, track ->
                PreviewRow(dj, track, index, preview.size, canQueue, hasTrack,
                    onSend = { action -> send(action, listOf(track)) },
                    onMove = { to -> replacePreview(preview.moved(index, to)) },
                    onRemove = { replacePreview(preview.filterIndexed { i, _ -> i != index }) })
            }
        }
    }
}

@Composable
private fun PreviewRow(
    dj: DJSession, track: JSONObject, index: Int, count: Int, canQueue: Boolean, hasTrack: Boolean,
    onSend: (String) -> Unit, onMove: (Int) -> Unit, onRemove: () -> Unit,
) {
    var open by remember { mutableStateOf(false) }
    val title = track.str("title")
    val artist = track.str("artist")
    val detail = listOf(artist, track.str("album").takeIf { it != title }.orEmpty(), kindLabel(track))
        .filter { it.isNotBlank() }.joinToString(" · ")
    val ready = !dj.busy && dj.confirmation.isBlank()
    Column {
        HorizontalDivider()
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(
                Modifier.weight(1f).heightIn(min = target)
                    .clickable(enabled = ready, onClickLabel = "Play now", role = Role.Button) { onSend("play") }
                    .padding(vertical = 6.dp),
            ) {
                Text(title, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.SemiBold,
                    maxLines = 2, overflow = TextOverflow.Ellipsis)
                if (detail.isNotEmpty()) Text(detail, style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
            Box {
                IconButton(onClick = { open = true }, Modifier.size(target)) {
                    Icon(Icons.Filled.MoreVert, "Options for $title${if (artist.isNotEmpty()) " by $artist" else ""}")
                }
                DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
                    @Composable
                    fun entry(text: String, icon: ImageVector, enabled: Boolean = true, action: () -> Unit) = DropdownMenuItem(
                        text = { Text(text) }, leadingIcon = { Icon(icon, null) }, enabled = enabled,
                        onClick = { open = false; action() },
                    )
                    entry("Play now", Icons.Filled.PlayArrow, ready) { onSend("play") }
                    if (canQueue) {
                        entry("Add to end", Icons.AutoMirrored.Filled.PlaylistAdd, ready) { onSend("append") }
                        entry("Play after current", Icons.Filled.SkipNext, ready && hasTrack) { onSend("afterCurrent") }
                    }
                    if (index > 0) entry("Move up", Icons.Filled.ArrowUpward, !dj.busy) { onMove(index - 1) }
                    if (index < count - 1) entry("Move down", Icons.Filled.ArrowDownward, !dj.busy) { onMove(index + 1) }
                    entry("Remove from preview", Icons.Filled.RemoveCircleOutline, !dj.busy) { onRemove() }
                }
            }
        }
    }
}

private fun kindLabel(track: JSONObject): String = when (track.str("kind")) {
    "album" -> "Album"
    "artist" -> "Artist"
    "collection" -> "Collection"
    "playlist" -> "Playlist"
    else -> ""
}

/** Shortcuts are model-independent; open-ended changes go through the selected model. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Steer(dj: DJSession, hasTrack: Boolean, beforeSteering: () -> Boolean) {
    val ready = !dj.busy && !dj.director.working && dj.confirmation.isBlank()
    fun steer(words: String) { if (beforeSteering()) dj.director.submit(words) }
    Column(Modifier.padding(top = 8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Section("Steer the set")
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedButton(onClick = { steer("Surprise me") }, enabled = ready, modifier = Modifier.heightIn(min = target)) {
                Text("Surprise me")
            }
            OutlinedButton(onClick = { steer("More like this") }, enabled = ready && hasTrack, modifier = Modifier.heightIn(min = target)) {
                Text("More like this")
            }
            OutlinedButton(onClick = { steer("Not this") }, enabled = ready && hasTrack, modifier = Modifier.heightIn(min = target)) {
                Text("Not this")
            }
            if (dj.active && dj.models.available) {
                OutlinedButton(onClick = { steer("Keep the current direction, but avoid live versions.") }, enabled = ready,
                    modifier = Modifier.heightIn(min = target)) { Text("No live versions") }
                OutlinedButton(onClick = { steer("Keep the current direction, but avoid remixes.") }, enabled = ready,
                    modifier = Modifier.heightIn(min = target)) { Text("No remixes") }
            }
            TextButton(onClick = { steer("End set") }, enabled = ready && dj.active,
                modifier = Modifier.heightIn(min = target)) { Text("End set") }
        }
        Hint("Surprise me follows your listening preferences. End set keeps what’s already queued.")
    }
}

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
import androidx.compose.material.icons.automirrored.filled.PlaylistAdd
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.Bookmark
import androidx.compose.material.icons.filled.BookmarkRemove
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material.icons.filled.Favorite
import androidx.compose.material.icons.filled.FavoriteBorder
import androidx.compose.material.icons.filled.LibraryMusic
import androidx.compose.material.icons.filled.MusicNote
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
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
import androidx.compose.runtime.rememberCoroutineScope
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
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

private val reach = 48.dp

/** The collection and submitted query for one profile. */
private data class Listing(val shelf: Shelf, val search: String, val tracksFirst: Boolean, val attempt: Int)

/**
 * Favorites, Listen Later and catalog search for the selected Roon profile, through the shared
 * native library connection. Items are exact, profile-bound selections from Rust.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun Library(dj: DJSession) {
    val room = dj.room
    val roomId = dj.roomId
    val roomName = room?.str("name").orEmpty().ifBlank { "this room" }
    val current = room?.optJSONObject("current")
    val status = dj.libraryStatus
    val reason = libraryReason(status, dj.connection.str("extension").ifBlank { "HiPhi DJ (Android)" })
    val roon = roomId.startsWith("roon:")
    val usable = dj.running && roon && reason == null
    val epoch = dj.epoch

    var shelf by remember(roomId) { mutableStateOf(Shelf.Favorites) }
    var query by remember(roomId) { mutableStateOf("") }
    var submitted by remember(roomId) { mutableStateOf("") }
    var trackFirst by remember(roomId) { mutableStateOf(false) }
    var attempt by remember(roomId) { mutableIntStateOf(0) }
    val scope = rememberCoroutineScope()

    fun live() = scope.isActive && dj.page == Page.Library && dj.epoch == epoch && dj.roomId == roomId &&
        dj.running && dj.libraryStatus == status

    fun search(text: String, tracks: Boolean = false) {
        val term = text.trim()
        if (!live() || dj.busy || term.isEmpty()) return
        shelf = Shelf.Catalog
        query = term
        submitted = term
        trackFirst = tracks
        attempt++
    }

    // Search and track pages pass a catalog term explicitly; opening from the menu shows Favorites.
    val seed = dj.searchSeed
    LaunchedEffect(seed, epoch, dj.busy) {
        if (seed.isBlank() || !live() || dj.busy || dj.searchSeed != seed) return@LaunchedEffect
        dj.searchSeed = ""
        if (seed.startsWith(mixSeedPrefix)) return@LaunchedEffect
        val term = seed.trim()
        search(term, tracks = term == current?.str("title") && term != current.str("album"))
    }

    var profileAttempt by remember(roomId) { mutableIntStateOf(0) }
    val profileKey = remember(roomId, status, epoch, profileAttempt) { Any() }
    var profiles by remember(profileKey) { mutableStateOf<List<JSONObject>?>(null) }
    var profileFailure by remember(profileKey) { mutableStateOf("") }
    val listener = profiles?.firstOrNull { it.str("id") == dj.listener }
    val profile = listener?.str("id").orEmpty()
    val askedProfiles = profileAttempt

    LaunchedEffect(profileKey, usable) {
        if (!usable || !live()) return@LaunchedEffect
        try {
            val found = (dj.call("profiles", "room" to roomId) as? JSONArray ?: error("Roon didn’t return profiles."))
                .rows().filter { it.str("id").isNotEmpty() }
            if (!live() || askedProfiles != profileAttempt) return@LaunchedEffect
            profiles = found
            if (found.isEmpty()) profileFailure = "No profiles found. Check your profiles in Roon."
            else if (found.size == 1 && found[0].str("id") != dj.listener && dj.connection.directRoon()?.optedIn != true) {
                dj.selectListener(found[0].str("id"))
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            if (live() && askedProfiles == profileAttempt) profileFailure = e.message ?: "Couldn’t read Roon profiles."
        }
    }

    val listing = if (usable && listener != null && (shelf != Shelf.Catalog || submitted.isNotEmpty()))
        Listing(shelf, if (shelf == Shelf.Catalog) submitted else "", shelf == Shelf.Catalog && trackFirst, attempt) else null
    val listKey = remember(listing, profileKey, profile) { Any() }
    var rows by remember(listKey) { mutableStateOf<List<JSONObject>>(emptyList()) }
    var next by remember(listKey) { mutableStateOf<Long?>(null) }
    var loading by remember(listKey) { mutableStateOf(false) }
    var failure by remember(listKey) { mutableStateOf("") }
    var loaded by remember(listKey) { mutableStateOf(false) }
    var opened by remember(listKey) { mutableStateOf("") }

    fun current(key: Listing) = live() && dj.listener == profile && askedProfiles == profileAttempt &&
        attempt == key.attempt && shelf == key.shelf && (shelf != Shelf.Catalog || submitted == key.search)

    suspend fun load(offset: Long, key: Listing) {
        if (loading || !current(key)) return
        loading = true
        failure = ""
        try {
            val page = (if (key.shelf == Shelf.Catalog) {
                dj.call("catalog", "room" to roomId, "profile" to profile, "query" to key.search)
            } else {
                dj.call("albums", "room" to roomId, "profile" to profile, "shelf" to key.shelf.wire, "offset" to offset)
            } as? JSONObject) ?: error("Roon didn’t return a collection.")
            if (!current(key)) return
            val items = page.rows("items")
            rows = if (offset != 0L) rows + items else if (key.tracksFirst) tracksFirst(items) else items
            next = nextOffset(page)
            loaded = true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            if (current(key)) failure = e.message ?: "Couldn’t read Roon."
        } finally {
            loading = false
        }
    }

    LaunchedEffect(listKey, dj.busy) {
        // Reopening while a mark is in flight must not load the pre-write collection.
        if (!loaded && !dj.busy) listing?.let { load(0L, it) }
    }

    LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        when {
            room == null -> { item { Hint("Pin a Roon room to browse its library.") }; return@LazyColumn }
            !roon -> {
                item {
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Hint("The library is for Roon rooms. Search finds music in $roomName.")
                        if (room.optBoolean("canSearch")) OutlinedButton(onClick = { dj.open(Page.Search) },
                            modifier = Modifier.heightIn(min = reach)) { Text("Search") }
                    }
                }
                return@LazyColumn
            }
            !dj.running -> {
                item {
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Hint("Local players are stopped. Reconnect in Players.")
                        OutlinedButton(onClick = { dj.open(Page.Players) }, modifier = Modifier.heightIn(min = reach)) { Text("Players") }
                    }
                }
                return@LazyColumn
            }
            reason != null -> {
                item {
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        if (status == "connecting" || status.isEmpty()) Row(verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                            Text(reason, Modifier.weight(1f))
                        } else Text(reason)
                        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            OutlinedButton(onClick = { dj.open(Page.Players) }, modifier = Modifier.heightIn(min = reach)) { Text("Players") }
                            if (status != "disabled") TextButton(onClick = { dj.refresh() }, enabled = !dj.busy,
                                modifier = Modifier.heightIn(min = reach)) { Text("Refresh connection") }
                        }
                    }
                }
                return@LazyColumn
            }
        }
        item {
            Listener(profiles, listener, profileFailure, busy = dj.busy, onRetry = { profileAttempt++ }, onPick = {
                if (live() && !dj.busy && it != dj.listener) dj.selectListener(it)
            })
        }
        if (listener == null) return@LazyColumn
        item {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    for ((label, pick) in listOf("Favorites" to Shelf.Favorites, "Listen Later" to Shelf.ListenLater, "Search" to Shelf.Catalog)) {
                        val selected = shelf == pick || (pick == Shelf.ListenLater && shelf == Shelf.Played)
                        FilterChip(selected = selected, enabled = !dj.busy,
                            onClick = { if (!selected && !dj.busy) shelf = pick }, label = { Text(label) },
                            modifier = Modifier.heightIn(min = reach))
                    }
                }
                if (shelf == Shelf.ListenLater || shelf == Shelf.Played) {
                    val played = shelf == Shelf.Played
                    Row(
                        Modifier.fillMaxWidth().heightIn(min = reach)
                            .clickable(enabled = !dj.busy, role = Role.Switch) { shelf = if (played) Shelf.ListenLater else Shelf.Played }
                            .semantics { toggleableState = ToggleableState(played) },
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("Show played albums only", Modifier.weight(1f))
                        Switch(checked = played, onCheckedChange = null)
                    }
                }
                if (current != null) FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    val album = current.str("album")
                    val title = current.str("title")
                    if (album.isNotBlank()) TextButton(onClick = { search(album) }, modifier = Modifier.heightIn(min = reach)) {
                        Icon(Icons.Filled.LibraryMusic, null); Spacer(Modifier.width(6.dp)); Text("Find current album")
                    }
                    if (title.isNotBlank()) TextButton(onClick = { search(title, tracks = true) }, modifier = Modifier.heightIn(min = reach)) {
                        Icon(Icons.Filled.MusicNote, null); Spacer(Modifier.width(6.dp)); Text("Find current track")
                    }
                }
                if (shelf == Shelf.Catalog) {
                    OutlinedTextField(
                        value = query, onValueChange = { if (!dj.busy) query = it }, singleLine = true, enabled = !dj.busy,
                        modifier = Modifier.fillMaxWidth(), label = { Text("Album, artist or track") },
                        shape = RoundedCornerShape(12.dp),
                        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                        keyboardActions = KeyboardActions(onSearch = { search(query) }),
                    )
                    Button(onClick = { search(query) }, enabled = query.isNotBlank() && !dj.busy, modifier = Modifier.heightIn(min = reach)) {
                        Icon(Icons.Filled.Search, null); Spacer(Modifier.width(6.dp)); Text("Search Roon")
                    }
                    if (submitted.isEmpty() || query.trim() != submitted) Hint("Search by album, artist or track title.")
                } else if (shelf == Shelf.Favorites) Section("Favorite albums")
                if (status == "readOnly") Hint("Favorites and Listen Later are read-only.")
            }
        }
        val showing = loaded && (shelf != Shelf.Catalog || query.trim() == submitted)
        if (showing && listing != null) itemsIndexed(rows, key = { index, record -> "$index:${record.str("id")}" }) { _, record ->
            val id = record.str("id")
            fun itemCurrent() = current(listing) && (shelf != Shelf.Catalog || query.trim() == listing.search)
            LibraryRow(record, open = opened == id, onToggle = {
                if (itemCurrent() && !dj.busy) opened = if (opened == id) "" else id
            })
            if (opened == id) ItemPanel(dj, record, roomId, roomName, listener,
                isCurrent = { itemCurrent() && opened == id },
                onChanged = { markedShelf, message ->
                    if (current(listing) && (shelf == markedShelf || shelf == Shelf.Played && markedShelf == Shelf.ListenLater)) {
                        // A changed membership can shift provider offsets. Start at page one.
                        attempt++
                        dj.acknowledge(message)
                    }
                },
            )
        }
        item {
            when {
                shelf == Shelf.Catalog && query.trim() != submitted -> Unit
                loading -> Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                    Text("Reading Roon…")
                }
                failure.isNotEmpty() -> Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text(failure, color = MaterialTheme.colorScheme.error, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
                    TextButton(onClick = {
                        val offset = next
                        if (listing != null && offset != null) scope.launch { load(offset, listing) }
                        else attempt++
                    }, modifier = Modifier.heightIn(min = reach)) { Text("Try again") }
                }
                showing && listing != null && next != null -> OutlinedButton(onClick = {
                    val offset = next ?: return@OutlinedButton
                    scope.launch { load(offset, listing) }
                }, enabled = !dj.busy,
                    modifier = Modifier.heightIn(min = reach)) { Text("Load more") }
                showing && rows.isEmpty() -> Hint(shelfEmpty(shelf, submitted))
            }
        }
    }
}

@Composable
private fun Listener(
    profiles: List<JSONObject>?, listener: JSONObject?, failure: String, busy: Boolean,
    onRetry: () -> Unit, onPick: (String) -> Unit,
) {
    fun label(profile: JSONObject) = profile.str("name").ifBlank { profile.str("id") }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        when {
            failure.isNotEmpty() -> {
                Text(failure, color = MaterialTheme.colorScheme.error)
                TextButton(onClick = onRetry, modifier = Modifier.heightIn(min = reach)) { Text("Try again") }
            }
            profiles == null -> Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                Text("Loading Roon profiles…")
            }
            profiles.size == 1 && listener != null -> Text("Roon profile: ${label(listener)}", style = MaterialTheme.typography.bodyLarge)
            else -> {
                var open by remember { mutableStateOf(false) }
                Box {
                    OutlinedButton(
                        onClick = { open = true }, enabled = !busy,
                        modifier = Modifier.heightIn(min = reach).semantics {
                            stateDescription = listener?.let(::label) ?: "None chosen"
                        },
                    ) {
                        Text(listener?.let { "Roon profile: ${label(it)}" } ?: "Choose a Roon profile")
                        Icon(Icons.Filled.ArrowDropDown, null)
                    }
                    PaneMenu(expanded = open, onDismissRequest = { open = false }) {
                        profiles.forEach { profile ->
                            val id = profile.str("id")
                            DropdownMenuItem(
                                text = { Text(label(profile)) },
                                leadingIcon = { if (id == listener?.str("id")) Icon(Icons.Filled.Check, null) },
                                onClick = { open = false; onPick(id) },
                            )
                        }
                    }
                }
                if (listener == null) Hint("Each profile has its own Favorites and Listen Later.")
            }
        }
    }
}

@Composable
private fun LibraryRow(record: JSONObject, open: Boolean, onToggle: () -> Unit) {
    val title = record.str("title")
    val artist = record.str("artist")
    val line = itemLine(record)
    Column {
        HorizontalDivider()
        Row(
            Modifier.fillMaxWidth().heightIn(min = reach)
                .clickable(onClickLabel = if (open) "Close actions" else "Open playback and library actions", role = Role.Button) { onToggle() }
                .padding(vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text(title, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.SemiBold,
                    maxLines = 2, overflow = TextOverflow.Ellipsis)
                if (artist.isNotBlank()) Text(artist, style = MaterialTheme.typography.bodyMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
                if (line.isNotEmpty()) Text(line, style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
            Icon(if (open) Icons.Filled.ExpandLess else Icons.Filled.ExpandMore, null)
        }
    }
}

/** Play, queue and marks for one exact item. Every change is read back from Roon before it shows. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ItemPanel(
    dj: DJSession, record: JSONObject, roomId: String, roomName: String, listener: JSONObject,
    isCurrent: () -> Boolean, onChanged: (Shelf, String) -> Unit,
) {
    val id = record.str("id")
    val profile = listener.str("id")
    val album = record.str("kind") == "album"
    var favorite by remember(id) { mutableStateOf<Boolean?>(null) }
    var banned by remember(id) { mutableStateOf(false) }
    var later by remember(id) { mutableStateOf<String?>(null) }
    var checking by remember(id) { mutableStateOf(true) }
    var writing by remember(id) { mutableStateOf(false) }
    var notice by remember(id) { mutableStateOf("") }
    var alert by remember(id) { mutableStateOf("") }
    var round by remember(id) { mutableIntStateOf(0) }
    val status = dj.libraryStatus
    val current = isCurrent()
    val ready = status == "ready"
    fun canWriteTarget() = isCurrent() && dj.libraryStatus == "ready" && dj.confirmation.isBlank()
    val writable = current && ready && !checking && !writing && !dj.busy && dj.confirmation.isBlank()
    fun playbackAvailable() = dj.libraryStatus == "ready" ||
        (dj.libraryStatus == "readOnly" && dj.connection.directRoon() == DirectRoon.Ready)
    fun canPlay() = isCurrent() && playbackAvailable() && dj.confirmation.isBlank()
    val playable = canPlay() && !checking && !writing && !dj.busy

    fun observe(shelf: Shelf, result: JSONObject) {
        if (shelf == Shelf.Favorites) {
            favorite = result.opt("favorite") as? Boolean ?: error("Roon didn’t report a favorite state.")
            banned = result.optBoolean("banned")
        } else later = result.str("later").takeIf { it == "pending" || it == "played" || it == "removed" }
            ?: error("Roon didn’t report a Listen Later state.")
    }

    suspend fun mark(shelf: Shelf, action: String): JSONObject =
        dj.call("mark", "room" to roomId, "profile" to profile, "id" to id, "shelf" to shelf.wire, "action" to action) as? JSONObject
            ?: throw IllegalStateException("Roon didn’t report this item’s state.")

    LaunchedEffect(id, status, dj.epoch, round) {
        if (!isCurrent() || libraryReason(status, "") != null) return@LaunchedEffect
        checking = true
        favorite = null
        banned = false
        later = null
        alert = ""
        notice = ""
        try {
            for (shelf in if (album) listOf(Shelf.Favorites, Shelf.ListenLater) else listOf(Shelf.Favorites)) {
                if (!isCurrent()) return@LaunchedEffect
                try {
                    val result = mark(shelf, "status")
                    if (!isCurrent()) return@LaunchedEffect
                    observe(shelf, result)
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    if (isCurrent()) alert = e.message ?: "Roon didn’t report this item’s state."
                }
            }
        } finally {
            checking = false
        }
    }

    fun change(choice: MarkChoice) {
        if (!writable || !canWriteTarget() || dj.busy || choice !in markChoices(favorite, later)) return
        val before = later
        dj.command {
            if (!canWriteTarget()) return@command
            writing = true
            notice = ""
            alert = ""
            try {
                val result = mark(choice.shelf, choice.action)
                if (isCurrent()) {
                    observe(choice.shelf, result)
                    notice = markNotice(choice.shelf, before, result)
                    onChanged(choice.shelf, notice)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                // The change may or may not have landed; show nothing until Roon is read again.
                if (isCurrent()) {
                    if (choice.shelf == Shelf.Favorites) {
                        favorite = null
                        banned = false
                    } else later = null
                    alert = e.message ?: "Roon didn’t confirm the change. Refresh before trying again."
                }
            } finally {
                writing = false
            }
        }
    }

    fun play(enqueue: Boolean) {
        if (!playable || !canPlay() || dj.busy) return
        dj.command {
            if (!canPlay()) return@command
            writing = true
            notice = ""
            alert = ""
            try {
                dj.drain()
                if (!canPlay()) return@command
                dj.call("playCatalog", "room" to roomId, "profile" to profile, "id" to id, "enqueue" to enqueue)
                if (isCurrent()) notice = if (enqueue) "Queued in $roomName." else "Playing in $roomName."
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                if (isCurrent()) alert = e.message ?: "Roon didn’t confirm playback. Check the room before trying again."
            } finally {
                writing = false
            }
        }
    }

    Column(
        Modifier.fillMaxWidth().padding(start = 8.dp, bottom = 8.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Text("Roon profile: ${listener.str("name").ifBlank { profile }}", style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant)
        if (!current) {
            Hint("The room or profile changed. Open this item again.")
            return@Column
        }
        if (playbackAvailable()) FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Button(onClick = { play(false) }, enabled = playable, modifier = Modifier.heightIn(min = reach)) {
                Icon(Icons.Filled.PlayArrow, null); Spacer(Modifier.width(6.dp)); Text("Play now")
            }
            OutlinedButton(onClick = { play(true) }, enabled = playable, modifier = Modifier.heightIn(min = reach)) {
                Icon(Icons.AutoMirrored.Filled.PlaylistAdd, null); Spacer(Modifier.width(6.dp)); Text("Add to queue")
            }
        } else Hint("Reconnect to play music or edit this library.")
        if (checking || writing) Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
            Text(if (writing) "Waiting for Roon…" else "Checking Roon…")
        }
        if (notice.isNotEmpty()) Text(notice, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        if (alert.isNotEmpty()) Text(alert, color = MaterialTheme.colorScheme.error,
            modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        if (banned) Hint("Banned in Roon. Changing its Favorites status can lift the ban.")
        val laterState = later
        if (!ready) {
            favorite?.let { Text(if (it) "In Favorites" else "Not in Favorites") }
            laterState?.let { Text(laterLabel(it)) }
        } else {
            val choices = markChoices(favorite, laterState)
            if (laterState != null) Text(laterLabel(laterState), style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant)
            if (choices.isNotEmpty()) FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                choices.forEach { choice ->
                    TextButton(onClick = { change(choice) }, enabled = writable, modifier = Modifier.heightIn(min = reach)) {
                        Icon(markIcon(choice), null); Spacer(Modifier.width(6.dp)); Text(choice.label)
                    }
                }
            }
        }
        TextButton(onClick = { if (isCurrent() && !dj.busy) { checking = true; round++ } }, enabled = !checking && !writing && !dj.busy,
            modifier = Modifier.heightIn(min = reach)) {
            Icon(Icons.Filled.Refresh, null); Spacer(Modifier.width(6.dp)); Text("Refresh from Roon")
        }
    }
}

private fun markIcon(choice: MarkChoice): ImageVector = when {
    choice.shelf == Shelf.Favorites && choice.action == "add" -> Icons.Filled.Favorite
    choice.shelf == Shelf.Favorites -> Icons.Filled.FavoriteBorder
    choice.action == "played" -> Icons.Filled.Check
    choice.action == "remove" -> Icons.Filled.BookmarkRemove
    else -> Icons.Filled.Bookmark
}

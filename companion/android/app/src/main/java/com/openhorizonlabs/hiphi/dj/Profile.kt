package com.openhorizonlabs.hiphi.dj

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Check
import androidx.compose.material3.Button
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import org.json.JSONArray

private val touchTarget = 48.dp
private val checkIcon: @Composable () -> Unit = { Icon(Icons.Filled.Check, null, Modifier.size(18.dp)) }
private val oneAtATime: @Composable () -> Unit = { Text("Add one at a time.") }

/**
 * Listening preferences: plain text the shared DJ reads for its own picks. The questions only
 * edit their own lines ("- Styles: …"); anything else typed here stays as written.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun Profile(dj: DJSession) {
    val saved = dj.profile
    var text by remember { mutableStateOf(saved) }
    var base by remember { mutableStateOf(saved) }
    // Follow a change saved elsewhere unless there are unsaved edits here.
    LaunchedEffect(saved) {
        if (text == base) text = saved
        base = saved
    }
    val roomId = dj.roomId
    val room = dj.room
    val current = room?.optJSONObject("current")
    val track = current?.let { it.str("title").trim() to it.str("artist").trim() }
    val epoch = dj.epoch
    val running = dj.running
    var heardArtists by remember(roomId, epoch, running) { mutableStateOf<List<String>>(emptyList()) }

    // The current artist updates live. Older suggestions belong only to this room's journal.
    LaunchedEffect(roomId, running, epoch) {
        if (!running || roomId.isEmpty()) return@LaunchedEffect
        try {
            val rows = (dj.call("journal", "room" to roomId) as? JSONArray).rows()
            if (dj.epoch == epoch && dj.roomId == roomId && dj.page == Page.Profile) {
                heardArtists = rows.mapNotNull { it.str("artist").trim().takeIf(String::isNotEmpty) }.distinct()
            }
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            // Suggestions can still use the current track and the examples.
        }
    }
    val currentArtist = track?.second.orEmpty()
    val roomArtists = remember(currentArtist, heardArtists) {
        if (currentArtist.isEmpty()) heardArtists else listOf(currentArtist) + heardArtists
    }

    val modelAvailable = dj.models.available
    val dirty = text.trim() != saved
    val starter = remember(saved, modelAvailable) { tasteStarter(saved, withModel = modelAvailable) }
    val canStart = dj.running && room?.optBoolean("canSearch") == true && room.optBoolean("canQueue")

    LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        item {
            Hint(
                if (modelAvailable) "The DJ follows these preferences unless you ask for something else."
                else "The DJ follows your styles, artists and things to leave out for its own picks. With a model, it also reads your notes. Search and Mix aren’t affected.",
            )
        }
        for (question in TasteQuestion.entries) item(key = question.name) {
            Question(question, text, roomArtists, track, modelAvailable, onChange = { text = it })
        }
        item {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                HorizontalDivider()
                Section("Your listening profile")
                OutlinedTextField(
                    value = text, onValueChange = { text = it },
                    modifier = Modifier.fillMaxWidth(), minLines = 5,
                    label = { Text("Preferences and notes") },
                    placeholder = { Text("Artists you like, styles to skip…") },
                    shape = RoundedCornerShape(12.dp),
                )
                Hint("To remove your preferences, clear the text and tap Save.")
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                    Button(onClick = { dj.saveProfile(text.trim()) },
                        enabled = dirty, modifier = Modifier.heightIn(min = touchTarget)) {
                        Icon(Icons.Filled.Check, null, Modifier.size(18.dp)); Text("Save")
                    }
                    if (dirty) TextButton(onClick = { text = saved }, modifier = Modifier.heightIn(min = touchTarget)) {
                        Text("Undo changes")
                    }
                }
            }
        }
        if (starter.isNotEmpty()) item {
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                OutlinedButton(
                    onClick = {
                        if (dj.page == Page.Profile && dj.epoch == epoch && dj.roomId == roomId &&
                            dj.running && !dj.busy && dj.confirmation.isBlank() && text.trim() == dj.profile
                        ) {
                            val hasModel = dj.models.available
                            val request = tasteStarter(dj.profile, withModel = hasModel)
                            if (request.isNotEmpty()) {
                                dj.director.reset()
                                dj.director.submit(if (hasModel) request else "Surprise me")
                                dj.open(Page.Deck)
                            }
                        }
                    },
                    enabled = canStart && !dirty && !dj.busy && dj.confirmation.isBlank(),
                    modifier = Modifier.heightIn(min = touchTarget),
                ) { Text("Start a set from my profile") }
                Hint(
                    when {
                        dirty -> "Save your changes to start a set with them."
                        room == null -> "Pin a room to start a set."
                        !canStart -> "HiPhi DJ can’t queue music in ${room.str("name").ifBlank { "this room" }}."
                        else -> starter
                    },
                )
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Question(
    question: TasteQuestion, text: String, roomArtists: List<String>, track: Pair<String, String>?,
    modelAvailable: Boolean, onChange: (String) -> Unit,
) {
    val choices = remember(text, question, roomArtists, track) { tasteChoices(text, question, roomArtists, track) }
    val selected = remember(text, question) {
        java.util.TreeSet(String.CASE_INSENSITIVE_ORDER).apply { addAll(tasteValues(text, question)) }
    }
    var typed by remember { mutableStateOf("") }
    fun add() {
        val next = addTaste(text, question, typed, choices) ?: return
        onChange(next)
        typed = ""
    }
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Section(question.title)
        Hint(
            when (question) {
                TasteQuestion.Styles -> "Pick as many as you like, or skip."
                TasteQuestion.Artists -> if (roomArtists.isNotEmpty()) "This room’s artists come first. Scroll or type to find more."
                    else "Scroll or type to find artists, or add your own."
                TasteQuestion.Discovery -> if (modelAvailable) "Choose one default. You can always ask for a change."
                    else "Used when a language model is selected."
                TasteQuestion.Avoid -> "The DJ will avoid these unless you ask for them."
            },
        )
        val chip: @Composable (String) -> Unit = { choice ->
            val on = choice in selected
            FilterChip(
                selected = on, onClick = { onChange(toggleTaste(text, question, choice)) },
                label = { Text(choice) },
                leadingIcon = if (on) checkIcon else null,
                modifier = Modifier.heightIn(min = touchTarget),
            )
        }
        if (question == TasteQuestion.Artists) {
            val suggestions = remember(choices, typed) {
                val term = typed.trim()
                if (term.isEmpty()) choices else choices.filter { it.contains(term, ignoreCase = true) }
            }
            LazyRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) { items(suggestions, key = { it }) { chip(it) } }
        } else FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            choices.forEach { chip(it) }
        }
        if (!question.single) OutlinedTextField(
            value = typed, onValueChange = { typed = it }, singleLine = true,
            modifier = Modifier.fillMaxWidth(), label = { Text(question.placeholder) },
            shape = RoundedCornerShape(12.dp),
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
            keyboardActions = KeyboardActions(onDone = { add() }),
            isError = typed.contains("; "),
            supportingText = if (typed.contains("; ")) oneAtATime else null,
            trailingIcon = {
                IconButton(onClick = { add() }, enabled = typed.isNotBlank() && !typed.contains("; "), modifier = Modifier.size(touchTarget)) {
                    Icon(Icons.Filled.Add, "Add")
                }
            },
        )
    }
}

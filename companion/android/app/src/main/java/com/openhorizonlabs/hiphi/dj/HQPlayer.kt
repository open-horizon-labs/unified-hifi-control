package com.openhorizonlabs.hiphi.dj

import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.automirrored.filled.VolumeOff
import androidx.compose.material.icons.automirrored.filled.VolumeUp
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.ContentPaste
import androidx.compose.material.icons.filled.GraphicEq
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Remove
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Share
import androidx.compose.material.icons.filled.SkipNext
import androidx.compose.material.icons.filled.SkipPrevious
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.disabled
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.currentStateAsState
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.json.JSONObject
import kotlin.math.floor

private val touch = 48.dp
private val pipelineSettings = listOf(HqpSetting.Mode, HqpSetting.Samplerate, HqpSetting.Filter1x, HqpSetting.FilterNx, HqpSetting.Shaper)
private val processingSettings = listOf(HqpSetting.MatrixProfile, HqpSetting.JunkFilter, HqpSetting.Convolution, HqpSetting.AdaptiveVolume)

/** A choice list for a setting, or for saved profiles when [setting] is null. */
private data class HqpChoice(val title: String, val setting: HqpSetting?, val current: String, val choices: List<String>)

/**
 * HQPlayer for the room it opened with: running signal, processing settings, saved profiles,
 * direct playback and volume, the chosen assistant and a reviewable handoff to any other
 * assistant. Nothing changes until the listener taps a control or a checked proposal.
 */
@Composable
fun HQPlayer(dj: DJSession) {
    val launcher = rememberCoroutineScope()
    val live = HqpScope.of(dj.room)
    var bound by remember { mutableStateOf(live) }
    // Only adopt a pairing when none is shown; an open panel never follows a pin change.
    LaunchedEffect(live) { if (bound == null && live != null) bound = live }
    Column(
        Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(horizontal = 16.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        val scope = bound
        if (scope == null) HqpUnpaired(dj)
        else key(scope) { HqpPanelView(dj, scope, live, launcher) { bound = it } }
    }
}

@Composable
private fun HqpUnpaired(dj: DJSession) {
    Text("HQPlayer isn’t paired", style = MaterialTheme.typography.titleMedium)
    Hint(
        if (dj.config.opt("hqplayer") == true) "Pair this room with HQPlayer in Players, or pin HQPlayer itself. Pairing adds controls; it doesn’t route audio."
        else "Turn on HQPlayer in Players, then pair it with this room or pin HQPlayer itself."
    )
    TextButton(onClick = { dj.open(Page.Players) }, modifier = Modifier.heightIn(min = touch)) { Text("Open Players") }
}

@Composable
private fun HqpPanelView(
    dj: DJSession,
    scope: HqpScope,
    live: HqpScope?,
    launcher: CoroutineScope,
    rebind: (HqpScope) -> Unit,
) {
    val roomLifecycle = LocalLifecycleOwner.current.lifecycle
    val panel = remember(roomLifecycle) { HqpPanel(dj, scope, launcher, roomLifecycle) }
    var question by rememberSaveable { mutableStateOf("") }
    var choice by remember { mutableStateOf<HqpChoice?>(null) }
    var pendingProfile by remember { mutableStateOf<String?>(null) }
    var reply by remember { mutableStateOf("") }
    val lifecycle by roomLifecycle.currentStateAsState()
    val foreground = lifecycle.isAtLeast(Lifecycle.State.STARTED)
    val current = panel.current
    // A share can survive a trip to another app, never a change to its room or engine.
    val otherScope = dj.room != null && live != scope

    LaunchedEffect(panel, foreground, current, dj.epoch, otherScope) {
        panel.suspend(keepShare = !otherScope)
        choice = null
        pendingProfile = null
        if (otherScope) reply = ""
        if (foreground && current) panel.open()
    }
    // On a two-pane screen, DJ can send another question while HQPlayer is already open.
    val routedQuestion = dj.director.hqpQuestion
    LaunchedEffect(panel, routedQuestion, panel.busy, foreground, current) {
        if (!foreground || !current || panel.busy || routedQuestion.isBlank() ||
            routedQuestion != dj.director.hqpQuestion
        ) return@LaunchedEffect
        dj.director.hqpQuestion = ""
        question = routedQuestion
        if (panel.snapshot?.status?.connected == true && dj.models.available) panel.startAsk(routedQuestion)
    }
    DisposableEffect(panel) { onDispose { panel.suspend() } }
    LaunchedEffect(dj.rooms) { panel.followPlayback() }

    if (!current) {
        Text("Room unavailable", style = MaterialTheme.typography.titleMedium)
        Hint("Return to Controls to check the room and its HQPlayer pairing.")
        TextButton(onClick = { dj.open(Page.Controls) }, modifier = Modifier.heightIn(min = touch)) { Text("Open Controls") }
        if (live != null && live != scope) {
            TextButton(onClick = { rebind(live) }, modifier = Modifier.heightIn(min = touch)) {
                Text("Show HQPlayer for ${dj.room?.str("name")?.ifBlank { null } ?: "this room"}")
            }
        }
        return
    }

    val data = panel.snapshot
    if (data != null && data.status.connected) {
        Signal(dj, panel, data)
        Assistant(dj, panel, question) { question = it }
        val options = data.status.options
        if (options != null) {
            val shaper = hqpShaperLabel(options[HqpSetting.Mode]?.current ?: data.status.pipeline?.mode.orEmpty())
            Section("Output pipeline")
            for (setting in pipelineSettings) {
                SettingRow(panel, setting, options[setting], if (setting == HqpSetting.Shaper) shaper else setting.label) { choice = it }
            }
            Section("Processing")
            for (setting in processingSettings) SettingRow(panel, setting, options[setting], setting.label) { choice = it }
        } else {
            Section("Output pipeline")
            Hint(data.status.optionsUnavailableReason ?: "HQPlayer hasn’t reported its settings. Refresh to try again.")
        }
        Profiles(dj, panel, data) { choice = it }
        Playback(dj, panel, data) { choice = it }
        Handoff(panel, reply) { reply = it }
    } else if (panel.activity != null) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            CircularProgressIndicator(Modifier.size(24.dp))
            Text(panel.activity.orEmpty())
        }
    } else {
        Text("HQPlayer offline", style = MaterialTheme.typography.titleMedium)
        val host = dj.config.str("hqpHost").ifBlank { "the HQPlayer server" }
        Hint("Check $host and allow network control in HQPlayer.")
        OutlinedButton(onClick = panel::reload, enabled = !panel.busy, modifier = Modifier.heightIn(min = touch)) { Text("Reconnect") }
    }
    if (scope.room != scope.target) {
        TextButton(onClick = { dj.open(Page.Players) }, modifier = Modifier.heightIn(min = touch)) { Text("Manage pairing in Players") }
    }

    choice?.let { list ->
        ChoiceSheet(list, onDismiss = { choice = null }) { value ->
            choice = null
            val setting = list.setting
            if (setting != null) panel.change(HqpAction.Set(setting, value)) else pendingProfile = value
        }
    }
    pendingProfile?.let { profile ->
        PaneAlert(
            onDismissRequest = { pendingProfile = null },
            title = { Text("Restart HQPlayer and load “$profile”?") },
            text = { Text("Playback will stop while HQPlayer restarts.") },
            confirmButton = {
                TextButton(
                    onClick = { pendingProfile = null; panel.change(HqpAction.Load(profile)) },
                    enabled = !panel.busy,
                ) {
                    Text("Load and restart", color = MaterialTheme.colorScheme.error)
                }
            },
            dismissButton = { TextButton(onClick = { pendingProfile = null }) { Text("Cancel") } },
        )
    }
    panel.error?.let { message ->
        PaneAlert(
            onDismissRequest = { panel.error = null },
            title = { Text("HQPlayer") },
            text = { Text(message) },
            confirmButton = { TextButton(onClick = { panel.error = null }) { Text("OK") } },
        )
    }
}

@Composable
private fun Signal(dj: DJSession, panel: HqpPanel, data: HqpSnapshot) {
    Section("Active signal")
    Row(verticalAlignment = Alignment.CenterVertically) {
        Icon(Icons.Filled.GraphicEq, null, tint = MaterialTheme.colorScheme.primary)
        Text(
            dj.room?.str("name")?.ifBlank { null } ?: data.room.str("name", "HQPlayer"),
            style = MaterialTheme.typography.titleMedium, color = MaterialTheme.colorScheme.primary,
            modifier = Modifier.weight(1f).padding(start = 8.dp),
        )
        val activity = panel.activity
        if (activity != null) {
            Box(Modifier.size(touch).semantics { contentDescription = activity }, contentAlignment = Alignment.Center) {
                CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
            }
        } else {
            IconButton(onClick = panel::reload, enabled = !dj.busy) { Icon(Icons.Filled.Refresh, "Refresh HQPlayer") }
        }
    }
    data.status.pipeline?.let { pipeline ->
        val headline = listOf(pipeline.mode, if (pipeline.rate > 0) hqpRate(pipeline.rate) else "").filter(String::isNotEmpty)
        if (headline.isNotEmpty()) {
            Text(headline.joinToString(" · "), style = MaterialTheme.typography.headlineSmall, fontWeight = FontWeight.SemiBold)
        }
        val chain = listOf(pipeline.filter, pipeline.shaper).filter(String::isNotEmpty)
        if (chain.isNotEmpty()) SelectionContainer { Text(chain.joinToString(" · "), style = MaterialTheme.typography.bodyMedium) }
    }
    val where = listOf(data.status.host ?: dj.config.str("hqpHost"), data.status.pipeline?.state.orEmpty()).filter(String::isNotEmpty)
    if (where.isNotEmpty()) {
        Text(where.joinToString(" · "), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun Assistant(dj: DJSession, panel: HqpPanel, question: String, onQuestion: (String) -> Unit) {
    val models = dj.models
    Section("Assistant")
    if (!models.available) {
        Hint(
            if (question.isNotBlank()) "${models.status.ifBlank { "No assistant is set up." }} You can change the settings below or ask another assistant."
            else "Choose an assistant in Models to ask about HQPlayer, or share the settings with another assistant below."
        )
        TextButton(onClick = { dj.open(Page.Models) }, modifier = Modifier.heightIn(min = touch)) { Text("Choose an assistant") }
        return
    }
    val focus = LocalFocusManager.current
    fun submit() {
        val text = question.trim()
        if (text.isEmpty() || panel.busy) return
        focus.clearFocus()
        panel.startAsk(text)
    }
    OutlinedTextField(
        value = question,
        onValueChange = { onQuestion(it); panel.clearAnswer() },
        label = { Text("Ask about HQPlayer") },
        maxLines = 4,
        enabled = !panel.busy,
        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
        keyboardActions = KeyboardActions(onSend = { submit() }),
        trailingIcon = {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Dictate { onQuestion(it); panel.clearAnswer() }
                IconButton(onClick = ::submit, enabled = question.isNotBlank() && !panel.busy) {
                    Icon(Icons.AutoMirrored.Filled.Send, "Ask ${models.label}")
                }
            }
        },
        modifier = Modifier.fillMaxWidth(),
    )
    if (panel.thinking) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
            Text("Asking ${models.label}…", style = MaterialTheme.typography.bodyMedium, modifier = Modifier.weight(1f))
            TextButton(onClick = panel::cancelAsk, modifier = Modifier.heightIn(min = touch)) { Text("Stop") }
        }
    }
    val answer = panel.answer
    if (answer != null) {
        SelectionContainer { Text(answer.text, style = MaterialTheme.typography.bodyMedium) }
        answer.proposal?.let { Proposal(panel, it) }
    } else if (!panel.thinking) {
        Hint("Ask about a filter or suggest a change. You decide what to apply. Uses ${models.label}.")
    }
}

/** The validated action itself, never the assistant's description of it. */
@Composable
private fun Proposal(panel: HqpPanel, proposal: HqpProposal, onApply: () -> Unit = {}) {
    Button(
        onClick = { onApply(); panel.apply(proposal) },
        enabled = !panel.busy,
        modifier = Modifier.fillMaxWidth().heightIn(min = touch),
    ) { Text(proposal.action.summary, textAlign = TextAlign.Center) }
    if (proposal.action is HqpAction.Load) Hint("Loading this profile restarts HQPlayer and interrupts playback.")
}

@Composable
private fun SettingRow(panel: HqpPanel, setting: HqpSetting, selection: HqpSelection?, title: String, choose: (HqpChoice) -> Unit) {
    if (selection == null || selection.choices.isEmpty()) return
    if (setting.toggle) {
        val on = selection.current == "true"
        Row(
            Modifier.fillMaxWidth().heightIn(min = touch)
                .toggleable(on, enabled = !panel.busy, role = Role.Switch) { panel.change(HqpAction.Set(setting, it.toString())) },
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(title, style = MaterialTheme.typography.bodyLarge, modifier = Modifier.weight(1f))
            Switch(checked = on, onCheckedChange = null, enabled = !panel.busy)
        }
    } else {
        ChoiceRow(title, if (selection.current.isEmpty()) "Choose" else hqpChoiceLabel(setting, selection.current), !panel.busy) {
            choose(HqpChoice(title, setting, selection.current, selection.choices))
        }
    }
}

@Composable
private fun ChoiceRow(title: String, selected: String, enabled: Boolean, onClick: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().heightIn(min = touch)
            .clickable(enabled = enabled, role = Role.Button, onClickLabel = "Choose $title", onClick = onClick),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(title, style = MaterialTheme.typography.bodyLarge, modifier = Modifier.padding(end = 12.dp))
        Text(
            selected, style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.primary,
            textAlign = TextAlign.End, modifier = Modifier.weight(1f),
        )
        Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun Profiles(dj: DJSession, panel: HqpPanel, data: HqpSnapshot, choose: (HqpChoice) -> Unit) {
    Section("Saved profiles")
    val active = data.status.activeProfile
    val profiles = panel.profiles
    if (!profiles.isNullOrEmpty()) {
        ChoiceRow("Load profile", active ?: "Choose", !panel.busy) {
            choose(HqpChoice("Load profile", null, active.orEmpty(), profiles))
        }
        return
    }
    if (active != null) {
        Row(Modifier.fillMaxWidth().heightIn(min = touch).semantics(mergeDescendants = true) {}, verticalAlignment = Alignment.CenterVertically) {
            Text("Active profile", style = MaterialTheme.typography.bodyLarge, modifier = Modifier.padding(end = 12.dp))
            Text(active, style = MaterialTheme.typography.bodyLarge, textAlign = TextAlign.End, modifier = Modifier.weight(1f))
        }
    }
    val issue = panel.profileIssue
    when {
        issue != null -> Hint(issue)
        panel.hasWebLogin -> Hint(if (profiles == null) "Reading saved profiles…" else "No saved profiles.")
        else -> {
            Hint("Add your HQPlayer Embedded web login in Players to load profiles.")
            TextButton(onClick = { dj.open(Page.Players) }, modifier = Modifier.heightIn(min = touch)) { Text("Open Players") }
        }
    }
}

@Composable
private fun Playback(dj: DJSession, panel: HqpPanel, data: HqpSnapshot, choose: (HqpChoice) -> Unit) {
    Section("HQPlayer playback")
    val enabled = !panel.busy
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceEvenly) {
        Control(panel, HqpControl.Previous, "Previous", Icons.Filled.SkipPrevious, enabled && data.canPrevious)
        if (data.playing) Control(panel, HqpControl.Pause, "Pause", Icons.Filled.Pause, enabled)
        else Control(panel, HqpControl.Play, "Play", Icons.Filled.PlayArrow, enabled)
        Control(panel, HqpControl.Stop, "Stop", Icons.Filled.Stop, enabled)
        Control(panel, HqpControl.Next, "Next", Icons.Filled.SkipNext, enabled && data.canNext)
        data.muted?.let { muted ->
            if (muted) Control(panel, HqpControl.Mute, "At minimum volume", Icons.AutoMirrored.Filled.VolumeOff, false)
            else Control(panel, HqpControl.Mute, "Mute", Icons.AutoMirrored.Filled.VolumeUp, enabled)
        }
    }
    // Dispose the actual slider on a recording change, not just its remembered values.
    key(panel.recording) { Position(panel, data) }
    Volume(dj, panel, data)
    data.status.options?.let { options ->
        SettingRow(panel, HqpSetting.RepeatMode, options[HqpSetting.RepeatMode], HqpSetting.RepeatMode.label, choose)
        SettingRow(panel, HqpSetting.Random, options[HqpSetting.Random], HqpSetting.Random.label, choose)
    }
    if (panel.scope.room != panel.scope.target) {
        val source = dj.room?.str("name")?.ifBlank { null } ?: "the source room"
        Hint("These controls go directly to HQPlayer. Use the main controls for $source.")
    }
}

@Composable
private fun Control(panel: HqpPanel, control: HqpControl, label: String, icon: ImageVector, enabled: Boolean) {
    IconButton(onClick = { panel.change(HqpAction.Control(control)) }, enabled = enabled, modifier = Modifier.size(touch)) {
        Icon(icon, label)
    }
}

@Composable
private fun Position(panel: HqpPanel, data: HqpSnapshot) {
    val duration = data.duration
    val seek = data.seekPosition
    if (!data.canSeek || duration == null || duration <= 0 || seek == null) return
    var scrub by remember { mutableStateOf<Float?>(null) }
    var scrubbed by remember { mutableStateOf<JSONObject?>(null) }
    var now by remember { mutableLongStateOf(System.nanoTime()) }
    LaunchedEffect(data.playing, panel.receivedAt) {
        now = System.nanoTime()
        while (data.playing) {
            delay(1000)
            now = System.nanoTime()
        }
    }
    val position = scrub?.toDouble() ?: playbackPosition(seek, data.playing, (now - panel.receivedAt) / 1e9, duration)
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(clock(position), style = MaterialTheme.typography.labelMedium)
        Slider(
            value = position.toFloat().coerceIn(0f, duration.toFloat()),
            onValueChange = {
                if (scrub == null) scrubbed = data.current
                scrub = it
            },
            onValueChangeFinished = {
                val target = scrub
                val recording = scrubbed
                scrub = null
                scrubbed = null
                if (target != null) panel.change(HqpAction.Control(HqpControl.Seek, floor(target.toDouble())), recording)
            },
            valueRange = 0f..duration.toFloat(),
            enabled = !panel.busy,
            modifier = Modifier.weight(1f).semantics {
                contentDescription = "HQPlayer position"
                stateDescription = "${clock(position)} of ${clock(duration)}"
            },
        )
        Text(clock(duration), style = MaterialTheme.typography.labelMedium)
    }
}

@Composable
private fun Volume(dj: DJSession, panel: HqpPanel, data: HqpSnapshot) {
    val range = HqpLevel.of(data.room) ?: return
    val level = panel.volume.projected(data.room) ?: return
    var target by remember(data.roomId, data.outputId) { mutableStateOf<Float?>(null) }
    val scale = data.room.str("volumeScale")
    val text = volumeText(target?.toDouble() ?: level, scale)
    val latest by rememberUpdatedState(panel)
    val hold = listOf(data.roomId, data.outputId, dj.epoch)
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Text("HQPlayer volume", style = MaterialTheme.typography.labelLarge, modifier = Modifier.weight(1f))
        Text(text, style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.primary)
    }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Step(-1, "HQPlayer volume down", Icons.Filled.Remove, hold, !panel.busy) { latest.adjust(it) }
        Slider(
            value = (target ?: level.toFloat()).coerceIn(range.low.toFloat(), range.high.toFloat()),
            onValueChange = { target = snapVolume(it.toDouble(), range.low, range.high, range.step).toFloat() },
            onValueChangeFinished = {
                target?.let { latest.change(HqpAction.Control(HqpControl.VolumeSet, snapVolume(it.toDouble(), range.low, range.high, range.step))) }
                target = null
            },
            valueRange = range.low.toFloat()..range.high.toFloat(),
            enabled = !panel.busy,
            modifier = Modifier.weight(1f).semantics {
                contentDescription = "HQPlayer volume"
                stateDescription = text
            },
        )
        Step(1, "HQPlayer volume up", Icons.Filled.Add, hold, !panel.busy) { latest.adjust(it) }
    }
    Hint("This is HQPlayer’s digital volume, not your amplifier. Mute sets the minimum; raise it to listen again.")
}

/** Press once for one step; hold to repeat. The panel batches rapid steps into one change. */
@Composable
private fun Step(delta: Int, label: String, icon: ImageVector, scope: List<Any>, enabled: Boolean, onStep: (Int) -> Unit) {
    val step by rememberUpdatedState(onStep)
    val modifier = if (!enabled) Modifier else Modifier
        .semantics(mergeDescendants = true) {
            onClick { step(delta); true }
        }
        .pointerInput(delta, scope) {
            detectTapGestures(onPress = {
                step(delta)
                coroutineScope {
                    val repeat = launch {
                        delay(450)
                        while (true) { step(delta); delay(110) }
                    }
                    tryAwaitRelease()
                    repeat.cancel()
                }
            })
        }
    Box(
        Modifier.size(touch).clip(CircleShape)
            .semantics(mergeDescendants = true) {
                role = Role.Button
                contentDescription = label
                if (!enabled) disabled()
            }
            .then(modifier),
        contentAlignment = Alignment.Center,
    ) {
        Icon(icon, null, Modifier.size(24.dp),
            tint = if (enabled) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurface.copy(alpha = 0.38f))
    }
}

@Composable
private fun Handoff(panel: HqpPanel, reply: String, onReply: (String) -> Unit) {
    val context = LocalContext.current
    fun edit(text: String) {
        onReply(text)
        panel.clearSuggestion()
    }
    Section("Ask another assistant")
    Hint("Share the signal, controls, available choices and profile names with your assistant. Room IDs and login details stay here.")
    OutlinedButton(
        onClick = {
            panel.share()?.let { text ->
                edit("")
                val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text)
                context.startActivity(Intent.createChooser(send, "Share HQPlayer settings"))
            }
        },
        enabled = !panel.busy,
        modifier = Modifier.heightIn(min = touch),
    ) {
        Icon(Icons.Filled.Share, null, Modifier.size(18.dp))
        Text("Share settings", Modifier.padding(start = 8.dp))
    }
    if (!panel.shared) {
        panel.suggestionIssue?.let { Hint(it) }
        return
    }
    OutlinedTextField(
        value = reply,
        onValueChange = ::edit,
        label = { Text("Paste the suggested JSON") },
        minLines = 2,
        maxLines = 6,
        trailingIcon = {
            IconButton(onClick = { pasted(context)?.let(::edit) }) { Icon(Icons.Filled.ContentPaste, "Paste") }
        },
        modifier = Modifier.fillMaxWidth(),
    )
    Button(
        onClick = { panel.review(reply) },
        enabled = reply.isNotBlank() && !panel.busy,
        modifier = Modifier.heightIn(min = touch),
    ) { Text("Review suggestion") }
    panel.suggestion?.let { result ->
        SelectionContainer { Text(result.text, style = MaterialTheme.typography.bodyMedium) }
        result.proposal?.let { Proposal(panel, it) { onReply("") } }
    }
    panel.suggestionIssue?.let {
        Text(it, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
    Hint("Copy the JSON from your assistant, then paste it here. Nothing changes until you tap the action.")
}

/** Read the clipboard only when the listener taps Paste. */
private fun pasted(context: Context): String? {
    val clip = context.getSystemService(ClipboardManager::class.java)?.primaryClip ?: return null
    if (clip.itemCount == 0) return null
    return clip.getItemAt(0).coerceToText(context)?.toString()?.takeIf { it.isNotBlank() }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ChoiceSheet(list: HqpChoice, onDismiss: () -> Unit, onSelect: (String) -> Unit) {
    var search by remember { mutableStateOf("") }
    val shown = remember(list, search) {
        val term = search.trim()
        list.choices.filter {
            term.isEmpty() || it.contains(term, ignoreCase = true) || hqpChoiceLabel(list.setting, it).contains(term, ignoreCase = true)
        }
    }
    val spanned = LocalHinge.current != null
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        modifier = detailOverlay(),
        sheetMaxWidth = if (spanned) androidx.compose.ui.unit.Dp.Unspecified else BottomSheetDefaults.SheetMaxWidth,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = spanned),
    ) {
        Column(Modifier.padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(list.title, style = MaterialTheme.typography.titleMedium)
            if (list.choices.size > 6) {
                OutlinedTextField(
                    value = search,
                    onValueChange = { search = it },
                    label = { Text(if (list.setting == null) "Find a profile" else "Find a setting") },
                    leadingIcon = { Icon(Icons.Filled.Search, null) },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            if (shown.isEmpty()) Hint("Nothing matches “${search.trim()}”.")
        }
        LazyColumn(Modifier.fillMaxWidth().padding(bottom = 16.dp)) {
            items(shown) { value ->
                val selected = value == list.current
                Row(
                    Modifier.fillMaxWidth().heightIn(min = touch)
                        .selectable(selected, role = if (list.setting == null) Role.Button else Role.RadioButton) {
                            if (selected) onDismiss() else onSelect(value)
                        }
                        .padding(horizontal = 16.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(hqpChoiceLabel(list.setting, value), style = MaterialTheme.typography.bodyLarge, modifier = Modifier.weight(1f))
                    if (selected) Icon(Icons.Filled.Check, null, tint = MaterialTheme.colorScheme.primary)
                }
            }
        }
    }
}

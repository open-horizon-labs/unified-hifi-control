package com.openhorizonlabs.hiphi.dj

import android.content.Intent
import androidx.compose.foundation.focusGroup
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material.icons.filled.VisibilityOff
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import org.json.JSONObject

private data class AmplifierConfirmation(
    val edit: LanAmplifierEdit,
    val deviceName: String,
    val roomName: String,
    val epoch: Long,
)

/** Presentation state for the Local network form. All engine work goes through [DJSession]. */
private class LanForm(private val dj: DJSession) {
    var base: LanDraft by mutableStateOf(LanSettings.draft(dj.config))
    var draft: LanDraft by mutableStateOf(base)
    var secrets by mutableStateOf(LanSecrets())
    private var chosenServer by mutableStateOf<JSONObject?>(null)
    var choices by mutableStateOf<List<JSONObject>>(emptyList())
        private set
    var findingServer by mutableStateOf(false)
        private set
    var attempted by mutableStateOf(false)
        private set
    var failure by mutableStateOf("")
        private set
    var result by mutableStateOf("")
        private set
    var confirmingDisconnect by mutableStateOf(false)
    var pendingAmplifier by mutableStateOf<AmplifierConfirmation?>(null)
    private var amplifierInventory by mutableStateOf<JSONObject?>(null)
    private var inventoryEpoch = -1L
    var loadingInventory by mutableStateOf(false)
        private set
    var inventoryFailure by mutableStateOf(false)
        private set
    var inventoryRevision by mutableStateOf(0)
        private set

    var pending by mutableStateOf(false)
        private set
    var retry by mutableStateOf(false)
        private set
    var confirmingRemoval by mutableStateOf(false)
        private set
    private var disposed = false

    val dirty: Boolean get() = draft != base || !secrets.empty
    val issues: Map<String, String> get() = LanSettings.issues(draft, secrets, dj.config)
    val inventory: JSONObject? get() = amplifierInventory.takeIf { inventoryEpoch == dj.epoch }

    fun close(leaving: Boolean) {
        // Back can remove the editor before Compose delivers its focus change.
        if (leaving && pending && issues.isEmpty()) submit()
        disposed = true
        secrets = LanSecrets()
    }

    private fun changed() {
        clearMessages()
        retry = false
        pending = dirty
    }

    private fun clearMessages() {
        failure = ""
        result = ""
    }

    // The session already presents command errors in the dismissible status bar.
    private fun failed(fallback: String) {
        if (!disposed && dj.notice.isBlank()) failure = fallback
    }

    fun edit(change: (LanDraft) -> LanDraft) {
        val before = draft
        val next = LanSettings.editedIdentity(before, change(before))
        secrets = LanSettings.secretsAfterEdit(before, next, secrets)
        draft = next
        if (!next.roon || next.manual != before.manual) {
            choices = emptyList()
            chosenServer = null
        }
        changed()
    }

    fun setManual(manual: Boolean) = edit {
        // Never carry an address or identity across the two ways of finding Roon.
        it.copy(
            manual = manual,
            roonHost = if (manual && base.manual) base.roonHost else "",
            roonPort = if (manual && base.manual) base.roonPort else "9330",
            roonServerID = if (manual) "" else base.roonServerID,
            roonCoreID = if (manual && base.manual) base.roonCoreID else "",
            roonBrokerID = if (manual == base.manual) base.roonBrokerID else "",
        )
    }

    fun editSecrets(change: (LanSecrets) -> LanSecrets) {
        secrets = change(secrets)
        changed()
    }

    fun serverName(id: String): String =
        chosenServer?.takeIf { LanSettings.serverId(it) == id }?.str("name").orEmpty()

    fun choose(server: JSONObject) {
        if (dj.busy || choices.none { it === server }) return
        selectServer(server)
    }

    private fun selectServer(server: JSONObject) {
        val id = LanSettings.serverId(server)
        edit { it.copy(roonServerID = id, roonBrokerID = if (id == it.roonServerID) it.roonBrokerID else LanSettings.brokerFor(id, base)) }
        chosenServer = server
        choices = emptyList()
        submit()
    }

    fun discover() {
        if (dj.busy || findingServer || !draft.roon || draft.manual) return
        choices = emptyList()
        clearMessages()
        findingServer = true
        pending = false
        dj.discover completed@{ succeeded ->
            if (disposed) return@completed
            findingServer = false
            if (!draft.roon || draft.manual) return@completed
            if (!succeeded) {
                failed("Couldn't look for Roon Server. Try again or enter its IP address.")
                return@completed
            }
            when (val pick = LanSettings.pick(dj.servers, draft.roonServerID)) {
                LanChoice.None -> {
                    failure = "No Roon Server found. Check your network, or enter the server's IP address."
                }
                is LanChoice.Auto -> selectServer(pick.server)
                is LanChoice.Choose -> choices = pick.servers
            }
        }
    }

    fun submit(removeCredentials: Boolean = false) {
        if (disposed || dj.busy || confirmingDisconnect || findingServer || choices.isNotEmpty()) return
        val retrying = retry
        pending = false
        retry = false
        confirmingRemoval = false
        if (!dirty && !retrying) return
        val settings = LanSettings.wire(draft, secrets, dj.config)
        if (settings == null) {
            when {
                draft.roon && !draft.manual && draft.roonServerID.isBlank() -> discover()
                "providers" in issues && dj.config.length() > 0 -> confirmingDisconnect = true
                else -> attempted = true
            }
            return
        }
        if (!retrying && dj.running && sameJson(settings, dj.config)) {
            resetDraft()
            return
        }
        if (!removeCredentials && LanSettings.dropsCredential(dj.config, settings)) {
            confirmingRemoval = true
            return
        }
        clearMessages()
        dj.connect(settings, server = chosenServer) { succeeded ->
            if (disposed) return@connect
            if (succeeded) resetDraft() else {
                retry = true
                failed("Couldn't apply the player settings.")
            }
        }
    }

    fun reconnect() {
        if (dj.busy) return
        clearMessages()
        dj.refresh { succeeded ->
            if (!succeeded) failed("Couldn't refresh the connection. Try again.")
        }
    }

    fun retryApproval() {
        if (dj.busy) return
        clearMessages()
        dj.retryApproval { succeeded ->
            if (!succeeded) failed("Check the current Roon connection before requesting approval again.")
        }
    }

    fun disconnect() {
        confirmingDisconnect = false
        if (dj.busy) return
        clearMessages()
        dj.disconnect completed@{ succeeded ->
            if (disposed) return@completed
            if (succeeded) {
                revert()
                pendingAmplifier = null
                if (dj.notice.isEmpty()) result = "Local player settings forgotten."
            } else {
                failed("Couldn't disconnect the local players.")
            }
        }
    }

    private fun resetDraft() {
        base = LanSettings.draft(dj.config)
        draft = base
        secrets = LanSecrets()
        attempted = false
        choices = emptyList()
        pending = false
        retry = false
        confirmingRemoval = false
        confirmingDisconnect = false
    }

    fun revert() {
        resetDraft()
        chosenServer = null
        clearMessages()
    }

    /** Follow a restored configuration unless the user is editing. */
    fun syncSaved() {
        val applied = LanSettings.draft(dj.config)
        if (applied == base) return
        val clean = !dirty
        base = applied
        if (clean) draft = applied
    }

    // ---- amplifiers ------------------------------------------------------

    fun refreshAmplifiers() {
        loadingInventory = true
        inventoryRevision++
    }

    suspend fun loadAmplifiers() {
        val epoch = dj.epoch
        val revision = inventoryRevision
        loadingInventory = true
        inventoryFailure = false
        try {
            val data = dj.call("devices") as? JSONObject
            if (dj.epoch == epoch && inventoryRevision == revision) {
                if (data == null) inventoryFailure = true else {
                    inventoryEpoch = epoch
                    amplifierInventory = data
                }
            }
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            if (dj.epoch == epoch && inventoryRevision == revision) inventoryFailure = true
        } finally {
            if (inventoryRevision == revision) loadingInventory = false
        }
    }

    fun confirmLink(device: LanAmplifier, roomId: String, roomName: String, linked: String, epoch: Long) {
        if (dj.busy || dj.epoch != epoch || dj.roomId != roomId) return
        pendingAmplifier = AmplifierConfirmation(LanAmplifierEdit(roomId, linked, device.id), device.name, roomName, epoch)
    }

    fun link(edit: LanAmplifierEdit, epoch: Long) {
        pendingAmplifier = null
        if (dj.busy) return
        clearMessages()
        if (dj.epoch != epoch || edit.roomId != dj.roomId || loadingInventory || inventoryFailure) {
            failure = "The room or its amplifier link changed. Refresh and try again."
            return
        }
        dj.command {
            // Read again before writing; a link may have changed while confirmation was open.
            val before = dj.call("devices") as? JSONObject
            val fields = LanAmplifiers.linkFields(edit, dj.roomId, before)
            if (dj.epoch != epoch || fields == null) {
                if (dj.epoch == epoch) {
                    inventoryEpoch = epoch
                    amplifierInventory = before
                    inventoryFailure = before == null
                }
                failure = "The room or its amplifier link changed. Refresh and try again."
            } else {
                dj.call("link", *fields.toTypedArray())
                val after = dj.call("devices") as? JSONObject
                if (dj.epoch == epoch && dj.roomId == edit.roomId) {
                    inventoryEpoch = epoch
                    amplifierInventory = after
                    inventoryFailure = after == null
                    if (after != null && LanAmplifiers.linked(after, edit.roomId) == edit.deviceId.orEmpty()) {
                        result = if (edit.deviceId == null) "Amplifier unlinked." else "Amplifier linked."
                    } else {
                        failure = "Couldn't confirm the amplifier link. Refresh and check it before trying again."
                    }
                }
            }
        }
    }

    // ---- HQPlayer --------------------------------------------------------

    fun pair(shown: LanHqp, shownRoom: String, epoch: Long) {
        if (dj.busy) return
        clearMessages()
        dj.command {
            val fields = LanHqpPairing.fields(shown, shownRoom, LanHqpPairing.state(dj.room, dj.rooms), dj.roomId)
            if (dj.epoch != epoch || fields == null) {
                failure = "The room changed. Check its HQPlayer pairing and try again."
            } else {
                dj.call("hqpLink", *fields.toTypedArray())
                if (dj.epoch == epoch && dj.roomId == shownRoom) {
                    result = if (shown is LanHqp.Paired) "HQPlayer unpaired." else "HQPlayer paired."
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun Players(dj: DJSession) {
    val form = remember(dj) { LanForm(dj) }
    val saved = dj.config
    val local = saved.length() > 0
    val running = dj.running
    val busy = dj.busy
    val on = !busy && !form.findingServer && !form.confirmingDisconnect && !form.confirmingRemoval
    val d = form.draft
    val issues = form.issues
    val connection = dj.connection
    val extension = LanSettings.extensionName(connection)
    val applied = remember(saved) { LanSettings.draft(saved) }
    val scroll = rememberScrollState()

    val view = LocalView.current
    val focus = LocalFocusManager.current
    var editing by remember { mutableStateOf(false) }
    val keyboard = WindowInsets.isImeVisible
    var hadKeyboard by remember { mutableStateOf(false) }
    DisposableEffect(form) { onDispose { form.close(leaving = view.hasWindowFocus()) } }
    LaunchedEffect(saved) { form.syncSaved() }
    LaunchedEffect(keyboard) {
        if (hadKeyboard && !keyboard && editing) focus.clearFocus()
        hadKeyboard = keyboard
    }
    // A group focus change is delivered after the handoff between two text fields.
    // Never send a partially typed host, port or credential on a timer.
    LaunchedEffect(form.pending, editing, on) {
        if (form.pending && !editing && on) form.submit()
    }
    val approval = local && running && applied.roon && connection.str("state") == "authorizing"
    LaunchedEffect(approval, form.failure, form.result) {
        if (approval || form.failure.isNotEmpty() || form.result.isNotEmpty()) scroll.scrollTo(0)
    }
    val amplifiers = local && running && applied.devices
    LaunchedEffect(amplifiers, dj.epoch, form.inventoryRevision) {
        if (amplifiers) form.loadAmplifiers()
    }

    Box(Modifier.fillMaxSize().verticalScroll(scroll).imePadding(), contentAlignment = Alignment.TopCenter) {
        Column(
            Modifier.widthIn(max = 640.dp).fillMaxWidth().padding(16.dp)
                .onFocusChanged { editing = it.hasFocus }.focusGroup(),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (form.failure.isNotEmpty()) LanMessage(form.failure, error = true)
            if (form.result.isNotEmpty()) LanMessage(form.result, error = false)
            if (form.retry) OutlinedButton(onClick = { form.submit() }, enabled = on) { Text("Try again") }

            // ---- connection -------------------------------------------------
            Section("Connection")
            if (!local) {
                Hint("Connect the players on your network. Your phone and players must be on the same Wi-Fi network.")
            } else {
                val names = LanSettings.providers(saved).joinToString(", ")
                Text("Configured: $names", style = MaterialTheme.typography.bodyMedium)
                if (!running) {
                    Hint("Local players are not connected.")
                    Button(onClick = form::reconnect, enabled = on) { Text("Reconnect") }
                } else if (!applied.roon) {
                    OutlinedButton(onClick = form::reconnect, enabled = on) { Text("Refresh rooms") }
                }
            }
            if (local && running && applied.roon) {
                LanRoonStatus(dj, form, connection, extension, on)
            }

            val setup = remember(view) {
                val context = view.context
                Intent().setClassName(context, "com.openhorizonlabs.hiphi.dj.BridgeSetupActivity")
                    .takeIf { context.packageManager.resolveActivity(it, 0) != null }
            }
            if (setup != null) {
                HorizontalDivider()
                Section("Play on this device")
                Hint("Make this device a Roon zone, even when HiPhi DJ is closed.")
                OutlinedButton(onClick = { view.context.startActivity(setup) }) { Text("HiPhi Endpoint") }
            }

            // ---- HQPlayer pairing ------------------------------------------
            if (local && running && applied.hqplayer) {
                HorizontalDivider()
                LanHqpSection(dj, form, saved.str("hqpHost"), on)
            }

            // ---- amplifiers --------------------------------------------------
            if (amplifiers) {
                HorizontalDivider()
                LanAmplifierSection(dj, form, on)
            }

            // ---- settings ---------------------------------------------------
            HorizontalDivider()
            Section("Local network")
            val connectedServer = connection.str("server").takeIf {
                running && applied.roon && !applied.manual && applied.roonServerID == d.roonServerID
            }.orEmpty()
            LanRoonSection(form, d, issues, connectedServer, on)
            HorizontalDivider()
            LanLyrionSection(form, d, issues, saved, on)
            HorizontalDivider()
            LanAssistantSection(form, d, issues, saved, on)
            HorizontalDivider()
            Section("Network discovery")
            LanSwitch("OpenHome", d.openhome, on) { v -> form.edit { it.copy(openhome = v) } }
            LanSwitch("UPnP", d.upnp, on) { v -> form.edit { it.copy(upnp = v) } }
            LanSwitch("Amplifiers", d.devices, on) { v -> form.edit { it.copy(devices = v) } }
            HorizontalDivider()
            LanHqpSettings(form, d, issues, saved, on)

            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (form.dirty) OutlinedButton(onClick = form::revert, enabled = busy.not()) { Text("Revert edits") }
                if (local) {
                    OutlinedButton(
                        onClick = { form.confirmingDisconnect = true },
                        enabled = on,
                        colors = ButtonDefaults.outlinedButtonColors(contentColor = MaterialTheme.colorScheme.error),
                    ) { Text("Disconnect local players") }
                }
            }
        }
    }

    if (form.confirmingRemoval) {
        PaneAlert(
            onDismissRequest = form::revert,
            title = { Text("Remove saved login?") },
            text = { Text("This change removes a saved password or token. You’ll need to enter it again to reconnect.") },
            confirmButton = { TextButton(onClick = { form.submit(removeCredentials = true) }) { Text("Remove") } },
            dismissButton = { TextButton(onClick = form::revert) { Text("Cancel") } },
        )
    }
    if (form.confirmingDisconnect) {
        fun cancelDisconnect() {
            if ("providers" in form.issues) form.revert() else form.confirmingDisconnect = false
        }
        PaneAlert(
            onDismissRequest = ::cancelDisconnect,
            title = { Text("Disconnect all local players?") },
            text = {
                Text(
                    "HiPhi DJ will forget these player settings and saved passwords or tokens." +
                        if (applied.roon) " To remove the app's approval in Roon, disable $extension in Roon Settings → Extensions." else "",
                )
            },
            confirmButton = { TextButton(onClick = form::disconnect) { Text("Disconnect") } },
            dismissButton = { TextButton(onClick = ::cancelDisconnect) { Text("Cancel") } },
        )
    }
    form.pendingAmplifier?.takeIf { it.epoch == dj.epoch && it.edit.roomId == dj.roomId }?.let { choice ->
        PaneAlert(
            onDismissRequest = { form.pendingAmplifier = null },
            title = { Text("Control amplifier volume from this room?") },
            text = { Text("Volume for ${choice.roomName} will use ${choice.deviceName}. The input won't change.") },
            confirmButton = { TextButton(onClick = { form.link(choice.edit, choice.epoch) }, enabled = on) { Text("Link ${choice.deviceName}") } },
            dismissButton = { TextButton(onClick = { form.pendingAmplifier = null }) { Text("Cancel") } },
        )
    }
}

// ---- sections ---------------------------------------------------------------

/** A room may be absent while the pin is being replaced. */
private fun JSONObject?.lanStr(key: String, fallback: String = ""): String =
    if (this == null) fallback else str(key, fallback)

@Composable
internal fun DirectRoonButton(dj: DJSession, connection: JSONObject, on: Boolean) {
    val direct = connection.directRoon() ?: return
    val directID = connection.str("directID")
    if (direct == DirectRoon.Unavailable) Hint("DJ will try again automatically.")
    key(directID, direct.optedIn) {
        OutlinedButton(onClick = { dj.useDirectRoon(directID, !direct.optedIn) }, enabled = on) {
            Text(if (direct.optedIn) "Stop direct connection" else "Use direct while waiting for approval")
        }
    }
}

@Composable
private fun LanRoonStatus(dj: DJSession, form: LanForm, connection: JSONObject, extension: String, on: Boolean) {
    val state = connection.str("state")
    val direct = connection.directRoon()
    val connected = state == "connected" || direct == DirectRoon.Ready
    val headline = LanSettings.roonHeadline(connection, extension)
    Text(headline, style = MaterialTheme.typography.bodyMedium, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
    if (state == "authorizing") {
        if (direct == null) {
            Hint("Keep HiPhi DJ open until your rooms appear. You can approve it from another device.")
        } else {
            Hint("We recommend enabling $extension in Roon → Settings → Extensions. DJ will use the direct connection only for features the extension doesn’t support.")
            DirectRoonButton(dj, connection, on)
        }
        if (direct?.optedIn != true) {
            OutlinedButton(onClick = form::retryApproval, enabled = on) { Text("Request approval again") }
        }
    }
    if (connected && dj.rooms.none { it.str("id").startsWith("roon:") }) {
        Hint("No Roon rooms yet. Check Settings → Audio in Roon.")
    }
    val library = dj.libraryStatus
    if (dj.config.str("roonCoreID").isNotBlank() && !(state == "authorizing" && library == "pairing")) {
        LanSettings.libraryText(library, extension).takeIf { it.isNotEmpty() }?.let { Hint(it) }
    }
    OutlinedButton(onClick = form::reconnect, enabled = on) {
        Text(if (connected) "Refresh rooms" else "Refresh connection")
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun LanHqpSection(dj: DJSession, form: LanForm, host: String, on: Boolean) {
    val state = LanHqpPairing.state(dj.room, dj.rooms)
    val roomId = dj.roomId
    val epoch = dj.epoch
    val room = dj.room.lanStr("name", "this room")
    Section("HQPlayer DSP")
    Text(
        when (state) {
            LanHqp.NoRoom -> "Choose a source room or HQPlayer from the room picker."
            LanHqp.Direct -> "This room controls HQPlayer directly."
            is LanHqp.Paired -> "HQPlayer is paired with $room. Unpairing removes its DSP controls without changing playback or routing."
            is LanHqp.Available -> "Pair $room with HQPlayer to expose its DSP controls. Pairing doesn't change playback or routing."
            LanHqp.Waiting -> "Waiting for HQPlayer at $host. Check the server and control port below."
        },
        style = MaterialTheme.typography.bodyMedium,
    )
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        when (state) {
            is LanHqp.Available -> Button(onClick = { form.pair(state, roomId, epoch) }, enabled = on) { Text("Pair HQPlayer") }
            is LanHqp.Paired -> {
                OutlinedButton(onClick = { dj.open(Page.HQPlayer) }) { Text("Open HQPlayer") }
                OutlinedButton(
                    onClick = { form.pair(state, roomId, epoch) },
                    enabled = on,
                    colors = ButtonDefaults.outlinedButtonColors(contentColor = MaterialTheme.colorScheme.error),
                ) { Text("Unpair HQPlayer") }
            }
            LanHqp.Direct -> OutlinedButton(onClick = { dj.open(Page.HQPlayer) }) { Text("Open HQPlayer") }
            else -> Unit
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun LanAmplifierSection(dj: DJSession, form: LanForm, on: Boolean) {
    val roomId = dj.roomId
    val room = dj.room.lanStr("name", "this room")
    val epoch = dj.epoch
    val inventory = form.inventory
    val devices = LanAmplifiers.devices(inventory)
    val linked = LanAmplifiers.linked(inventory, roomId)
    Section("Amplifier")
    if (roomId.isEmpty()) {
        Text("Choose a room to link an amplifier.", style = MaterialTheme.typography.bodyMedium)
    } else {
        Hint("Link an amplifier to control its volume from $room when available. The input won't change. Amplifier support is experimental.")
        when {
            form.loadingInventory -> Hint("Reading amplifiers…")
            form.inventoryFailure -> LanMessage("Couldn't read amplifiers. Refresh to try again.", error = true)
            inventory != null && devices.isEmpty() -> Hint("No amplifiers found. Check that they are on and on this network, then refresh.")
        }
        for (device in devices) {
            val here = device.id == linked
            val elsewhere = LanAmplifiers.elsewhere(inventory, device.id, roomId, dj.rooms)
            val detail = listOfNotNull(
                device.model.takeIf { it.isNotBlank() },
                if (here) "Linked to this room" else elsewhere.takeIf { it.isNotEmpty() }?.let { "Linked to ${it.joinToString(", ")}" },
            ).joinToString(" · ")
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Column(Modifier.weight(1f)) {
                    Text(device.name, style = MaterialTheme.typography.bodyLarge)
                    if (detail.isNotEmpty()) Text(detail, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                OutlinedButton(
                    onClick = { form.confirmLink(device, roomId, room, linked, epoch) },
                    enabled = on && !here && !form.loadingInventory && !form.inventoryFailure,
                    modifier = Modifier.semantics {
                        contentDescription = if (here) "${device.name} is linked to this room" else "Link ${device.name}"
                    },
                ) { Text(if (here) "Linked" else "Link") }
            }
        }
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedButton(onClick = form::refreshAmplifiers, enabled = on && !form.loadingInventory) { Text("Refresh amplifiers") }
            if (linked.isNotEmpty()) {
                OutlinedButton(
                    onClick = { form.link(LanAmplifierEdit(roomId, linked, null), epoch) },
                    enabled = on && !form.loadingInventory && !form.inventoryFailure,
                    colors = ButtonDefaults.outlinedButtonColors(contentColor = MaterialTheme.colorScheme.error),
                ) { Text("Unlink amplifier") }
            }
        }
    }
}

@Composable
private fun LanRoonSection(form: LanForm, d: LanDraft, issues: Map<String, String>, connected: String, on: Boolean) {
    val show = form.attempted
    LanSwitch("Roon", d.roon, on) { v -> form.edit { it.copy(roon = v) } }
    if (!d.roon) return
    Column(Modifier.padding(start = 12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        LanSwitch("Enter address manually", d.manual, on) { form.setManual(it) }
        if (!d.manual) {
            if (d.roonServerID.isNotEmpty()) {
                val name = form.serverName(d.roonServerID).ifEmpty { connected }.ifEmpty { "Saved Roon Server" }
                Text("Roon Server: $name", style = MaterialTheme.typography.bodyMedium)
            }
            OutlinedButton(onClick = { form.discover() }, enabled = on) {
                Text(if (form.findingServer) "Finding Roon Server…" else "Find Roon Server")
            }
            if (form.choices.isNotEmpty()) {
                Text("Choose a Roon Server", style = MaterialTheme.typography.titleSmall, modifier = Modifier.semantics { heading() })
                for (server in form.choices) {
                    val chosen = LanSettings.serverId(server) == d.roonServerID
                    val label = LanSettings.serverLabel(server)
                    if (chosen) Button(onClick = { form.choose(server) }, enabled = on, modifier = Modifier.fillMaxWidth()) { Text(label) }
                    else OutlinedButton(onClick = { form.choose(server) }, enabled = on, modifier = Modifier.fillMaxWidth()) { Text(label) }
                }
            }
            if (show && d.roonServerID.isNotBlank()) issues["roonServer"]?.let { LanMessage(it, error = true) }
        } else {
            LanAddress(
                host = d.roonHost, port = d.roonPort, hostLabel = "Roon Server IP address", hostHint = "192.168.1.20",
                hostError = if (show || d.roonHost.isNotEmpty()) issues["roonHost"].orEmpty() else "",
                portError = if (show || d.roonPort != "9330") issues["roonPort"].orEmpty() else "",
                enabled = on, onHost = { v -> form.edit { it.copy(roonHost = v) } }, onPort = { v -> form.edit { it.copy(roonPort = v) } },
                hostKeyboard = KeyboardType.Uri,
            )
        }
        LanSwitch("Roon library", d.roonLibrary, on) { v -> form.edit { it.copy(roonLibrary = v) } }
        if (d.roonLibrary) {
            if (d.manual) {
                LanField("Paired Core ID", d.roonCoreID, on, error = if (show) issues["roonCoreID"].orEmpty() else "") { v ->
                    form.edit { it.copy(roonCoreID = v) }
                }
            }
            val identity = if (d.manual) d.roonCoreID.trim() else d.roonServerID.trim()
            if (identity.isNotEmpty() && !LanSettings.validCore(identity)) {
                LanField("Broker ID", d.roonBrokerID, on, error = if (show) issues["roonBrokerID"].orEmpty() else "") { v ->
                    form.edit { it.copy(roonBrokerID = v) }
                }
            }
        }
        Hint("Turn on Roon library for track details, lyrics, Favorites and Listen Later. Playback works without it.")
    }
}

@Composable
private fun LanLyrionSection(form: LanForm, d: LanDraft, issues: Map<String, String>, saved: JSONObject, on: Boolean) {
    val show = form.attempted
    LanSwitch("Lyrion Music Server (LMS)", d.lms, on) { v -> form.edit { it.copy(lms = v) } }
    if (!d.lms) return
    Column(Modifier.padding(start = 12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        LanAddress(
            host = d.lmsHost, port = d.lmsPort, hostLabel = "Server", hostHint = "Host or IP address",
            hostError = if (show || d.lmsHost.isNotEmpty()) issues["lmsHost"].orEmpty() else "",
            portError = if (show || d.lmsPort != "9000") issues["lmsPort"].orEmpty() else "",
            enabled = on, onHost = { v -> form.edit { it.copy(lmsHost = v) } }, onPort = { v -> form.edit { it.copy(lmsPort = v) } },
        )
        LanField("Username", d.lmsUser, on, error = issues["lmsUser"].orEmpty()) { v -> form.edit { it.copy(lmsUser = v) } }
        val keeps = LanSettings.lmsKeeps(d, form.secrets, saved)
        LanField(
            "Password", form.secrets.lmsPassword, on && !form.secrets.clearLmsPassword, secret = true,
            hint = when {
                !LanSettings.lmsSaved(saved) -> ""
                keeps -> "A password is saved. Leave blank to keep it."
                form.secrets.clearLmsPassword -> "The saved password will be removed."
                else -> "Enter the password again. Saved passwords stay with the server and user they were saved for."
            },
        ) { v -> form.editSecrets { it.copy(lmsPassword = v) } }
        if (LanSettings.lmsSaved(saved) && (keeps || form.secrets.clearLmsPassword)) {
            LanSwitch("Remove saved password", form.secrets.clearLmsPassword, on) { v ->
                form.editSecrets { it.copy(clearLmsPassword = v, lmsPassword = if (v) "" else it.lmsPassword) }
            }
        }
        Hint("Enter a username and password only if your server requires them. Lyrion sends credentials over HTTP, so use a trusted network.")
    }
}

@Composable
private fun LanAssistantSection(form: LanForm, d: LanDraft, issues: Map<String, String>, saved: JSONObject, on: Boolean) {
    val show = form.attempted
    LanSwitch("Music Assistant", d.musicAssistant, on) { v -> form.edit { it.copy(musicAssistant = v) } }
    if (!d.musicAssistant) return
    Column(Modifier.padding(start = 12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        LanAddress(
            host = d.maHost, port = d.maPort, hostLabel = "Server", hostHint = "Host or IP address",
            hostError = if (show || d.maHost.isNotEmpty()) issues["maHost"].orEmpty() else "",
            portError = if (show || d.maPort != "8095") issues["maPort"].orEmpty() else "",
            enabled = on, onHost = { v -> form.edit { it.copy(maHost = v) } }, onPort = { v -> form.edit { it.copy(maPort = v) } },
        )
        LanSwitch("Use TLS", d.maTLS, on) { v -> form.edit { it.copy(maTLS = v) } }
        val keeps = LanSettings.maKeeps(d, form.secrets, saved)
        LanField(
            "Access token", form.secrets.maToken, on && !form.secrets.clearMaToken, secret = true,
            hint = when {
                !LanSettings.maSaved(saved) -> "Paste the token from Music Assistant."
                keeps -> "A token is saved. Leave blank to keep it."
                form.secrets.clearMaToken -> "The saved token will be removed."
                else -> "Enter the token again. Saved tokens stay with the server they were saved for."
            },
        ) { v -> form.editSecrets { it.copy(maToken = v) } }
        if (LanSettings.maSaved(saved) && (keeps || form.secrets.clearMaToken)) {
            LanSwitch("Remove saved token", form.secrets.clearMaToken, on) { v ->
                form.editSecrets { it.copy(clearMaToken = v, maToken = if (v) "" else it.maToken) }
            }
        }
        if (!d.maTLS) {
            LanMessage("With TLS off, anyone who can read your network traffic can see the token. Use a trusted network.", error = true)
        }
    }
}

@Composable
private fun LanHqpSettings(form: LanForm, d: LanDraft, issues: Map<String, String>, saved: JSONObject, on: Boolean) {
    val show = form.attempted
    LanSwitch("HQPlayer", d.hqplayer, on) { v -> form.edit { it.copy(hqplayer = v) } }
    if (!d.hqplayer) return
    Column(Modifier.padding(start = 12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        LanAddress(
            host = d.hqpHost, port = d.hqpPort, hostLabel = "Server", hostHint = "Host or IP address", portLabel = "Control port",
            hostError = if (show || d.hqpHost.isNotEmpty()) issues["hqpHost"].orEmpty() else "",
            portError = if (show || d.hqpPort != "4321") issues["hqpPort"].orEmpty() else "",
            enabled = on, onHost = { v -> form.edit { it.copy(hqpHost = v) } }, onPort = { v -> form.edit { it.copy(hqpPort = v) } },
        )
        Hint("Optional HQPlayer Embedded web login for saved profiles. Use it on a trusted network. Changing the server or either port asks for the password again.")
        LanField("Web port", d.hqpWebPort, on, keyboard = KeyboardType.Number, error = issues["hqpWebPort"].orEmpty()) { v ->
            form.edit { it.copy(hqpWebPort = v) }
        }
        LanField("Web username", d.hqpUsername, on) { v -> form.edit { it.copy(hqpUsername = v) } }
        val keeps = LanSettings.hqpKeeps(d, form.secrets, saved)
        LanField(
            "Web password", form.secrets.hqpPassword, on, secret = true,
            error = if (show) issues["hqpPassword"].orEmpty() else "",
            hint = if (keeps) "A password is saved. Leave blank to keep it." else "",
        ) { v -> form.editSecrets { it.copy(hqpPassword = v) } }
        if (LanSettings.hqpSaved(saved) && d.hqpUsername.isNotBlank()) {
            TextButton(onClick = { form.edit { it.copy(hqpUsername = "") } }, enabled = on) { Text("Remove saved login") }
        }
        Hint("Pin a room and choose Pair HQPlayer above. Pairing doesn't change the audio route.")
    }
}

// ---- controls -----------------------------------------------------------------

@Composable
private fun LanMessage(text: String, error: Boolean) {
    Text(
        text,
        style = MaterialTheme.typography.bodyMedium,
        color = if (error) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurface,
        modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
    )
}

@Composable
private fun LanSwitch(label: String, checked: Boolean, enabled: Boolean, onChange: (Boolean) -> Unit) {
    val focus = LocalFocusManager.current
    Row(
        Modifier.fillMaxWidth().toggleable(value = checked, enabled = enabled, role = Role.Switch) {
            focus.clearFocus()
            onChange(it)
        }
            .padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text(label, Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge)
        Switch(checked = checked, onCheckedChange = null, enabled = enabled)
    }
}

@Composable
private fun LanField(
    label: String,
    value: String,
    enabled: Boolean,
    modifier: Modifier = Modifier,
    keyboard: KeyboardType = KeyboardType.Text,
    secret: Boolean = false,
    error: String = "",
    hint: String = "",
    onChange: (String) -> Unit,
) {
    var visible by remember { mutableStateOf(false) }
    val focus = LocalFocusManager.current
    val note = error.ifEmpty { hint }
    OutlinedTextField(
        value = value,
        onValueChange = onChange,
        modifier = modifier.fillMaxWidth(),
        enabled = enabled,
        singleLine = true,
        label = { Text(label) },
        isError = error.isNotEmpty(),
        supportingText = if (note.isEmpty()) null else ({ Text(note) }),
        keyboardOptions = KeyboardOptions(
            capitalization = androidx.compose.ui.text.input.KeyboardCapitalization.None,
            autoCorrectEnabled = false,
            imeAction = ImeAction.Done,
            keyboardType = if (secret) KeyboardType.Password else keyboard,
        ),
        keyboardActions = KeyboardActions(onDone = { focus.clearFocus() }),
        visualTransformation = if (secret && !visible) PasswordVisualTransformation() else VisualTransformation.None,
        trailingIcon = if (!secret) null else ({
            IconButton(onClick = { visible = !visible }) {
                Icon(
                    if (visible) Icons.Filled.VisibilityOff else Icons.Filled.Visibility,
                    contentDescription = if (visible) "Hide $label" else "Show $label",
                )
            }
        }),
    )
}

@Composable
private fun LanAddress(
    host: String,
    port: String,
    hostLabel: String,
    hostHint: String,
    hostError: String,
    portError: String,
    enabled: Boolean,
    onHost: (String) -> Unit,
    onPort: (String) -> Unit,
    portLabel: String = "Port",
    hostKeyboard: KeyboardType = KeyboardType.Uri,
) {
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.Top) {
        LanField(hostLabel, host, enabled, Modifier.weight(1f), hostKeyboard, error = hostError, hint = if (host.isEmpty()) hostHint else "", onChange = onHost)
        LanField(portLabel, port, enabled, Modifier.width(112.dp), KeyboardType.Number, error = portError, onChange = onPort)
    }
}

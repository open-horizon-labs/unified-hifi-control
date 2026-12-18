package com.openhorizonlabs.hiphi.dj

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp

/** Choose and prepare the model that answers music requests and track questions. */
@Composable
fun ModelSettings(dj: DJSession) {
    val models = dj.models
    LaunchedEffect(models) { models.refresh() }
    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Current(models)
        if (models.problem.isNotEmpty()) {
            Text(
                models.problem,
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.bodyMedium,
                modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
            )
        }
        Section("On this phone")
        Column(Modifier.selectableGroup()) {
            Option(models, ModelChoice.Nano, "Built into Android. Requests stay on this phone.") { NanoDetails(models) }
            Option(models, ModelChoice.Gemma, "Google’s open model, a ${gigabytes(GemmaAsset.SIZE)} download. Requests stay on this phone.") {
                GemmaDetails(models)
            }
        }
        // A paused or running Gemma download stays reachable while another model is chosen.
        if (models.choice != ModelChoice.Gemma && models.gemmaState !is GemmaState.Missing && models.gemmaState != GemmaState.Installed) {
            Indented { GemmaDetails(models) }
        }
        Section("Remote models")
        val host = Endpoint.host(models.endpoint)
        Column(Modifier.selectableGroup()) {
            Option(models, ModelChoice.Luna, "Quick picks and answers from $host.") { RemoteDetails(models, ModelChoice.Luna) }
            Option(models, ModelChoice.Sol, "Deeper, slower picks from $host.") { RemoteDetails(models, ModelChoice.Sol) }
        }
        Spacer(Modifier.size(4.dp))
        Hint("Search, browsing and playback controls work without a model. The model suggests music; HiPhi finds it in your library and plays only what you asked for.")
    }
}

@Composable
private fun Current(models: Models) {
    val ready = models.available
    Row(
        Modifier
            .fillMaxWidth()
            .padding(vertical = 4.dp)
            .semantics(mergeDescendants = true) {},
        verticalAlignment = Alignment.Top,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Icon(
            if (ready) Icons.Outlined.CheckCircle else Icons.Outlined.Info,
            contentDescription = null,
            tint = if (ready) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(models.label, style = MaterialTheme.typography.titleMedium)
            Text(models.status, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
    HorizontalDivider()
}

@Composable
private fun Option(models: Models, option: ModelChoice, detail: String, content: @Composable () -> Unit) {
    val selected = models.choice == option
    Row(
        Modifier
            .fillMaxWidth()
            .selectable(selected = selected, enabled = !models.savingSettings, role = Role.RadioButton, onClick = { models.select(option) })
            .padding(vertical = 8.dp),
        verticalAlignment = Alignment.Top,
    ) {
        RadioButton(selected = selected, onClick = null, enabled = !models.savingSettings)
        Spacer(Modifier.width(12.dp))
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(option.label, style = MaterialTheme.typography.bodyLarge)
            Text(detail, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
    if (selected) Indented(content)
}

@Composable
private fun Indented(content: @Composable () -> Unit) {
    Column(
        Modifier
            .fillMaxWidth()
            .padding(start = 36.dp, bottom = 8.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) { content() }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Actions(content: @Composable () -> Unit) {
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) { content() }
}

@Composable
private fun Progress(done: Long, total: Long, description: String) {
    val modifier = Modifier
        .fillMaxWidth()
        .semantics { stateDescription = description }
    if (total > 0) {
        LinearProgressIndicator(progress = { (done.toFloat() / total).coerceIn(0f, 1f) }, modifier = modifier)
    } else {
        LinearProgressIndicator(modifier = modifier)
    }
}

@Composable
private fun NanoDetails(models: Models) {
    when (val state = models.nanoState) {
        NanoState.Checking -> Progress(0, 0, "Checking")
        NanoState.Ready -> Hint("Answers come from Android’s on-device model. Nothing is sent to a server.")
        NanoState.Unsupported -> Hint("This phone doesn’t offer Gemini Nano. Gemma 4 runs here after a download.")
        NanoState.Downloadable -> {
            Hint("Android downloads Gemini Nano once and keeps it up to date. The size depends on the phone.")
            Actions { Button(onClick = models::downloadNano) { Text("Download Gemini Nano") } }
        }
        NanoState.AndroidDownloading -> {
            Progress(0, 0, "Android is downloading Gemini Nano")
            Hint("Android is already downloading Gemini Nano.")
            Actions { OutlinedButton(onClick = models::refresh) { Text("Check again") } }
        }
        is NanoState.Downloading -> {
            val text = if (state.total > 0) "${gigabytes(state.done)} of ${gigabytes(state.total)}" else "Android is downloading Gemini Nano."
            Progress(state.done, state.total, text)
            Hint("$text Android can finish this even if you leave HiPhi.")
        }
        is NanoState.Problem -> {
            Hint(state.text)
            Actions { OutlinedButton(onClick = models::refresh) { Text("Check again") } }
        }
    }
}

@Composable
private fun GemmaDetails(models: Models) {
    var confirming by rememberSaveable { mutableStateOf(false) }
    val total = gigabytes(GemmaAsset.SIZE)
    when (val state = models.gemmaState) {
        GemmaState.Missing -> {
            Hint("Downloads $total from Hugging Face. Use Wi-Fi if your data plan is limited. HiPhi checks the file before using it.")
            MemoryHint(models)
            Actions { Button(onClick = models::downloadGemma) { Text("Download Gemma 4") } }
        }
        is GemmaState.Downloading -> {
            val text = "${gigabytes(state.bytes)} of $total"
            Progress(state.bytes, GemmaAsset.SIZE, text)
            Hint("$text. Keep HiPhi open until the download finishes.")
            Actions { OutlinedButton(onClick = models::pauseGemma) { Text("Pause download") } }
        }
        GemmaState.Verifying -> {
            Progress(0, 0, "Checking the download")
            Hint("Checking the download…")
        }
        GemmaState.Removing -> {
            Progress(0, 0, "Removing Gemma 4")
            Hint("Removing Gemma 4…")
        }
        is GemmaState.Paused -> {
            Hint("Downloaded ${gigabytes(state.bytes)} of $total.")
            Actions {
                Button(onClick = models::downloadGemma) { Text("Continue download") }
                TextButton(onClick = { confirming = true }) { Text("Remove") }
            }
        }
        GemmaState.Installed -> {
            if (models.gemmaLoading) Progress(0, 0, "Loading Gemma 4")
            Hint("Uses $total of storage. The first request after opening HiPhi takes a moment while Gemma 4 loads.")
            MemoryHint(models)
            Actions { TextButton(onClick = { confirming = true }) { Text("Remove Gemma 4") } }
        }
        is GemmaState.Problem -> {
            Text(state.text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.error)
            Actions {
                Button(onClick = models::downloadGemma) { Text(if (state.bytes > 0) "Continue download" else "Try again") }
                if (state.bytes > 0) TextButton(onClick = { confirming = true }) { Text("Remove") }
            }
        }
    }
    if (confirming) {
        AlertDialog(
            onDismissRequest = { confirming = false },
            title = { Text("Remove Gemma 4?") },
            text = { Text("This frees storage on this phone. Using Gemma 4 again means downloading $total.") },
            confirmButton = {
                TextButton(onClick = {
                    confirming = false
                    models.removeGemma()
                }) { Text("Remove") }
            },
            dismissButton = { TextButton(onClick = { confirming = false }) { Text("Keep") } },
        )
    }
}

@Composable
private fun MemoryHint(models: Models) {
    if (models.memory in 1 until 6_000_000_000L) {
        Hint("This phone has ${gigabytes(models.memory)} of memory. Gemma 4 may not load; close other apps first.")
    }
}

@Composable
private fun RemoteDetails(models: Models, option: ModelChoice) {
    val address = models.endpoint
    val host = Endpoint.host(address)
    EndpointField(models)
    KeyField(models, address)
    val allowed = models.consented(option)
    Row(
        Modifier
            .fillMaxWidth()
            .toggleable(value = allowed, enabled = !models.savingSettings, role = Role.Switch,
                onValueChange = { models.consent(option, address, it) })
            .padding(vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text("Send requests to $host", style = MaterialTheme.typography.bodyLarge)
            Text(
                "Music requests, track questions and HQPlayer questions may send your words, listening profile, likes, " +
                    "recent plays, track details or HQPlayer settings and profile names to $host for ${option.label}. " +
                    "That service’s terms and charges apply. A request that was already sent may still be processed after you stop it.",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        Spacer(Modifier.width(12.dp))
        Switch(checked = allowed, onCheckedChange = null, enabled = !models.savingSettings)
    }
}

@Composable
private fun KeyField(models: Models, address: String) {
    val host = Endpoint.host(address)
    if (models.hasKey) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("API key saved", Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge)
            TextButton(onClick = { models.removeKey(address) }, enabled = !models.savingSettings) { Text("Remove key") }
        }
        Hint("Stored encrypted on this phone and sent only to this service address.")
        return
    }
    // Never place a credential in Android's saved instance state or retain it after switching addresses.
    var draft by remember(address) { mutableStateOf("") }
    val save = { models.saveKey(address, draft) }
    OutlinedTextField(
        value = draft,
        onValueChange = { draft = it },
        enabled = !models.savingSettings,
        label = { Text("API key for $host") },
        singleLine = true,
        visualTransformation = PasswordVisualTransformation(),
        keyboardOptions = KeyboardOptions(
            capitalization = KeyboardCapitalization.None,
            autoCorrectEnabled = false,
            keyboardType = KeyboardType.Password,
            imeAction = ImeAction.Done,
        ),
        keyboardActions = KeyboardActions(onDone = { save() }),
        modifier = Modifier.fillMaxWidth(),
    )
    Hint("Use a key from this service. HiPhi stores it encrypted on this phone and never reuses it at another address.")
    Actions { Button(onClick = save, enabled = draft.isNotBlank() && !models.savingSettings) { Text("Save key") } }
}

@Composable
private fun EndpointField(models: Models) {
    var editing by rememberSaveable { mutableStateOf(false) }
    val custom = models.endpoint != Endpoint.OPENAI
    if (!editing) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text("Service", style = MaterialTheme.typography.bodyLarge)
                Text(
                    models.endpoint,
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.semantics { contentDescription = "Service address ${models.endpoint}" },
                )
            }
            TextButton(onClick = { editing = true }, enabled = !models.savingSettings) { Text("Change") }
        }
        if (custom) {
            Actions { TextButton(onClick = { models.useEndpoint(Endpoint.OPENAI) }, enabled = !models.savingSettings) { Text("Use OpenAI") } }
        }
        return
    }
    // An unvalidated pasted URL may contain a secret.
    var draft by remember { mutableStateOf(models.endpoint) }
    val save = { models.useEndpoint(draft) { editing = false } }
    OutlinedTextField(
        value = draft,
        onValueChange = { draft = it },
        label = { Text("Service address") },
        enabled = !models.savingSettings,
        singleLine = true,
        keyboardOptions = KeyboardOptions(
            capitalization = KeyboardCapitalization.None,
            autoCorrectEnabled = false,
            keyboardType = KeyboardType.Uri,
            imeAction = ImeAction.Done,
        ),
        keyboardActions = KeyboardActions(onDone = { save() }),
        modifier = Modifier.fillMaxWidth(),
    )
    Hint("Choose only a service you trust that offers the OpenAI Responses API over https://. Keys and permission are saved separately for each address.")
    Actions {
        Button(onClick = save, enabled = draft.isNotBlank() && !models.savingSettings) { Text("Use this service") }
        TextButton(onClick = { editing = false }, enabled = !models.savingSettings) { Text("Cancel") }
    }
}

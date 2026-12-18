package com.openhorizonlabs.hiphi.dj

import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.AbsoluteAlignment
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.compose.currentStateAsState
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.IOException

private const val GUIDANCE = "https://community.roonlabs.com/t/introducing-ropieee-a-roonbridge-to-go-image-for-the-raspberry-pi/24868/26"

class BridgeSetupActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setDJContent { Setup() }
    }

    @Composable
    internal fun Panels(primary: @Composable () -> Unit, detail: @Composable () -> Unit) {
        val hinge = LocalHinge.current
        @Composable fun panel(modifier: Modifier, first: Boolean, content: @Composable () -> Unit) {
            Box(modifier.safeDrawingPadding(), contentAlignment = Alignment.TopCenter) {
                Column(Modifier.widthIn(max = 580.dp).fillMaxWidth().padding(horizontal = 20.dp)) {
                    if (first) Row(verticalAlignment = Alignment.CenterVertically) {
                        IconButton(onClick = ::finish) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") }
                        Text("HiPhi Endpoint", style = MaterialTheme.typography.titleLarge)
                    }
                    Column(Modifier.verticalScroll(rememberScrollState()).padding(bottom = 24.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp)) { content() }
                }
            }
        }
        if (hinge == null) {
            panel(Modifier.fillMaxSize(), true) {
                primary()
                HorizontalDivider()
                detail()
            }
        } else {
            val start = with(LocalDensity.current) { hinge.start.toDp() }
            Box(Modifier.fillMaxSize(), contentAlignment = AbsoluteAlignment.TopLeft) {
                val first = if (hinge.vertical) Modifier.width(start).fillMaxHeight() else Modifier.height(start).fillMaxWidth()
                panel(first, true, primary)
                panel(detailOverlay().fillMaxSize(), false, detail)
            }
        }
    }

    @Composable
    private fun Setup() {
        val job by packState.collectAsStateWithLifecycle()
        val lifecycleState by lifecycle.currentStateAsState()
        val visible = lifecycleState == Lifecycle.State.RESUMED
        val active = job is PackState.Working
        var files by remember { mutableStateOf<BridgeFiles?>(null) }
        var version by remember { mutableStateOf<String?>(null) }
        var prepared by remember { mutableStateOf(false) }
        var issue by remember { mutableStateOf("") }
        var retry by remember { mutableIntStateOf(0) }

        fun begin(install: Boolean) {
            packState.value = PackState.Working(if (install) "Sending HiPhi Endpoint to Android" else "Preparing HiPhi Endpoint")
            try {
                val request = Intent(this, BridgePackService::class.java)
                if (install) request.action = INSTALL_PREPARED
                startForegroundService(request)
            } catch (_: IllegalStateException) {
                packState.value = PackState.Failed("Android couldn’t start setup. Reopen DJ and try again.")
            }
        }

        fun open(intent: Intent) {
            try {
                startActivity(intent)
            } catch (_: ActivityNotFoundException) {
                issue = "Android couldn’t open that screen. Check your installed apps."
            } catch (_: SecurityException) {
                issue = "Android blocked this action. Check your device settings."
            }
        }
        LaunchedEffect(visible, job, retry) {
            if (!visible || active) return@LaunchedEffect
            val confirmation = job as? PackState.Confirm
            if (confirmation != null) {
                // A receiver cannot bring an installer to the foreground while the listener is away.
                packState.value = PackState.Idle
                open(confirmation.intent)
                return@LaunchedEffect
            }
            issue = ""
            try {
                val (source, installed, ready) = withContext(Dispatchers.IO) {
                    val source = BridgeFiles(applicationContext)
                    val installed = source.installed()
                    if (installed != null && installed.lastUpdateTime >= source.staged.lastModified()) source.staged.delete()
                    Triple(source, installed?.versionName, source.staged.isFile)
                }
                version = installed
                prepared = ready
                files = source
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                files = null
                issue = packError(e)
            }
        }
        val source = files
        val installed = version
        val update: @Composable () -> Unit = {
            if (issue.isNotEmpty()) {
                Problem(issue)
                OutlinedButton(onClick = { retry++ }) { Text("Check again") }
            } else if (source == null && !active) {
                LinearProgressIndicator(Modifier.fillMaxWidth())
            } else {
                Install(job, source, installed, prepared, ::open, ::begin)
            }
        }
        if (installed == null || source == null || issue.isNotEmpty()) {
            Panels(primary = {
                Text("Play on ${Build.MODEL}", style = MaterialTheme.typography.headlineSmall)
                Text("HiPhi Endpoint makes this device a zone in Roon. You can close HiPhi DJ while listening.")
            }, detail = update)
        } else {
            Playback(visible && !active, source, update) {
                val intent = packageManager.getLaunchIntentForPackage(BRIDGE_PACKAGE)
                if (intent == null) issue = "Couldn’t open HiPhi Endpoint. Check that it’s enabled in Android settings."
                else open(intent)
            }
        }
    }

    @Composable
    private fun Install(state: PackState, source: BridgeFiles?, installed: String?, prepared: Boolean,
                        open: (Intent) -> Unit, begin: (Boolean) -> Unit) {
        if (installed != null) Section("HiPhi Endpoint $installed")
        when (state) {
            is PackState.Working -> {
                Section(state.step)
                val percent = state.percent
                if (percent == null) LinearProgressIndicator(Modifier.fillMaxWidth()) else {
                    LinearProgressIndicator(progress = { percent / 100f }, modifier = Modifier.fillMaxWidth())
                    Hint("$percent%")
                }
                Hint("You can leave this screen. Return here to finish installing.")
                return
            }
            is PackState.Failed -> Problem(state.reason)
            else -> Unit
        }
        if (source == null) return
        val endpoint = source.endpoint
        if (prepared) {
            Text("Verified and signed on this device. Android will ask you to confirm the installation.")
            val allowed = packageManager.canRequestPackageInstalls()
            if (!allowed) Hint("Allow HiPhi DJ to install apps from this source, then come back here.")
            Button(onClick = {
                if (!packageManager.canRequestPackageInstalls()) {
                    open(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:$packageName")))
                } else {
                    begin(true)
                }
            }) { Text(if (!allowed) "Open install settings" else if (installed == null) "Install HiPhi Endpoint" else "Install update") }
        } else if (installed == null || installed != endpoint.shell.versionName) {
            if (installed == null) Section("Before you install") else Text("Available: ${endpoint.shell.versionName}. Updating stops playback.")
            Text("This device downloads Roon Bridge directly from Roon Labs. DJ checks the files and signs HiPhi Endpoint on this device. Don’t share the app.")
            Hint("Roon recommends downloading Bridge at install time instead of distributing a copy. Its guidance covers Linux installers, not this unofficial Android package.")
            TextButton(onClick = { open(Intent(Intent.ACTION_VIEW, Uri.parse(GUIDANCE))) }) { Text("Read Roon’s installer guidance") }
            TextButton(onClick = { open(Intent(Intent.ACTION_VIEW, Uri.parse(endpoint.licence.vendorUrl))) }) { Text("Roon’s terms and conditions") }
            Hint("Continue only if you have the right to use Roon this way. Keep DJ’s app data for updates. It holds your signing key.")
            Button(onClick = { begin(false) }) { Text("Download and prepare") }
        } else Hint("Keep HiPhi DJ installed. Its signing key lets you update HiPhi Endpoint without losing settings.")
    }
}

@Composable
private fun Problem(message: String) {
    Text(message, Modifier.semantics { liveRegion = LiveRegionMode.Polite }, color = MaterialTheme.colorScheme.error)
}

@Composable
private fun BridgeSetupActivity.Playback(visible: Boolean, source: BridgeFiles, update: @Composable () -> Unit, open: () -> Unit) {
    var status by remember { mutableStateOf<EndpointReading?>(null) }
    var failure by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var refresh by remember { mutableIntStateOf(0) }
    val scope = rememberCoroutineScope()
    LaunchedEffect(visible, source, busy, refresh) {
        if (!visible || busy) return@LaunchedEffect
        while (true) {
            try {
                status = withContext(Dispatchers.IO) { LocalEndpoint.read() }
            } catch (e: IOException) {
                status = null
                failure = e.message.orEmpty()
                break
            }
            delay(3000)
        }
    }
    fun change(command: () -> EndpointReading) {
        if (busy) return
        busy = true
        failure = ""
        scope.launch {
            try {
                status = withContext(Dispatchers.IO) {
                    if (source.installed() == null) throw IOException("HiPhi Endpoint is no longer installed.")
                    command()
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                failure = packError(e)
            } finally {
                busy = false
            }
        }
    }
    val current = status
    val enabled = visible && !busy
    Panels(primary = {
        if (current == null) {
            Section("Set up playback")
            Text("Open HiPhi Endpoint to choose a DAC. For speakers or Bluetooth, return here and choose Android audio.")
            Button(onClick = open, enabled = enabled) { Text("Open HiPhi Endpoint") }
            OutlinedButton(onClick = { failure = ""; refresh++ }, enabled = enabled) { Text("Check again") }
        } else {
            Text(current.name, style = MaterialTheme.typography.headlineSmall)
            Text(if (current.running) current.stream.ifBlank { "Waiting for audio" } else "Playback stopped",
                style = MaterialTheme.typography.titleMedium)
            Hint(current.state)
            if (current.writable) {
                Button(onClick = { change { LocalEndpoint.setRunning(!current.running) } }, enabled = enabled) {
                    Text(if (current.running) "Stop player" else "Start player")
                }
            } else Hint("To change playback here, enable remote control in HiPhi Endpoint.")
            Hint("In Roon, enable this device under Settings → Audio. Closing DJ leaves HiPhi Endpoint running.")
        }
        if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
        if (failure.isNotBlank()) Problem(failure)
    }, detail = {
        if (current != null) {
            AudioOutput(current, enabled, open) { output -> change { LocalEndpoint.setOutput(output) } }
            HorizontalDivider()
        }
        update()
    })
}

@Composable
private fun AudioOutput(current: EndpointReading, enabled: Boolean, open: () -> Unit, select: (EndpointOutput) -> Unit) {
    Section("Audio output")
    Hint("Applies to the next stream. Direct routes refuse unsupported formats instead of using the mixer.")
    val supportsDirect = Build.VERSION.SDK_INT in 28..34
    Column(Modifier.selectableGroup()) {
        for (output in EndpointOutput.entries) {
            if (output == EndpointOutput.Direct && !supportsDirect && current.output != output) continue
            val label = when (output) {
                EndpointOutput.Auto -> "Automatic · direct only"
                EndpointOutput.Usb -> "USB DAC · direct"
                EndpointOutput.Direct -> if (supportsDirect) "Internal DAC · direct" else "Internal DAC · unsupported"
                EndpointOutput.Android -> "Android audio · system mixer"
            }
            val selected = output == current.output
            val available = enabled && current.writable && (output != EndpointOutput.Direct || supportsDirect)
            Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).selectable(selected, enabled = available,
                role = Role.RadioButton, onClick = { if (!selected) select(output) }),
                verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                RadioButton(selected, onClick = null, enabled = available)
                Text(label)
            }
        }
    }
    if (!supportsDirect) Hint("Internal direct audio isn’t supported on this Android version. Use a USB DAC for direct audio, or Android audio for speakers and Bluetooth.")
    OutlinedButton(onClick = open, enabled = enabled) { Text("Open HiPhi Endpoint") }
}

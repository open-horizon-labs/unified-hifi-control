package com.openhorizonlabs.hiphi.dj

import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.suspendCancellableCoroutine
import java.net.URI
import kotlin.coroutines.resume

// A discovery reply is an untrusted suggestion, not permission to open a URL.
internal fun bridgeAddress(text: String): String? {
    val raw = text.trim().let { if ("://" in it) it else "http://$it" }
    val uri = try { URI(raw) } catch (_: java.net.URISyntaxException) { return null }
    if (uri.scheme !in listOf("https", "http") || uri.host.isNullOrEmpty() || uri.userInfo != null ||
        uri.rawQuery != null || uri.rawFragment != null || uri.port == 0 || uri.port > 65535) return null
    return uri.toASCIIString()
}

private fun NsdManager.bridges() = callbackFlow<List<NsdServiceInfo>> {
    val known = mutableMapOf<String, NsdServiceInfo>()
    val listener = object : NsdManager.DiscoveryListener {
        override fun onDiscoveryStarted(type: String) = Unit
        override fun onDiscoveryStopped(type: String) { close() }
        override fun onStartDiscoveryFailed(type: String, code: Int) { close(IllegalStateException()) }
        override fun onStopDiscoveryFailed(type: String, code: Int) { close() }
        override fun onServiceFound(service: NsdServiceInfo) {
            known[service.serviceName] = service
            trySend(known.values.toList())
        }
        override fun onServiceLost(service: NsdServiceInfo) {
            known.remove(service.serviceName)
            trySend(known.values.toList())
        }
    }
    discoverServices("_uhc._tcp.", NsdManager.PROTOCOL_DNS_SD, listener)
    awaitClose {
        try { stopServiceDiscovery(listener) } catch (_: IllegalArgumentException) { /* registration failed */ }
    }
}

@Suppress("DEPRECATION") // One-shot resolution, also supported on the Duo.
private suspend fun NsdManager.address(service: NsdServiceInfo): String? = suspendCancellableCoroutine { pending ->
    resolveService(service, object : NsdManager.ResolveListener {
        override fun onResolveFailed(info: NsdServiceInfo, code: Int) { pending.resume(null) }
        override fun onServiceResolved(info: NsdServiceInfo) {
            val host = info.host?.hostAddress
            val address = info.attributes["base"]?.decodeToString()?.let(::bridgeAddress)
                ?: host?.let { bridgeAddress("http://${if (':' in it) "[$it]" else it}:${info.port}") }
            pending.resume(address)
        }
    })
}

@Composable
fun Bridge(dj: DJSession) {
    val context = LocalContext.current
    val manager = remember(context) { context.getSystemService(NsdManager::class.java) }
    var looking by remember { mutableStateOf(false) }
    var servers by remember { mutableStateOf(emptyList<NsdServiceInfo>()) }
    var raw by remember { mutableStateOf("") }
    var selected by remember { mutableStateOf<NsdServiceInfo?>(null) }
    LaunchedEffect(looking) {
        if (looking && manager != null) try {
            manager.bridges().collect { servers = it }
        } catch (cancelled: kotlinx.coroutines.CancellationException) {
            throw cancelled
        } catch (_: RuntimeException) {
            looking = false
            dj.tell("Couldn’t find servers. Enter the address instead.")
        }
    }
    LaunchedEffect(selected) {
        val info = selected ?: return@LaunchedEffect
        raw = try { manager?.address(info).orEmpty() } catch (_: SecurityException) { "" }
        if (raw.isEmpty()) dj.tell("Couldn’t read the server address. Enter it below.")
        selected = null
    }
    Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Hint("Open your server’s rooms and settings in the browser. The DJ connects to local players separately.")
        if (manager != null) TextButton({ looking = !looking; servers = emptyList() }) {
            Text(if (looking) "Stop looking" else "Find UHC")
        }
        if (looking && servers.isEmpty()) Hint("Looking for servers on this network…")
        for (server in servers) TextButton({ selected = server }, enabled = selected == null) { Text(server.serviceName) }
        OutlinedTextField(raw, { raw = it }, Modifier.fillMaxWidth(), singleLine = true,
            label = { Text("Server address") }, placeholder = { Text("http://server.local:8088") }, enabled = selected == null)
        val url = bridgeAddress(raw)
        Hint("Check the address. Only open a server you trust.")
        Button({
            if (url != null) try {
                context.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)).addCategory(Intent.CATEGORY_BROWSABLE))
            } catch (_: ActivityNotFoundException) {
                dj.tell("Install a browser to open the server.")
            }
        }, enabled = url != null && selected == null) { Text("Open in browser") }
    }
}

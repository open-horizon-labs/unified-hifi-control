package com.openhorizonlabs.hiphi.dj

import java.io.ByteArrayOutputStream
import java.io.IOException
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.Socket
import java.net.SocketTimeoutException
import java.nio.charset.CharacterCodingException

internal enum class EndpointOutput { Auto, Usb, Direct, Android }

internal data class EndpointReading(
    val running: Boolean,
    val state: String,
    val name: String,
    val output: EndpointOutput,
    val stream: String,
    val writable: Boolean,
)

/** Blocking. The selected output is a preference for the next stream, not a sink grant. */
internal object LocalEndpoint {
    private val bridge = EndpointProtocol(::exchange) { Thread.sleep(250) }

    fun read(): EndpointReading = bridge.read()
    fun setOutput(output: EndpointOutput): EndpointReading = bridge.setOutput(output)
    fun setRunning(run: Boolean): EndpointReading = bridge.setRunning(run)
}

internal class EndpointProtocol(
    private val request: (String, String?) -> String,
    private val pause: () -> Unit,
) {
    fun read(): EndpointReading = reading(status())

    fun setOutput(output: EndpointOutput): EndpointReading {
        val sink = when (output) {
            EndpointOutput.Auto -> "auto"
            EndpointOutput.Usb -> "usb"
            EndpointOutput.Direct -> "direct"
            EndpointOutput.Android -> "smoke"
        }
        // smoke pins the mixer by itself. test_mode instead enables a fallback in auto.
        val reply = request("/set", "sink=$sink&test_mode=off")
        if (!reply.startsWith("Changed:\n") && !reply.startsWith("Nothing changed;")) malformed()
        val settings = request("/settings", null)
        val confirmed = reading(status(), settings)
        if (settings.setting("test_mode") != "off" || confirmed.output != output) {
            throw IOException("HiPhi Endpoint didn’t confirm the output change.")
        }
        return confirmed
    }

    fun setRunning(run: Boolean): EndpointReading {
        if (run) output(request("/settings", null)) // Never start Auto with mixer fallback enabled.
        val reply = request("/action", if (run) "do=start" else "do=stop")
        val acknowledgement = if (run) "Start requested for client=" else "Stop requested for the running client."
        if (!reply.startsWith(acknowledgement)) malformed()
        // The action is queued. Stop leaves the service and diagnostics listener up.
        for (attempt in 0..12) {
            if (attempt > 0) pause()
            val current = status()
            val confirmed = if (run) current.running else current.stopped
            if (confirmed) return reading(current)
        }
        throw IOException(if (run) "HiPhi Endpoint didn’t confirm startup." else "HiPhi Endpoint didn’t confirm stopping.")
    }

    private class Status(val text: String, val running: Boolean, val stopped: Boolean)

    private fun status(): Status {
        val text = request("/status", null)
        val service = text.field("service: ")
        if (service != "running" && service != "stopped") malformed()
        val client = text.field("client-state: ")
        if (client != "running" && client != "stopped" && !exitState.matches(client)) malformed()
        return Status(text, service == "running" && client == "running", client == "stopped")
    }

    private fun reading(status: Status, settings: String = request("/settings", null)): EndpointReading {
        return EndpointReading(
            running = status.running,
            state = status.text.field("state: "),
            name = status.text.field("endpoint-name: "),
            output = output(settings),
            stream = status.text.field("stream: ").takeIf { status.running && it.startsWith("Streaming ") }.orEmpty(),
            writable = when (settings.setting("remote_writes")) {
                "enabled" -> true
                "disabled" -> false
                else -> malformed()
            },
        )
    }

    private fun output(settings: String): EndpointOutput {
        val test = settings.setting("test_mode")
        if (test != "on" && test != "off") malformed()
        return when (settings.setting("sink")) {
            "auto" -> {
                if (test == "on") throw IOException("Turn off the test sink in HiPhi Endpoint before using Auto.")
                EndpointOutput.Auto
            }
            "usb" -> EndpointOutput.Usb
            "direct", "internal" -> EndpointOutput.Direct
            "smoke" -> EndpointOutput.Android
            else -> malformed()
        }
    }

    private fun String.setting(key: String) = field("$key = ").substringBefore(' ')
}

private val exitState = Regex("""finished \(exit -?\d+\)|restarting \(exit -?\d+\) in \d+ s""")

private fun String.field(prefix: String): String = lineSequence().singleOrNull { it.startsWith(prefix) }
    ?.substring(prefix.length)?.trim()?.takeIf { it.isNotEmpty() } ?: malformed()

private fun malformed(): Nothing = throw IOException("Unexpected response from HiPhi Endpoint.")

private const val HOST = "127.0.0.1:48620"
private val address = InetSocketAddress(InetAddress.getByAddress(byteArrayOf(127, 0, 0, 1)), 48620)

// DiagnosticsServer sends one Content-Length response and closes. No proxy, DNS or redirects.
private fun exchange(path: String, form: String?): String {
    val request = buildString {
        append(if (form == null) "GET" else "POST")
        append(" $path HTTP/1.1\r\nHost: $HOST\r\nConnection: close\r\n")
        if (form != null) {
            append("Content-Type: application/x-www-form-urlencoded\r\nContent-Length: ${form.length}\r\n")
        }
        append("\r\n")
        if (form != null) append(form)
    }
    val bytes = try {
        Socket(Proxy.NO_PROXY).use { socket ->
            socket.connect(address, 750)
            socket.soTimeout = 1500
            socket.getOutputStream().write(request.toByteArray(Charsets.US_ASCII))
            val input = socket.getInputStream()
            val response = ByteArrayOutputStream()
            val buffer = ByteArray(4096)
            val start = System.nanoTime()
            while (true) {
                val count = input.read(buffer)
                if (count < 0) break
                if (System.nanoTime() - start > 2_000_000_000L) throw SocketTimeoutException()
                if (response.size() + count > 64 * 1024) throw IOException()
                response.write(buffer, 0, count)
            }
            response.toByteArray()
        }
    } catch (e: SecurityException) {
        throw IOException("Android blocked access to HiPhi Endpoint.", e)
    } catch (e: IOException) {
        throw IOException("Can’t reach HiPhi Endpoint. Open it and retry.", e)
    }
    return endpointBody(bytes)
}

internal fun endpointBody(bytes: ByteArray): String {
    val split = (0..bytes.size - 4).firstOrNull { i ->
        bytes[i] == 13.toByte() && bytes[i + 1] == 10.toByte() &&
            bytes[i + 2] == 13.toByte() && bytes[i + 3] == 10.toByte()
    } ?: malformed()
    val header = bytes.decodeToString(0, split)
    val status = header.substringBefore("\r\n")
    if (status.startsWith("HTTP/1.1 403 ")) throw IOException("HiPhi Endpoint refused access. Check its diagnostics settings.")
    if (!status.startsWith("HTTP/1.1 200 ")) malformed()
    if (header.field("Content-Length: ").toIntOrNull() != bytes.size - split - 4) malformed()
    return try {
        bytes.decodeToString(split + 4, throwOnInvalidSequence = true)
    } catch (_: CharacterCodingException) {
        malformed()
    }
}

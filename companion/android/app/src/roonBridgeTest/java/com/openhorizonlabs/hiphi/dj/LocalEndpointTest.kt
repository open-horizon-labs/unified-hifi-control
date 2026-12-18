package com.openhorizonlabs.hiphi.dj

import java.io.IOException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class LocalEndpointTest {
    private fun status(
        service: String = "running",
        client: String = "running",
        stream: String = "No stream",
    ) = """
        service: $service
        state: Ready (1.0)
        client-state: $client
        endpoint-name: Duo: café
        stream: $stream
        stream-header: none
        sink: USB DAC
    """.trimIndent()

    private fun settings(sink: String = "auto", test: String = "off", writes: String = "enabled") = """
        remote_writes = $writes (default enabled) [on-device only]
        test_mode = $test (default off) [immediate]
        sink = $sink (default auto) [immediate]
    """.trimIndent()

    private fun endpoint(status: String = status(), settings: String = settings()) =
        EndpointProtocol({ path, _ -> if (path == "/status") status else settings }, {})

    @Test fun reportsConfiguredOutputNotHardwareAndDoesNotInventPlayback() {
        val reading = endpoint(status(stream = "Waiting for audio -- idle"), settings("internal", writes = "disabled")).read()
        assertEquals(EndpointReading(true, "Ready (1.0)", "Duo: café", EndpointOutput.Direct, "", false), reading)
        val stream = "Streaming PCM 48000 Hz 2ch to Android mixer"
        assertEquals(stream, endpoint(status(stream = stream), settings("smoke")).read().stream)
        assertFalse(endpoint(status(service = "stopped")).read().running)
        assertFalse(endpoint(status(client = "restarting (exit 1) in 4 s")).read().running)
    }

    @Test fun malformedOrAmbiguousRepliesAreNotStoppedOrAuto() {
        for (reply in listOf("", status(client = "unknown"), status() + "\nservice: stopped")) {
            assertThrows(IOException::class.java) { endpoint(reply).read() }
        }
        for (reply in listOf(settings("unknown"), settings(test = "maybe"), settings(writes = "maybe"))) {
            assertThrows(IOException::class.java) { endpoint(settings = reply).read() }
        }
    }

    @Test fun outputRequiresReadbackAndAutoMustNeverPermitMixerFallback() {
        var current = settings("usb")
        val bridge = EndpointProtocol({ path, body ->
            when (path) {
                "/set" -> {
                    assertEquals("sink=auto&test_mode=off", body)
                    "Changed:\n  sink: usb -> auto\n"
                }
                "/settings" -> current
                else -> status()
            }
        }, {})
        assertThrows(IOException::class.java) { bridge.setOutput(EndpointOutput.Auto) }
        current = settings(test = "on")
        assertThrows(IOException::class.java) { bridge.setOutput(EndpointOutput.Auto) }
        current = settings()
        assertEquals(EndpointOutput.Auto, bridge.setOutput(EndpointOutput.Auto).output)
    }

    @Test fun onlyExplicitAndroidSelectionRequestsMixerPlayback() {
        var sink = "auto"
        val bridge = EndpointProtocol({ path, body ->
            when (path) {
                "/set" -> {
                    sink = body.orEmpty().substringAfter("sink=").substringBefore('&')
                    "Changed:\n  sink: auto -> $sink\n"
                }
                "/settings" -> settings(sink, if (sink == "auto") "on" else "off")
                "/status" -> status()
                else -> error("Must not start with implicit mixer fallback")
            }
        }, {})
        assertThrows(IOException::class.java) { bridge.setRunning(true) }
        for ((output, expected) in listOf(
            EndpointOutput.Android to "smoke",
            EndpointOutput.Usb to "usb",
            EndpointOutput.Direct to "direct",
        )) {
            assertEquals(output, bridge.setOutput(output).output)
            assertEquals(expected, sink)
        }
    }

    @Test fun startWaitsForTheClientAndStopDoesNotMistakeRestartingForStopped() {
        var action = ""
        var client = "stopped"
        val bridge = EndpointProtocol({ path, body ->
            when (path) {
                "/action" -> {
                    action = body.orEmpty()
                    if (action == "do=start") "Start requested for client=roon." else "Stop requested for the running client."
                }
                "/settings" -> settings()
                else -> status(client = client)
            }
        }, { client = if (action == "do=start") "running" else "restarting (exit 1) in 4 s" })
        assertTrue(bridge.setRunning(true).running)
        assertThrows(IOException::class.java) { bridge.setRunning(false) }
        client = "stopped"
        assertFalse(bridge.setRunning(false).running)
    }

    @Test fun refusesRedirectsDenialsAndTruncatedResponses() {
        val body = "café\n"
        fun reply(code: String, length: Int) =
            "HTTP/1.1 $code\r\nContent-Length: $length\r\nConnection: close\r\n\r\n$body".toByteArray()
        assertEquals(body, endpointBody(reply("200 OK", 6)))
        for (response in listOf(reply("302 Found", 6), reply("403 Forbidden", 6), reply("200 OK", 7))) {
            assertThrows(IOException::class.java) { endpointBody(response) }
        }
    }
}

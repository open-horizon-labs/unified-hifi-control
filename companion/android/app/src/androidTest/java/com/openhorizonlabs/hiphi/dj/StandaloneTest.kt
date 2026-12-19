package com.openhorizonlabs.hiphi.dj

import android.graphics.Bitmap
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.layout.positionOnScreen
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.ViewModelProvider
import androidx.test.platform.app.InstrumentationRegistry
import androidx.window.layout.FoldingFeature
import androidx.window.testing.layout.FoldingFeature as testHinge
import androidx.window.testing.layout.TestWindowLayoutInfo
import androidx.window.testing.layout.WindowLayoutInfoPublisherRule
import java.io.Closeable
import java.io.File
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.NetworkInterface
import java.net.SocketException
import java.util.Timer
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.concurrent.schedule
import kotlin.concurrent.thread
import kotlinx.coroutines.runBlocking
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okio.ByteString
import okio.ByteString.Companion.encodeUtf8
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.RuleChain
import org.junit.rules.TestRule

/** Run only on an isolated test network with a fresh installation, never on a listener's saved setup. */
class StandaloneTest {
    // Only override WindowInfoTracker on a simulated Duo. Hardware runs use the real posture.
    private val layouts = if (InstrumentationRegistry.getArguments().getString("simulateDuo") == "true")
        WindowLayoutInfoPublisherRule() else null
    private val ui = createAndroidComposeRule<MainActivity>()
    @get:Rule val rules: TestRule = layouts?.let { RuleChain.outerRule(it).around(ui) } ?: ui
    private val dj get() = ViewModelProvider(ui.activity)[DJSession::class.java]

    private fun await(predicate: (DJSession) -> Boolean) {
        ui.waitUntil(20_000) { ui.runOnUiThread { predicate(dj) } }
    }

    private fun capture(name: String) {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        if (InstrumentationRegistry.getArguments().getString("capture") != "true") return
        ui.waitForIdle()
        val shot = ui.onRoot().captureToImage().asAndroidBitmap()
        val output = requireNotNull(instrumentation.targetContext.getExternalFilesDir(null))
        File(output, "$name.png").outputStream().use {
            shot.compress(Bitmap.CompressFormat.PNG, 100, it)
        }
        shot.recycle()
    }

    @Test fun noticesDoNotMoveBottomNavigation() {
        val tab = ui.onNode(hasText("DJ") and isSelectable())
        val bottom = tab.assertIsDisplayed().fetchSemanticsNode().boundsInRoot.bottom
        for (message in listOf("Connected", "A long status message. ".repeat(60))) {
            ui.runOnIdle { dj.tell(message) }
            ui.onNodeWithText(message).assertIsDisplayed()
            assertEquals(bottom, tab.fetchSemanticsNode().boundsInRoot.bottom, 1f)
            ui.onNodeWithText("Connect local players").performScrollTo().assertIsDisplayed()
        }
        ui.runOnIdle { dj.tell("") }
        assertEquals(bottom, tab.fetchSemanticsNode().boundsInRoot.bottom, 1f)
    }

    @Test fun unsupportedNanoIsNotAChoice() {
        ui.runOnIdle { dj.open(Page.Models) }
        await { !it.models.savingSettings && it.models.nanoState != NanoState.Checking }
        assumeTrue(ui.runOnIdle { dj.models.nanoState == NanoState.Unsupported })
        ui.onNodeWithText("Gemini Nano").assertIsNotEnabled().assertIsNotSelected()
            .assert(hasText("Unavailable on this phone"))
        ui.onNode(hasText("Gemma 4") and isSelectable()).assertIsEnabled()
        capture("models")
    }

    @Test fun directNeedsATapAndFailureDoesNotPreventApproval() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("isolatedLan") == "true")
        ui.runOnIdle { check(!dj.running && dj.config.length() == 0) }
        // Only a loopback extension socket. No discovery, native listener or real Roon Server.
        Studio(music = false, loopback = true).use { studio ->
            try {
                ui.runOnIdle {
                    dj.connect(obj("roon" to true, "roonHost" to "127.0.0.1", "roonPort" to studio.port))
                }
                await { it.connection.str("direct") == "available" && !it.busy }
                val useDirect = "Use direct while waiting for approval"
                ui.onNodeWithText(useDirect).performScrollTo().performClick()
                await { it.connection.str("direct") == "unavailable" && !it.busy }
                ui.runOnIdle {
                    assertTrue(dj.rooms.isEmpty())
                    dj.open(Page.Players)
                }
                ui.onNodeWithText("Couldn’t connect directly to Studio Server.").assertExists()
                ui.onNodeWithText("We recommend enabling HiPhi DJ (Android)", substring = true).assertExists()
                ui.onNodeWithText("Request approval again").assertDoesNotExist()
                ui.onNodeWithText("Stop direct connection").performScrollTo().performClick()
                await { it.connection.str("direct") == "available" && !it.busy }
                ui.onNodeWithText(useDirect).performScrollTo().assertIsEnabled()
                ui.onNodeWithText("Request approval again").performScrollTo().performClick()
                await { it.connection.str("state") == "connected" && it.rooms.any { r -> r.str("id") == "roon:studio-1" } }
                ui.onNodeWithText(useDirect).assertDoesNotExist()
                ui.onNodeWithText("Request approval again").assertDoesNotExist()
                ui.onNodeWithText("Refresh rooms").assertExists()
            } finally {
                await { !it.busy }
                ui.runOnIdle { dj.disconnect() }
                await { !it.running && !it.busy && it.config.length() == 0 }
            }
        }
    }

    @Test fun discoveryApprovalPinAndPause() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("isolatedLan") == "true")
        ui.waitForIdle()
        ui.runOnIdle { check(!dj.running && dj.config.length() == 0) { "Requires a fresh DJ installation" } }
        val music = InstrumentationRegistry.getArguments().getString("musicModel") == "true"
        Studio(music).use { studio ->
            try {
                capture("start")
                ui.onNodeWithText("Connect local players").performScrollTo().performClick()
                ui.onNodeWithText("Roon").performScrollTo().performClick()
                ui.onNodeWithText("Enter address manually").assertIsOff()
                ui.onNodeWithText("Connect").assertDoesNotExist()
                await { it.connection.str("state") == "authorizing" && !it.busy }
                ui.runOnIdle { assertEquals(studio.id, dj.config.str("roonServerID")) }
                ui.onNodeWithText("Settings → Extensions", substring = true).assertIsDisplayed()
                capture("approval")
                ui.onNodeWithText("Request approval again").performScrollTo().performClick()
                await { it.rooms.any { row -> row.str("id") == "roon:studio-1" } && !it.busy }
                assertEquals("HiPhi DJ (Android)", studio.extension)
                // An incomplete edit must not replace a working connection.
                ui.onNodeWithText("Lyrion Music Server (LMS)").performScrollTo().performClick()
                ui.onNodeWithText("Server").performScrollTo().performTextInput("http://")
                ui.onNodeWithText(LanSettings.HOST).assertExists()
                ui.runOnIdle { assertFalse(dj.config.optBoolean("lms")); assertTrue(dj.running) }
                ui.onNodeWithText("Lyrion Music Server (LMS)").performScrollTo().performClick()
                ui.onNodeWithText("OpenHome").performScrollTo().performClick()
                await { it.config.optBoolean("openhome") && !it.busy }
                ui.onNodeWithText("OpenHome").performScrollTo().performClick()
                await { !it.config.optBoolean("openhome") && !it.busy && it.rooms.any { row -> row.str("id") == "roon:studio-1" } }
                ui.onNodeWithText("Apply").assertDoesNotExist()
                ui.onNodeWithText("Roon").performScrollTo().performClick()
                ui.onNodeWithText("Disconnect all local players?").assertIsDisplayed()
                ui.onNodeWithText("Cancel").performClick()
                ui.onNodeWithText("Roon").assertIsOn()
                ui.runOnIdle { assertTrue(dj.running); assertEquals(studio.id, dj.config.str("roonServerID")) }
                // A one-room household can already have a pin. Exercise the actual picker either way.
                ui.onNodeWithContentDescription("Pin room").performClick()
                ui.onNodeWithText("Study · ", substring = true).performClick()
                await { it.roomId == "roon:studio-1" }
                if (ui.runOnIdle { dj.page != Page.Deck }) ui.onNodeWithContentDescription("Back").performClick()
                ui.onAllNodesWithText(studio.opening.first).onFirst().assertExists()
                capture("listening")
                // This extension-only Core has no writable library. Never imply a Roon save.
                ui.onAllNodesWithContentDescription("DJ feedback").onFirst().performScrollTo().performClick()
                ui.onNodeWithText("Like in DJ").assertIsDisplayed()
                ui.onNodeWithText("Like in Roon").assertDoesNotExist()
                ui.onNodeWithText("Like in DJ").performClick()
                await { !it.busy && it.notice.contains("Liked") && it.notice.contains("DJ") }
                ui.runOnIdle { dj.open(Page.History) }
                ui.waitUntil(5_000) {
                    ui.onAllNodesWithText("Liked on this device.").fetchSemanticsNodes().isNotEmpty()
                }
                ui.onNodeWithText("Like in DJ").assertIsSelected()
                capture("private-feedback")
                ui.onNodeWithText("Clear DJ feedback").performScrollTo().performClick()
                await { !it.busy && it.notice.contains("Cleared") }
                ui.runOnIdle { dj.back() }
                ui.activityRule.scenario.recreate()
                await { !it.busy && it.roomId == "roon:studio-1" && it.room?.optBoolean("playing") == true }
                ui.onNodeWithContentDescription("Pause").performScrollTo().performClick()
                await { it.room?.str("state") == "paused" }
                assertEquals(listOf("studio-1:pause"), studio.controls.toList())
                ui.onNodeWithContentDescription("Play").assertExists()
                ui.runOnIdle { repeat(3) { dj.volume(1) } }
                await { it.pendingLevel == null && it.room?.num("volume") == 35.0 }
                assertEquals(listOf("a:35"), studio.levels.toList())
                ui.activityRule.scenario.moveToState(Lifecycle.State.CREATED)
                ui.activityRule.scenario.moveToState(Lifecycle.State.RESUMED)
                await { it.roomId == "roon:studio-1" && !it.busy && it.room?.str("state") == "paused" }
                assertEquals(listOf("studio-1:pause"), studio.controls.toList())
                if (music) steerWithGemma(studio)
            } finally {
                await { !it.busy }
                ui.runOnIdle { dj.disconnect() }
                await { !it.running && !it.busy && it.config.length() == 0 }
            }
        }
    }

    @Test fun hingedMenusAndConfirmationsStayOnTheirPanels() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("isolatedLan") == "true")
        val publisher = layouts ?: return assumeTrue(false)
        ui.runOnIdle { check(!dj.running && dj.config.length() == 0) }
        val window = ui.onRoot().fetchSemanticsNode().size
        val vertical = window.width > window.height
        val feature = testHinge(ui.activity, size = 66, state = FoldingFeature.State.FLAT,
            orientation = if (vertical) FoldingFeature.Orientation.VERTICAL else FoldingFeature.Orientation.HORIZONTAL)
        publisher.overrideWindowLayoutInfo(TestWindowLayoutInfo(listOf(feature)))
        ui.waitForIdle()
        fun checkPane(node: SemanticsNodeInteraction, primary: Boolean) {
            val coordinates = node.assertIsDisplayed().fetchSemanticsNode().layoutInfo.coordinates
            ui.runOnIdle {
                val point = coordinates.positionOnScreen()
                val start = if (vertical) point.x else point.y
                val end = start + if (vertical) coordinates.size.width else coordinates.size.height
                val gap = feature.bounds
                val inside = if (primary) end <= (if (vertical) gap.left else gap.top)
                    else start >= (if (vertical) gap.right else gap.bottom)
                assertTrue("Control $start..$end overlaps or crosses $gap", inside)
            }
        }
        ui.onNodeWithContentDescription("More options").performClick()
        checkPane(ui.onNodeWithText("Listening preferences"), true)
        checkPane(ui.onNodeWithText("Unified Hi-Fi Control"), true)
        ui.onNodeWithText("Models").performClick()
        checkPane(ui.onNodeWithContentDescription("Back"), false)
        ui.onNodeWithContentDescription("Back").performClick()
        try {
            ui.onNodeWithText("OpenHome").performScrollTo().performClick()
            await { it.running && !it.busy }
            ui.onNodeWithText("OpenHome").performScrollTo().performClick()
            checkPane(ui.onNodeWithText("Disconnect all local players?"), false)
            checkPane(ui.onNodeWithText("Cancel"), false)
            ui.onNodeWithText("Cancel").performClick()
            ui.onNodeWithText("OpenHome").assertIsOn()
        } finally {
            await { !it.busy }
            ui.runOnIdle { dj.disconnect() }
            await { !it.running && !it.busy && it.config.length() == 0 }
        }
    }

    @Test fun manualSettingsWaitForEditingToFinish() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("isolatedLan") == "true")
        ui.runOnIdle { check(!dj.running && dj.config.length() == 0) }
        try {
            ui.onNodeWithText("Connect local players").performScrollTo().performClick()
            ui.onNodeWithText("Lyrion Music Server (LMS)").performScrollTo().performClick()
            ui.onNodeWithText("Server").performScrollTo().performTextInput("127.0.0.1")
            ui.onNodeWithText("Username").performScrollTo().performTextInput("listener")
            ui.runOnIdle { assertFalse(dj.running); assertFalse(dj.busy) }
            ui.onNodeWithText("Username").performImeAction()
            await { it.running && !it.busy && it.config.str("lmsUser") == "listener" }
            ui.onNodeWithText("Server").performScrollTo().performTextReplacement("http://")
            ui.onNodeWithText("Server").performImeAction()
            ui.onNodeWithText(LanSettings.HOST).assertExists()
            ui.runOnIdle { assertEquals("127.0.0.1", dj.config.str("lmsHost")); assertTrue(dj.running) }
        } finally {
            await { !it.busy }
            ui.runOnIdle { dj.disconnect() }
            await { !it.running && !it.busy && it.config.length() == 0 }
        }
    }

    /** Opt-in, isolated device with verified weights. A plausible JSON plan alone isn't a pass. */
    private fun steerWithGemma(studio: Studio) {
        val prior = ui.runOnIdle { dj.models.choice }
        try {
            ui.runOnIdle { dj.models.select(ModelChoice.Gemma) }
            await { it.models.choice == ModelChoice.Gemma && it.models.available }
            ui.onNodeWithContentDescription("Play").performScrollTo().performClick()
            await { it.room?.optBoolean("playing") == true && !it.busy }
            val hinge = layouts?.let { publisher ->
                val window = ui.onRoot().fetchSemanticsNode().size
                val orientation = if (window.width > window.height) FoldingFeature.Orientation.VERTICAL
                    else FoldingFeature.Orientation.HORIZONTAL
                val feature = testHinge(ui.activity, size = 84, state = FoldingFeature.State.FLAT, orientation = orientation)
                publisher.overrideWindowLayoutInfo(TestWindowLayoutInfo(listOf(feature)))
                ui.waitForIdle()
                feature
            }
            val controls = ui.onNode(hasText("Controls") and isSelectable())
            val bottom = controls.assertIsDisplayed().fetchSemanticsNode().boundsInRoot.bottom
            fun checkPlayerRestored() {
                ui.onNode(hasSetTextAction()).assertIsNotFocused()
                ui.onNodeWithContentDescription("Pause").assertIsDisplayed()
                // The deck is the playback confirmation. A sent track isn't a draft to review.
                ui.onNodeWithContentDescription("Dismiss message").assertDoesNotExist()
                ui.onNodeWithText("Review ", substring = true).assertDoesNotExist()
                assertEquals(bottom, controls.assertIsDisplayed().fetchSemanticsNode().boundsInRoot.bottom, 1f)
                if (hinge != null) {
                    val deck = ui.onNodeWithContentDescription("More options").assertIsDisplayed().fetchSemanticsNode().boundsInRoot
                    val panel = ui.onNode(hasText("Controls") and !isSelectable()).assertIsDisplayed().fetchSemanticsNode().boundsInRoot
                    val search = ui.onNode(hasText("Search") and isSelectable()).assertIsDisplayed().fetchSemanticsNode().boundsInRoot
                    val gap = hinge.bounds
                    if (hinge.orientation == FoldingFeature.Orientation.VERTICAL) {
                        assertTrue(deck.right <= gap.left && panel.left >= gap.right && search.left >= gap.right)
                    } else {
                        assertTrue(deck.bottom <= gap.top && panel.top >= gap.bottom && search.top >= gap.bottom)
                    }
                }
            }
            ui.onNode(hasSetTextAction()).performScrollTo()
                .performTextInput("Something more lively than this EDM stuff. Rock maybe")
            ui.onNodeWithContentDescription("Play request").performScrollTo().performClick()
            ui.waitUntil(180_000) {
                ui.runOnUiThread { dj.director.draft.isEmpty() && !dj.director.working && !dj.busy }
            }
            val played = studio.selected.toList()
            val outcome = ui.runOnIdle {
                "${dj.page}, ${dj.notice}, ${dj.preview.size} in preview, ${studio.searches} searches; ${dj.logs.joinToString()}"
            }
            assertEquals(outcome, listOf("play", "queue"), played.map { it.first })
            assertTrue(played.all { it.second in studio.rock })
            assertNotEquals(played.first().second, played.last().second)
            await { it.room?.optJSONObject("current")?.str("title") == played.first().second.first && it.active }
            checkPlayerRestored()
            // The second pane also shows the title in the room list. Check the deck's title and credit.
            val (title, artist) = played.first().second
            ui.onNode(hasText(title) and hasText(artist)).assertIsDisplayed()
            capture("rock")

            // Redirect an active set. The Core publishes the change but returns
            // another menu: neither guessing from the reply nor resending is safe.
            studio.menuAfterWrite = true
            ui.onNode(hasSetTextAction()).performScrollTo().performTextInput("Sting with an xmas vibe")
            ui.onNodeWithContentDescription("Play request").performScrollTo().performClick()
            ui.waitUntil(180_000) {
                ui.runOnUiThread { dj.director.draft.isEmpty() && !dj.director.working && !dj.busy }
            }
            val seasonal = studio.selected.toList().drop(played.size)
            assertEquals(ui.runOnIdle { dj.notice }, listOf("play", "queue"), seasonal.map { it.first })
            assertEquals(studio.seasonal.toSet(), seasonal.map { it.second }.toSet())
            await { it.room?.optJSONObject("current")?.str("title") == seasonal.first().second.first && it.active }
            checkPlayerRestored()
            capture("seasonal")
        } finally {
            ui.runOnIdle { dj.models.select(prior) }
            await { it.models.choice == prior && !it.models.savingSettings }
        }
    }
}

/** An actual SOOD reply and WebSocket exchange. No substitute implementation of the player or JNI. */
private class Studio(music: Boolean, loopback: Boolean = false) : Closeable {
    val opening = if (music) "One More Time" to "Daft Punk" else "Spring" to "The Studio Trio"
    val rock = listOf(
        "Everlong" to "Foo Fighters", "The Pretender" to "Foo Fighters",
        "Black Dog" to "Led Zeppelin", "Immigrant Song" to "Led Zeppelin",
        "Thunderstruck" to "AC/DC", "Back in Black" to "AC/DC",
        "Don't Stop Me Now" to "Queen", "We Will Rock You" to "Queen",
        "Paint It Black" to "The Rolling Stones", "Start Me Up" to "The Rolling Stones",
        "Seven Nation Army" to "The White Stripes", "Fell in Love with a Girl" to "The White Stripes",
        "Smells Like Teen Spirit" to "Nirvana", "Lithium" to "Nirvana",
        "Sweet Child O' Mine" to "Guns N' Roses", "Paradise City" to "Guns N' Roses",
        "Are You Gonna Be My Girl" to "Jet", "Last Nite" to "The Strokes",
        "Mr. Brightside" to "The Killers", "Somebody Told Me" to "The Killers",
        "Basket Case" to "Green Day", "American Idiot" to "Green Day",
    )
    val seasonal = listOf(
        "Christmas at Sea" to "Sting, Mary Macmaster",
        "Silent Night (Christmas Is Coming)" to "Sting, Shaggy",
    )
    private val catalog = rock + listOf("Fields of Gold" to "Sting", "Christmas" to "Another singer") + seasonal
    @Volatile var menuAfterWrite = false
    val selected = LinkedBlockingQueue<Pair<String, Pair<String, String>>>()
    val searches = AtomicInteger()
    val id = "c15245cb-7696-49de-be0a-af0a8f6c4f98"
    val controls = LinkedBlockingQueue<String>()
    val levels = LinkedBlockingQueue<String>()
    @Volatile var extension = ""
    private val registration = AtomicBoolean()
    private val address = if (loopback) java.net.InetAddress.getByName("127.0.0.1")
        else NetworkInterface.getNetworkInterfaces().toList().flatMap { it.inetAddresses.toList() }
            .first { it is Inet4Address && it.isSiteLocalAddress }
    private val socket = if (loopback) null else DatagramSocket(9003, address)
    private val server = MockWebServer()
    val port get() = server.port
    private val heartbeat = Timer("Studio ping", true)
    private val responder: Thread?

    init {
        // Registration, approval, then two automatic provider changes.
        repeat(4) { server.enqueue(MockResponse().withWebSocketUpgrade(Core())) }
        server.start(address, 0)
        responder = if (socket == null) null else thread(isDaemon = true) {
            while (!socket.isClosed) {
                val input = DatagramPacket(ByteArray(2048), 2048)
                try { socket.receive(input) } catch (closed: SocketException) {
                    if (socket.isClosed) break else throw closed
                }
                if (input.address != address) continue
                val query = input.data.decodeToString(0, input.length)
                if (!query.startsWith("SOOD\u0002Q\u0004_tid\u0000$")) continue
                val tid = query.substring(13, 49)
                fun field(key: String, value: String) = "${key.length.toChar()}$key\u0000${value.length.toChar()}$value"
                val reply = ("SOOD\u0002R" + field("_tid", tid) + field("name", "Studio Server") +
                    field("service_id", "00720724-5143-4a9b-abac-0e50cba674bb") + field("unique_id", id) +
                    field("http_port", server.port.toString())).encodeToByteArray()
                socket.send(DatagramPacket(reply, reply.size, input.socketAddress))
            }
        }
    }

    override fun close() {
        heartbeat.cancel()
        socket?.close()
        responder?.join()
        server.shutdown()
    }

    private inner class Core : WebSocketListener() {
        private var subscription: String? = null
        private var paused = false
        private var level = 32
        private val songs = mutableListOf(opening)
        private val pages = mutableMapOf<String, List<JSONObject>>()
        private val current get() = songs.first()
        private fun recording(song: Pair<String, String>) = obj(
            "length" to 231, "one_line" to obj("line1" to song.first),
            "two_line" to obj("line1" to song.first, "line2" to song.second),
            "three_line" to obj("line1" to song.first, "line2" to song.second, "line3" to "Seasons"),
        )
        private fun zones() = """{"zones":[{"zone_id":"studio-1","display_name":"Study","state":"${if (paused) "paused" else "playing"}",
            "is_next_allowed":true,"is_previous_allowed":true,"is_pause_allowed":${!paused},"is_play_allowed":$paused,"is_seek_allowed":true,
            "queue_items_remaining":${songs.size},"queue_time_remaining":160,"now_playing":${recording(current).put("seek_position", 71)},
            "settings":{"loop":"disabled","shuffle":false,"auto_radio":false},"outputs":[{"output_id":"a","zone_id":"studio-1",
            "can_group_with_output_ids":[],"display_name":"Study","source_controls":null,
            "volume":{"type":"number","min":0.0,"max":100.0,"value":$level,"step":1.0,"is_muted":false}}]}]}"""

        // The real Core pings during idle periods. Without it the extension disconnects
        // after ten seconds of silence, e.g. while the phone loads a local model.
        override fun onOpen(webSocket: WebSocket, response: Response) {
            var id = 1_000_000
            heartbeat.schedule(3_000, 3_000) {
                if (!webSocket.send("MOO/1 REQUEST com.roonlabs.ping:1/ping\nRequest-Id: ${++id}\n\n".encodeUtf8())) cancel()
            }
        }

        override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
            val frame = bytes.utf8()
            if (!frame.startsWith("MOO/1 REQUEST ")) return
            val request = frame.lineSequence().firstOrNull { it.startsWith("Request-Id:") } ?: return
            fun respond(status: String, body: String, key: String = request) {
                webSocket.send("MOO/1 $status\n$key\nContent-Length: ${body.encodeToByteArray().size}\nContent-Type: application/json\n\n$body".encodeUtf8())
            }
            when (frame.substringBefore('\n').substringAfter('/' , "").substringAfterLast('/')) {
                "info" -> respond("COMPLETE Success", """{"core_id":"$id","display_name":"Studio Server","display_version":"2.0"}""")
                "register" -> {
                    extension = JSONObject(frame.substringAfter("\n\n")).str("display_name")
                    if (registration.getAndSet(true)) respond("COMPLETE Registered", """{"token":"approved"}""")
                }
                "get_zones" -> respond("COMPLETE Success", zones())
                "subscribe_zones" -> {
                    subscription = request
                    respond("CONTINUE Subscribed", zones())
                }
                "subscribe_queue" -> {
                    val rows = songs.mapIndexed { i, song -> recording(song).put("queue_item_id", i + 1) }
                    respond("CONTINUE Subscribed", obj("items" to org.json.JSONArray(rows)).toString())
                }
                "unsubscribe_queue" -> respond("COMPLETE Unsubscribed", "{}")
                "browse", "load" -> {
                    val body = JSONObject(frame.substringAfter("\n\n"))
                    val session = body.str("multi_session_key")
                    val key = body.str("item_key")
                    val action = key.substringBefore(':')
                    fun row(title: String, key: String, hint: String = "list") =
                        obj("title" to title, "item_key" to key, "hint" to hint)
                    val loading = frame.startsWith("MOO/1 REQUEST com.roonlabs.browse:1/load")
                    if (!loading) pages[session] = when (action) {
                        "" -> listOf(row("Library", "library"))
                        "library" -> listOf(row("Search", "search"))
                        "search" -> {
                            val term = DirectorRules.key(body.getString("input"))
                            searches.incrementAndGet()
                            val words = term.split(' ')
                            catalog.mapIndexedNotNull { i, (title, artist) ->
                                val text = DirectorRules.key("$artist $title")
                                if (!(term == "rock" && i < rock.size) && words.none { text.contains(it) }) null
                                else row(title, "track:$i", "action_list").put("subtitle", "Track by $artist")
                            }
                        }
                        "track" -> listOf(row("Play Now", key.replace("track:", "play:"), "action"),
                            row("Queue", key.replace("track:", "queue:"), "action"))
                        "play", "queue" -> {
                            check(body.str("zone_or_output_id") == "studio-1")
                            val song = catalog[key.substringAfter(':').toInt()]
                            if (action == "play") { songs.clear(); paused = false }
                            songs.add(song)
                            selected.add(action to song)
                            subscription?.let { respond("CONTINUE Changed", zones().replace("\"zones\":", "\"zones_changed\":"), it) }
                            if (!menuAfterWrite) {
                                respond("COMPLETE Success", """{"action":"none"}""")
                                return
                            }
                            listOf(row("Play Now", key, "action"))
                        }
                        else -> error("Unexpected selection")
                    }
                    val rows = pages.getValue(session)
                    val list = obj("title" to "Music", "level" to 2, "count" to rows.size)
                    val result = if (loading) obj("offset" to 0, "list" to list, "items" to org.json.JSONArray(rows))
                        else obj("action" to "list", "list" to list)
                    respond("COMPLETE Success", result.toString())
                }
                "change_volume" -> {
                    val body = JSONObject(frame.substringAfter("\n\n"))
                    level = (if (body.str("how") == "absolute") 0 else level) + body.getInt("value")
                    levels.add("${body.str("output_id")}:$level")
                    subscription?.let { respond("CONTINUE Changed", zones().replace("\"zones\":", "\"zones_changed\":"), it) }
                    respond("COMPLETE Success", "{}")
                }
                "control" -> {
                    val body = JSONObject(frame.substringAfter("\n\n"))
                    controls.add("${body.str("zone_or_output_id")}:${body.str("control")}")
                    paused = body.str("control") == "pause"
                    subscription?.let { respond("CONTINUE Changed", zones().replace("\"zones\":", "\"zones_changed\":"), it) }
                    respond("COMPLETE Success", "{}")
                }
                "ping" -> respond("COMPLETE Success", "{}")
            }
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) { webSocket.close(1000, null) }
    }
}

class LocalModelTest {
    @Test fun gemmaAnswersFromInstalledWeights() = runBlocking {
        assumeTrue(InstrumentationRegistry.getArguments().getString("gemma") == "true")
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val runner = GemmaRunner(context)
        if (!runner.installed()) {
            // ADB can stage the published file without access to app-private data.
            // Exercise the real resume verifier before loading it, without a network request.
            val fixture = File(requireNotNull(context.getExternalFilesDir(null)), GemmaAsset.FILE)
            assertEquals("Stage Gemma 4 E2B in the app's external files directory", GemmaAsset.SIZE, fixture.length())
            val stage = File(context.noBackupFilesDir, "models/${GemmaAsset.FILE}.part")
            check(!stage.exists()) { "Use a test installation without an in-progress download" }
            fixture.copyTo(stage, bufferSize = 256 * 1024)
            runner.download { _, _ -> }
        }
        assertTrue(runner.installed())
        try {
            val request = "Something more lively than this EDM stuff. Rock maybe"
            val track = obj("title" to "One More Time", "artist" to "Daft Punk", "genre" to "EDM")
            val reply = runner.generate(DirectorRules.interpretPrompt(request, null, track, "")) {}
            val plan = requireNotNull(DirectorRules.interpret(reply)) { "Gemma didn't return a DJ plan" }
            assertEquals(DirectorRules.Intent.Play, plan.intent)
            val brief = DirectorRules.steer(request, null, track, plan.change, plan.direction, plan.energy, plan.avoid, plan.seeds)
            assertTrue(DirectorRules.contains(brief.direction, "rock"))
            assertTrue(brief.exclusions.any { DirectorRules.contains(it, "EDM") })
            assertTrue(DirectorRules.seedQuery(brief).isNotBlank())
        } finally { runner.release() }
    }
}

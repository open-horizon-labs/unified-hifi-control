package com.openhorizonlabs.hiphi.dj

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class SessionSupportTest {
    private fun room(volume: Double?, low: Double = 0.0, high: Double = 100.0, step: Double = 1.0, output: String? = "o1") =
        obj("id" to "roon:a", "volume" to volume, "volumeMin" to low, "volumeMax" to high, "volumeStep" to step,
            "volumeScale" to "number", "outputID" to output)

    private fun track(title: String) = obj("title" to title, "artist" to "A", "album" to "B", "duration" to 200.0)

    private fun playing(seek: Double?, title: String = "One", play: Boolean = true, id: String = "roon:a") =
        obj("id" to id, "current" to track(title), "playing" to play, "state" to if (play) "playing" else "paused",
            "seekPosition" to seek)

    @Test
    fun volumeRangeRejectsUnusableProjections() {
        assertNull(VolumeRange.of(room(null)))
        assertNull(VolumeRange.of(room(10.0, low = 50.0, high = 50.0)))
        assertNull(VolumeRange.of(room(10.0, step = 0.0)))
        assertNull(VolumeRange.of(JSONObject("""{"volume":10,"volumeMin":0,"volumeMax":null,"volumeStep":1}""")))
        assertNull(VolumeRange.of(room(10.0, output = null))!!.output)
    }

    @Test
    fun volumeStepsRoundHalfAwayAndReachOffGridBounds() {
        val range = VolumeRange.of(room(50.0, step = 2.0))!!
        // 2.5 steps: banker's rounding would send 2 and stop short of the requested level.
        assertEquals(3L, range.steps(55.0))
        assertEquals(-3L, range.steps(45.0))
        val ragged = VolumeRange.of(room(98.0, step = 3.0))!!
        assertEquals(1L, ragged.steps(100.0))
        assertEquals(100.0, ragged.after(1), 0.0)
        assertEquals(100.0, ragged.snap(100.0), 0.0)
        assertEquals(99.0, ragged.snap(98.0), 0.0)
        assertEquals(0.0, ragged.snap(-4.0), 0.0)
        val floor = VolumeRange.of(room(1.0, step = 3.0))!!
        assertEquals(-1L, floor.steps(0.0))
    }

    @Test
    fun volumeNeedsNoWriteOnlyInsideHalfAStepAwayFromBounds() {
        val range = VolumeRange.of(room(99.6, step = 1.0))!!
        assertTrue(range.reached(99.6))
        assertTrue(range.reached(99.3))
        assertFalse(range.reached(100.0))
        assertFalse(range.reached(98.0))
    }

    @Test
    fun readbackAcceptsQuantizedPlayerLevelsButNotAnUnchangedRoom() {
        // LMS rounds a 2.5 step to a whole percent.
        assertTrue(VolumeRange.confirms(from = 50.0, expected = 52.5, observed = 52.0, step = 2.5))
        assertTrue(VolumeRange.confirms(from = 50.0, expected = 52.5, observed = 52.5, step = 2.5))
        assertFalse(VolumeRange.confirms(from = 50.0, expected = 52.5, observed = 50.0, step = 2.5))
        assertFalse(VolumeRange.confirms(from = 50.0, expected = 55.0, observed = 52.5, step = 2.5))
    }

    @Test
    fun volumeGesturesResetWhenTheOutputOrRangeChanges() {
        val base = VolumeRange.of(room(10.0))!!
        assertTrue(base.sameOutput(VolumeRange.of(room(30.0))!!))
        assertFalse(base.sameOutput(VolumeRange.of(room(10.0, output = "o2"))!!))
        assertFalse(base.sameOutput(VolumeRange.of(room(10.0, high = 80.0))!!))
    }

    @Test
    fun aRepeatedCachedSeekSampleKeepsItsTime() {
        val before = playing(10.0)
        assertEquals(1_000L, sampleAnchor(before, 1_000L, playing(10.0), now = 9_000L))
    }

    @Test
    fun aSlightlyStaleSampleKeepsTheClockContinuousAndNeverAnchorsInTheFuture() {
        val before = playing(10.0)
        // Expected 12.0 at t=3000; the provider reports 11.5. Keep showing 12.0.
        val at = sampleAnchor(before, 1_000L, playing(11.5), now = 3_000L)
        assertEquals(2_500L, at)
        assertEquals(12.0, 11.5 + (3_000L - at) / 1000.0, 1e-9)
        // Ahead of our estimate: jump forward to the provider's sample.
        assertEquals(3_000L, sampleAnchor(before, 1_000L, playing(13.0), now = 3_000L))
        // Far behind it: a seek back, re-anchor.
        assertEquals(3_000L, sampleAnchor(before, 1_000L, playing(4.0), now = 3_000L))
    }

    @Test
    fun aNewRecordingStateOrRoomReanchors() {
        val before = playing(10.0)
        assertEquals(5_000L, sampleAnchor(before, 1_000L, playing(10.0, title = "Two"), now = 5_000L))
        assertEquals(5_000L, sampleAnchor(before, 1_000L, playing(10.0, play = false), now = 5_000L))
        assertEquals(5_000L, sampleAnchor(before, 1_000L, playing(10.0, id = "roon:b"), now = 5_000L))
        assertEquals(5_000L, sampleAnchor(null, 1_000L, playing(10.0), now = 5_000L))
        assertEquals(5_000L, sampleAnchor(playing(10.0, play = false), 1_000L, playing(11.0, play = false), now = 5_000L))
    }

    @Test
    fun aPauseEdgeEndsAnActiveSetUnlessACueIsProvingItsOwnWrite() {
        val one = track("One")
        assertEquals(Steering.End, steering(one, "playing", one, "paused", active = true, performing = false))
        assertEquals(Steering.End, steering(one, "playing", null, "stopped", active = true, performing = false))
        assertEquals(Steering.Observe, steering(one, "playing", one, "paused", active = true, performing = true))
        assertEquals(Steering.Observe, steering(one, "playing", one, "paused", active = false, performing = false))
        // Already paused: not an edge.
        assertEquals(Steering.Hold, steering(one, "paused", one, "paused", active = true, performing = false))
    }

    @Test
    fun onlyANewRecordingOrStateAsksRustToCheckTheSet() {
        val one = track("One")
        assertEquals(Steering.Hold, steering(one, "playing", track("One"), "playing", active = true, performing = false))
        assertEquals(Steering.Observe, steering(one, "playing", track("Two"), "playing", active = true, performing = false))
        assertEquals(Steering.Observe, steering(null, "", one, "playing", active = true, performing = false))
        assertEquals(Steering.Hold, steering(one, "playing", obj("title" to " "), "loading", active = true, performing = false))
    }

    @Test
    fun unchangedRoomsKeepTheirInstancesAndList() {
        val a = JSONObject("""{"id":"a","volume":10}""")
        val b = JSONObject("""{"id":"b","volume":20}""")
        val old = listOf(a, b)
        assertSame(old, reuseRows(old, listOf(JSONObject("""{"id":"a","volume":10}"""), JSONObject("""{"id":"b","volume":20}"""))))
        val changed = reuseRows(old, listOf(JSONObject("""{"id":"a","volume":10}"""), JSONObject("""{"id":"b","volume":21}""")))
        assertNotSame(old, changed)
        assertSame(a, changed[0])
        assertNotSame(b, changed[1])
        val reordered = reuseRows(old, listOf(JSONObject("""{"id":"b","volume":20}"""), JSONObject("""{"id":"a","volume":10}""")))
        assertEquals(listOf(b, a).map { System.identityHashCode(it) }, reordered.map { System.identityHashCode(it) })
        assertTrue(reuseRows(old, emptyList()).isEmpty())
    }

    @Test
    fun settingsCompareStructurally() {
        assertTrue(sameJson(JSONObject("""{"roon":true,"roonPort":9330,"x":{"a":[1,2]}}"""),
            JSONObject("""{"x":{"a":[1.0,2]},"roonPort":9330.0,"roon":true}""")))
        assertFalse(sameJson(JSONObject("""{"a":1}"""), JSONObject("""{"a":1,"b":null}""")))
        assertFalse(sameJson(JSONObject("""{"a":[1,2]}"""), JSONObject("""{"a":[2,1]}""")))
        assertTrue(sameJson(JSONObject.NULL, null))
    }

    @Test
    fun aRoonListenerSurvivesOnlyTheSameServerAndCore() {
        val saved = JSONObject("""{"roon":true,"roonServerID":"s1","roonCoreID":"c1","roonHost":"","lms":true}""")
        assertTrue(sameRoon(saved, JSONObject("""{"roon":true,"roonServerID":"s1","roonCoreID":"c1","lms":false}""")))
        assertFalse(sameRoon(saved, JSONObject("""{"roon":true,"roonServerID":"s2","roonCoreID":"c1"}""")))
        assertFalse(sameRoon(saved, JSONObject("""{"roon":true,"roonServerID":"s1","roonCoreID":"c1","roonPort":9331}""")))
        assertFalse(sameRoon(saved, JSONObject("""{"roonServerID":"s1","roonCoreID":"c1"}""")))
    }

    @Test
    fun onlyTheSavedServerLendsItsAddressAndOnlyForThisStart() {
        val saved = JSONObject("""{"roon":true,"roonServerID":"s1","roonHost":""}""")
        val options = startOptions(saved, obj("id" to "s1", "host" to "10.0.0.9", "port" to 9330))
        assertEquals("10.0.0.9", options.str("roonHost"))
        assertEquals(9330, options.getInt("roonPort"))
        assertTrue(options.getBoolean("journal"))
        assertEquals("", saved.str("roonHost"))
        assertFalse(saved.has("journal"))
        assertEquals("", startOptions(saved, obj("id" to "other", "host" to "10.0.0.8", "port" to 9330)).str("roonHost"))
        val manual = JSONObject("""{"roon":true,"roonServerID":"s1","roonHost":"10.0.0.2","roonPort":9100}""")
        assertEquals("10.0.0.2", startOptions(manual, obj("id" to "s1", "host" to "10.0.0.9", "port" to 9330)).str("roonHost"))
        assertEquals("", startOptions(JSONObject("""{"roon":true,"roonHost":""}"""), obj("id" to "", "host" to "10.0.0.9", "port" to 1)).str("roonHost"))
    }

    @Test
    fun aServerLocalPinDoesNotFollowAnIdenticalRoomIdToAnotherEndpoint() {
        val id = "musicassistant:sonos-kitchen"
        val first = obj("musicAssistant" to true, "maHost" to "studio.local", "maPort" to 8095)
        val other = obj("musicAssistant" to true, "maHost" to "living-room.local", "maPort" to 8095)
        val pin = savedPin(id, first)

        assertEquals(id, restoredPin(id, first))
        assertEquals(id, restoredPin(pin, first))
        assertEquals("", restoredPin(pin, other))
        assertEquals("", restoredPin(savedPin("", first), other))
        assertFalse(samePinSource(id, first, other))
    }

    @Test
    fun aPinSurvivesCredentialRotationAndUnrelatedProviderChanges() {
        val id = "musicassistant:sonos-kitchen"
        val saved = obj("maHost" to "studio.local", "maToken" to "old")
        val updated = obj("maHost" to "STUDIO.local", "maPort" to 8095, "maToken" to "new", "roon" to true)

        assertEquals(id, restoredPin(savedPin(id, saved), updated))
        assertTrue(samePinSource(id, saved, updated))
    }

    @Test
    fun seekingBackToTheCachedSecondReanchorsWithoutWaitingForTheRoomRowToChange() {
        val row = playing(42.0)
        val track = row.getJSONObject("current")
        val reset = SeekReadback(track, 42, firstRequest = 7)
        assertFalse(reset.arrived(6, row, row))
        assertTrue(reset.arrived(7, row, row))

        val forward = SeekReadback(track, 90, firstRequest = 7)
        val withVolume = playing(42.0).put("volume", 30)
        assertFalse(forward.arrived(7, row, withVolume))
        assertTrue(forward.arrived(8, withVolume, playing(90.0)))
    }

    @Test
    fun aSeekGuardNamesTheRecordingWithoutNulls() {
        val guard = recordingGuard(obj("title" to "One", "artist" to "A", "album" to null, "duration" to 200.0, "genre" to "Jazz"))
        assertEquals(setOf("title", "artist", "duration"), guard.keys().asSequence().toSet())
    }

    @Test
    fun diagnosticsDropCredentialsUrlsSecretsAndBodies() {
        val line = sanitizeLog(
            "LMS hunter2pass failed\n Authorization: Bearer abc.def-123 {\"token\":\"t0k3n\"} api_key=xyz " +
                "http://user:pw@host:9000/x?auth=secret sk-abcdefghijklmnop",
            listOf("hunter2pass", "ab"),
        )
        for (leak in listOf("hunter2pass", "abc.def-123", "t0k3n", "xyz", "user:pw", "auth=secret", "sk-abcdefghijklmnop", "\n")) {
            assertFalse("leaked $leak in $line", line.contains(leak))
        }
        assertTrue(line.startsWith("LMS ••• failed Authorization:"))
        assertTrue(line.contains("http://host:9000/x"))
        val long = sanitizeLog("x".repeat(LOG_LINE_LIMIT * 3), emptyList())
        assertEquals(LOG_LINE_LIMIT, long.length)
        assertTrue(long.endsWith("…"))
        assertEquals("Enter a valid token for LMS", sanitizeLog("Enter a valid  token for LMS", emptyList()))
    }

    @Test
    fun backReturnsToTheEarlierVisitInsteadOfLooping() {
        val trail = PageTrail()
        var page = trail.open(Page.Deck, Page.Search)
        page = trail.open(page, Page.Library)
        page = trail.open(page, Page.Search)
        assertEquals(Page.Search, page)
        assertEquals(Page.Deck, trail.back())
        assertEquals(Page.Deck, trail.back())
        page = trail.open(Page.Deck, Page.Queue)
        page = trail.open(page, Page.Details)
        assertEquals(Page.Queue, trail.back())
        page = trail.open(Page.Queue, Page.Deck)
        assertEquals(Page.Deck, page)
        assertEquals(Page.Deck, trail.back())
    }
}

package com.openhorizonlabs.hiphi.dj

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class HqpToolsTest {
    private val target = "hqplayer:den"
    private val source = "roon:living"

    private fun track(artwork: String = "art-1") = JSONObject()
        .put("title", "So What").put("artist", "Miles Davis").put("album", "Kind of Blue")
        .put("artworkKey", artwork).put("duration", 562.0)

    private fun selection(current: String, vararg choices: String) =
        JSONObject().put("current", current).put("choices", JSONArray(choices.toList()))

    private fun data(
        connected: Boolean = true,
        id: String = target,
        volume: Double? = -20.0,
        current: JSONObject? = track(),
        options: Boolean = true,
    ): JSONObject {
        val status = JSONObject().put("connected", connected).put("host", "10.0.0.5")
            .put("active_profile", JSONObject.NULL)
            .put("pipeline", JSONObject().put("state", "Playing").put("mode", "SDM").put("filter", "poly-sinc-gauss-long")
                .put("shaper", "ASDM7EC").put("rate", 22579200))
        if (options) {
            status.put("options", JSONObject()
                .put("mode", selection("SDM", "PCM", "SDM"))
                .put("samplerate", selection("22579200", "0", "22579200"))
                .put("filter1x", selection("poly-sinc-gauss-long", "poly-sinc-gauss-long", "poly-sinc-gauss-short", "sinc-L"))
                .put("filterNx", selection("sinc-L", "sinc-L"))
                .put("shaper", selection("ASDM7EC", "ASDM7EC", "ASDM5"))
                .put("junk_filter", selection("none", "none"))
                .put("matrix_profile", selection("", "Café", "Studio"))
                .put("convolution", false).put("adaptive_volume", true).put("repeat", "off").put("random", false))
        }
        val room = JSONObject().put("id", id).put("name", "Den").put("playing", true)
            .put("current", current ?: JSONObject.NULL).put("canSeek", true).put("seekPosition", 30.0)
            .put("volume", volume ?: JSONObject.NULL).put("volumeMin", -60.0).put("volumeMax", 0.0).put("volumeStep", 0.5)
        return JSONObject().put("status", status).put("room", room).put("muted", false)
            .put("canNext", true).put("canPrevious", false)
    }

    private fun tools(
        snapshot: JSONObject = data(),
        room: String = source,
        profiles: List<String> = listOf("Night", "Day"),
    ) = HqpTools(room, target, HqpSnapshot.parse(snapshot), profiles)

    private fun message(block: () -> Unit): String = assertThrows(HqpException::class.java) { block() }.message.orEmpty()

    @Test
    fun jsonNullNeverBecomesTextAndPartialOptionsStayUsable() {
        val raw = data()
        raw.getJSONObject("status").getJSONObject("options").remove("filterNx")
        val snapshot = HqpSnapshot.parse(raw)
        assertNull(snapshot.status.activeProfile)
        assertNull(snapshot.status.options!![HqpSetting.FilterNx])
        assertEquals(HqpSelection("true", listOf("false", "true")), snapshot.status.options[HqpSetting.AdaptiveVolume])
        assertEquals(HqpSelection("off", listOf("off", "one", "all")), snapshot.status.options[HqpSetting.RepeatMode])
        assertNull(HqpSnapshot.parse(data(options = false)).status.options)
        assertFalse(tools().summaryText().contains("null"))
    }

    @Test
    fun toolsRefuseAMismatchedOrForeignScope() {
        message { HqpTools(source, "hqplayer:other", HqpSnapshot.parse(data()), emptyList()) }
        message { HqpTools(source, "roon:den", HqpSnapshot.parse(data(id = "roon:den")), emptyList()) }
        // A pinned HQPlayer may be its own room, but never a different HQPlayer.
        message { HqpTools("hqplayer:kitchen", target, HqpSnapshot.parse(data()), emptyList()) }
        HqpTools(target, target, HqpSnapshot.parse(data()), emptyList())
    }

    @Test
    fun choicesAreByteExact() {
        val tools = tools()
        tools.propose(HqpAction.Set(HqpSetting.MatrixProfile, "Café"))
        // NFD spelling of the same text and a case difference are both different wire names.
        message { tools.propose(HqpAction.Set(HqpSetting.MatrixProfile, "Cafe\u0301")) }
        message { tools.propose(HqpAction.Set(HqpSetting.Filter1x, "SINC-L")) }
        message { tools.propose(HqpAction.Load("night")) }
    }

    @Test
    fun proposalIsBoundToTheScopeThatMadeIt() {
        val proposal = tools().propose(HqpAction.Control(HqpControl.Pause))
        assertEquals(HqpAction.Control(HqpControl.Pause), tools().validate(proposal))
        val repinned = tools(room = "roon:kitchen")
        assertTrue(message { repinned.validate(proposal) }.contains("changed"))
    }

    @Test
    fun seekBindsTheRecordingAndRejectsANewOne() {
        val proposal = tools().propose(HqpAction.Control(HqpControl.Seek, 90.0))
        assertNotNull(proposal.recording)
        tools().validate(proposal)
        // Same title, artist and album: a different artwork key is a different recording.
        val changed = tools(data(current = track(artwork = "art-2")))
        assertTrue(message { changed.validate(proposal) }.contains("recording changed"))
        message { tools(data(current = null)).validate(proposal) }
        message { tools().propose(HqpAction.Control(HqpControl.Seek, 563.0)) }
    }

    @Test
    fun approvalRequiresCurrentSettingsProfilesAndControlCapabilities() {
        val old = tools()
        val filter = old.propose(HqpAction.Set(HqpSetting.Filter1x, "sinc-L"))
        val load = old.propose(HqpAction.Load("Night"))
        val next = old.propose(HqpAction.Control(HqpControl.Next))
        val day = old.propose(HqpAction.Load("Day"))
        val current = data().put("canNext", false)
        current.getJSONObject("status").getJSONObject("options")
            .put("filter1x", selection("poly-sinc-gauss-long", "poly-sinc-gauss-long"))
        val refreshed = tools(current, profiles = listOf("Day"))
        message { refreshed.validate(filter) }
        message { refreshed.validate(load) }
        message { refreshed.validate(next) }
        assertEquals(HqpAction.Load("Day"), refreshed.validate(day))
        current.getJSONObject("status").put("active_profile", "Day")
        assertTrue(message { tools(current).validate(day) }.contains("already active"))
    }

    @Test
    fun volumeControlsFollowTheDeviceRange() {
        val tools = tools()
        assertEquals(HqpParameter.Value("dB delta", 0.5, 20.0, 0.5), tools.parameter(HqpTool.Control(HqpControl.VolumeUp)))
        message { tools.propose(HqpAction.Control(HqpControl.VolumeUp, 20.5)) }
        message { tools.propose(HqpAction.Control(HqpControl.VolumeDown, -3.0)) }
        message { tools.propose(HqpAction.Control(HqpControl.Mute, 1.0)) }
        // Less than one step of headroom: raising is unavailable, lowering is not.
        val top = tools(data(volume = -0.25))
        assertNull(top.parameter(HqpTool.Control(HqpControl.VolumeUp)))
        assertNotNull(top.parameter(HqpTool.Control(HqpControl.VolumeDown)))
        // Without a reported level there is no mute or volume tool at all.
        val unknown = tools(data(volume = null))
        assertNull(unknown.parameter(HqpTool.Control(HqpControl.Mute)))
        assertNull(unknown.parameter(HqpTool.Control(HqpControl.VolumeSet)))
        assertNull(tools.parameter(HqpTool.Control(HqpControl.Previous)))
    }

    @Test
    fun disconnectedPlayerOffersReadsOnly() {
        val tools = tools(data(connected = false))
        assertTrue(tools.catalog.all { it.first.readOnly })
        message { tools.propose(HqpAction.Control(HqpControl.Play)) }
    }

    @Test
    fun callsCannotChooseARoomOrHQPlayer() {
        for (key in listOf("room", "roomID", "target", "instance")) {
            val call = JSONObject().put("tool", "pause").put(key, JSONObject.NULL)
            assertTrue(message { HqpCall.parse(call) }.contains("different room"))
        }
        message { HqpCall.parse(JSONObject().put("tool", "volume_set").put("value", "-10")) }
        assertEquals(-10.0, HqpCall.parse(JSONObject().put("tool", "volume_set").put("value", "-10"), lenient = true).value)
        message { HqpCall.parse(JSONObject().put("tool", "rm -rf")) }
    }

    @Test
    fun handoffNeedsThisRequestAndOneSuggestion() {
        val snapshot = data()
        snapshot.getJSONObject("status").put("options_unavailable_reason", "private diagnostic")
        snapshot.getJSONObject("room").put("outputID", "native output id")
        val handoff = HqpHandoff(tools(snapshot), "req-1")
        val prompt = handoff.prompt()
        for (excluded in listOf("10.0.0.5", source, target, "So What", "art-1", "private diagnostic", "native output id")) {
            assertFalse(prompt.contains(excluded))
        }
        assertTrue(prompt.contains("poly-sinc-gauss-long"))
        assertTrue(prompt.contains("Night"))
        message { handoff.review("""{"request":"req-0","tool":"pause"}""") }
        message { handoff.review("""{"request":"req-1","tool":"pause"} {"request":"req-0","tool":"stop"}""") }
        val answer = handoff.review("Here you go:\n```json\n{\"request\":\"req-1\",\"tool\":\"set_filter1x\",\"choice\":\"sinc-L\"}\n```")
        assertEquals(HqpAction.Set(HqpSetting.Filter1x, "sinc-L"), answer.proposal!!.action)
        assertEquals(source, answer.proposal.roomId)
        // A pasted reply never resolves partial names.
        message { handoff.review("""{"request":"req-1","tool":"set_filter1x","choice":"sinc"}""") }
    }

    @Test
    fun aNewShareCannotRetargetASeekSuggestedForAnEarlierRecording() {
        val earlier = HqpHandoff(tools(), "earlier")
        val newRecording = tools(data(current = track(artwork = "new")))
        val later = HqpHandoff(newRecording, "later")
        val oldReply = """{"request":"${earlier.id}","tool":"seek","value":90}"""
        val oldSuggestion = earlier.review(oldReply).proposal!!
        message { later.review(oldReply) }
        message { newRecording.validate(oldSuggestion) }
    }

    @Test
    fun assistantResolvesOnlyAUniqueMatchAndDropsUnusedFields() {
        val tools = tools()
        val unique = HqpAssistant.interpret("""{"tool":"set_filter1x","choice":"short","value":0,"advice":""}""", tools)
        assertEquals(HqpAction.Set(HqpSetting.Filter1x, "poly-sinc-gauss-short"), unique.proposal!!.action)
        assertTrue(message { HqpAssistant.interpret("""{"tool":"set_filter1x","choice":"gauss"}""", tools) }.contains("Several"))
        message { HqpAssistant.interpret("""{"tool":"set_filter1x","choice":"apodizing"}""", tools) }
        val pause = HqpAssistant.interpret("""{"tool":"pause","choice":"","value":0}""", tools)
        assertEquals(HqpAction.Control(HqpControl.Pause), pause.proposal!!.action)
        val advice = HqpAssistant.interpret("Sure. {\"tool\":\"advice\",\"advice\":\"Gauss filters ring less.\"}", tools)
        assertNull(advice.proposal)
        message { HqpAssistant.interpret("I changed it for you.", tools) }
        message { HqpAssistant.interpret("""{"tool":"pause"} {"tool":"stop"}""", tools) }
        val prompt = HqpAssistant.prompt("use the short gauss filter", tools)
        assertTrue(prompt.contains("poly-sinc-gauss-short"))
        assertFalse(prompt.contains("10.0.0.5") || prompt.contains(source) || prompt.contains("Kind of Blue"))
    }

    @Test
    fun onlyRestartsAndTransportTakePlaybackFromTheDJ() {
        assertTrue(HqpAction.Load("Night").steers)
        assertTrue(HqpAction.Control(HqpControl.PlayPause).steers)
        assertFalse(HqpAction.Control(HqpControl.Seek, 10.0).steers)
        assertFalse(HqpAction.Control(HqpControl.VolumeUp, 1.0).steers)
        assertFalse(HqpAction.Set(HqpSetting.Filter1x, "sinc-L").steers)
    }

    @Test
    fun volumeBurstsStayInsideTheRange() {
        assertEquals(1.5, hqpVolumeAmount(3, 0.5, -20.0, -60.0, 0.0)!!, 0.0)
        assertEquals(0.5, hqpVolumeAmount(10, 0.5, -0.5, -60.0, 0.0)!!, 0.0)
        assertNull(hqpVolumeAmount(4, 0.5, -0.25, -60.0, 0.0))
        assertNull(hqpVolumeAmount(0, 0.5, -20.0, -60.0, 0.0))
        assertEquals(0.0, hqpProject(-1.0, -60.0, 0.0, 0.5, 10), 0.0)
        assertEquals(-58.0, hqpProject(-20.0, -60.0, 0.0, 0.5, 2, base = -59.0), 0.0)
    }

    @Test
    fun labelsRenderValidatedValues() {
        assertEquals("44.1 kHz", hqpRate(44100))
        assertEquals("Auto", hqpRate(0))
        assertEquals("Raise volume by 1.5 dB", HqpAction.Control(HqpControl.VolumeUp, 1.5).summary)
        assertEquals("Set volume to -20 dB", HqpAction.Control(HqpControl.VolumeSet, -20.0).summary)
        assertEquals("Modulator", hqpShaperLabel("SDM"))
        assertEquals("Dither / noise shaper", hqpShaperLabel("PCM"))
    }

    private fun HqpTools.summaryText() = answer(HqpCall(HqpTool.Status)).text
}

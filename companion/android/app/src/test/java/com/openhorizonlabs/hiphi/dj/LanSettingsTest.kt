package com.openhorizonlabs.hiphi.dj

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class LanSettingsTest {
    private val none = JSONObject()

    private fun wire(d: LanDraft, s: LanSecrets = LanSecrets(), saved: JSONObject = none) =
        LanSettings.wire(d, s, saved)

    @Test fun portsAreAsciiDigitsBetween1And65535() {
        assertEquals(9000, LanSettings.port(" 9000 "))
        assertEquals(80, LanSettings.port("000080"))
        listOf("", "0", "65536", "-1", "+80", "80a", "8 0", "٣٣", "123456", "1e3").forEach {
            assertNull(it, LanSettings.port(it))
        }
    }

    @Test fun hostsAreNamesOrBracketedIpv6NeverUrls() {
        listOf("lms.local", "192.168.1.5", "my_host-1", "[fe80::1]", "[::1]").forEach { assertTrue(it, LanSettings.validHost(it)) }
        listOf("", "http://lms", "lms:9000", "user@lms", "lms/path", "fe80::1", "[nope]", "[1:2:3]", "lms name", "lms?x").forEach {
            assertFalse(it, LanSettings.validHost(it))
        }
    }

    @Test fun roonAddressIsALiteralIp() {
        listOf("192.168.1.20", "10.0.0.1", "::1", "fe80::1", "2001:db8::8:800:200c:417a", "::ffff:192.0.2.1",
            "1:2:3:4:5:6:7:8", "1::").forEach { assertTrue(it, LanSettings.validIp(it)) }
        listOf("roon.local", "256.1.1.1", "01.2.3.4", "1.2.3", "1.2.3.4.5", "[::1]", "1:2:3:4:5:6:7:8:9",
            "1::2::3", ":::", "12345::", "fe80::1%wlan0", "1:2:3:4:5:6:7::8", "").forEach {
            assertFalse(it, LanSettings.validIp(it))
        }
    }

    @Test fun lyrionOnlyBuildsItsOwnFieldsWithNumericPorts() {
        val d = LanDraft(lms = true, lmsHost = " lms.local ", lmsPort = "9000", lmsUser = " me ")
        val w = wire(d, LanSecrets(lmsPassword = "pw"))!!
        assertEquals(9000, w.get("lmsPort"))
        assertEquals("lms.local", w.getString("lmsHost"))
        assertEquals("me", w.getString("lmsUser"))
        assertEquals("pw", w.getString("lmsPassword"))
        assertTrue(w.getBoolean("lms"))
        listOf("roonHost", "roonPort", "maHost", "maToken", "hqpHost", "hqpPassword", "maTLS").forEach { assertFalse(it, w.has(it)) }
    }

    @Test fun savedPasswordIsKeptOnlyForTheSameServerAndUser() {
        val saved = JSONObject("""{"lms":true,"lmsHost":"lms.local","lmsPort":9000,"lmsUser":"me","lmsPassword":"old"}""")
        val same = LanDraft(lms = true, lmsHost = "lms.local", lmsPort = "9000", lmsUser = "me")
        assertEquals("old", wire(same, saved = saved)!!.getString("lmsPassword"))
        assertTrue(LanSettings.lmsKeeps(same, LanSecrets(), saved))
        for (moved in listOf(same.copy(lmsHost = "other.local"), same.copy(lmsPort = "9001"), same.copy(lmsUser = "you"))) {
            val w = wire(moved, saved = saved)!!
            assertFalse("moved endpoint must not receive the saved password", w.has("lmsPassword"))
        }
        assertFalse(wire(same, LanSecrets(clearLmsPassword = true), saved)!!.has("lmsPassword"))
        assertEquals("new", wire(same, LanSecrets(lmsPassword = "new"), saved)!!.getString("lmsPassword"))
    }

    @Test fun autosaveRequiresConfirmationOnlyWhenAStoredLoginWouldBeLost() {
        val d = LanDraft(lms = true, lmsHost = "local", lmsUser = "me", openhome = true)
        val saved = wire(d, LanSecrets(lmsPassword = "old"))!!
        val moved = d.copy(lmsHost = "new")
        assertTrue(LanSettings.dropsCredential(saved, wire(moved, saved = saved)!!))
        assertTrue(LanSettings.dropsCredential(saved, wire(d.copy(lms = false), saved = saved)!!))
        assertFalse(LanSettings.dropsCredential(saved, wire(moved, LanSecrets(lmsPassword = "new"), saved)!!))
        assertFalse(LanSettings.dropsCredential(saved, wire(d.copy(devices = true), saved = saved)!!))
    }

    @Test fun savedPasswordIsNotForwardedWhenProviderWasOffInTheSavedSettings() {
        val saved = JSONObject("""{"lms":false,"lmsHost":"lms.local","lmsPort":9000,"lmsUser":"me","lmsPassword":"old"}""")
        val d = LanDraft(lms = true, lmsHost = "lms.local", lmsPort = "9000", lmsUser = "me")
        assertFalse(wire(d, saved = saved)!!.has("lmsPassword"))
    }

    @Test fun passwordNeedsAUsername() {
        val d = LanDraft(lms = true, lmsHost = "lms", lmsUser = " ")
        assertEquals(setOf("lmsUser"), LanSettings.issues(d, LanSecrets(lmsPassword = "x"), none).keys)
        assertNull(wire(d, LanSecrets(lmsPassword = "x")))
        assertNotNull(wire(d))
    }

    @Test fun disabledProviderLeaksNothing() {
        val d = LanDraft(lms = false, lmsHost = "lms", musicAssistant = true, maHost = "ma.local")
        val w = wire(d, LanSecrets(lmsPassword = "lms-secret", maToken = "tok"))!!
        assertFalse(w.has("lmsPassword")); assertFalse(w.has("lmsHost"))
        assertEquals("tok", w.getString("maToken"))
        assertEquals(8095, w.get("maPort"))
        assertTrue(w.getBoolean("maTLS"))
        assertFalse(w.toString().contains("lms-secret"))
    }

    @Test fun musicAssistantTokenStaysWithHostPortAndTransport() {
        val saved = JSONObject("""{"musicAssistant":true,"maHost":"ma","maPort":8095,"maTLS":true,"maToken":"tok"}""")
        val same = LanDraft(musicAssistant = true, maHost = "ma")
        assertEquals("tok", wire(same, saved = saved)!!.getString("maToken"))
        for (moved in listOf(same.copy(maTLS = false), same.copy(maHost = "evil"), same.copy(maPort = "1234"))) {
            assertFalse(wire(moved, saved = saved)!!.has("maToken"))
        }
        assertFalse(wire(same, LanSecrets(clearMaToken = true), saved)!!.has("maToken"))
        assertEquals("pasted", wire(same, LanSecrets(maToken = " pasted \n"), saved)!!.getString("maToken"))
    }

    @Test fun typedSecretsCannotFollowEditedEndpoints() {
        val before = LanDraft(
            lms = true, lmsHost = "lms", lmsUser = "owner",
            musicAssistant = true, maHost = "ma",
            hqplayer = true, hqpHost = "hqp", hqpUsername = "admin",
        )
        val secrets = LanSecrets(lmsPassword = "pw", maToken = "token", hqpPassword = "web-pw")
        val changed = before.copy(lmsUser = "guest", maTLS = false, hqpWebPort = "8089")
        val edited = LanSettings.secretsAfterEdit(before, changed, secrets)
        val w = wire(changed.copy(hqpUsername = ""), edited)!!
        assertFalse(w.has("lmsPassword"))
        assertFalse(w.has("maToken"))
        assertNull(wire(changed, edited))
        // Returning to the old destination cannot recover what was typed before editing.
        assertTrue(LanSettings.secretsAfterEdit(changed, before, edited).empty)
    }

    @Test fun explicitlyRemovedSecretsStayRemovedWhileEditing() {
        val saved = JSONObject("""{"lms":true,"lmsHost":"lms","lmsUser":"owner","lmsPassword":"old"}""")
        val before = LanSettings.draft(saved)
        val moved = before.copy(lmsHost = "other")
        val removed = LanSettings.secretsAfterEdit(before, moved, LanSecrets(clearLmsPassword = true))
        val back = LanSettings.secretsAfterEdit(moved, before, removed)
        assertFalse(wire(before, back, saved)!!.has("lmsPassword"))
    }

    @Test fun savedTlsDefaultsToOnWhenAbsent() {
        val saved = JSONObject("""{"musicAssistant":true,"maHost":"ma","maToken":"tok"}""")
        assertTrue(LanSettings.draft(saved).maTLS)
        assertEquals("tok", wire(LanSettings.draft(saved), saved = saved)!!.getString("maToken"))
    }

    @Test fun hqplayerWebLoginIsAllOrNothingAndBoundToTheEndpoint() {
        val saved = JSONObject(
            """{"hqplayer":true,"hqpHost":"hqp","hqpPort":4321,"hqpWebPort":8088,"hqpUsername":"admin","hqpPassword":"pw"}""",
        )
        val same = LanSettings.draft(saved)
        val kept = wire(same, saved = saved)!!
        assertEquals("admin", kept.getString("hqpUsername")); assertEquals("pw", kept.getString("hqpPassword"))
        assertEquals(8088, kept.get("hqpWebPort"))
        for (moved in listOf(same.copy(hqpHost = "elsewhere"), same.copy(hqpPort = "4322"), same.copy(hqpWebPort = "8089"), same.copy(hqpUsername = "root"))) {
            assertEquals(setOf("hqpPassword"), LanSettings.issues(moved, LanSecrets(), saved).keys)
            assertNull(wire(moved, saved = saved))
        }
        // A new password for a moved endpoint is accepted.
        assertEquals("fresh", wire(same.copy(hqpHost = "elsewhere"), LanSecrets(hqpPassword = "fresh"), saved)!!.getString("hqpPassword"))
        // Blank username removes the whole login, even with a typed password.
        val removed = wire(same.copy(hqpUsername = ""), LanSecrets(hqpPassword = "leftover"), saved)!!
        assertFalse(removed.has("hqpUsername")); assertFalse(removed.has("hqpPassword"))
    }

    @Test fun hqplayerBlankWebPortUsesTheStockPort() {
        val w = wire(LanDraft(hqplayer = true, hqpHost = "hqp", hqpWebPort = " "))!!
        assertEquals(8088, w.get("hqpWebPort")); assertEquals(4321, w.get("hqpPort"))
        assertEquals(setOf("hqpWebPort"), LanSettings.issues(LanDraft(hqplayer = true, hqpHost = "hqp", hqpWebPort = "0"), LanSecrets(), none).keys)
    }

    @Test fun hqpSecretsDoNotCrossToAnotherProvider() {
        val saved = JSONObject("""{"hqplayer":true,"hqpHost":"hqp","hqpUsername":"a","hqpPassword":"hqp-secret"}""")
        val d = LanDraft(lms = true, lmsHost = "lms", lmsUser = "a", hqplayer = false)
        val w = wire(d, saved = saved)!!
        assertFalse(w.toString().contains("hqp-secret"))
    }

    @Test fun automaticRoonKeepsIdentityOnlyAndNoStaleManualAddress() {
        val d = LanDraft(roon = true, manual = false, roonHost = "10.0.0.2", roonPort = "1234", roonServerID = "srv", roonCoreID = "ignored")
        val w = wire(d)!!
        assertEquals("srv", w.getString("roonServerID"))
        listOf("roonHost", "roonPort", "roonCoreID", "roonBrokerID").forEach { assertFalse(it, w.has(it)) }
    }

    @Test fun automaticRoonLibraryPinsTheChosenServer() {
        val id = "c15245cb-7696-49de-be0a-af0a8f6c4f98"
        val w = wire(LanDraft(roon = true, roonServerID = id, roonLibrary = true, roonBrokerID = "ignored"))!!
        assertEquals(id, w.getString("roonCoreID")); assertFalse(w.has("roonBrokerID"))
        val opaque = LanDraft(roon = true, roonServerID = "opaque-id", roonLibrary = true)
        assertEquals(setOf("roonBrokerID"), LanSettings.issues(opaque, LanSecrets(), none).keys)
        val broker = "ab".repeat(16)
        assertEquals(broker, wire(opaque.copy(roonBrokerID = " $broker "))!!.getString("roonBrokerID"))
        assertEquals(setOf("roonBrokerID"), LanSettings.issues(opaque.copy(roonBrokerID = "zz".repeat(16)), LanSecrets(), none).keys)
    }

    @Test fun automaticRoonNeedsAServerChoiceBeforeConnecting() {
        val found = LanSettings.issues(LanDraft(roon = true), LanSecrets(), none)
        assertEquals(setOf("roonServer"), found.keys)
        assertNull(wire(LanDraft(roon = true)))
    }

    @Test fun manualRoonIsAnIpWithAPortAndNoServerIdentity() {
        val w = wire(LanDraft(roon = true, manual = true, roonHost = " 192.168.1.9 ", roonPort = "9331", roonServerID = "stale"))!!
        assertEquals("192.168.1.9", w.getString("roonHost")); assertEquals(9331, w.get("roonPort"))
        assertFalse(w.has("roonServerID")); assertFalse(w.has("roonCoreID"))
        val bad = LanSettings.issues(LanDraft(roon = true, manual = true, roonHost = "roon.local", roonPort = "99999"), LanSecrets(), none)
        assertEquals(listOf("roonHost", "roonPort"), bad.keys.toList())
        val lib = wire(LanDraft(roon = true, manual = true, roonHost = "10.0.0.2", roonLibrary = true,
            roonCoreID = "6edc99cd-030f-43c0-9a12-ec3c6ffbbcb1", roonBrokerID = "x"))!!
        assertEquals("6edc99cd-030f-43c0-9a12-ec3c6ffbbcb1", lib.getString("roonCoreID")); assertFalse(lib.has("roonBrokerID"))
        assertEquals(setOf("roonCoreID"), LanSettings.issues(LanDraft(roon = true, manual = true, roonHost = "10.0.0.2", roonLibrary = true), LanSecrets(), none).keys)
    }

    @Test fun nativeLibraryAcceptsLocalAddressesAndNonzeroIdentitiesOnly() {
        val base = LanDraft(roon = true, manual = true, roonLibrary = true,
            roonHost = "127.0.0.1", roonCoreID = "c15245cb769649debe0aaf0a8f6c4f98")
        listOf("172.31.1.2", "127.0.0.1", "fd00::b", "0:0:0:0:0:0:0:0001").forEach { host ->
            assertEquals(base.roonCoreID, wire(base.copy(roonHost = host))!!.getString("roonCoreID"))
        }
        listOf("203.0.113.4", "172.32.1.2", "fe80::a", "::ffff:192.168.1.10").forEach { host ->
            assertEquals(setOf("roonHost"), LanSettings.issues(base.copy(roonHost = host), LanSecrets(), none).keys)
            assertNotNull(wire(base.copy(roonHost = host, roonLibrary = false)))
        }
        assertNull(wire(base.copy(roonCoreID = "0".repeat(32))))
        assertNull(wire(base.copy(roonCoreID = "opaque", roonBrokerID = "0".repeat(32))))
    }

    @Test fun editingManualRoonAddressOrCoreDropsTheOldPin() {
        val base = LanDraft(roon = true, manual = true, roonLibrary = true,
            roonHost = "192.168.1.9", roonCoreID = "first-core", roonBrokerID = "a".repeat(32))
        val moved = LanSettings.editedIdentity(base, base.copy(roonHost = "192.168.1.8"))
        assertEquals(setOf("roonCoreID"), LanSettings.issues(moved, LanSecrets(), none).keys)
        val changedCore = LanSettings.editedIdentity(moved, moved.copy(roonCoreID = "new-core"))
        assertEquals(setOf("roonBrokerID"), LanSettings.issues(changedCore, LanSecrets(), none).keys)
        assertNull(wire(LanSettings.editedIdentity(base, base.copy(roonCoreID = "new-core"))))
    }

    @Test fun libraryOffDropsCorePin() {
        val w = wire(LanDraft(roon = true, manual = true, roonHost = "10.0.0.2", roonLibrary = false, roonCoreID = "6edc99cd-030f-43c0-9a12-ec3c6ffbbcb1"))!!
        assertFalse(w.has("roonCoreID"))
    }

    @Test fun atLeastOnePlayerIsRequired() {
        assertEquals(setOf("providers"), LanSettings.issues(LanDraft(), LanSecrets(), none).keys)
        assertNotNull(wire(LanDraft(devices = true)))
        assertNotNull(wire(LanDraft(upnp = true)))
    }

    @Test fun savedSettingsRoundTripThroughTheForm() {
        val saved = JSONObject(
            """{"roon":true,"roonServerID":"srv","roonCoreID":"srv","roonBrokerID":"","lms":true,"lmsHost":"l","lmsPort":"9100","lmsUser":"u",
               "musicAssistant":false,"hqplayer":true,"hqpHost":"h","hqpPort":4321,"hqpWebPort":8088,"devices":true,"roonHost":null}""",
        )
        val d = LanSettings.draft(saved)
        assertTrue(d.roon && !d.manual && d.roonLibrary)
        assertEquals("9100", d.lmsPort); assertEquals("9330", d.roonPort); assertEquals("", d.roonHost)
        assertEquals("srv", d.roonServerID)
        assertEquals(listOf("Roon", "Lyrion", "HQPlayer", "Amplifiers"), LanSettings.providers(saved))
    }

    @Test fun nullsAndWrongTypesAreNotText() {
        val saved = JSONObject().put("lmsHost", JSONObject.NULL).put("lmsPort", JSONObject.NULL).put("roon", JSONObject.NULL)
            .put("lmsUser", JSONObject.NULL)
        val d = LanSettings.draft(saved)
        assertEquals("", d.lmsHost); assertEquals("", d.lmsUser); assertEquals("9000", d.lmsPort); assertFalse(d.roon)
        assertEquals("Roon Server", LanSettings.serverLabel(JSONObject().put("name", JSONObject.NULL)))
    }

    @Test fun secretsNeverAppearInText() {
        val text = LanSecrets(lmsPassword = "p1", maToken = "t1", hqpPassword = "h1").toString()
        listOf("p1", "t1", "h1").forEach { assertFalse(text.contains(it)) }
        assertTrue(LanSecrets().empty)
        assertFalse(LanSecrets(maToken = "x").empty)
    }

    private fun server(id: String, name: String = "Home", host: String = "10.0.0.2") =
        JSONObject().put("id", id).put("name", name).put("host", host).put("port", 9331)

    @Test fun discoveryTakesOnlyAnUnambiguousServer() {
        assertTrue(LanSettings.pick(emptyList(), "") is LanChoice.None)
        assertEquals("a", ((LanSettings.pick(listOf(server("a")), "") as LanChoice.Auto).server).getString("id"))
        assertTrue(LanSettings.pick(listOf(server("a")), "a") is LanChoice.Auto)
        // A different single server than the saved one is a decision, not an automatic switch.
        assertTrue(LanSettings.pick(listOf(server("b")), "a") is LanChoice.Choose)
        assertTrue(LanSettings.pick(listOf(server("a"), server("b")), "a") is LanChoice.Choose)
        // Rows without an identity and duplicates are not choices.
        assertTrue(LanSettings.pick(listOf(server(""), server("a"), server("a")), "") is LanChoice.Auto)
        assertEquals("Home · 10.0.0.2", LanSettings.serverLabel(server("a")))
        assertEquals("Roon Server · 10.0.0.2", LanSettings.serverLabel(server("a", name = " ")))
    }

    @Test fun brokerIdBelongsToOneServer() {
        val base = LanDraft(roonServerID = "a", roonBrokerID = "ab".repeat(16))
        assertEquals("ab".repeat(16), LanSettings.brokerFor("a", base))
        assertEquals("", LanSettings.brokerFor("b", base))
    }

    @Test fun aListenerChangeNeverStartsDirectAccess() {
        val status = JSONObject("""{"state":"authorizing","direct":"available","directID":"current"}""")
        assertNull(status.directListenerRequest("profile-a"))
        for (state in listOf("connecting", "ready", "unavailable")) {
            status.put("direct", state)
            val request = requireNotNull(status.directListenerRequest("profile-a"))
            assertEquals("directRoonListener", request.getString("op"))
            assertEquals("current", request.getString("directID"))
            assertEquals("profile-a", request.getString("listener"))
            assertFalse(request.has("enabled"))
        }
        status.put("state", "connected")
        assertNull(status.directListenerRequest("profile-a"))
    }

    @Test fun directAccessIsOnlyForThePendingServer() {
        val status = JSONObject("""{"state":"authorizing","server":"Study","direct":"ready"}""")
        assertNull(status.directRoon())
        status.put("directID", "pending-1")
        assertEquals(DirectRoon.Ready, status.directRoon())
        assertEquals("Connected directly to Study.", LanSettings.roonHeadline(status, "DJ"))
        assertEquals("Connected directly to Roon", DiagnosticsModel.connectionLabel(status))
        status.put("state", "connected")
        assertNull(status.directRoon())
        assertEquals("Roon is connected to Study.", LanSettings.roonHeadline(status, "DJ"))
        status.put("state", "authorizing").put("direct", "unknown")
        assertNull(status.directRoon())
    }

    @Test fun roonStatusText() {
        val authorizing = JSONObject("""{"state":"authorizing","server":"Study","extension":"HiPhi DJ (Android)"}""")
        assertEquals("HiPhi DJ (Android)", LanSettings.extensionName(authorizing))
        assertEquals("In Roon on Study, open Settings → Extensions and tap Enable next to HiPhi DJ (Android).",
            LanSettings.roonHeadline(authorizing, "HiPhi DJ (Android)"))
        assertEquals("HiPhi DJ (Android)", LanSettings.extensionName(JSONObject().put("extension", JSONObject.NULL)))
        assertEquals("Roon is connected.", LanSettings.roonHeadline(JSONObject("""{"state":"connected","server":null}"""), "x"))
        assertEquals("Checking the Roon connection…", LanSettings.roonHeadline(JSONObject(), "x"))
        assertEquals("", LanSettings.libraryText("disabled", "x"))
        assertTrue(LanSettings.libraryText("pairing", "HiPhi DJ").endsWith("enable HiPhi DJ."))
    }
}

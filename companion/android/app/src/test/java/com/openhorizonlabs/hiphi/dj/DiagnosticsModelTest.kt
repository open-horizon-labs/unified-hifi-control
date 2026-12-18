package com.openhorizonlabs.hiphi.dj

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DiagnosticsModelTest {
    @Test fun connectionAndLibraryHaveReadableLabels() {
        assertEquals("Waiting for approval in Roon", DiagnosticsModel.connectionLabel(JSONObject().put("state", "authorizing")))
        assertEquals("No Roon connection", DiagnosticsModel.connectionLabel(null))
        assertEquals("No Roon connection", DiagnosticsModel.connectionLabel(JSONObject().put("state", JSONObject.NULL)))
        assertTrue(DiagnosticsModel.libraryLabel("pairing").contains("extension"))
        assertEquals("Roon library status unknown", DiagnosticsModel.libraryLabel("???"))
    }

    @Test fun roomSummaryListsOnlyRealAbilities() {
        assertEquals(listOf("No room chosen"), DiagnosticsModel.roomLines(null))
        val lines = DiagnosticsModel.roomLines(JSONObject().put("name", "Den").put("provider", JSONObject.NULL).put("canSeek", true))
        assertEquals("Source: unknown", lines[0])
        assertEquals("Can: seek", lines[2])
        assertEquals("No additional controls reported", DiagnosticsModel.roomLines(JSONObject().put("name", "x"))[2])
    }

    @Test fun reportDoesNotExportNamesAddressesOrRawPlayerFields() {
        val connection = obj("state" to "connected", "server" to "Private server")
        val room = obj("name" to "Private room", "id" to "roon:secret-room", "provider" to "Roon provider payload",
            "state" to "Provider failure body", "host" to "secret.local", "canSeek" to true,
            "current" to obj("title" to "Private track"))
        val report = DiagnosticsModel.report(connection, "ready", room, ModelChoice.Sol, false, true, listOf("Cover unavailable"))
        for (excluded in listOf("Private", "secret-room", "secret.local", "payload", "failure body")) {
            assertFalse(excluded, report.contains(excluded))
        }
        assertTrue(report.contains("Connected to Roon"))
        assertTrue(report.contains("Can: seek"))
        assertTrue(report.contains("Cover unavailable"))
    }
}

package com.openhorizonlabs.hiphi.dj

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class LanLinksTest {
    private fun room(id: String, name: String = id, target: Any? = null) =
        JSONObject().put("id", id).put("name", name).apply { if (target != null) put("hqpTarget", target) }

    private val inventory = JSONObject(
        """{"devices":[{"device_id":"d1","name":"Front","model":"SR6008"},{"device_id":"d2","name":"Rear","model":"X"},
            {"device_id":"","name":"nameless"},{"device_id":null,"name":"x"}],
           "links":[{"zone_id":"z1","device_id":"d1"},{"zone_id":"z2","device_id":"d1","zone_name":"Kitchen"},
            {"zone_id":"z3","device_id":"d1","zone_name":null}]}""",
    )

    @Test fun inventoryIgnoresRowsWithoutAnIdentity() {
        assertEquals(listOf("d1", "d2"), LanAmplifiers.devices(inventory).map { it.id })
        assertTrue(LanAmplifiers.devices(null).isEmpty())
        assertTrue(LanAmplifiers.devices(JSONObject()).isEmpty())
    }

    @Test fun linkIsFoundForTheRoomOnly() {
        assertEquals("d1", LanAmplifiers.linked(inventory, "z1"))
        assertEquals("", LanAmplifiers.linked(inventory, "z9"))
        assertEquals("", LanAmplifiers.linked(inventory, ""))
        assertEquals("", LanAmplifiers.linked(null, "z1"))
    }

    @Test fun otherRoomsUseTheirNames() {
        val rooms = listOf(room("z3", "Study"))
        assertEquals(listOf("Kitchen", "Study"), LanAmplifiers.elsewhere(inventory, "d1", "z1", rooms))
        assertEquals(listOf("another room"), LanAmplifiers.elsewhere(inventory, "d1", "z1", emptyList()).drop(1))
        assertTrue(LanAmplifiers.elsewhere(inventory, "d2", "z1", rooms).isEmpty())
    }

    @Test fun amplifierEditRefusesChangedRoomLinkOrDevice() {
        val link = LanAmplifierEdit("z1", "d1", "d2")
        assertEquals(listOf("room" to "z1", "device" to "d2"), LanAmplifiers.linkFields(link, "z1", inventory))
        assertNull(LanAmplifiers.linkFields(link, "z2", inventory))
        val missingDevice = JSONObject(inventory.toString()).apply { getJSONArray("devices").remove(1) }
        val changedLink = JSONObject(inventory.toString()).apply {
            getJSONArray("links").getJSONObject(0).put("device_id", "d3")
        }
        assertNull(LanAmplifiers.linkFields(link, "z1", missingDevice))
        assertNull(LanAmplifiers.linkFields(link, "z1", changedLink))
        val unlink = link.copy(deviceId = null)
        assertNull(LanAmplifiers.linkFields(unlink, "z1", changedLink))
        assertEquals(listOf("room" to "z1", "device" to JSONObject.NULL),
            LanAmplifiers.linkFields(unlink, "z1", missingDevice))
    }

    @Test fun hqpStatesComeOnlyFromTheRoomsProjection() {
        val direct = room("hqplayer:phone-1", target = "hqplayer:phone-1")
        val other = room("hqplayer:server", target = null)
        assertEquals(LanHqp.NoRoom, LanHqpPairing.state(null, listOf(direct)))
        assertEquals(LanHqp.NoRoom, LanHqpPairing.state(JSONObject(), listOf(direct)))
        assertEquals(LanHqp.Direct, LanHqpPairing.state(direct, listOf(direct)))
        assertEquals(LanHqp.Available("hqplayer:phone-1"), LanHqpPairing.state(room("roon:z"), listOf(other, direct)))
        assertEquals(LanHqp.Waiting, LanHqpPairing.state(room("roon:z"), listOf(other)))
        assertEquals(LanHqp.Paired("hqplayer:phone-1"), LanHqpPairing.state(room("roon:z", target = "hqplayer:phone-1"), listOf(direct)))
        // JSON null is not a target.
        assertEquals(LanHqp.Available("hqplayer:phone-1"), LanHqpPairing.state(room("roon:z", target = JSONObject.NULL), listOf(direct)))
    }

    @Test fun pairingFieldsDistinguishPairFromUnpair() {
        val pair = LanHqpPairing.fields(LanHqp.Available("hqplayer:p"), "roon:z", LanHqp.Available("hqplayer:p"), "roon:z")!!
        assertEquals(listOf("room" to "roon:z", "target" to JSONObject.NULL, "instance" to "hqplayer:p"), pair)
        val unpair = LanHqpPairing.fields(LanHqp.Paired("hqplayer:p"), "roon:z", LanHqp.Paired("hqplayer:p"), "roon:z")!!
        assertEquals(listOf("room" to "roon:z", "target" to "hqplayer:p", "instance" to JSONObject.NULL), unpair)
    }

    @Test fun staleHqpButtonsDoNothing() {
        val shown = LanHqp.Paired("hqplayer:a")
        assertNull(LanHqpPairing.fields(shown, "roon:z", shown, "roon:other"))
        assertNull(LanHqpPairing.fields(shown, "roon:z", LanHqp.Paired("hqplayer:b"), "roon:z"))
        assertNull(LanHqpPairing.fields(shown, "roon:z", LanHqp.Waiting, "roon:z"))
        assertNull(LanHqpPairing.fields(LanHqp.Direct, "hqplayer:p", LanHqp.Direct, "hqplayer:p"))
        assertNull(LanHqpPairing.fields(LanHqp.Available("i"), "", LanHqp.Available("i"), ""))
    }
}

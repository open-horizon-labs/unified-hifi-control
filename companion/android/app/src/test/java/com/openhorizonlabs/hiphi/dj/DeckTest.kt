package com.openhorizonlabs.hiphi.dj

import org.junit.Assert.assertEquals
import org.junit.Test

class DeckTest {
    @Test fun aDisplayMaskSplitsOnlySpannedWindowsAtTheActualOcclusion() {
        val gap = Hinge(true, 1344, 1410)
        assertEquals(gap, gap.inWindow(0, 2754))
        assertEquals(null, gap.inWindow(0, 1344))
        assertEquals(null, gap.inWindow(1410, 1344))
        assertEquals(Hinge(false, 1244, 1310), gap.copy(vertical = false).inWindow(100, 2300))
        assertEquals(null, Hinge(true, 1377, 1377).inWindow(0, 2754))
    }

    @Test fun positionAdvancesOnlyWhilePlayingAndStaysInTrack() {
        assertEquals(70.0, playbackPosition(60.0, true, 10.0, 200.0), 0.0)
        assertEquals(60.0, playbackPosition(60.0, false, 10.0, 200.0), 0.0)
        assertEquals(200.0, playbackPosition(195.0, true, 30.0, 200.0), 0.0)
        assertEquals(5.0, playbackPosition(5.0, true, -3.0, 200.0), 0.0)
    }

    @Test fun volumeSnapsToDeviceStepsWithinRange() {
        assertEquals(-30.5, snapVolume(-30.4, -64.0, 0.0, 0.5), 1e-9)
        assertEquals(0.0, snapVolume(3.0, -64.0, 0.0, 0.5), 0.0)
        assertEquals(-64.0, snapVolume(-80.0, -64.0, 0.0, 0.5), 0.0)
        assertEquals(10.0, snapVolume(9.6, 0.0, 100.0, 5.0), 0.0)
    }

    @Test fun volumeTextUsesScaleUnitsAndTrimsZeros() {
        assertEquals("-12.5 dB", volumeText(-12.5, "decibel"))
        assertEquals("40%", volumeText(40.0, "percentage"))
        assertEquals("7", volumeText(7.0, "number"))
        assertEquals("0.33", volumeText(0.3333, ""))
    }

    @Test fun sliderFloatRoundingCannotSeekPastEndOfTrack() {
        val duration = 300.999999
        assertEquals(300, RecordModel.seekTarget(duration.toFloat().toDouble(), duration))
    }
}

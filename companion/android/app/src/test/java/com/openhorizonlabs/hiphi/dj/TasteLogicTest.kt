package com.openhorizonlabs.hiphi.dj

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TasteLogicTest {
    @Test
    fun editsOnlyOwnLabelsAndKeepFreeFormNotes() {
        val profile = "Loves quiet mornings. Styles: anything\n- Styles: Jazz\nNo vocals before 9"
        val added = toggleTaste(profile, TasteQuestion.Styles, "Folk")
        assertEquals("Loves quiet mornings. Styles: anything\n- Styles: Jazz; Folk\nNo vocals before 9", added)
        val removed = toggleTaste(toggleTaste(added, TasteQuestion.Styles, "jazz"), TasteQuestion.Styles, "Folk")
        assertEquals("Loves quiet mornings. Styles: anything\nNo vocals before 9", removed)
        assertEquals("- Artists: Sade", toggleTaste("", TasteQuestion.Artists, "Sade"))
    }

    @Test
    fun everyLabelledLineCountsLikeTheEngineAndEditsMergeThem() {
        val split = "- Styles: Jazz\nnote\n  - Styles: Rock"
        assertEquals(listOf("Jazz", "Rock"), tasteValues(split, TasteQuestion.Styles))
        // Removing a style must not leave it in a second line the engine would still read.
        assertEquals("- Styles: Jazz\nnote", toggleTaste(split, TasteQuestion.Styles, "Rock"))
        // Values are separated by "; " exactly, as the engine splits them.
        assertEquals(listOf("Rock;Pop"), tasteValues("- Styles: Rock;Pop", TasteQuestion.Styles))
    }

    @Test
    fun discoveryKeepsOneAnswer() {
        val first = toggleTaste("", TasteQuestion.Discovery, discoveryChoices[0])
        val second = toggleTaste(first, TasteQuestion.Discovery, discoveryChoices[3])
        assertEquals(listOf(discoveryChoices[3]), tasteValues(second, TasteQuestion.Discovery))
        assertNull(addTaste(second, TasteQuestion.Discovery, "Anything", discoveryChoices))
    }

    @Test
    fun typedAnswersCannotSmuggleSeparatorsAndMatchOfferedSpelling() {
        assertNull(addTaste("", TasteQuestion.Artists, "Sade; Prince", emptyList()))
        assertNull(addTaste("", TasteQuestion.Artists, "   ", emptyList()))
        assertEquals("- Artists: Björk", addTaste("", TasteQuestion.Artists, "  björk ", listOf("Björk")))
        assertEquals("- Artists: Björk", addTaste("- Artists: Björk", TasteQuestion.Artists, "BJÖRK", emptyList()))
    }

    @Test
    fun allRoomArtistsAndExamplesRemainSelectableAfterTheFirstScreen() {
        val room = listOf("Joni Mitchell", "joni mitchell", "  Sade  ", "A; B") + (1..40).map { "Artist $it" }
        val choices = tasteChoices("- Artists: Previous favorite", TasteQuestion.Artists, room, null)
        assertEquals(listOf("Joni Mitchell", "Sade"), choices.take(2))
        assertEquals(1, choices.count { it.equals("Joni Mitchell", ignoreCase = true) })
        assertTrue(choices.indexOf("Artist 40") in 2 until choices.indexOf("Miles Davis"))
        assertTrue("Astrud Gilberto" in choices)
        assertTrue("Previous favorite" in choices)
        assertEquals(listOf("Miles Davis", "Nina Simone", "Bill Evans", "Nubya Garcia"),
            artistSuggestions(listOf("jazz"), emptyList()))
    }

    @Test
    fun savedAnswersStayOfferedAndTheCurrentSongCanBeAvoided() {
        val choices = tasteChoices("- Avoid unless requested: Bagpipes", TasteQuestion.Avoid, emptyList(), "Blue" to "Joni Mitchell")
        assertEquals(listOf("Blue by Joni Mitchell", "Bagpipes"), choices.takeLast(2))
        assertEquals(avoidChoices, tasteChoices("", TasteQuestion.Avoid, emptyList(), "" to "Joni Mitchell"))
    }

    @Test
    fun notesAndDiscoveryNeedAModelButStructuredTasteDoesNot() {
        val notes = "Just notes\n- Discovery: Mostly familiar songs"
        assertEquals("", tasteStarter(notes, withModel = false))
        assertEquals("Start an ongoing set based on my listening profile.", tasteStarter(notes, withModel = true))
        assertEquals("Start an ongoing set based on my listening profile.",
            tasteStarter("- Avoid unless requested: Remixes", withModel = false))
    }
}

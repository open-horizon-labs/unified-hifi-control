package com.openhorizonlabs.hiphi.dj

import android.content.Intent
import android.graphics.Bitmap
import androidx.lifecycle.Lifecycle
import io.github.muness.roonpackager.core.RoonPolicy
import io.github.muness.roonpackager.core.PackProgress
import io.github.muness.roonpackager.core.Catalogue
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.test.platform.app.InstrumentationRegistry
import androidx.window.layout.FoldingFeature
import androidx.window.testing.layout.FoldingFeature as testHinge
import androidx.window.testing.layout.TestWindowLayoutInfo
import androidx.window.testing.layout.WindowLayoutInfoPublisherRule
import java.io.File
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.RuleChain

class BridgeSetupTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()

    @Test fun playersOffersPrivateSetup() {
        val activity = ui.activity
        val intent = Intent().setClassName(activity, "com.openhorizonlabs.hiphi.dj.BridgeSetupActivity")
        val component = activity.packageManager.resolveActivity(intent, 0)?.activityInfo
        assertNotNull("This build has no Bridge setup", component)
        assertFalse(component!!.exported)
        ui.runOnIdle { androidx.lifecycle.ViewModelProvider(activity)[DJSession::class.java].open(Page.Players) }
        ui.onNodeWithText("HiPhi Endpoint").performScrollTo().assertIsDisplayed().assertHasClickAction()
        if (InstrumentationRegistry.getArguments().getString("duo") == "true") {
            val menu = ui.onNodeWithContentDescription("More options").fetchSemanticsNode().boundsInRoot
            val button = ui.onNodeWithText("HiPhi Endpoint").fetchSemanticsNode().boundsInRoot
            assertTrue(menu.right <= 1344 && button.left >= 1410)
        }
    }
}

/** Exercise first installs and upgrades on paired hardware without interacting with Android's installer. */
class EndpointPackageTest {
    @Test fun prepareAndVerifyOnDevice() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("packageEndpoint") == "true")
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val files = BridgeFiles(context)
        val previous = files.installed()
        files.prepare(PackProgress.NONE)
        val info = requireNotNull(context.packageManager.getPackageArchiveInfo(files.staged.path, 0))
        val app = requireNotNull(info.applicationInfo)
        app.sourceDir = files.staged.path
        app.publicSourceDir = app.sourceDir
        assertEquals("HiPhi Endpoint", app.loadLabel(context.packageManager).toString())
        assertEquals(previous?.lastUpdateTime, files.installed()?.lastUpdateTime)
    }
}

class BridgeDeviceTest {
    @get:Rule val ui = createAndroidComposeRule<BridgeSetupActivity>()
    private val args get() = InstrumentationRegistry.getArguments()

    private fun capture(name: String) {
        if (args.getString("capture") != "true") return
        val shot = ui.onRoot().captureToImage().asAndroidBitmap()
        File(ui.activity.cacheDir, "$name.png").outputStream().use { shot.compress(Bitmap.CompressFormat.PNG, 100, it) }
        shot.recycle()
    }

    @Test fun refusesAMirrorEvenWithAPinnedArchive() {
        val catalogue = ui.activity.assets.open("roon-packager/catalogue.json").use { Catalogue.read(it) }
        RoonPolicy.validate(catalogue)
        catalogue.byId("roon").vendorArchive.urlPattern = "https://example.org/builds/RoonBridge_linuxarmv8.tar.bz2"
        assertThrows(IllegalArgumentException::class.java) { RoonPolicy.validate(catalogue) }
    }

    /** Explicit hardware run only. Never confirm an Android permission or install from the test. */
    @Test fun prepareOnThisDevice() {
        assumeTrue(args.getString("prepareBridge") == "true")
        val files = BridgeFiles(ui.activity)
        val previous = files.installed()
        ui.waitUntil(20_000) { ui.onAllNodesWithText("Download and prepare").fetchSemanticsNodes().isNotEmpty() }
        ui.onNodeWithText("Read Roon’s installer guidance").performScrollTo().assertHasClickAction()
        capture("bridge-notice")
        ui.onNodeWithText("Download and prepare").performScrollTo().performClick()
        ui.activityRule.scenario.moveToState(Lifecycle.State.CREATED)
        ui.waitUntil(240_000) { packState.value !is PackState.Working }
        ui.activityRule.scenario.moveToState(Lifecycle.State.RESUMED)
        assertTrue("Preparation failed: ${packState.value}", files.staged.isFile)
        assertEquals(previous?.lastUpdateTime, files.installed()?.lastUpdateTime)
        ui.waitUntil(10_000) {
            ui.onAllNodesWithText("Verified and signed", substring = true).fetchSemanticsNodes().isNotEmpty()
        }
        capture("bridge-ready")
    }

    @Test fun exposesTheIndependentClientAfterReturningToDJ() {
        assumeTrue(args.getString("checkBridge") == "true")
        val files = BridgeFiles(ui.activity)
        val installed = requireNotNull(files.installed())
        assertEquals(files.endpoint.shell.versionName, installed.versionName)
        assertEquals("HiPhi Endpoint", installed.applicationInfo!!.loadLabel(ui.activity.packageManager).toString())
        ui.waitUntil(15_000) { ui.onAllNodesWithText("Stop player").fetchSemanticsNodes().isNotEmpty() }
        ui.onNodeWithText("USB DAC · direct").assertIsEnabled()
        ui.onNodeWithText("Android audio · system mixer").assertIsEnabled()
        if (args.getString("duo") == "true") {
            val player = ui.onNodeWithText("Stop player").assertIsDisplayed().fetchSemanticsNode().boundsInRoot
            val output = ui.onNodeWithText("USB DAC · direct").assertIsDisplayed().fetchSemanticsNode().boundsInRoot
            assertTrue(player.right <= 1344 && output.left >= 1410)
        }
        capture("bridge-running")
        ui.activityRule.scenario.moveToState(Lifecycle.State.CREATED)
        assertTrue(LocalEndpoint.read().running)
    }
}

class EndpointPostureTest {
    private val layouts = WindowLayoutInfoPublisherRule()
    private val ui = createAndroidComposeRule<BridgeSetupActivity>()
    @get:Rule val rules: RuleChain = RuleChain.outerRule(layouts).around(ui)

    @Test fun tabletopAndCompactKeepTheSamePlayerAndAllOutputsReachable() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("simulateTabletop") == "true")
        val player = ui.onNodeWithText("Stop player")
        val output = ui.onNodeWithText("USB DAC · direct")
        ui.waitUntil(15_000) { ui.onAllNodesWithText("Stop player").fetchSemanticsNodes().isNotEmpty() }
        val fold = testHinge(ui.activity, size = 66, state = FoldingFeature.State.FLAT,
            orientation = FoldingFeature.Orientation.HORIZONTAL)
        layouts.overrideWindowLayoutInfo(TestWindowLayoutInfo(listOf(fold)))
        ui.waitForIdle()
        output.performScrollTo().assertIsDisplayed()
        assertTrue(player.assertIsDisplayed().fetchSemanticsNode().boundsInRoot.bottom <= fold.bounds.top)
        assertTrue(output.fetchSemanticsNode().boundsInRoot.top >= fold.bounds.bottom)
        ui.onNodeWithText("Android audio · system mixer").performScrollTo().assertIsDisplayed()
        layouts.overrideWindowLayoutInfo(TestWindowLayoutInfo(emptyList()))
        ui.waitForIdle()
        player.performScrollTo().assertIsDisplayed()
        output.performScrollTo().assertIsDisplayed()
        assertEquals(player.fetchSemanticsNode().boundsInRoot.left, output.fetchSemanticsNode().boundsInRoot.left, 1f)
    }
}

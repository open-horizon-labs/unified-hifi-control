package com.openhorizonlabs.hiphi.dj

import io.github.muness.roonpackager.core.Downloader
import io.github.muness.roonpackager.core.PackProgress
import io.github.muness.roonpackager.core.Sha256
import io.github.muness.roonpackager.core.SigningKey
import java.io.File
import java.io.IOException
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class BridgeInstallTest {
    @get:Rule val dir = TemporaryFolder()

    @Test fun rejectsChangedDownloadsWithoutAskingTheListenerToTrustANewHash() {
        val source = dir.newFile().apply { writeText("verified") }
        val pin = Sha256.of(source)
        source.writeText("unrecognised replacement")
        val failure = assertThrows(IOException::class.java) {
            Downloader.fetch(source.path, pin, dir.newFile(), PackProgress.NONE)
        }
        assertTrue(packError(failure).contains("Nothing was installed"))
        assertFalse(packError(failure).contains(source.name))
    }

    @Test fun updatesUseTheSameSigningIdentityButAnotherInstallationDoesNot() {
        val key = File(dir.root, "bridge.p12")
        val first = SigningKey.loadOrCreate(key).certificateSha256()
        assertEquals(first, SigningKey.loadOrCreate(key).certificateSha256())
        assertNotEquals(first, SigningKey.loadOrCreate(File(dir.root, "other.p12")).certificateSha256())
    }
}

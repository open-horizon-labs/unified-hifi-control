package com.openhorizonlabs.hiphi.dj

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.os.Build
import android.os.IBinder
import io.github.muness.roonpackager.core.Catalogue
import io.github.muness.roonpackager.core.DownloadCache
import io.github.muness.roonpackager.core.PackProgress
import io.github.muness.roonpackager.core.PackRun
import io.github.muness.roonpackager.core.RoonPolicy
import io.github.muness.roonpackager.core.Sha256
import io.github.muness.roonpackager.core.SigningKey
import java.io.File
import java.io.IOException
import java.security.GeneralSecurityException
import kotlin.concurrent.thread
import kotlinx.coroutines.flow.MutableStateFlow

internal const val BRIDGE_PACKAGE = "io.github.muness.roonbridge"
internal const val INSTALL_PREPARED = "com.openhorizonlabs.hiphi.dj.INSTALL_PREPARED"
private const val CHANNEL = "roon-bridge-setup"
private const val NOTIFICATION = 977

internal sealed interface PackState {
    data object Idle : PackState
    data class Working(val step: String, val percent: Int? = null) : PackState
    data class Confirm(val intent: Intent) : PackState
    data class Failed(val reason: String) : PackState
    data object Installed : PackState
}

internal val packState = MutableStateFlow<PackState>(PackState.Idle)

internal class BridgeFiles(private val context: Context) {
    private val catalogue = context.assets.open("roon-packager/catalogue.json").use { RoonPolicy.validate(Catalogue.read(it)) }
    // Validate the upstream policy before substituting our own vendor-free host.
    // PackRun verifies the local file against the digest inside DJ's signed assets.
    val endpoint: Catalogue.Endpoint = catalogue.byId("roon").apply {
        shell.sha256 = assetText("endpoint.sha256")
        shell.versionName = assetText("endpoint.version")
    }
    private fun assetText(name: String) = context.assets.open("roon-packager/$name").bufferedReader().use { it.readText() }
    private val key = File(context.noBackupFilesDir, "roon-bridge.p12")
    private val directory = File(context.cacheDir, "roon-bridge")
    val staged = File(directory, "${endpoint.shell.sha256}-${endpoint.vendorArchiveSha256()}.apk")
    private val pm = context.packageManager

    init {
        require(endpoint.endpointDiagnosticsPort == 48620)
    }

    @Suppress("DEPRECATION")
    private val flags = if (Build.VERSION.SDK_INT >= 28) PackageManager.GET_SIGNING_CERTIFICATES else PackageManager.GET_SIGNATURES

    @Suppress("DEPRECATION")
    private fun verify(info: PackageInfo) {
        val signatures = if (Build.VERSION.SDK_INT >= 28) info.signingInfo?.apkContentsSigners else info.signatures
        val signer = signatures?.singleOrNull()
        if (info.packageName != BRIDGE_PACKAGE || signer == null || !key.isFile || !SigningKey.passwordFile(key).isFile ||
            Sha256.of(signer.toByteArray()) != SigningKey.loadOrCreate(key).certificateSha256()) {
            throw IOException("This player uses a different signing key. Manage it with its original installer.")
        }
    }

    fun installed(): PackageInfo? = try {
        pm.getPackageInfo(BRIDGE_PACKAGE, flags).also { verify(it) }
    } catch (_: PackageManager.NameNotFoundException) {
        null
    }

    private fun candidate(file: File): PackageInfo {
        val info = pm.getPackageArchiveInfo(file.absolutePath, flags)
            ?: throw IOException("Android couldn’t verify the prepared app. Download it again.")
        verify(info)
        check(info.versionName == endpoint.shell.versionName)
        return info
    }

    fun prepare(progress: PackProgress) {
        installed() // Never replace a key left by another installer, even after a DJ reinstall.
        if (key.isFile != SigningKey.passwordFile(key).isFile) throw IOException("The HiPhi Endpoint signing key is incomplete. Restore DJ’s original app data.")
        val work = File(directory, "work")
        val downloads = DownloadCache(File(directory, "downloads"))
        val shell = File(directory, "endpoint.apk")
        val hash = endpoint.vendorArchiveSha256()
        // The vendor URL is a moving target. Do not silently reuse an older, once-valid build.
        downloads.delete(hash)
        check(!downloads.fileFor(hash).exists())
        try {
            context.assets.open("roon-packager/endpoint.apk").use { input ->
                shell.outputStream().use { input.copyTo(it) }
            }
            endpoint.shell.url = shell.absolutePath
            val packed = PackRun(endpoint, work, downloads, key, 26, progress).run()
            candidate(packed.signedApk)
            if (!packed.signedApk.renameTo(staged)) throw IOException("Couldn’t save HiPhi Endpoint. Check free space and try again.")
            downloads.evictUnreferenced(catalogue.referencedHashes())
            directory.listFiles()?.forEach { if (it != staged && it.extension == "apk") it.delete() }
        } finally {
            shell.delete()
            downloads.delete(hash)
            work.deleteRecursively()
        }
    }

    @Suppress("DEPRECATION")
    fun install() {
        val current = installed()
        val next = candidate(staged)
        if (current != null && current.versionCode > next.versionCode) throw IOException("A newer HiPhi Endpoint is already installed.")
        val installer = pm.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
            setAppPackageName(BRIDGE_PACKAGE)
            setSize(staged.length())
            if (Build.VERSION.SDK_INT >= 31) setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_REQUIRED)
        }
        val id = installer.createSession(params)
        var submitted = false
        try {
            installer.openSession(id).use { session ->
                session.openWrite("base.apk", 0, staged.length()).use { out ->
                    staged.inputStream().use { it.copyTo(out, 256 * 1024) }
                    session.fsync(out)
                }
                val result = Intent(context, BridgeInstallResult::class.java)
                val callback = PendingIntent.getBroadcast(context, id, result, PendingIntent.FLAG_MUTABLE)
                session.commit(callback.intentSender)
                submitted = true
            }
        } finally {
            if (!submitted) installer.abandonSession(id)
        }
    }
}

internal fun packError(e: Exception): String = when {
    e is GeneralSecurityException -> "Couldn’t verify the HiPhi Endpoint signing key. Keep DJ’s app data and retry."
    e.message?.contains("expected sha256") == true -> "The download changed. Nothing was installed. Update HiPhi DJ before trying again."
    e is IOException && e.message?.startsWith("the server answered HTTP") == true -> "The download server returned ${e.message?.substringAfter("answered ")?.substringBefore(" for")}. Try again later."
    e is IOException -> e.message ?: "Couldn’t prepare HiPhi Endpoint. Check Wi-Fi and free space."
    else -> "Couldn’t prepare HiPhi Endpoint. Check free space and update HiPhi DJ."
}

class BridgePackService : Service(), PackProgress {
    private var active = false
    private var label = "Preparing HiPhi Endpoint"
    private val notifications by lazy { requireNotNull(getSystemService(NotificationManager::class.java)) }
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (active) return START_NOT_STICKY
        active = true
        notifications.createNotificationChannel(NotificationChannel(CHANNEL, "HiPhi Endpoint setup", NotificationManager.IMPORTANCE_LOW))
        startForeground(NOTIFICATION, notification())
        thread(name = "bridge-setup") {
            try {
                val files = BridgeFiles(this)
                if (intent?.action == INSTALL_PREPARED) files.install()
                else {
                    files.prepare(this)
                    packState.value = PackState.Idle
                }
            } catch (e: Exception) {
                packState.value = PackState.Failed(packError(e))
            } finally {
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
        }
        return START_NOT_STICKY
    }

    private fun notification() = Notification.Builder(this, CHANNEL)
        .setSmallIcon(android.R.drawable.stat_sys_download).setContentTitle("HiPhi Endpoint").setContentText(label)
        .setContentIntent(PendingIntent.getActivity(this, 0, Intent(this, BridgeSetupActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP), PendingIntent.FLAG_IMMUTABLE))
        .setOnlyAlertOnce(true).setOngoing(true).build()

    override fun step(step: PackProgress.Step, detail: String?) {
        label = when (step) {
            PackProgress.Step.DOWNLOADING_SHELL -> "Checking HiPhi Endpoint"
            PackProgress.Step.DOWNLOADING_VENDOR -> if (detail?.startsWith("https://snapshot.debian.org/") == true)
                "Downloading Linux libraries" else "Downloading Roon Bridge"
            else -> step.label.replaceFirstChar { it.uppercase() }
        }
        packState.value = PackState.Working(label)
        notifications.notify(NOTIFICATION, notification())
    }

    override fun bytes(done: Long, total: Long) {
        if (total > 0) packState.value = PackState.Working(label, (done * 100 / total).toInt().coerceIn(0, 100))
    }

    override fun note(line: String?) = Unit // Never log private file paths or signing details.
}

class BridgeInstallResult : BroadcastReceiver() {
    @Suppress("DEPRECATION")
    override fun onReceive(context: Context, intent: Intent) {
        packState.value = when (intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> intent.getParcelableExtra<Intent>(Intent.EXTRA_INTENT)
                ?.let { PackState.Confirm(it) } ?: PackState.Failed("Android didn’t provide an install prompt. Try again.")
            PackageInstaller.STATUS_SUCCESS -> PackState.Installed
            PackageInstaller.STATUS_FAILURE_ABORTED -> PackState.Failed("Installation canceled. The prepared app is still on this device.")
            PackageInstaller.STATUS_FAILURE_STORAGE -> PackState.Failed("Not enough space. Free up storage and try again.")
            PackageInstaller.STATUS_FAILURE_BLOCKED -> PackState.Failed("Android blocked this installation. Check permissions for HiPhi DJ.")
            else -> PackState.Failed("Android couldn’t install HiPhi Endpoint. Check the installed version and try again.")
        }
    }
}

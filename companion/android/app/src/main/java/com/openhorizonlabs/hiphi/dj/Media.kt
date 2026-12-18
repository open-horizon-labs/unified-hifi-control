package com.openhorizonlabs.hiphi.dj

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.graphics.BitmapFactory
import android.media.MediaRouter2
import android.os.Build
import android.provider.Settings
import android.speech.RecognizerIntent
import android.util.Base64
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Album
import androidx.compose.material.icons.filled.Mic
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject

// Decode close to the displayed size. A high-resolution cover can be tiny on the wire.
private fun cover(text: String): ImageBitmap? {
    val bytes = Base64.decode(text, Base64.DEFAULT)
    val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)
    if (options.outWidth <= 0 || options.outHeight <= 0) return null
    options.inJustDecodeBounds = false
    options.inSampleSize = 1
    while (maxOf(options.outWidth, options.outHeight) / options.inSampleSize > 2048) options.inSampleSize *= 2
    return BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)?.asImageBitmap()
}

@Composable
fun Art(track: JSONObject?, dj: DJSession, modifier: Modifier = Modifier) {
    val token = track?.str("artworkKey").orEmpty()
    val room = dj.roomId
    var image by remember(room, token) { mutableStateOf<ImageBitmap?>(null) }
    LaunchedEffect(dj.epoch, room, token) {
        if (token.isEmpty() || room.isEmpty() || image != null) return@LaunchedEffect
        try {
            val data = dj.call("artwork", "room" to room, "key" to token) as? String ?: return@LaunchedEffect
            image = withContext(Dispatchers.Default) { cover(data) }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            dj.log("Cover unavailable")
        }
    }
    Surface(modifier, color = MaterialTheme.colorScheme.surfaceContainerHigh) {
        val bitmap = image
        if (bitmap != null) Image(bitmap, "Album cover", Modifier.fillMaxSize(), contentScale = ContentScale.Fit)
        else Box(contentAlignment = Alignment.Center) {
            Icon(Icons.Filled.Album, "Album cover unavailable", Modifier.size(52.dp), tint = MaterialTheme.colorScheme.outline)
        }
    }
}

/** Android's recognizer owns microphone access. A result only fills the field; never auto-send. */
@Composable
fun Dictate(onResult: (String) -> Unit) {
    val context = LocalContext.current
    fun notice(text: String) = Toast.makeText(context, text, Toast.LENGTH_LONG).show()
    val launcher = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        if (result.resultCode == Activity.RESULT_OK) {
            val text = result.data?.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS)?.firstOrNull()?.trim()
            if (!text.isNullOrEmpty()) onResult(text) else notice("No speech detected. Try again or type your request.")
        }
    }
    IconButton({
        val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH)
            .putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
            .putExtra(RecognizerIntent.EXTRA_PREFER_OFFLINE, true)
        try {
            launcher.launch(intent)
        } catch (_: ActivityNotFoundException) {
            notice("No speech recognizer installed. Type your request instead.")
        } catch (_: SecurityException) {
            notice("Allow microphone access in your speech app or type your request.")
        }
    }) { Icon(Icons.Filled.Mic, "Dictate with Android") }
}

@Composable
fun OutputPicker() {
    val context = LocalContext.current
    TextButton({
        if (Build.VERSION.SDK_INT >= 34 && MediaRouter2.getInstance(context).showSystemOutputSwitcher()) return@TextButton
        try {
            context.startActivity(Intent(Settings.ACTION_BLUETOOTH_SETTINGS))
        } catch (_: ActivityNotFoundException) {
            Toast.makeText(context, "Choose an output in Android settings.", Toast.LENGTH_LONG).show()
        }
    }) { Text(if (Build.VERSION.SDK_INT >= 34) "This device’s audio output" else "Bluetooth settings") }
}

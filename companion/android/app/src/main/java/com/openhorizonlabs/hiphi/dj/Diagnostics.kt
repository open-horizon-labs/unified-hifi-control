package com.openhorizonlabs.hiphi.dj

import android.content.Intent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp

/** Plain-language health of the connection, room, library and model, plus the app's sanitized activity notes. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun Diagnostics(dj: DJSession) {
    val context = LocalContext.current
    val connection = DiagnosticsModel.connectionLabel(dj.connection)
    val library = DiagnosticsModel.libraryLabel(dj.libraryStatus)
    val room = DiagnosticsModel.roomLines(dj.room)
    val model = "${dj.models.label} · ${dj.models.status}"
    val logs = dj.logs

    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(16.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        item { Section("Status") }
        item {
            SelectionContainer {
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text(if (dj.running) "Engine running" else "Engine stopped")
                    Text(connection)
                    Text(library)
                    Text("Model: $model")
                }
            }
        }
        item { Section("Room") }
        item {
            SelectionContainer {
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    room.forEach { Text(it) }
                }
            }
        }
        item { Section("Recent activity") }
        if (logs.isEmpty()) {
            item { Hint("Connection and request notes will appear here.") }
        } else {
            items(logs) { line ->
                SelectionContainer {
                    Text(line, Modifier.fillMaxWidth(), style = MaterialTheme.typography.bodyMedium)
                }
            }
        }
        item {
            Hint("Share connection status and activity notes. Room names, addresses, credentials, prompts and provider replies aren’t included.")
        }
        item {
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(onClick = {
                    val text = DiagnosticsModel.report(
                        dj.connection, dj.libraryStatus, dj.room, dj.models.choice, dj.models.available, dj.running, dj.logs,
                    )
                    val send = Intent(Intent.ACTION_SEND).apply {
                        type = "text/plain"
                        putExtra(Intent.EXTRA_SUBJECT, "HiPhi DJ diagnostics")
                        putExtra(Intent.EXTRA_TEXT, text)
                    }
                    context.startActivity(Intent.createChooser(send, "Share diagnostics").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                }) { Text("Share diagnostics") }
                if (logs.isNotEmpty()) OutlinedButton(onClick = { dj.clearLogs() }) { Text("Clear") }
            }
        }
    }
}

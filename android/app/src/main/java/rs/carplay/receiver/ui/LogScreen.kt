package rs.carplay.receiver.ui

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.json.JSONArray
import org.json.JSONObject

/**
 * The receiver's recent log lines (also in logcat under the tag `carplay`), and what the phone
 * reports about itself while one is connected.
 */
@Composable
fun LogScreen(lines: List<String>, metadata: JSONObject?, onBack: () -> Unit, onClear: () -> Unit) {
    var reports by rememberSaveable { mutableStateOf(false) }
    val hasReports = sections(metadata).isNotEmpty()
    val showReports = reports && hasReports
    // The page's title, buttons and notes follow the app's language; the log and the phone's
    // reports stay in English.
    val log = words("android.log.title")
    val phoneReports = words("android.log.phone-reports")
    Column(Modifier.fillMaxSize()) {
        TopBar(title = if (showReports) phoneReports else log, onBack = onBack) {
            if (hasReports) {
                TopBarButton(if (showReports) log else phoneReports, onClick = { reports = !reports })
            }
            if (!showReports) TopBarButton(words("android.log.clear"), onClick = onClear)
        }
        if (showReports) {
            PhoneReports(metadata)
            return@Column
        }
        val state = rememberLazyListState()
        LaunchedEffect(lines.size) { if (lines.isNotEmpty()) state.scrollToItem(lines.size - 1) }
        if (lines.isEmpty()) {
            Note(words("android.log.empty"), Modifier.padding(horizontal = 24.dp))
        }
        // The selectable text is all that takes the D-pad focus here: Up and Down scroll.
        SelectionContainer(Modifier.dpadScroll(state)) {
            LazyColumn(state = state, modifier = Modifier.fillMaxSize().padding(horizontal = 24.dp)) {
                items(lines) { line ->
                    Text(
                        line,
                        fontFamily = FontFamily.Monospace,
                        fontSize = 14.sp,
                        lineHeight = 20.sp,
                        color = if (line.startsWith("E ") || line.startsWith("W ")) {
                            MaterialTheme.colorScheme.error
                        } else {
                            MaterialTheme.colorScheme.onSurface
                        },
                        modifier = Modifier.padding(vertical = 2.dp),
                    )
                }
            }
        }
    }
}

/** The sections of Rust's metadata document that are present, with their labels. */
private fun sections(metadata: JSONObject?): List<Pair<String, String>> = listOf(
    "phone" to "Phone",
    "nowPlaying" to "Now playing",
    "navigation" to "Navigation",
    "calls" to "Calls",
    "communications" to "Communications",
    "power" to "Power",
    "modes" to "Modes",
    "audio" to "Audio",
    "device" to "Device",
    "video" to "Video",
).filter { metadata?.has(it.first) == true }

/** What the phone reports (Rust's metadata document): a summary per section, then the raw JSON. */
@Composable
private fun PhoneReports(metadata: JSONObject?) {
    val sections = sections(metadata)
    val scroll = rememberScrollState()
    Column(Modifier.fillMaxSize().dpadScroll(scroll).verticalScroll(scroll)) {
        PageColumn {
            if (metadata == null || sections.isEmpty()) {
                Note(words("android.log.no-phone"))
                return@PageColumn
            }
            for ((key, label) in sections) {
                LabeledValue(label, summary(metadata.get(key)))
            }
            SectionTitle("Raw data")
            SelectionContainer {
                Text(
                    metadata.toString(2),
                    fontFamily = FontFamily.Monospace,
                    fontSize = 14.sp,
                    lineHeight = 20.sp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Gap(24)
        }
    }
}

/** A short one-line form of a JSON value. */
private fun summary(value: Any?): String = when (value) {
    is JSONObject -> value.keys().asSequence().take(6).joinToString(", ") { k -> "$k: ${summary(value.opt(k))}" }
        .let { if (value.length() > 6) "$it, …" else it }
    is JSONArray -> "${value.length()} item${if (value.length() == 1) "" else "s"}"
    null, JSONObject.NULL -> "none"
    is String -> if (value.length > 60) value.take(60) + "…" else value
    else -> value.toString()
}

package rs.carplay.receiver.ui

import android.content.pm.ApplicationInfo
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import rs.carplay.receiver.AppState
import rs.carplay.receiver.DeviceReport
import rs.carplay.receiver.Message
import rs.carplay.receiver.Run

/**
 * The app's own page, opened from "Device report" in the home screen's Settings: what this
 * device offers CarPlay (ABIs, network, Wi-Fi Direct,
 * decoders, microphone, Bluetooth, display), the version, the log, and in debug builds the
 * Developer overrides. Save writes the report to a text file and the log.
 */
@Composable
fun ReportScreen(running: Run, version: JSONObject, onLog: () -> Unit, onBack: () -> Unit) {
    val context = LocalContext.current
    var revision by remember { mutableIntStateOf(0) }
    val sections = remember(revision) { DeviceReport.collect(context) }
    var testing by remember { mutableStateOf(false) }
    var saved by remember { mutableStateOf<Message?>(null) }
    val scope = rememberCoroutineScope()
    val developer = remember { context.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0 }

    // The page's title, buttons and notes follow the app's language; the report itself (its
    // sections, rows and values) stays in English, as the log does, so it reads the same
    // whoever sends it.
    Column(Modifier.fillMaxSize()) {
        TopBar(title = words("settings.platform.device-report"), onBack = onBack) {
            TopBarButton(words("android.log.title"), onClick = onLog)
            TopBarButton(words("button.save")) {
                saved = runCatching { Message("android.report.saved", "path" to DeviceReport.save(context, sections).path) }
                    .getOrElse { Message("android.report.not-saved", "reason" to (it.message ?: it.toString())) }
                AppState.log("I device report:\n${DeviceReport.text(sections)}")
            }
        }
        // Its text takes the D-pad focus (readable), so a TV remote can scroll the whole page.
        Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState())) {
            PageColumn {
                Note(words("android.report.explanation"), Modifier.readable())
                saved?.let { Note(it.shown(), Modifier.padding(top = 4.dp).readable()) }
                SectionTitle("About", Modifier.readable())
                LabeledValue("Version", version.optString("version"), modifier = Modifier.readable())
                LabeledValue(
                    "MFi identity",
                    if (version.optString("identity") == "development") {
                        "Development (self-signed; iPhones refuse it)"
                    } else {
                        version.optString("identityDescription")
                    },
                    modifier = Modifier.readable(),
                )
                BigButton(
                    if (testing) words("android.report.testing-wifi-direct") else words("android.report.test-wifi-direct"),
                    {
                        testing = true
                        scope.launch {
                            withContext(Dispatchers.IO) { DeviceReport.testWifiDirect(context) }
                            testing = false
                            revision++
                        }
                    },
                    Modifier.padding(top = 16.dp, bottom = 8.dp),
                    enabled = !testing && running == Run.STOPPED,
                )
                Note(
                    if (running == Run.STOPPED) words("android.report.test-explanation") else words("android.report.test-when-stopped"),
                    Modifier.readable(),
                )
                for (section in sections) {
                    SectionTitle(section.title, Modifier.readable())
                    for ((label, value) in section.rows) LabeledValue(label, value, modifier = Modifier.readable())
                }
                if (developer) DeveloperSettings()
                Gap(32)
            }
        }
    }
}

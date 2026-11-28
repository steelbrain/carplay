package rs.carplay.receiver.ui

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.core.content.edit
import rs.carplay.receiver.LocalHotspot
import rs.carplay.receiver.Settings

/**
 * Overrides for testing, in debuggable builds only: the network type (TVs use the home network
 * and head units a Wi-Fi Direct group by themselves), the Wi-Fi Direct name and password, what
 * `/info` declares for input, and the detailed log. They apply when CarPlay next starts.
 */
@Composable
fun DeveloperSettings() {
    val context = LocalContext.current
    val prefs = remember { Settings.prefs(context) }
    var revision by remember { mutableIntStateOf(0) }
    val settings = remember(revision) { Settings.load(context) }
    fun save(change: android.content.SharedPreferences.Editor.() -> Unit) {
        prefs.edit { change() }
        revision++
    }
    SectionTitle("Developer")
    Note("In debug builds only. Changes apply when CarPlay next starts.")
    Gap(8)
    Text("Network", style = MaterialTheme.typography.bodyLarge)
    val modes = buildList {
        add(Settings.WIFI_SHARED to "Home network (the default on TVs)")
        add(Settings.WIFI_DIRECT to "Wi-Fi Direct group (the default elsewhere)")
        if (LocalHotspot.supported) add(Settings.WIFI_HOTSPOT to "Local-only hotspot (not yet tried with an iPhone)")
    }
    for ((wifiMode, text) in modes) {
        Choice(text, settings.wifiMode == wifiMode) { save { putString("wifiMode", wifiMode) } }
    }
    if (settings.wifiMode != Settings.WIFI_SHARED) {
        val hotspot = settings.wifiMode == Settings.WIFI_HOTSPOT && LocalHotspot.supported
        TextSetting(
            label = "Network name",
            value = settings.wifiName,
            problem = Settings.wifiNameProblem(settings.wifiName, if (hotspot) Settings.WIFI_HOTSPOT else Settings.WIFI_DIRECT),
        ) {
            save {
                putString("wifiName", it)
                putBoolean(Settings.WIFI_NAME_BY_HAND, true)
            }
        }
        BigButton(
            "Make from the receiver name",
            {
                // A Wi-Fi Direct name in either mode: a hotspot takes the receiver name itself
                // (Settings.load), and Wi-Fi Direct, chosen again later, needs its DIRECT- prefix.
                save {
                    putString("wifiName", Settings.generateWifiName(settings.name))
                    putBoolean(Settings.WIFI_NAME_BY_HAND, false)
                }
            },
            Modifier.padding(vertical = 4.dp),
        )
        TextSetting(
            label = "Password",
            value = settings.wifiPassphrase,
            problem = Settings.passphraseProblem(settings.wifiPassphrase),
            secret = true,
        ) { save { putString("wifiPassphrase", it) } }
        BigButton(
            "Generate a new password",
            { save { putString("wifiPassphrase", Settings.generatePassphrase()) } },
            Modifier.padding(vertical = 4.dp),
        )
    }
    Gap(8)
    Text("Input, as /info declares it", style = MaterialTheme.typography.bodyLarge)
    val inputs = listOf(
        Settings.INPUT_TOUCH to "Touchscreen (the default elsewhere)",
        Settings.INPUT_KNOB to "Knob first, touch as well (the default on TVs)",
        Settings.INPUT_KNOB_ONLY to "Knob only (CarPlay's list keyboard)",
    )
    for ((value, label) in inputs) {
        Choice(label, settings.inputMode == value) { save { putString("inputMode", value) } }
    }
    Gap(8)
    Text("Left and right", style = MaterialTheme.typography.bodyLarge)
    Choice("Turn the knob (the default)", settings.knobLayout == Settings.LAYOUT_ROTATE) {
        save { putString("knobLayout", Settings.LAYOUT_ROTATE) }
    }
    Choice("Tilt sideways; the channel keys turn", settings.knobLayout == Settings.LAYOUT_TILT) {
        save { putString("knobLayout", Settings.LAYOUT_TILT) }
    }
    Gap(8)
    SwitchSetting("Detailed log", settings.verboseLog) { save { putBoolean("verboseLog", it) } }
}

/** A radio choice: the whole 64 dp row selects it. */
@Composable
private fun Choice(label: String, selected: Boolean, onSelect: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().heightIn(min = Touch).focusRing(RoundedCornerShape(8.dp)).clickable(onClick = onSelect),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        RadioButton(selected = selected, onClick = onSelect)
        Text(label, style = MaterialTheme.typography.bodyLarge, modifier = Modifier.padding(start = 4.dp))
    }
}

@Composable
private fun SwitchSetting(label: String, checked: Boolean, onChange: (Boolean) -> Unit) {
    Row(
        Modifier.fillMaxWidth().heightIn(min = Touch).focusRing(RoundedCornerShape(8.dp)).clickable { onChange(!checked) },
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(label, style = MaterialTheme.typography.bodyLarge, modifier = Modifier.weight(1f).padding(end = 16.dp))
        Switch(checked = checked, onCheckedChange = onChange)
    }
}

/**
 * A text setting: a row the remote moves past, and OK or a tap opens the field with the
 * keyboard in a dialog. (A text field in the page takes the keyboard as soon as focus reaches
 * it on a TV, and the arrows then move through the keyboard instead of down the page.)
 */
@Composable
private fun TextSetting(
    label: String,
    value: String,
    problem: String? = null,
    secret: Boolean = false,
    onChange: (String) -> Unit,
) {
    var editing by remember { mutableStateOf(false) }
    Column(
        Modifier.fillMaxWidth().heightIn(min = Touch).focusRing(RoundedCornerShape(8.dp))
            .clickable { editing = true }.padding(horizontal = 12.dp, vertical = 8.dp),
    ) {
        Text(label, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Text(
            when {
                value.isEmpty() -> "Not set"
                secret -> "•".repeat(value.length.coerceAtMost(16))
                else -> value
            },
            style = MaterialTheme.typography.bodyLarge,
        )
        problem?.let { Text(it, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.error) }
    }
    if (editing) {
        var text by remember { mutableStateOf(value) }
        val focus = remember { FocusRequester() }
        AlertDialog(
            onDismissRequest = { editing = false },
            title = { Text(label) },
            text = {
                OutlinedTextField(
                    value = text,
                    onValueChange = { text = it },
                    singleLine = true,
                    textStyle = MaterialTheme.typography.bodyLarge,
                    keyboardOptions = KeyboardOptions(
                        keyboardType = if (secret) KeyboardType.Password else KeyboardType.Text,
                        imeAction = ImeAction.Done,
                    ),
                    keyboardActions = KeyboardActions(onDone = {
                        onChange(text)
                        editing = false
                    }),
                    modifier = Modifier.fillMaxWidth().focusRequester(focus).dpadLeaves(),
                )
                LaunchedEffect(Unit) { focus.requestFocus() }
            },
            confirmButton = {
                TextButton(onClick = {
                    onChange(text)
                    editing = false
                }, modifier = Modifier.heightIn(min = Touch).focusRing()) { Text("Save") }
            },
            dismissButton = {
                TextButton(onClick = { editing = false }, modifier = Modifier.heightIn(min = Touch).focusRing()) { Text("Cancel") }
            },
        )
    }
}

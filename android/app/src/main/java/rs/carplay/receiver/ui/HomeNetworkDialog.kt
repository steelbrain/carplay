package rs.carplay.receiver.ui

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import rs.carplay.receiver.SharedNetwork

/**
 * Home-network mode, after the iPhone did not share its network: the password Android cannot
 * give the app (asked once, Skip tries without it), and the network's name where Android hides
 * it.
 */
@Composable
fun HomeNetworkDialog(ask: SharedNetwork.Ask, onSave: (name: String, password: String) -> Unit, onSkip: (name: String) -> Unit) {
    var name by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    val known = ask.knownName
    AlertDialog(
        onDismissRequest = { onSkip(name) },
        title = {
            Text(
                when {
                    ask.name -> words("android.home-network.title")
                    known != null -> words("android.home-network.password-title-named", "network" to known)
                    else -> words("android.home-network.password-title")
                },
            )
        },
        text = {
            Column {
                if (ask.name) {
                    Text(
                        if (ask.ethernet) words("android.home-network.name-ethernet") else words("android.home-network.name-hidden"),
                        style = MaterialTheme.typography.bodyLarge,
                    )
                    OutlinedTextField(
                        value = name,
                        onValueChange = { name = it },
                        label = { Text(words("android.home-network.name-label")) },
                        singleLine = true,
                        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Next),
                        modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp).dpadLeaves(),
                    )
                }
                if (ask.password) {
                    Text(
                        if (known != null) {
                            words("android.home-network.password-named", "network" to known)
                        } else {
                            words("android.home-network.password")
                        },
                        style = MaterialTheme.typography.bodyLarge,
                    )
                    OutlinedTextField(
                        value = password,
                        onValueChange = { password = it },
                        label = { Text(words("android.home-network.password-label")) },
                        singleLine = true,
                        visualTransformation = PasswordVisualTransformation(),
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Done),
                        // The on-screen keyboard covers the buttons on a TV: Done saves.
                        keyboardActions = KeyboardActions(onDone = { onSave(name, password) }),
                        modifier = Modifier.fillMaxWidth().padding(top = 8.dp).dpadLeaves(),
                    )
                }
            }
        },
        confirmButton = {
            TextButton(onClick = { onSave(name, password) }, modifier = Modifier.heightIn(min = Touch).focusRing()) {
                Text(words("button.save"))
            }
        },
        dismissButton = {
            if (ask.password) {
                TextButton(onClick = { onSkip(name) }, modifier = Modifier.heightIn(min = Touch).focusRing()) {
                    Text(words("android.home-network.skip"))
                }
            }
        },
    )
}

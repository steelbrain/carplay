package rs.carplay.receiver.ui

import androidx.compose.foundation.border
import androidx.compose.foundation.focusable
import androidx.compose.foundation.gestures.ScrollableState
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusDirection
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.launch

/** The smallest touch target for anything the driver may press. */
val Touch: Dp = 64.dp

/**
 * A ring around the element while it has D-pad or keyboard focus, so a TV remote shows where it
 * is (Material's focus tint alone is too faint at a distance). Put it before the clickable.
 */
@Composable
fun Modifier.focusRing(shape: Shape = RoundedCornerShape(percent = 50)): Modifier {
    var focused by remember { mutableStateOf(false) }
    val ring = if (focused) Modifier.border(3.dp, MaterialTheme.colorScheme.onSurface, shape) else Modifier
    return this.onFocusChanged { focused = it.hasFocus }.then(ring)
}

/**
 * Text a TV remote can stop on: it takes the D-pad focus, with a ring, so the page scrolls to
 * it. Compose scrolls a page only to bring an element that takes the focus into view, so a
 * remote could not scroll a page of text past its last button (the Device report).
 */
@Composable
fun Modifier.readable(): Modifier = focusRing(RoundedCornerShape(8.dp)).focusable()

/**
 * D-pad Up and Down scroll this page, a step at a time, while the focus is in it, and move the
 * focus as usual once it can scroll no further that way (Up to the top bar). For pages whose
 * only element that takes the focus is their selectable text (the Log, Phone reports): Compose
 * would not scroll them for a TV remote. A ring shows while the focus is in the page and keys
 * move it (selecting text by touch also gives the text the focus).
 */
@Composable
fun Modifier.dpadScroll(state: ScrollableState): Modifier {
    val scope = rememberCoroutineScope()
    val step = with(LocalDensity.current) { DpadScrollStep.toPx() }
    var focused by remember { mutableStateOf(false) }
    val keys = LocalInputModeManager.current.inputMode == InputMode.Keyboard
    val ring = if (focused && keys) Modifier.border(3.dp, MaterialTheme.colorScheme.onSurface, RoundedCornerShape(8.dp)) else Modifier
    return onFocusChanged { focused = it.hasFocus }.then(ring).onPreviewKeyEvent { event ->
        if (event.type != KeyEventType.KeyDown) return@onPreviewKeyEvent false
        val by = when {
            event.key == Key.DirectionDown && state.canScrollForward -> step
            event.key == Key.DirectionUp && state.canScrollBackward -> -step
            else -> return@onPreviewKeyEvent false
        }
        scope.launch { state.scrollBy(by) }
        true
    }
}

/** How far one D-pad press scrolls a page ([dpadScroll]): a few lines. */
private val DpadScrollStep: Dp = 120.dp

/**
 * D-pad Up and Down leave a text field. Compose keeps them in the field, even from a remote,
 * so a TV could not reach a dialog's buttons below it.
 */
@Composable
fun Modifier.dpadLeaves(): Modifier {
    val focus = LocalFocusManager.current
    return onPreviewKeyEvent { event ->
        if (event.type != KeyEventType.KeyDown) return@onPreviewKeyEvent false
        when (event.key) {
            Key.DirectionDown -> focus.moveFocus(FocusDirection.Down)
            Key.DirectionUp -> focus.moveFocus(FocusDirection.Up)
            else -> false
        }
    }
}

/** A plain top bar: optional back arrow, a title on the left, optional buttons on the right. */
@Composable
fun TopBar(title: String, onBack: (() -> Unit)? = null, actions: @Composable RowScope.() -> Unit = {}) {
    Row(
        Modifier
            .fillMaxWidth()
            .height(Touch)
            .padding(horizontal = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (onBack != null) {
            IconButton(onClick = onBack, modifier = Modifier.size(Touch).focusRing()) {
                Icon(painterResource(rs.carplay.receiver.R.drawable.ic_back), contentDescription = words("button.back"))
            }
        } else {
            Spacer(Modifier.width(16.dp))
        }
        Text(
            title,
            style = MaterialTheme.typography.titleLarge,
            maxLines = 1,
            modifier = Modifier
                .weight(1f)
                .padding(start = 4.dp),
        )
        actions()
    }
}

/** A text button in the top bar. */
@Composable
fun TopBarButton(text: String, onClick: () -> Unit) {
    TextButton(
        onClick = onClick,
        modifier = Modifier.heightIn(min = Touch).widthIn(min = Touch).focusRing(),
        contentPadding = PaddingValues(horizontal = 16.dp),
    ) {
        Text(text, style = MaterialTheme.typography.labelLarge)
    }
}

/**
 * A 64 dp button: filled for the main action of a screen, outlined otherwise. [small] sets the
 * label at 18 sp, for two buttons side by side in a narrow column.
 */
@Composable
fun BigButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    primary: Boolean = false,
    enabled: Boolean = true,
    small: Boolean = false,
) {
    val m = modifier.heightIn(min = Touch).focusRing()
    val padding = PaddingValues(horizontal = if (small) 12.dp else 20.dp, vertical = 8.dp)
    val label = @Composable {
        Text(
            text,
            style = MaterialTheme.typography.labelLarge.let { if (small) it.copy(fontSize = 18.sp) else it },
            textAlign = TextAlign.Center,
        )
    }
    if (primary) {
        Button(onClick = onClick, enabled = enabled, modifier = m, contentPadding = padding) { label() }
    } else {
        OutlinedButton(onClick = onClick, enabled = enabled, modifier = m, contentPadding = padding) { label() }
    }
}

/** A section heading in a list of settings or details. */
@Composable
fun SectionTitle(text: String, modifier: Modifier = Modifier) {
    Text(
        text,
        style = MaterialTheme.typography.titleSmall,
        color = MaterialTheme.colorScheme.primary,
        fontWeight = FontWeight.Medium,
        modifier = modifier.padding(top = 28.dp, bottom = 8.dp),
    )
}

/** A label and a value on one line (the value wraps). */
@Composable
fun LabeledValue(label: String, value: String, valueColor: Color? = null, modifier: Modifier = Modifier) {
    Row(modifier.fillMaxWidth().padding(vertical = 4.dp), horizontalArrangement = Arrangement.spacedBy(16.dp)) {
        Text(
            label,
            style = MaterialTheme.typography.bodyLarge,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.width(140.dp),
        )
        Text(
            value,
            style = MaterialTheme.typography.bodyLarge,
            color = valueColor ?: MaterialTheme.colorScheme.onSurface,
            modifier = Modifier.weight(1f),
        )
    }
}

/** Body text in the secondary color. */
@Composable
fun Note(text: String, modifier: Modifier = Modifier, color: Color? = null) {
    Text(
        text,
        style = MaterialTheme.typography.bodyMedium,
        color = color ?: MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = modifier,
    )
}

@Composable
fun Gap(height: Int = 16) = Spacer(Modifier.height(height.dp))

/** A left-aligned column of readable width for settings and other long pages. */
@Composable
fun PageColumn(modifier: Modifier = Modifier, content: @Composable () -> Unit) {
    Column(modifier.widthIn(max = 760.dp).fillMaxWidth().padding(horizontal = 24.dp)) { content() }
}

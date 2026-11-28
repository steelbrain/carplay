package rs.carplay.receiver.ui

import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.intl.LocaleList
import androidx.compose.ui.unit.sp
import rs.carplay.receiver.AppLanguage
import rs.carplay.receiver.R

/*
 * The look of the home screen (crates/carplay-ui, docs/design/ui.md 1.2 and 1.3) for the app's
 * own pages: its palette, with one accent and amber for problems, and IBM Plex Sans (SIL OFL,
 * assets/IBMPlexSans-OFL.txt).
 */

private val Light = lightColorScheme(
    primary = Color(0xFF0B5FCC),
    onPrimary = Color.White,
    primaryContainer = Color(0xFFE1E7EF),
    onPrimaryContainer = Color(0xFF101826),
    secondary = Color(0xFF0B5FCC),
    onSecondary = Color.White,
    secondaryContainer = Color(0xFFE1E7EF),
    onSecondaryContainer = Color(0xFF101826),
    tertiary = Color(0xFF0B5FCC),
    background = Color(0xFFF2F5F9),
    onBackground = Color(0xFF101826),
    surface = Color(0xFFF2F5F9),
    onSurface = Color(0xFF101826),
    surfaceVariant = Color(0xFFEEF2F7),
    onSurfaceVariant = Color(0xFF4A5567),
    surfaceContainer = Color.White,
    surfaceContainerHigh = Color.White,
    surfaceContainerHighest = Color(0xFFEEF2F7),
    surfaceContainerLow = Color.White,
    outline = Color(0xFFD3DBE5),
    outlineVariant = Color(0xFFD3DBE5),
    error = Color(0xFFA85F00),
)

private val Dark = darkColorScheme(
    primary = Color(0xFF6CB6FF),
    onPrimary = Color(0xFF06111F),
    primaryContainer = Color(0xFF212C4A),
    onPrimaryContainer = Color(0xFFEEF2F8),
    secondary = Color(0xFF6CB6FF),
    onSecondary = Color(0xFF06111F),
    secondaryContainer = Color(0xFF212C4A),
    onSecondaryContainer = Color(0xFFEEF2F8),
    tertiary = Color(0xFF6CB6FF),
    background = Color(0xFF0C1426),
    onBackground = Color(0xFFEEF2F8),
    surface = Color(0xFF0C1426),
    onSurface = Color(0xFFEEF2F8),
    surfaceVariant = Color(0xFF18213A),
    onSurfaceVariant = Color(0xFFA9B4C8),
    surfaceContainer = Color(0xFF18213A),
    surfaceContainerHigh = Color(0xFF18213A),
    surfaceContainerHighest = Color(0xFF212C4A),
    surfaceContainerLow = Color(0xFF18213A),
    outline = Color(0xFF2C3858),
    outlineVariant = Color(0xFF2C3858),
    error = Color(0xFFF5B544),
)

private val Plex = FontFamily(
    Font(R.font.ibm_plex_sans_regular, FontWeight.Normal),
    Font(R.font.ibm_plex_sans_semibold, FontWeight.SemiBold),
)

/** The home screen's sizes in sp: titles 24, headings and buttons 20 SemiBold, body 20, secondary 18. */
private val Base = Typography()
private fun TextStyle.at(size: Int, line: Int, weight: FontWeight = FontWeight.Normal) =
    copy(fontFamily = Plex, fontSize = size.sp, lineHeight = line.sp, fontWeight = weight)
private val HeadUnit = Typography(
    headlineMedium = Base.headlineMedium.at(30, 38, FontWeight.SemiBold),
    headlineSmall = Base.headlineSmall.at(30, 38, FontWeight.SemiBold),
    titleLarge = Base.titleLarge.at(24, 30, FontWeight.SemiBold),
    titleMedium = Base.titleMedium.at(20, 26, FontWeight.SemiBold),
    titleSmall = Base.titleSmall.at(20, 26, FontWeight.SemiBold),
    bodyLarge = Base.bodyLarge.at(20, 28),
    bodyMedium = Base.bodyMedium.at(18, 26),
    bodySmall = Base.bodySmall.at(17, 22),
    labelLarge = Base.labelLarge.at(20, 24, FontWeight.SemiBold),
    labelMedium = Base.labelMedium.at(18, 22),
    labelSmall = Base.labelSmall.at(17, 20),
)

/**
 * [HeadUnit] in [language] (`Language::code`): the text's locale, so that where Plex lacks a
 * character Android's fallback takes the language's own font (Noto Sans CJK JP for Japanese, SC
 * for Chinese), not the system language's.
 */
private fun typography(language: String): Typography {
    val locale = LocaleList(language)
    fun TextStyle.local() = copy(localeList = locale)
    return with(HeadUnit) {
        copy(
            headlineMedium = headlineMedium.local(),
            headlineSmall = headlineSmall.local(),
            titleLarge = titleLarge.local(),
            titleMedium = titleMedium.local(),
            titleSmall = titleSmall.local(),
            bodyLarge = bodyLarge.local(),
            bodyMedium = bodyMedium.local(),
            bodySmall = bodySmall.local(),
            labelLarge = labelLarge.local(),
            labelMedium = labelMedium.local(),
            labelSmall = labelSmall.local(),
        )
    }
}

/** The app's look, and its language ([LocalLanguage]) for the words of the pages inside. */
@Composable
fun ReceiverTheme(dark: Boolean, content: @Composable () -> Unit) {
    val scheme = if (dark) Dark else Light
    val language by AppLanguage.code.collectAsState()
    val typography = remember(language) { typography(language) }
    // Text and icons outside a Surface take LocalContentColor, which defaults to black.
    MaterialTheme(colorScheme = scheme, typography = typography) {
        CompositionLocalProvider(LocalContentColor provides scheme.onBackground, LocalLanguage provides language, content = content)
    }
}

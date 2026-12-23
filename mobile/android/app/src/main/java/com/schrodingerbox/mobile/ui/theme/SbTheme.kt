package com.schrodingerbox.mobile.ui.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * 1:1 parity design tokens adapted from the authorized native Android Compose reference.
 * Existing fields used by PairingScreen.kt are preserved verbatim.
 */
object SbStyle {
    // Primary accents & surfaces
    val BrandBlue = Color(0xFF4176E6)
    val BrandBlueDark = Color(0xFF92B5FF)
    val UserBubbleLight = Color(0xFFEDF2FE)
    val UserBubbleDark = Color(0xFF283855)
    val SettingsCanvasLight = Color(0xFFF2F2F7)
    val SelectedRowLight = Color(0xFFEAEAED)
    val ScopeTrackLight = Color(0xFFEFF0F2)
    val ScopeInkLight = Color(0xFF737982)
    val SearchBodyLight = Color(0xFFF3F4F6)
    val ComposerSheetLight = Color(0xFFF4F4F4)

    // Status & semantic colors
    val StatusOnline = Color(0xFF34C759)
    val StatusReconnecting = Color(0xFFF59E0B)
    val StatusOffline = Color(0xFF8A8F99)
    val AttentionOrange = Color(0xFFF59E0B)
    val AttentionBgLight = Color(0xFFFFF7ED)
    val AttentionBgDark = Color(0xFF332615)
    val DangerRed = Color(0xFFEC1313)
    val DisconnectBannerLight = Color(0xFFFFE7E9)

    // Diff colors
    val DiffAddBgLight = Color(0x1A16A34A)
    val DiffAddBgDark = Color(0xFF193224)
    val DiffAddText = Color(0xFF1A8E47)
    val DiffDelBgLight = Color(0x14DC2626)
    val DiffDelBgDark = Color(0xFF3A1D21)
    val DiffDelText = Color(0xFFDC2626)
}

private val LightColors = lightColorScheme(
    primary = Color(0xFF18191B),
    onPrimary = Color.White,
    primaryContainer = Color(0xFFEAF0FD),
    onPrimaryContainer = Color(0xFF2858B7),
    secondary = SbStyle.BrandBlue,
    onSecondary = Color.White,
    secondaryContainer = Color(0xFFEAF0FD),
    onSecondaryContainer = Color(0xFF2858B7),
    surface = Color.White,
    background = Color(0xFFFAFAFA),
    onSurface = Color(0xFF18191B),
    onSurfaceVariant = Color(0xFF96989D),
    surfaceContainer = Color(0xFFF7F7F8),
    surfaceContainerLow = Color(0xFFF7F7F8),
    surfaceContainerHigh = Color(0xFFF0F1F4),
    surfaceContainerHighest = Color(0xFFECEEF1),
    surfaceTint = Color.Transparent,
    outline = Color(0xFFDADCE0),
    outlineVariant = Color(0xFFEDEDF0),
    error = Color(0xFFCF3434),
)

private val DarkColors = darkColorScheme(
    primary = Color(0xFFE9EAED),
    onPrimary = Color(0xFF18191B),
    primaryContainer = Color(0xFF283855),
    onPrimaryContainer = Color(0xFFBDD2FF),
    secondary = SbStyle.BrandBlueDark,
    onSecondary = Color(0xFF0E1B33),
    secondaryContainer = Color(0xFF283855),
    onSecondaryContainer = Color(0xFFBDD2FF),
    surface = Color(0xFF18191B),
    background = Color(0xFF18191B),
    onSurface = Color(0xFFE9EAED),
    onSurfaceVariant = Color(0xFF9B9EA7),
    surfaceContainer = Color(0xFF24262A),
    surfaceContainerLow = Color(0xFF202226),
    surfaceContainerHigh = Color(0xFF2B2D32),
    surfaceContainerHighest = Color(0xFF33363C),
    surfaceTint = Color.Transparent,
    outline = Color(0xFF41444B),
    outlineVariant = Color(0xFF41444B),
    error = Color(0xFFFF8C8C),
)

@Composable
fun SbTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    val base = Typography()
    fun text(size: Int, line: Int, weight: FontWeight = FontWeight.Normal) =
        TextStyle(fontSize = size.sp, lineHeight = line.sp, fontWeight = weight, letterSpacing = 0.sp)

    MaterialTheme(
        colorScheme = if (darkTheme) DarkColors else LightColors,
        typography = base.copy(
            headlineSmall = text(23, 30, FontWeight.SemiBold),
            titleLarge = text(20, 27, FontWeight.SemiBold),
            titleMedium = text(16, 23, FontWeight.SemiBold),
            titleSmall = text(14, 20, FontWeight.Medium),
            bodyLarge = text(16, 24),
            bodyMedium = text(14, 21),
            bodySmall = text(12, 18),
            labelLarge = text(15, 21, FontWeight.Medium),
            labelMedium = text(13, 18, FontWeight.Medium),
            labelSmall = text(11, 16),
        ),
        shapes = Shapes(
            extraSmall = RoundedCornerShape(8.dp),
            small = RoundedCornerShape(12.dp),
            medium = RoundedCornerShape(16.dp),
            large = RoundedCornerShape(22.dp),
            extraLarge = RoundedCornerShape(28.dp),
        ),
        content = content,
    )
}

// ---------------------------------------------------------------------------
// Semantic chat & settings colors (1:1 parity with reference helpers)
// ---------------------------------------------------------------------------

@Composable
fun chatInk(): Color = if (isSystemInDarkTheme())
    MaterialTheme.colorScheme.onSurface else Color(0xFF0F1115)

@Composable
fun chatError(): Color = if (isSystemInDarkTheme())
    MaterialTheme.colorScheme.error else SbStyle.DangerRed

@Composable
fun chatDivider(): Color = if (isSystemInDarkTheme())
    MaterialTheme.colorScheme.outlineVariant else Color.Black.copy(alpha = 0.10f)

@Composable
fun chatTertiary(): Color = if (isSystemInDarkTheme())
    MaterialTheme.colorScheme.onSurfaceVariant else Color(0xFF81858C)

@Composable
fun chatSecondary(): Color = if (isSystemInDarkTheme())
    MaterialTheme.colorScheme.onSurfaceVariant else Color(0xFF61666B)

@Composable
fun chatRunning(): Color = if (isSystemInDarkTheme())
    Color(0xFF7D9ADF) else Color(0xFF345EBA)

@Composable
fun chatRunningHighlight(): Color = if (isSystemInDarkTheme())
    Color(0xFF8ABCFE) else Color(0xFF243D80)

@Composable
fun chatPanel(): Color = if (isSystemInDarkTheme())
    MaterialTheme.colorScheme.surfaceContainer else Color(0xFFF9FAFB)

@Composable
fun chatBorder(): Color = if (isSystemInDarkTheme())
    MaterialTheme.colorScheme.outlineVariant else Color.Black.copy(alpha = 0.04f)

@Composable
fun settingsCanvas(): Color = if (isSystemInDarkTheme())
    MaterialTheme.colorScheme.background else SbStyle.SettingsCanvasLight

@Composable
fun composerSheetCanvas(): Color = if (isSystemInDarkTheme())
    MaterialTheme.colorScheme.surfaceContainer else SbStyle.ComposerSheetLight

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
 * Design tokens adapted from the authorized `dudu` native Android Compose design.
 */
object SbStyle {
    val BrandBlue = Color(0xFF4176E6)
    val BrandBlueDark = Color(0xFF92B5FF)
    val UserBubbleLight = Color(0xFFEDF2FE)
    val UserBubbleDark = Color(0xFF283855)
    val StatusOnline = Color(0xFF16A34A)
    val StatusReconnecting = Color(0xFFD97706)
    val StatusOffline = Color(0xFF8A8F99)
    val AttentionOrange = Color(0xFFD97706)
    val AttentionBgLight = Color(0xFFFFF7ED)
    val AttentionBgDark = Color(0xFF332615)
    val DiffAddBgLight = Color(0xFFEAF7EE)
    val DiffAddBgDark = Color(0xFF193224)
    val DiffAddText = Color(0xFF16A34A)
    val DiffDelBgLight = Color(0xFFFDECEC)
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
    onSurfaceVariant = Color(0xFF737982),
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
    outlineVariant = Color(0xFF33363C),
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
            headlineSmall = text(22, 29, FontWeight.SemiBold),
            titleLarge = text(19, 26, FontWeight.SemiBold),
            titleMedium = text(16, 22, FontWeight.SemiBold),
            titleSmall = text(14, 20, FontWeight.Medium),
            bodyLarge = text(15, 23),
            bodyMedium = text(14, 21),
            bodySmall = text(12, 18),
            labelLarge = text(14, 20, FontWeight.Medium),
            labelMedium = text(12, 17, FontWeight.Medium),
            labelSmall = text(11, 15),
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

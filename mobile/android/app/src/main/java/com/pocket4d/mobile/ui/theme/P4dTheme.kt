package com.pocket4d.mobile.ui.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * Pocket4D v7.2 Authentic Color Tokens — 1:1 parity with `android-v2-design-demo.html`
 * and `crates/core/src/theme.rs`.
 *
 * Zero purple gradients, zero neon glow, zero harsh #FFFFFF glare, 1px architectural hairlines.
 */
@Immutable
data class P4dColors(
    val bg: Color,
    val panel: Color,
    val shell: Color,
    val floating: Color,
    val raised: Color,
    val inset: Color,
    val hover: Color,
    val active: Color,
    val beacon: Color,
    val wishBg: Color,
    val wishBorder: Color,
    val line: Color,
    val lineOpaque: Color,
    val lineStrong: Color,
    val lineSubtle: Color,
    val scrim: Color,
    val text: Color,
    val textMuted: Color,
    val textFaint: Color,
    val textGhost: Color,
    val ink: Color,
    val inkFg: Color,
    val brand: Color,
    val brandHover: Color,
    val brandPress: Color,
    val brandFg: Color,
    val accentSoft: Color,
    val accentInk: Color,
    val good: Color,
    val goodSoft: Color,
    val caution: Color,
    val cautionSoft: Color,
    val bad: Color,
    val badSoft: Color,
    val sigRun: Color,
    val sigRunSoft: Color,
    val diffAddBg: Color,
    val diffAddText: Color,
    val diffDelBg: Color,
    val diffDelText: Color,
)

val P4dDarkColors = P4dColors(
    bg = Color(0xFF191A1D),
    panel = Color(0xFF1E1F22),
    shell = Color(0xFF151618),
    floating = Color(0xFF242529),
    raised = Color(0xFF2A2B2F),
    inset = Color(0xFF18191C),
    hover = Color(0xFF25262B),
    active = Color(0xFF2C2D33),
    beacon = Color(0xFF342A1F),
    wishBg = Color(0xFF262321),
    wishBorder = Color(0xFFF2BB7C).copy(alpha = 0.18f),
    line = Color.White.copy(alpha = 0.08f),
    lineOpaque = Color(0xFF2E3138),
    lineStrong = Color.White.copy(alpha = 0.14f),
    lineSubtle = Color.White.copy(alpha = 0.05f),
    scrim = Color(0xFF090A0C).copy(alpha = 0.58f),
    text = Color(0xFFEDEDEF),
    textMuted = Color(0xFFAAABB3),
    textFaint = Color(0xFF999AA4),
    textGhost = Color(0xFF6E707A),
    ink = Color(0xFFEDEDEF),
    inkFg = Color(0xFF191A1D),
    brand = Color(0xFFF2BB7C),
    brandHover = Color(0xFFFAC78F),
    brandPress = Color(0xFFE0A564),
    brandFg = Color(0xFF24190D),
    accentSoft = Color(0xFF342A1F),
    accentInk = Color(0xFFF2BB7C),
    good = Color(0xFF89CAA7),
    goodSoft = Color(0xFF89CAA7).copy(alpha = 0.14f),
    caution = Color(0xFFF2BB7C),
    cautionSoft = Color(0xFFF2BB7C).copy(alpha = 0.15f),
    bad = Color(0xFFE49187),
    badSoft = Color(0xFFE49187).copy(alpha = 0.15f),
    sigRun = Color(0xFF91BCE7),
    sigRunSoft = Color(0xFF91BCE7).copy(alpha = 0.15f),
    diffAddBg = Color(0xFF1E3026),
    diffAddText = Color(0xFF89CAA7),
    diffDelBg = Color(0xFF362223),
    diffDelText = Color(0xFFE49187),
)

val P4dLightColors = P4dColors(
    bg = Color(0xFFE3E0D9),
    panel = Color(0xFFEEECE6),
    shell = Color(0xFFD8D4CB),
    floating = Color(0xFFF5F3EE),
    raised = Color(0xFFF5F3EE),
    inset = Color(0xFFE6E3DC),
    hover = Color(0xFFE8E5DE),
    active = Color(0xFFDFDBD2),
    beacon = Color(0xFFEBE0CF),
    wishBg = Color(0xFFF6F1E7),
    wishBorder = Color(0xFF77400D).copy(alpha = 0.18f),
    line = Color(0xFF362B18).copy(alpha = 0.11f),
    lineOpaque = Color(0xFFD7D3CB),
    lineStrong = Color(0xFF302410).copy(alpha = 0.20f),
    lineSubtle = Color(0xFF362B18).copy(alpha = 0.06f),
    scrim = Color(0xFF292722).copy(alpha = 0.36f),
    text = Color(0xFF2A2C30),
    textMuted = Color(0xFF4C5059),
    textFaint = Color(0xFF5B5F68),
    textGhost = Color(0xFF7D7F86),
    ink = Color(0xFF2A2C30),
    inkFg = Color(0xFFF5F3EE),
    brand = Color(0xFF77400D),
    brandHover = Color(0xFF8C4D12),
    brandPress = Color(0xFF613309),
    brandFg = Color(0xFFF5F3EE),
    accentSoft = Color(0xFFEAE0D1),
    accentInk = Color(0xFF77400D),
    good = Color(0xFF1D5940),
    goodSoft = Color(0xFF1D5940).copy(alpha = 0.12f),
    caution = Color(0xFF77400D),
    cautionSoft = Color(0xFF77400D).copy(alpha = 0.12f),
    bad = Color(0xFF90342E),
    badSoft = Color(0xFF90342E).copy(alpha = 0.12f),
    sigRun = Color(0xFF2F5080),
    sigRunSoft = Color(0xFF2F5080).copy(alpha = 0.12f),
    diffAddBg = Color(0xFF1D5940).copy(alpha = 0.11f),
    diffAddText = Color(0xFF1D5940),
    diffDelBg = Color(0xFF90342E).copy(alpha = 0.10f),
    diffDelText = Color(0xFF90342E),
)

private val LocalP4dColors = staticCompositionLocalOf { P4dDarkColors }
private val LocalP4dIsDark = staticCompositionLocalOf { true }

object P4dThemeTokens {
    val colors: P4dColors
        @Composable
        @ReadOnlyComposable
        get() = LocalP4dColors.current

    val isDark: Boolean
        @Composable
        @ReadOnlyComposable
        get() = LocalP4dIsDark.current
}

/**
 * Legacy compatibility token bridge re-mapped strictly to Pocket4D v7.2 palette.
 * Zero legacy bright blue or pure white glare remains.
 */
object P4dStyle {
    val AccentAmberDark = Color(0xFFF2BB7C)
    val AccentAmberLight = Color(0xFF77400D)
    val StatusOnlineDark = Color(0xFF89CAA7)
    val StatusOnlineLight = Color(0xFF1D5940)
    val StatusRunningDark = Color(0xFF91BCE7)
    val StatusRunningLight = Color(0xFF2F5080)
    val DangerDark = Color(0xFFE49187)
    val DangerLight = Color(0xFF90342E)
}

private val LightMaterialColors = lightColorScheme(
    primary = P4dLightColors.brand,
    onPrimary = P4dLightColors.brandFg,
    primaryContainer = P4dLightColors.accentSoft,
    onPrimaryContainer = P4dLightColors.accentInk,
    secondary = P4dLightColors.brand,
    onSecondary = P4dLightColors.brandFg,
    secondaryContainer = P4dLightColors.accentSoft,
    onSecondaryContainer = P4dLightColors.accentInk,
    surface = P4dLightColors.panel,
    background = P4dLightColors.bg,
    onSurface = P4dLightColors.text,
    onBackground = P4dLightColors.text,
    onSurfaceVariant = P4dLightColors.textMuted,
    surfaceContainer = P4dLightColors.floating,
    surfaceContainerLow = P4dLightColors.inset,
    surfaceContainerHigh = P4dLightColors.hover,
    surfaceContainerHighest = P4dLightColors.active,
    surfaceTint = Color.Transparent,
    outline = P4dLightColors.lineStrong,
    outlineVariant = P4dLightColors.lineOpaque,
    error = P4dLightColors.bad,
    onError = P4dLightColors.brandFg,
    errorContainer = P4dLightColors.badSoft,
    onErrorContainer = P4dLightColors.bad,
)

private val DarkMaterialColors = darkColorScheme(
    primary = P4dDarkColors.brand,
    onPrimary = P4dDarkColors.brandFg,
    primaryContainer = P4dDarkColors.accentSoft,
    onPrimaryContainer = P4dDarkColors.accentInk,
    secondary = P4dDarkColors.brand,
    onSecondary = P4dDarkColors.brandFg,
    secondaryContainer = P4dDarkColors.accentSoft,
    onSecondaryContainer = P4dDarkColors.accentInk,
    surface = P4dDarkColors.panel,
    background = P4dDarkColors.bg,
    onSurface = P4dDarkColors.text,
    onBackground = P4dDarkColors.text,
    onSurfaceVariant = P4dDarkColors.textMuted,
    surfaceContainer = P4dDarkColors.floating,
    surfaceContainerLow = P4dDarkColors.inset,
    surfaceContainerHigh = P4dDarkColors.raised,
    surfaceContainerHighest = P4dDarkColors.active,
    surfaceTint = Color.Transparent,
    outline = P4dDarkColors.lineStrong,
    outlineVariant = P4dDarkColors.lineOpaque,
    error = P4dDarkColors.bad,
    onError = P4dDarkColors.brandFg,
    errorContainer = P4dDarkColors.badSoft,
    onErrorContainer = P4dDarkColors.bad,
)

@Composable
fun P4dTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    val p4dColors = if (darkTheme) P4dDarkColors else P4dLightColors
    val base = Typography()
    // 1:1 Demo D:98-112: global SansSerif body mapping + global `tabular-nums` alignment across all scales
    fun text(
        size: Int,
        line: Int,
        weight: FontWeight = FontWeight.Normal,
        tabular: Boolean = true,
    ) = TextStyle(
        fontFamily = androidx.compose.ui.text.font.FontFamily.SansSerif,
        fontSize = size.sp,
        lineHeight = line.sp,
        fontWeight = weight,
        letterSpacing = 0.sp,
        fontFeatureSettings = if (tabular) "tnum" else null,
    )

    CompositionLocalProvider(
        LocalP4dColors provides p4dColors,
        LocalP4dIsDark provides darkTheme,
    ) {
        MaterialTheme(
            colorScheme = if (darkTheme) DarkMaterialColors else LightMaterialColors,
            typography = base.copy(
                headlineSmall = text(22, 29, FontWeight.SemiBold),
                titleLarge = text(19, 26, FontWeight.SemiBold),
                titleMedium = text(16, 22, FontWeight.SemiBold),
                titleSmall = text(14, 20, FontWeight.Medium),
                bodyLarge = text(15, 24),
                bodyMedium = text(14, 21),
                bodySmall = text(12, 18),
                labelLarge = text(14, 20, FontWeight.Medium),
                labelMedium = text(12, 16, FontWeight.Medium),
                labelSmall = text(11, 14),
            ),
            shapes = Shapes(
                extraSmall = RoundedCornerShape(4.dp),
                small = RoundedCornerShape(6.dp),
                medium = RoundedCornerShape(10.dp),
                large = RoundedCornerShape(16.dp),
                extraLarge = RoundedCornerShape(20.dp),
            ),
        ) {
            androidx.compose.material3.ProvideTextStyle(
                value = TextStyle(
                    fontFamily = androidx.compose.ui.text.font.FontFamily.SansSerif,
                    fontFeatureSettings = "tnum",
                ),
                content = content,
            )
        }
    }
}

// ---------------------------------------------------------------------------
// Semantic helper accessors bound strictly to LocalP4dColors (honor manual theme toggle!)
// ---------------------------------------------------------------------------

@Composable
@ReadOnlyComposable
fun p4dColors(): P4dColors = P4dThemeTokens.colors

@Composable
@ReadOnlyComposable
fun p4dIsDark(): Boolean = P4dThemeTokens.isDark

@Composable
@ReadOnlyComposable
fun chatInk(): Color = P4dThemeTokens.colors.text

@Composable
@ReadOnlyComposable
fun chatError(): Color = P4dThemeTokens.colors.bad

@Composable
@ReadOnlyComposable
fun chatDivider(): Color = P4dThemeTokens.colors.line

@Composable
@ReadOnlyComposable
fun chatTertiary(): Color = P4dThemeTokens.colors.textFaint

@Composable
@ReadOnlyComposable
fun chatSecondary(): Color = P4dThemeTokens.colors.textMuted

@Composable
@ReadOnlyComposable
fun chatRunning(): Color = P4dThemeTokens.colors.sigRun

@Composable
@ReadOnlyComposable
fun chatRunningHighlight(): Color = P4dThemeTokens.colors.brand

@Composable
@ReadOnlyComposable
fun chatPanel(): Color = P4dThemeTokens.colors.panel

@Composable
@ReadOnlyComposable
fun chatBorder(): Color = P4dThemeTokens.colors.line

@Composable
@ReadOnlyComposable
fun settingsCanvas(): Color = P4dThemeTokens.colors.bg

@Composable
@ReadOnlyComposable
fun composerSheetCanvas(): Color = P4dThemeTokens.colors.floating

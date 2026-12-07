import ElvoraCore
import SwiftUI

/// The component recipe in the environment. Views that draw a shared surface, border, glow or
/// text tone read these tokens instead of inventing a white or black of their own.
struct ThemeTokens: Equatable {
    var text = Color.white
    var muted = Color.white.opacity(0.6)
    var surface = Color.black.opacity(0.38)
    var card = Color.black.opacity(0.28)
    var border = Color.white.opacity(0.16)
    var glow = Color.white
    var selection = Color.white
    var accent = Color.blue
    var secondaryAccent = Color.blue
    var isLight = false
    var cornerRadius: CGFloat = 16
    var spacing: CGFloat = 1
    var tileScale: CGFloat = 1
    var heroScale: CGFloat = 1
    var showMetadata = true
    var showTitles = true
    var showHeroInfo = true
    var surfaceOpacity = 0.78
    var borderWidth: CGFloat = 1
    var borderOpacity = 0.16
    var glowIntensity = 0.45
    var shadow = 0.55
    var titleScale = 1.0
    var textScale = 1.0
    var metadataScale = 1.0
    var face = ThemeTypeFace.system
    var reduceMotion = false
    var motionIntensity = 1.0

    init() {}

    init(design: ThemeDesign?, style: Theme, reduceMotion: Bool) {
        let appearance = design?.resolvedAppearance ?? .defaults(for: style)
        let colors = appearance.colors
        func colour(_ hex: String, _ fallback: SIMD3<Float>) -> Color {
            ThemeDesign.rgb(hex).map { Color(rgb: $0) } ?? Color(rgb: fallback)
        }
        let palette = design?.palette ?? style.palette
        accent = design.map { Color(rgb: $0.accentRGB) } ?? style.defaultAccent.color
        secondaryAccent = colour(colors.secondaryAccent, style.secondaryPalette.2)
        text = colour(colors.text, palette.2)
        muted = colour(colors.muted, palette.2).opacity(0.72)
        surface = colour(colors.surface, palette.1).opacity(appearance.surfaces.panelOpacity)
        card = colour(colors.card, palette.1).opacity(appearance.surfaces.cardOpacity)
        border = colour(colors.border, palette.2).opacity(appearance.surfaces.borderOpacity)
        glow = colour(colors.glow, palette.2)
        selection = colour(colors.selection, palette.2)
        isLight = style.isLight
        // A white theme's component recipe is tuned for its light surfaces in previews, but the
        // launcher's shared views still draw their text in white. On a bright backdrop those
        // get smoked panels and an ink scrim instead of becoming unreadable. The gallery card
        // itself uses the recipe's light ink, so the theme still reads as Whiteout at a glance.
        if style.isLight {
            text = .white
            muted = .white.opacity(0.72)
            surface = .black.opacity(0.64)
            card = .black.opacity(0.48)
            border = .white.opacity(0.26)
            selection = .white
        }
        cornerRadius = CGFloat(appearance.surfaces.cornerRadius)
        spacing = CGFloat(appearance.layout.spacing * appearance.layout.density.spacing)
        tileScale = CGFloat(max(0.75, min(1.35, appearance.layout.tileScale)))
        heroScale = CGFloat(max(0.8, min(1.25, appearance.layout.heroScale)))
        showMetadata = appearance.layout.metadata
        showTitles = appearance.layout.titles
        showHeroInfo = appearance.layout.heroInfo
        surfaceOpacity = appearance.surfaces.panelOpacity
        borderWidth = CGFloat(max(0, min(3, appearance.surfaces.borderWidth)))
        borderOpacity = appearance.surfaces.borderOpacity
        glowIntensity = appearance.effects.glow
        shadow = appearance.surfaces.shadow
        titleScale = appearance.typography.titleScale
        textScale = appearance.typography.scale
        metadataScale = appearance.typography.metadataScale
        face = appearance.typography.face
        self.reduceMotion = reduceMotion || !appearance.motion.enabled
        motionIntensity = appearance.motion.intensity
    }

    /// The card that drops over a game uses the theme's corner language, within the two sizes
    /// that still read as a launcher banner.
    var bannerRadius: CGFloat { min(24, max(14, cornerRadius + 2)) }
    var bannerGlyphRadius: CGFloat { max(10, bannerRadius - 6) }

    var fontDesign: Font.Design {
        switch face {
        case .system: return .default
        case .rounded: return .rounded
        case .serif: return .serif
        case .monospaced: return .monospaced
        }
    }

    /// Ink that reads on a focused or accent fill.
    var onAccent: Color {
        guard let rgb = NSColor(accent).usingColorSpace(.sRGB) else { return .white }
        return GlassRecipe.prefersDarkInk(on: GlassRecipe.RGB(Double(rgb.redComponent), Double(rgb.greenComponent), Double(rgb.blueComponent))) ? Color(recipe: GlassRecipe.ink) : .white
    }
}

extension ThemeTokens {
    /// The gallery's own console surface. It deliberately does not follow the theme being
    /// browsed: cards can be compared without the room repainting itself on every preview.
    static var gallery: ThemeTokens {
        var tokens = ThemeTokens()
        tokens.text = Color(red: 0.957, green: 0.969, blue: 0.976)
        tokens.muted = Color(red: 0.663, green: 0.714, blue: 0.745)
        tokens.surface = Color(red: 0.043, green: 0.059, blue: 0.075).opacity(0.74)
        tokens.card = Color(red: 0.063, green: 0.086, blue: 0.110).opacity(0.82)
        tokens.border = Color.white.opacity(0.14)
        tokens.glow = Color(red: 0.561, green: 0.827, blue: 0.910)
        tokens.selection = .white
        tokens.accent = Color(red: 0.561, green: 0.827, blue: 0.910)
        tokens.secondaryAccent = Color(red: 0.498, green: 0.651, blue: 0.788)
        tokens.isLight = false
        tokens.cornerRadius = 18
        tokens.surfaceOpacity = 0.74
        tokens.borderWidth = 1
        tokens.borderOpacity = 0.14
        tokens.glowIntensity = 0.22
        tokens.shadow = 0.6
        tokens.face = .system
        tokens.reduceMotion = false
        tokens.motionIntensity = 0.8
        return tokens
    }
}

private struct ThemeTokensKey: EnvironmentKey {
    static let defaultValue = ThemeTokens()
}

extension EnvironmentValues {
    var themeTokens: ThemeTokens {
        get { self[ThemeTokensKey.self] }
        set { self[ThemeTokensKey.self] = newValue }
    }
}

extension Font {
    /// A font from the user's typography recipe: the same hierarchy, a chosen face and weight.
    static func themed(_ size: CGFloat, _ weight: Font.Weight = .regular, tokens: ThemeTokens) -> Font {
        .system(size: size * tokens.textScale, weight: weight, design: tokens.fontDesign)
    }
}

/// The built-in gallery's copy, kept beside the theme numbers so a card, onboarding and the
/// settings row cannot drift apart.
extension LookStyle {
    var detail: String {
        switch self {
        case .cosmic: return T.text(.themeCosmicDetail)
        case .aurora: return T.text(.themeAuroraDetail)
        case .sunset: return T.text(.themeSunsetDetail)
        case .glass: return T.text(.themeGlassDetail)
        case .obsidian: return T.text(.themeObsidianDetail)
        case .neonTokyo: return T.text(.themeNeonTokyoDetail)
        case .deepOcean: return T.text(.themeDeepOceanDetail)
        case .ember: return T.text(.themeEmberDetail)
        case .phantom: return T.text(.themePhantomDetail)
        case .tactical: return T.text(.themeTacticalDetail)
        case .nordic: return T.text(.themeNordicDetail)
        case .whiteout: return T.text(.themeWhiteoutDetail)
        case .synthwave: return T.text(.themeSynthwaveDetail)
        case .carbon: return T.text(.themeCarbonDetail)
        case .crimson: return T.text(.themeCrimsonDetail)
        case .arctic: return T.text(.themeArcticDetail)
        }
    }

    /// An ephemeral design used by the gallery and previews. It is never saved.
    var previewDesign: ThemeDesign {
        let (deep, middle, bright) = palette
        return ThemeDesign(id: "builtin-\(rawValue)", name: title, author: "Elvora", style: rawValue,
                           deep: ThemeDesign.hex(deep), middle: ThemeDesign.hex(middle), bright: ThemeDesign.hex(bright),
                           // The applied component tokens take the accent from defaultAccent. The
                           // preview must do the same; using the palette's bright for a white
                           // accent made Obsidian and Carbon preview a colour they never apply.
                           accent: ThemeDesign.hex(defaultAccent.colorRGB),
                           appearance: .defaults(for: self))
    }
}

extension AccentColor {
    var colorRGB: SIMD3<Float> {
        let colour = NSColor(color).usingColorSpace(.sRGB) ?? .systemBlue
        return SIMD3(Float(colour.redComponent), Float(colour.greenComponent), Float(colour.blueComponent))
    }
}

/// The quick recipes a user can apply from the gallery or Studio. They are intentionally few and
/// change related properties together, never one arbitrary knob.
enum ThemePreset: String, CaseIterable, Identifiable {
    case minimal, cinematic, immersive, neon, clean, performance, glass, highContrast

    var id: String { rawValue }

    var title: String {
        switch self {
        case .minimal: return "Minimal"
        case .cinematic: return "Cinematic"
        case .immersive: return "Immersive"
        case .neon: return "Neon"
        case .clean: return "Clean"
        case .performance: return "Performance"
        case .glass: return "Glass"
        case .highContrast: return "High Contrast"
        }
    }

    var symbol: String {
        switch self {
        case .minimal: return "minus.circle"
        case .cinematic: return "film"
        case .immersive: return "sparkles"
        case .neon: return "bolt.fill"
        case .clean: return "square.on.square"
        case .performance: return "speedometer"
        case .glass: return "cube.transparent"
        case .highContrast: return "circle.lefthalf.filled"
        }
    }

    func apply(to appearance: inout ThemeAppearance) {
        switch self {
        case .minimal:
            appearance.effects = .init(preset: .none, glow: 0, blur: 0.18, transparency: 0.72, shadow: 0.25, border: 0.2, depth: 0.15)
            appearance.surfaces = .init(style: .solid, cornerRadius: 12, panelOpacity: 0.92, cardOpacity: 0.82, borderWidth: 1, borderOpacity: 0.08, shadow: 0.22)
            appearance.background.kind = .theme
            appearance.background.intensity = 0.55
        case .cinematic:
            appearance.effects = .init(preset: .balanced, glow: 0.55, blur: 0.6, transparency: 0.52, shadow: 0.7, border: 0.45, depth: 0.65)
            appearance.surfaces = .init(style: .glass, cornerRadius: 18, panelOpacity: 0.66, cardOpacity: 0.42, borderWidth: 1, borderOpacity: 0.16, shadow: 0.65)
            appearance.background.kind = .atmosphere
            appearance.background.vignette = 0.55
            appearance.background.intensity = 1.1
        case .immersive:
            appearance.effects = .init(preset: .expressive, glow: 0.72, blur: 0.72, transparency: 0.42, shadow: 0.72, border: 0.55, depth: 0.8)
            appearance.surfaces = .init(style: .frosted, cornerRadius: 20, panelOpacity: 0.58, cardOpacity: 0.4, borderWidth: 1, borderOpacity: 0.22, shadow: 0.72)
            appearance.background.kind = .aurora
            appearance.background.animationSpeed = 1.25
            appearance.background.intensity = 1.25
            appearance.motion = .init(preset: .fluid, enabled: true, intensity: 1.2, speed: 1.12, hover: 1.1, background: 1.2)
        case .neon:
            appearance.effects = .init(preset: .expressive, glow: 0.82, blur: 0.55, transparency: 0.5, shadow: 0.6, border: 0.8, depth: 0.7)
            appearance.surfaces = .init(style: .outlined, cornerRadius: 14, panelOpacity: 0.52, cardOpacity: 0.34, borderWidth: 1.5, borderOpacity: 0.5, shadow: 0.6)
            appearance.background.kind = .particles
            appearance.background.particleDensity = 0.85
            appearance.background.saturation = 1.25
        case .clean:
            appearance.effects = .init(preset: .subtle, glow: 0.15, blur: 0.4, transparency: 0.7, shadow: 0.35, border: 0.25, depth: 0.3)
            appearance.surfaces = .init(style: .soft, cornerRadius: 14, panelOpacity: 0.88, cardOpacity: 0.68, borderWidth: 1, borderOpacity: 0.1, shadow: 0.36)
            appearance.background.kind = .gradient
            appearance.background.intensity = 0.7
            appearance.motion = .init(preset: .subtle, enabled: true, intensity: 0.5, speed: 0.8, hover: 0.6, background: 0.5)
        case .performance:
            appearance.effects = .init(preset: .none, glow: 0, blur: 0, transparency: 0.94, shadow: 0.1, border: 0.1, depth: 0)
            appearance.surfaces = .init(style: .solid, cornerRadius: 10, panelOpacity: 1, cardOpacity: 0.96, borderWidth: 1, borderOpacity: 0.06, shadow: 0.08)
            appearance.background.kind = .solid
            appearance.background.intensity = 0.3
            appearance.motion = .init(preset: .still, enabled: false, intensity: 0, speed: 0.2, hover: 0, background: 0)
        case .glass:
            appearance.effects = .init(preset: .balanced, glow: 0.4, blur: 0.8, transparency: 0.7, shadow: 0.6, border: 0.4, depth: 0.6)
            appearance.surfaces = .init(style: .glass, cornerRadius: 20, panelOpacity: 0.58, cardOpacity: 0.38, borderWidth: 1, borderOpacity: 0.18, shadow: 0.62)
            appearance.background.kind = .theme
        case .highContrast:
            appearance.effects = .init(preset: .subtle, glow: 0.1, blur: 0.2, transparency: 0.9, shadow: 0.5, border: 0.85, depth: 0.35)
            appearance.surfaces = .init(style: .outlined, cornerRadius: 12, panelOpacity: 0.94, cardOpacity: 0.88, borderWidth: 2, borderOpacity: 0.55, shadow: 0.45)
            appearance.background.kind = .gradient
            appearance.background.saturation = 0.35
            appearance.background.intensity = 0.45
        }
        appearance.version = ThemeDesign.currentVersion
    }
}

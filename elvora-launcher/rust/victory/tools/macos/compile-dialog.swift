// compile-dialog — the compile prompt and progress card for victory.sh,
// drawn in Elvora's theme: the BannerGlass card and the VXPreparationCard
// layout (icon, title, percent, capsule bar, stage, counts, note) with the
// colour tokens of the look and accent saved in Elvora's preferences.
//
//   compile-dialog ask
//       Prints the chosen button title and exits 0: "Compile first" (the
//       default; Return), "Don't ask again", or "Play now" (Escape, or 120 s
//       without an answer).
//   compile-dialog progress <log> <script-pid>
//       Shows the compile steps of <log> with a loading bar, until
//       `[precompile] finished` is in the log or the script is gone; then
//       shows the result for a moment and exits 0.
//
// Built on demand by tools/macos/victory.sh, which keeps the system dialog
// and the notification as the fallback when swiftc is not there.
import AppKit
import Darwin
import QuartzCore

// MARK: - Colour and theme

struct RGBA {
    var r: CGFloat
    var g: CGFloat
    var b: CGFloat
    var a: CGFloat

    init(_ r: CGFloat, _ g: CGFloat, _ b: CGFloat, _ a: CGFloat = 1) {
        self.r = r
        self.g = g
        self.b = b
        self.a = a
    }

    /// `#RRGGBB` (the hex strings of Elvora's ThemeDesign).
    init?(hex: String, alpha: CGFloat = 1) {
        var digits = hex
        if digits.hasPrefix("#") { digits.removeFirst() }
        guard digits.count == 6, let value = UInt32(digits, radix: 16) else { return nil }
        self.init(CGFloat((value >> 16) & 0xFF) / 255, CGFloat((value >> 8) & 0xFF) / 255, CGFloat(value & 0xFF) / 255, alpha)
    }

    func alpha(_ a: CGFloat) -> RGBA { RGBA(r, g, b, a) }

    var color: NSColor { NSColor(srgbRed: r, green: g, blue: b, alpha: a) }
    var cg: CGColor { CGColor(srgbRed: r, green: g, blue: b, alpha: a) }
}

func rgb(_ r: CGFloat, _ g: CGFloat, _ b: CGFloat) -> RGBA { RGBA(r, g, b) }

func linear(_ c: CGFloat) -> CGFloat { c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4) }

func luminance(_ c: RGBA) -> CGFloat { 0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b) }

func contrast(_ a: RGBA, _ b: RGBA) -> CGFloat {
    let la = luminance(a), lb = luminance(b)
    return (max(la, lb) + 0.05) / (min(la, lb) + 0.05)
}

/// One of Elvora's 16 looks (LookStyle in ElvoraCore, in its raw-value order).
struct Look {
    let deep: RGBA
    let middle: RGBA
    let bright: RGBA
    let defaultAccent: String
}

let looks: [Look] = [
    Look(deep: rgb(0.031, 0.035, 0.043), middle: rgb(0.075, 0.082, 0.094), bright: rgb(0.910, 0.914, 0.929), defaultAccent: "white"),   // 0 cosmic
    Look(deep: rgb(0.006, 0.030, 0.045), middle: rgb(0.020, 0.300, 0.300), bright: rgb(0.560, 1.000, 0.780), defaultAccent: "mint"),    // 1 aurora
    Look(deep: rgb(0.060, 0.010, 0.040), middle: rgb(0.520, 0.110, 0.220), bright: rgb(1.000, 0.640, 0.330), defaultAccent: "coral"),   // 2 sunset
    Look(deep: rgb(0.016, 0.063, 0.110), middle: rgb(0.110, 0.310, 0.450), bright: rgb(0.812, 0.937, 1.000), defaultAccent: "ice"),     // 3 glass
    Look(deep: rgb(0.010, 0.011, 0.013), middle: rgb(0.040, 0.043, 0.048), bright: rgb(0.930, 0.936, 0.946), defaultAccent: "white"),   // 4 obsidian
    Look(deep: rgb(0.010, 0.014, 0.030), middle: rgb(0.080, 0.018, 0.120), bright: rgb(0.000, 0.910, 1.000), defaultAccent: "ice"),     // 5 neonTokyo
    Look(deep: rgb(0.004, 0.025, 0.055), middle: rgb(0.025, 0.165, 0.260), bright: rgb(0.500, 0.890, 1.000), defaultAccent: "ice"),     // 6 deepOcean
    Look(deep: rgb(0.035, 0.024, 0.018), middle: rgb(0.210, 0.085, 0.030), bright: rgb(1.000, 0.610, 0.300), defaultAccent: "gold"),    // 7 ember
    Look(deep: rgb(0.030, 0.016, 0.055), middle: rgb(0.135, 0.060, 0.240), bright: rgb(0.800, 0.610, 1.000), defaultAccent: "violet"),  // 8 phantom
    Look(deep: rgb(0.022, 0.030, 0.024), middle: rgb(0.090, 0.120, 0.085), bright: rgb(0.760, 0.670, 0.450), defaultAccent: "gold"),    // 9 tactical
    Look(deep: rgb(0.040, 0.060, 0.080), middle: rgb(0.150, 0.230, 0.300), bright: rgb(0.850, 0.940, 1.000), defaultAccent: "ice"),     // 10 nordic
    Look(deep: rgb(0.830, 0.810, 0.760), middle: rgb(0.950, 0.930, 0.890), bright: rgb(0.120, 0.170, 0.300), defaultAccent: "blue"),    // 11 whiteout
    Look(deep: rgb(0.040, 0.008, 0.070), middle: rgb(0.200, 0.030, 0.250), bright: rgb(1.000, 0.300, 0.580), defaultAccent: "violet"),  // 12 synthwave
    Look(deep: rgb(0.018, 0.020, 0.022), middle: rgb(0.090, 0.095, 0.100), bright: rgb(0.640, 0.680, 0.720), defaultAccent: "white"),   // 13 carbon
    Look(deep: rgb(0.026, 0.008, 0.012), middle: rgb(0.160, 0.020, 0.035), bright: rgb(1.000, 0.330, 0.360), defaultAccent: "coral"),   // 14 crimson
    Look(deep: rgb(0.024, 0.051, 0.071), middle: rgb(0.082, 0.157, 0.200), bright: rgb(0.737, 0.875, 0.918), defaultAccent: "ice"),     // 15 arctic
]

let accentColours: [String: RGBA] = [
    "blue": rgb(0.31, 0.58, 1.0),
    "mint": rgb(0.36, 0.92, 0.74),
    "coral": rgb(1.0, 0.50, 0.40),
    "violet": rgb(0.66, 0.52, 1.0),
    "gold": rgb(1.0, 0.80, 0.36),
    "white": rgb(0.910, 0.914, 0.929),
    "ice": rgb(0.54, 0.85, 1.0),
]

/// The drawn part of ThemeTokens: the look's palette, the appearance
/// defaults of ThemeDesign.defaults(for:) (with Arctic's own recipe) and the
/// accent saved in Elvora's preferences.
struct Tokens {
    var accent: RGBA
    var text: RGBA
    var muted: RGBA
    var surface: RGBA
    var card: RGBA
    var border: RGBA
    var glow: RGBA
    var isGlass: Bool
    var reduceMotion: Bool
    var cornerRadius: CGFloat
    var borderWidth: CGFloat
    var glowIntensity: CGFloat

    var bannerRadius: CGFloat { min(24, max(14, cornerRadius + 2)) }
    var bannerGlyphRadius: CGFloat { max(10, bannerRadius - 6) }

    /// ThemeTokens.onAccent: dark ink or white, whichever reads better on the accent.
    var onAccent: RGBA {
        let ink = rgb(0.027, 0.078, 0.133)
        return contrast(ink, accent) > contrast(rgb(1, 1, 1), accent) ? ink : rgb(1, 1, 1)
    }
}

/// Elvora's saved preferences, from the launcher's defaults domain (the plist
/// key `Elvora.preferences.v1` holds JSON), with the plist file as fallback.
func elvoraPreferences() -> [String: Any] {
    let home = FileManager.default.homeDirectoryForCurrentUser
    if let prefs = UserDefaults(suiteName: "org.elvora.launcher"),
       let data = prefs.data(forKey: "Elvora.preferences.v1"),
       let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
        return obj
    }
    let plist = home.appendingPathComponent("Library/Preferences/org.elvora.launcher.plist")
    if let data = try? Data(contentsOf: plist),
       let obj = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any],
       let prefsData = obj["Elvora.preferences.v1"] as? Data,
       let prefs = try? JSONSerialization.jsonObject(with: prefsData) as? [String: Any] {
        return prefs
    }
    return [:]
}

func loadTokens() -> Tokens {
    let prefs = elvoraPreferences()
    var style = prefs["theme"] as? Int ?? 0
    if !(0..<looks.count).contains(style) { style = 0 }
    let accentName = prefs["accent"] as? String
    let reduceMotion = prefs["reducedMotion"] as? Bool ?? false
    var look = looks[style]

    // A theme made in the Studio: its palette and accent, with the defaults of
    // its style for the rest. (The optional v2 component recipe is not read.)
    if let id = prefs["customTheme"] as? String, !id.isEmpty, !id.contains("/"), id != ".", id != ".." {
        let home = FileManager.default.homeDirectoryForCurrentUser
        let url = home.appendingPathComponent("Application Support/Elvora/Themes/\(id)/theme.json")
        if let data = try? Data(contentsOf: url),
           let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
            if let s = obj["style"] as? Int, (0..<looks.count).contains(s) { style = s; look = looks[s] }
            look = Look(deep: (obj["deep"] as? String).flatMap { RGBA(hex: $0) } ?? look.deep,
                        middle: (obj["middle"] as? String).flatMap { RGBA(hex: $0) } ?? look.middle,
                        bright: (obj["bright"] as? String).flatMap { RGBA(hex: $0) } ?? look.bright,
                        defaultAccent: look.defaultAccent)
            var accent = (obj["accent"] as? String).flatMap { RGBA(hex: $0) } ?? rgb(0.31, 0.58, 1.0)
            accent.a = 1
            return finishTokens(style: style, look: look, accent: accent, reduceMotion: reduceMotion)
        }
    }
    // An accent a newer launcher saved and this one does not know is Blue (AccentColor).
    let accent: RGBA
    if let name = accentName {
        accent = accentColours[name] ?? accentColours["blue"]!
    } else {
        accent = accentColours[look.defaultAccent] ?? accentColours["blue"]!
    }
    return finishTokens(style: style, look: look, accent: accent, reduceMotion: reduceMotion)
}

func finishTokens(style: Int, look: Look, accent: RGBA, reduceMotion: Bool) -> Tokens {
    let isGlass = style == 3
    let isLight = style == 11
    // ThemeDesign.defaults(for:), then the Arctic recipe.
    var surfaceHex = RGBA(hex: hexString(look.deep))!
    var cardHex = RGBA(hex: hexString(look.middle))!
    var borderHex = RGBA(hex: "#FFFFFF")!
    var textHex = RGBA(hex: "#F4F6F9")!
    var mutedHex = RGBA(hex: "#AAB0BA")!
    var glow = look.bright
    var panelOpacity: CGFloat = isGlass ? 0.62 : 0.78
    var cardOpacity: CGFloat = isGlass ? 0.46 : 0.58
    var cornerRadius: CGFloat = 16
    var borderWidth: CGFloat = 1
    var borderOpacity: CGFloat = 0.16
    var glowIntensity: CGFloat = isGlass ? 0.36 : 0.45
    if style == 15 {
        surfaceHex = RGBA(hex: "#0A1318")!
        cardHex = RGBA(hex: "#0E171D")!
        borderHex = RGBA(hex: "#D8EAF0")!
        textHex = RGBA(hex: "#F2F7F9")!
        mutedHex = RGBA(hex: "#C4D6DC")!
        glow = RGBA(hex: "#8FD3E8")!
        panelOpacity = 0.82
        cardOpacity = 0.82
        cornerRadius = 20
        borderWidth = 1
        borderOpacity = 0.16
        glowIntensity = 0.22
    }
    var surface = surfaceHex.alpha(panelOpacity)
    var card = cardHex.alpha(cardOpacity)
    var border = borderHex.alpha(borderOpacity)
    var text = textHex
    var muted = mutedHex.alpha(0.72)
    if isLight {
        // A white theme's panels are smoked, with white ink.
        text = rgb(1, 1, 1)
        muted = rgb(1, 1, 1).alpha(0.72)
        surface = rgb(0, 0, 0).alpha(0.64)
        card = rgb(0, 0, 0).alpha(0.48)
        border = rgb(1, 1, 1).alpha(0.26)
    }
    return Tokens(accent: accent, text: text, muted: muted, surface: surface, card: card, border: border,
                  glow: glow, isGlass: isGlass, reduceMotion: reduceMotion,
                  cornerRadius: cornerRadius, borderWidth: borderWidth, glowIntensity: glowIntensity)
}

func hexString(_ c: RGBA) -> String {
    func byte(_ v: CGFloat) -> Int { Int((min(1, max(0, v)) * 255).rounded()) }
    return String(format: "#%02X%02X%02X", byte(c.r), byte(c.g), byte(c.b))
}

// MARK: - Text, symbols and shared drawing

let numberFormat: NumberFormatter = {
    let f = NumberFormatter()
    f.numberStyle = .decimal
    f.usesGroupingSeparator = true
    f.maximumFractionDigits = 0
    return f
}()

func fmt(_ n: Int) -> String { numberFormat.string(from: NSNumber(value: n)) ?? String(n) }

/// The view both cards share: a flipped canvas with the Elvora theme and the
/// drawing helpers for the banner background, text, symbols and bars.
class CardView: NSView {
    let tokens: Tokens

    init(tokens: Tokens, frame: NSRect) {
        self.tokens = tokens
        super.init(frame: frame)
        wantsLayer = true
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func hitTest(_ point: NSPoint) -> NSView? { self }

    /// BannerGlass, the non-glass branch: a black floor, the theme surface at
    /// near-solid strength, the accent-to-glow sheen and the accent rim.
    /// Glass themes get the pane of ice over the window's blur material.
    func drawBanner(_ ctx: CGContext) {
        let rect = bounds
        let radius = tokens.bannerRadius
        let shape = CGPath(roundedRect: rect, cornerWidth: radius, cornerHeight: radius, transform: nil)
        let space = CGColorSpace(name: CGColorSpace.sRGB)!
        if tokens.isGlass {
            ctx.saveGState()
            ctx.addPath(shape)
            ctx.clip()
            ctx.setFillColor(CGColor(srgbRed: 0.016, green: 0.063, blue: 0.110, alpha: 0.72))
            ctx.fill(rect)
            if let g = CGGradient(colorsSpace: space, colors: [
                CGColor(srgbRed: 1, green: 1, blue: 1, alpha: 0.09),
                CGColor(srgbRed: 1, green: 1, blue: 1, alpha: 0.02),
                CGColor(srgbRed: 0.54, green: 0.85, blue: 1, alpha: 0.06),
            ] as CFArray, locations: [0, 0.6, 1]) {
                ctx.drawLinearGradient(g, start: CGPoint(x: rect.minX, y: rect.minY), end: CGPoint(x: rect.maxX, y: rect.maxY), options: [])
            }
            ctx.restoreGState()
            let lw: CGFloat = 1
            let rim = CGPath(roundedRect: rect.insetBy(dx: lw / 2, dy: lw / 2), cornerWidth: radius - lw / 2, cornerHeight: radius - lw / 2, transform: nil)
            ctx.addPath(rim)
            ctx.setLineWidth(lw)
            ctx.setStrokeColor(CGColor(srgbRed: 1, green: 1, blue: 1, alpha: 0.22))
            ctx.strokePath()
            return
        }
        ctx.saveGState()
        ctx.addPath(shape)
        ctx.clip()
        ctx.setFillColor(CGColor(srgbRed: 0, green: 0, blue: 0, alpha: 0.58))
        ctx.fill(rect)
        let s = tokens.surface
        ctx.setFillColor(CGColor(srgbRed: s.r, green: s.g, blue: s.b, alpha: min(1, s.a * 0.92)))
        ctx.fill(rect)
        let a = tokens.accent
        let g0 = tokens.glow
        if let g = CGGradient(colorsSpace: space, colors: [
            CGColor(srgbRed: a.r, green: a.g, blue: a.b, alpha: 0.16),
            CGColor(srgbRed: a.r, green: a.g, blue: a.b, alpha: 0),
            CGColor(srgbRed: g0.r, green: g0.g, blue: g0.b, alpha: 0.05),
        ] as CFArray, locations: [0, 0.55, 1]) {
            ctx.drawLinearGradient(g, start: CGPoint(x: rect.minX, y: rect.minY), end: CGPoint(x: rect.maxX, y: rect.maxY), options: [])
        }
        ctx.restoreGState()
        let lw = max(1, tokens.borderWidth)
        let rim = CGPath(roundedRect: rect.insetBy(dx: lw / 2, dy: lw / 2), cornerWidth: max(0, radius - lw / 2), cornerHeight: max(0, radius - lw / 2), transform: nil)
        ctx.addPath(rim)
        ctx.setLineWidth(lw)
        ctx.setStrokeColor(CGColor(srgbRed: a.r, green: a.g, blue: a.b, alpha: 0.34))
        ctx.strokePath()
    }

    func drawSymbol(_ name: String, in rect: CGRect, pointSize: CGFloat, weight: NSFont.Weight, color: RGBA) {
        let config = NSImage.SymbolConfiguration(pointSize: pointSize, weight: weight)
            .applying(NSImage.SymbolConfiguration(paletteColors: [color.color]))
        guard let image = NSImage(systemSymbolName: name, accessibilityDescription: nil)?.withSymbolConfiguration(config) else { return }
        let size = image.size
        let r = CGRect(x: rect.midX - size.width / 2, y: rect.midY - size.height / 2, width: size.width, height: size.height)
        image.draw(in: r, from: .zero, operation: .sourceOver, fraction: 1, respectFlipped: true, hints: nil)
    }

    func textSize(_ s: String, font: NSFont) -> NSSize {
        (s as NSString).size(withAttributes: [.font: font])
    }

    func drawText(_ s: String, at point: CGPoint, font: NSFont, color: RGBA) {
        let attr = NSAttributedString(string: s, attributes: [.font: font, .foregroundColor: color.color])
        attr.draw(at: point)
    }

    /// A single line centred vertically in `row`; `x` is the left edge, or
    /// the right edge when `alignRight`.
    func drawInRow(_ s: String, row: CGRect, x: CGFloat, font: NSFont, color: RGBA, alignRight: Bool) {
        let size = textSize(s, font: font)
        let y = row.minY + (row.height - size.height) / 2
        drawText(s, at: CGPoint(x: alignRight ? x - size.width : x, y: y), font: font, color: color)
    }

    func drawCentered(_ s: String, in rect: CGRect, font: NSFont, color: RGBA) {
        let size = textSize(s, font: font)
        drawText(s, at: CGPoint(x: rect.midX - size.width / 2, y: rect.midY - size.height / 2), font: font, color: color)
    }

    /// One line in `rect` (centred vertically), cut with an ellipsis if long.
    func drawTruncated(_ s: String, in rect: CGRect, font: NSFont, color: RGBA) {
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byTruncatingTail
        let attr = NSAttributedString(string: s, attributes: [.font: font, .foregroundColor: color.color, .paragraphStyle: style])
        let h = ceil(textSize(s, font: font).height)
        let r = CGRect(x: rect.minX, y: rect.minY + max(0, (rect.height - h) / 2), width: rect.width, height: h)
        attr.draw(with: r, options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine])
    }

    /// Components.ProgressLine: capsule track white 0.16, capsule fill in the
    /// accent with its glow; Components.IndeterminateLine: a fading accent
    /// segment that sweeps along the track while a stage has no count.
    func drawBar(_ ctx: CGContext, rect: CGRect, fraction: Double?, shown: Double, sweeping: Bool, sweep: CGFloat) {
        let r = rect.height / 2
        let track = CGPath(roundedRect: rect, cornerWidth: r, cornerHeight: r, transform: nil)
        ctx.addPath(track)
        ctx.setFillColor(CGColor(srgbRed: 1, green: 1, blue: 1, alpha: 0.16))
        ctx.fillPath()
        let a = tokens.accent
        if sweeping {
            ctx.saveGState()
            ctx.addPath(track)
            ctx.clip()
            let w = rect.width * 0.4
            let x = rect.minX - w + (rect.width + w) * sweep
            let seg = CGRect(x: x, y: rect.minY, width: w, height: rect.height)
            ctx.addPath(CGPath(roundedRect: seg, cornerWidth: r, cornerHeight: r, transform: nil))
            ctx.clip()
            if let g = CGGradient(colorsSpace: CGColorSpace(name: CGColorSpace.sRGB)!, colors: [
                CGColor(srgbRed: a.r, green: a.g, blue: a.b, alpha: 0),
                CGColor(srgbRed: a.r, green: a.g, blue: a.b, alpha: 1),
                CGColor(srgbRed: a.r, green: a.g, blue: a.b, alpha: 0),
            ] as CFArray, locations: [0, 0.5, 1]) {
                ctx.drawLinearGradient(g, start: CGPoint(x: seg.minX, y: seg.midY), end: CGPoint(x: seg.maxX, y: seg.midY), options: [])
            }
            ctx.restoreGState()
            return
        }
        let f = fraction ?? shown
        guard f > 0.0005 else { return }
        let w = max(rect.height, rect.width * CGFloat(min(1, max(0, f))))
        let fill = CGRect(x: rect.minX, y: rect.minY, width: w, height: rect.height)
        ctx.saveGState()
        ctx.setShadow(offset: .zero, blur: 8, color: CGColor(srgbRed: a.r, green: a.g, blue: a.b, alpha: 0.6))
        ctx.addPath(CGPath(roundedRect: fill, cornerWidth: r, cornerHeight: r, transform: nil))
        ctx.setFillColor(a.cg)
        ctx.fillPath()
        ctx.restoreGState()
    }
}

// MARK: - Windows

final class CardPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }
}

/// The display the pointer is on: the one the Play click came from.
func screenForDialog() -> NSScreen? {
    let mouse = NSEvent.mouseLocation
    return NSScreen.screens.first { NSMouseInRect(mouse, $0.frame, false) } ?? NSScreen.main ?? NSScreen.screens.first
}

/// A borderless panel with a clear background: the card itself is the window,
/// over every space (also a fullscreen launcher).
func makePanel(title: String, size: CGSize, tokens: Tokens, level: NSWindow.Level, centerOffset: CGFloat) -> CardPanel {
    let screen = screenForDialog()
    let vf = screen?.visibleFrame ?? CGRect(x: 0, y: 0, width: 1440, height: 900)
    let origin = CGPoint(x: (vf.midX - size.width / 2).rounded(), y: (vf.midY - size.height / 2 + centerOffset).rounded())
    let panel = CardPanel(contentRect: CGRect(origin: origin, size: size), styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
    panel.title = title
    panel.isOpaque = false
    panel.backgroundColor = .clear
    panel.hasShadow = true
    panel.level = level
    panel.isReleasedWhenClosed = false
    panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary]
    panel.isMovableByWindowBackground = false
    panel.hidesOnDeactivate = false
    panel.appearance = NSAppearance(named: .darkAqua)
    panel.animationBehavior = .none
    return panel
}

func attach(content: CardView, to panel: CardPanel, tokens: Tokens, size: CGSize) {
    if tokens.isGlass {
        // The blur behind the pane of ice.
        let fx = NSVisualEffectView(frame: CGRect(origin: .zero, size: size))
        fx.material = .hudWindow
        fx.blendingMode = .behindWindow
        fx.state = .active
        fx.wantsLayer = true
        fx.layer?.cornerRadius = tokens.bannerRadius
        fx.layer?.cornerCurve = .continuous
        fx.layer?.masksToBounds = true
        fx.addSubview(content)
        panel.contentView = fx
    } else {
        panel.contentView = content
    }
}

func showPanel(_ panel: CardPanel, tokens: Tokens, key: Bool) {
    panel.alphaValue = tokens.reduceMotion ? 1 : 0
    if key {
        panel.makeKeyAndOrderFront(nil)
        if #available(macOS 14.0, *) {
            NSApp.activate()
        } else {
            NSApp.activate(ignoringOtherApps: true)
        }
        // An accessory app started by the launcher may not get cooperative
        // activation: ask for it the old way too, so the prompt takes keys.
        NSApp.activate(ignoringOtherApps: true)
    } else {
        panel.orderFrontRegardless()
    }
    if !tokens.reduceMotion {
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.16
            ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
            panel.animator().alphaValue = 1
        }
    }
}

func fadeOutAndExit(_ panel: NSWindow, tokens: Tokens) {
    if tokens.reduceMotion { exit(0) }
    NSAnimationContext.runAnimationGroup { ctx in
        ctx.duration = 0.18
        panel.animator().alphaValue = 0
    }
    // The exit does not wait on the animation's completion: a window that is
    // not on screen may never animate, and the answer is already printed.
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { exit(0) }
}

// MARK: - The ask card

struct AskMetrics {
    let size: CGSize
    let tile: CGRect
    let textX: CGFloat
    let titleY: CGFloat
    let title: String
    let titleFont: NSFont
    let body: NSAttributedString
    let bodyRect: CGRect
    let buttons: [(title: String, primary: Bool, rect: CGRect)]
    let buttonFont: NSFont
    let primaryFont: NSFont
}

func askMetrics(tokens: Tokens) -> AskMetrics {
    let width: CGFloat = 600
    let padX: CGFloat = 26
    let padTop: CGFloat = 24
    let padBottom: CGFloat = 22
    let tileSide: CGFloat = 46
    let textX = padX + tileSide + 16
    let textW = width - textX - padX

    let title = "Compile before play?"
    let titleFont = NSFont.systemFont(ofSize: 20, weight: .semibold)
    let bodyFont = NSFont.systemFont(ofSize: 13.5, weight: .regular)
    let bodyText = "Compile first waits a few minutes: it translates the game's shaders into the cache and maps its Xbox functions ahead of time, so the game has less work while you play."
    let paragraph = NSMutableParagraphStyle()
    paragraph.lineSpacing = 3
    paragraph.lineBreakMode = .byWordWrapping
    let body = NSAttributedString(string: bodyText, attributes: [.font: bodyFont, .foregroundColor: tokens.muted.color, .paragraphStyle: paragraph])
    let bodyH = ceil(body.boundingRect(with: NSSize(width: textW, height: .greatestFiniteMagnitude), options: [.usesLineFragmentOrigin, .usesFontLeading]).height)
    let titleH = ceil(("Compile before play?" as NSString).size(withAttributes: [.font: titleFont]).height)
    let headerH = max(tileSide, titleH + 8 + bodyH)

    let buttonFont = NSFont.systemFont(ofSize: 13, weight: .medium)
    let primaryFont = NSFont.systemFont(ofSize: 13, weight: .semibold)
    let specs: [(String, Bool)] = [("Don't ask again", false), ("Play now", false), ("Compile first", true)]
    let buttonH: CGFloat = 34
    let gap: CGFloat = 10
    let widths: [CGFloat] = specs.map { spec in
        let font = spec.1 ? primaryFont : buttonFont
        let tw = (spec.0 as NSString).size(withAttributes: [.font: font]).width
        return ceil(tw) + (spec.1 ? 32 : 26)
    }
    let buttonsW = widths.reduce(0, +) + gap * CGFloat(specs.count - 1)
    let buttonsY = padTop + headerH + 22
    var x = width - padX - buttonsW
    var buttons: [(title: String, primary: Bool, rect: CGRect)] = []
    for (i, spec) in specs.enumerated() {
        buttons.append((spec.0, spec.1, CGRect(x: x, y: buttonsY, width: widths[i], height: buttonH)))
        x += widths[i] + gap
    }
    let size = CGSize(width: width, height: buttonsY + buttonH + padBottom)
    return AskMetrics(size: size,
                      tile: CGRect(x: padX, y: padTop, width: tileSide, height: tileSide),
                      textX: textX,
                      titleY: padTop + 1,
                      title: title,
                      titleFont: titleFont,
                      body: body,
                      bodyRect: CGRect(x: textX, y: padTop + titleH + 8, width: textW, height: bodyH),
                      buttons: buttons,
                      buttonFont: buttonFont,
                      primaryFont: primaryFont)
}

final class AskView: CardView {
    let metrics: AskMetrics
    var hovered: Int?
    var pressed: Int?
    var focused = 2 // "Compile first"
    var done = false
    var onChoose: ((String) -> Void)?

    init(tokens: Tokens, metrics: AskMetrics) {
        self.metrics = metrics
        super.init(tokens: tokens, frame: CGRect(origin: .zero, size: metrics.size))
        setAccessibilityLabel("Compile before play?")
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for area in trackingAreas { removeTrackingArea(area) }
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseMoved, .mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil))
    }

    private func button(at point: CGPoint) -> Int? {
        metrics.buttons.firstIndex { $0.rect.contains(point) }
    }

    override func mouseMoved(with event: NSEvent) {
        let hit = button(at: convert(event.locationInWindow, from: nil))
        if hit != hovered {
            hovered = hit
            needsDisplay = true
        }
    }

    override func mouseExited(with event: NSEvent) {
        if hovered != nil {
            hovered = nil
            needsDisplay = true
        }
    }

    override func mouseDown(with event: NSEvent) {
        guard !done else { return }
        pressed = button(at: convert(event.locationInWindow, from: nil))
        needsDisplay = true
    }

    override func mouseUp(with event: NSEvent) {
        guard !done else { return }
        let hit = button(at: convert(event.locationInWindow, from: nil))
        if let hit, hit == pressed { choose(hit) }
        pressed = nil
        needsDisplay = true
    }

    /// The "Play now" button: the answer to Escape and to the time out.
    private var playNow: Int { metrics.buttons.firstIndex { $0.title == "Play now" } ?? 1 }

    override func keyDown(with event: NSEvent) {
        guard !done else { return }
        let count = metrics.buttons.count
        switch event.keyCode {
        case 36, 76, 49: choose(focused) // Return, Enter, Space
        case 53: choose(playNow) // Escape: Play now
        case 48: focused = (focused + (event.modifierFlags.contains(.shift) ? count - 1 : 1)) % count
        case 123: focused = (focused + count - 1) % count
        case 124: focused = (focused + 1) % count
        default:
            super.keyDown(with: event)
            return
        }
        needsDisplay = true
    }

    override func cancelOperation(_ sender: Any?) { choose(playNow) }

    private func choose(_ index: Int) {
        guard !done, index >= 0, index < metrics.buttons.count else { return }
        done = true
        onChoose?(metrics.buttons[index].title)
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        drawBanner(ctx)
        let m = metrics
        let a = tokens.accent

        // NoticeToast's glyph tile.
        let tile = CGPath(roundedRect: m.tile, cornerWidth: tokens.bannerGlyphRadius, cornerHeight: tokens.bannerGlyphRadius, transform: nil)
        ctx.addPath(tile)
        ctx.setFillColor(CGColor(srgbRed: a.r, green: a.g, blue: a.b, alpha: 0.14))
        ctx.fillPath()
        ctx.addPath(tile)
        ctx.setLineWidth(1)
        ctx.setStrokeColor(CGColor(srgbRed: a.r, green: a.g, blue: a.b, alpha: 0.22))
        ctx.strokePath()
        drawSymbol("square.stack.3d.up.fill", in: m.tile, pointSize: 19, weight: .semibold, color: tokens.accent)

        drawText(m.title, at: CGPoint(x: m.textX, y: m.titleY), font: m.titleFont, color: tokens.text)
        m.body.draw(with: m.bodyRect, options: [.usesLineFragmentOrigin, .usesFontLeading])

        for (i, b) in m.buttons.enumerated() {
            drawButton(ctx, rect: b.rect, title: b.title, primary: b.primary,
                       hovered: hovered == i, pressed: pressed == i, focused: focused == i,
                       font: b.primary ? m.primaryFont : m.buttonFont)
        }
    }

    /// ThemeGallery's pill and primary button styles: a 34 pt capsule; the
    /// primary in the accent with onAccent ink and the glow shadow, the others
    /// on the card colour with the theme border and text.
    private func drawButton(_ ctx: CGContext, rect: CGRect, title: String, primary: Bool, hovered: Bool, pressed: Bool, focused: Bool, font: NSFont) {
        let r = rect.height / 2
        let shape = CGPath(roundedRect: rect, cornerWidth: r, cornerHeight: r, transform: nil)
        if primary {
            let a = tokens.accent
            let g = tokens.glow
            let alpha: CGFloat = pressed ? 0.78 : (hovered ? 0.94 : 1)
            ctx.saveGState()
            ctx.setShadow(offset: .zero, blur: focused ? 16 : 12,
                          color: CGColor(srgbRed: g.r, green: g.g, blue: g.b, alpha: tokens.glowIntensity * (focused ? 0.55 : 0.45)))
            ctx.addPath(shape)
            ctx.setFillColor(CGColor(srgbRed: a.r, green: a.g, blue: a.b, alpha: alpha))
            ctx.fillPath()
            ctx.restoreGState()
            drawCentered(title, in: rect, font: font, color: tokens.onAccent)
        } else {
            let c = tokens.card
            let factor: CGFloat = pressed ? 0.95 : (hovered ? 0.84 : 0.66)
            ctx.addPath(shape)
            ctx.setFillColor(CGColor(srgbRed: c.r, green: c.g, blue: c.b, alpha: min(1, c.a * factor)))
            ctx.fillPath()
            let b = tokens.border
            let borderAlpha = hovered ? min(1, b.a * 2) : b.a
            ctx.addPath(shape)
            ctx.setLineWidth(max(1, tokens.borderWidth))
            ctx.setStrokeColor(CGColor(srgbRed: b.r, green: b.g, blue: b.b, alpha: borderAlpha))
            ctx.strokePath()
            drawCentered(title, in: rect, font: font, color: tokens.text.alpha(pressed ? 0.65 : (hovered ? 0.98 : 0.86)))
        }
        if focused {
            let ring = rect.insetBy(dx: -3.5, dy: -3.5)
            let a = tokens.accent
            ctx.addPath(CGPath(roundedRect: ring, cornerWidth: ring.height / 2, cornerHeight: ring.height / 2, transform: nil))
            ctx.setLineWidth(2)
            ctx.setStrokeColor(CGColor(srgbRed: a.r, green: a.g, blue: a.b, alpha: 0.9))
            ctx.strokePath()
        }
    }
}

final class AskDelegate: NSObject, NSApplicationDelegate {
    let tokens: Tokens
    let metrics: AskMetrics
    let view: AskView
    let panel: CardPanel
    let started = Date()
    var timer: Timer?
    private var finished = false

    override init() {
        tokens = loadTokens()
        metrics = askMetrics(tokens: tokens)
        view = AskView(tokens: tokens, metrics: metrics)
        panel = makePanel(title: "Compile before play?", size: metrics.size, tokens: tokens, level: .modalPanel, centerOffset: 24)
        super.init()
        view.onChoose = { [weak self] title in self?.finish(title) }
        attach(content: view, to: panel, tokens: tokens, size: metrics.size)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        showPanel(panel, tokens: tokens, key: true)
        panel.makeFirstResponder(view)
        let t = Timer(timeInterval: 0.5, repeats: true) { [weak self] _ in
            guard let self, !self.finished else { return }
            if Date().timeIntervalSince(self.started) >= 120 { self.finish("Play now") }
        }
        RunLoop.main.add(t, forMode: .common)
        timer = t
    }

    private func finish(_ title: String) {
        // The view marks itself done before it calls this, so the guard is
        // the delegate's own.
        guard !finished else { return }
        finished = true
        view.done = true
        timer?.invalidate()
        print(title)
        fflush(stdout)
        fadeOutAndExit(panel, tokens: tokens)
    }
}

// MARK: - The progress card

enum Phase { case waiting, interpret, shaders, pipelines, finished, stopped }

struct LogState {
    var phase: Phase = .waiting
    var failed: [String] = []
    var functions: Int?
    var shaderTotal: Int?
    var shadersDone = 0
    var shadersBad: Int?
    var shaderSecs = 0
    var shadersFinal = false
    var warmKnown: Int?
    var warmToMake: Int?
    var warmDone = 0
    var warmSecs = 0
    var warmMade: Int?
    var warmRefused: Int?
    var warmCrashed: Int?
    var warmFinal = false
}

let regexCache = NSCache<NSString, NSRegularExpression>()

func captures(_ pattern: String, _ line: String) -> [String]? {
    let regex: NSRegularExpression
    if let cached = regexCache.object(forKey: pattern as NSString) {
        regex = cached
    } else {
        guard let compiled = try? NSRegularExpression(pattern: pattern) else { return nil }
        regexCache.setObject(compiled, forKey: pattern as NSString)
        regex = compiled
    }
    let ns = line as NSString
    guard let m = regex.firstMatch(in: line, options: [], range: NSRange(location: 0, length: ns.length)) else { return nil }
    return (1..<m.numberOfRanges).map { i in
        let r = m.range(at: i)
        return r.location == NSNotFound ? "" : ns.substring(with: r)
    }
}

let ansiRegex = try! NSRegularExpression(pattern: "\u{1B}\\[[0-9;?]*[A-Za-z]?")

func stripANSI(_ line: String) -> String {
    guard line.contains("\u{1B}") else { return line }
    let ns = line as NSString
    return ansiRegex.stringByReplacingMatches(in: line, options: [], range: NSRange(location: 0, length: ns.length), withTemplate: "")
}

/// Reads the lines victory.sh and victory.exe write to the precompile log.
func parseLog(_ text: String) -> LogState {
    var st = LogState()
    for raw in text.split(separator: "\n", omittingEmptySubsequences: false) {
        let line = stripANSI(String(raw)).trimmingCharacters(in: .whitespacesAndNewlines)
        if line.isEmpty { continue }
        if line.hasPrefix("[precompile] ") {
            let rest = String(line.dropFirst("[precompile] ".count))
            // The result and failure lines before the step headers: "shaders
            // failed" starts with "shaders" too.
            if rest == "finished" {
                st.phase = .finished
            } else if rest.hasSuffix(" failed") {
                st.failed.append(String(rest.dropLast(" failed".count)))
            } else if rest.hasPrefix("interpret") {
                st.phase = .interpret
            } else if rest.hasPrefix("shaders") {
                st.phase = .shaders
            } else if rest.hasPrefix("warm") {
                st.phase = .pipelines
            }
            continue
        }
        if let m = captures("^(\\d+) functions mapped from \\d+ images", line) {
            st.functions = Int(m[0])
        } else if let m = captures("^(\\d+) shaders found$", line) {
            st.shaderTotal = Int(m[0])
        } else if let m = captures("^(\\d+) of (\\d+) shaders in the cache, \\d+ translated, (\\d+) s$", line) {
            st.shadersDone = Int(m[0]) ?? 0
            st.shaderTotal = Int(m[1])
            st.shaderSecs = Int(m[2]) ?? 0
        } else if let m = captures("^(\\d+) of (\\d+) shaders in the cache, (\\d+) do not translate, (\\d+) s$", line) {
            st.shadersDone = Int(m[0]) ?? 0
            st.shaderTotal = Int(m[1])
            st.shadersBad = Int(m[2])
            st.shaderSecs = Int(m[3]) ?? 0
            st.shadersFinal = true
        } else if let m = captures("^(\\d+) pipelines known, .*, (\\d+) to make, \\d+ processes$", line) {
            st.warmKnown = Int(m[0])
            st.warmToMake = Int(m[1])
        } else if let m = captures("^(\\d+) of (\\d+), (\\d+) s$", line) {
            st.warmDone = Int(m[0]) ?? 0
            st.warmSecs = Int(m[2]) ?? 0
        } else if let m = captures("^(\\d+) made in (\\d+) s \\((\\d+) have no host pipeline, (\\d+) ended their process\\)", line) {
            st.warmMade = Int(m[0])
            st.warmSecs = Int(m[1]) ?? st.warmSecs
            st.warmRefused = Int(m[2])
            st.warmCrashed = Int(m[3])
            st.warmFinal = true
        }
    }
    return st
}

struct Presentation: Equatable {
    var icon: String
    var title: String
    var percent: String
    var stage: String
    var counts: String
    var note: String
    /// Target of the stage bar; nil while the stage has no count.
    var fraction: Double?
    /// Indeterminate sweep while the stage has no count.
    var sweeping: Bool
    /// Keep the last fill (the compile stopped mid-way).
    var holdBar: Bool
    /// How long the card stays up once there is nothing more to do.
    var closeAfter: TimeInterval?
}

let progressTitle = "Compiling before play"

func percentText(_ f: Double) -> String { "\(Int((f * 100).rounded()))%" }

func present(_ st: LogState) -> Presentation {
    let title = progressTitle
    let icon = "square.stack.3d.up.fill"
    switch st.phase {
    case .waiting:
        return Presentation(icon: icon, title: title, percent: "—", stage: "Starting the compile", counts: "",
                            note: "Opening the shader cache.", fraction: nil, sweeping: true, holdBar: false, closeAfter: nil)
    case .interpret:
        let counts = st.functions.map { "\(fmt($0)) functions mapped" } ?? ""
        return Presentation(icon: icon, title: title, percent: "—", stage: "Step 1 of 3 · Mapping Xbox functions", counts: counts,
                            note: "Listing the game's external functions before it starts.", fraction: nil, sweeping: true, holdBar: false, closeAfter: nil)
    case .shaders:
        if let total = st.shaderTotal, total > 0 || st.shadersFinal {
            let f = st.shadersFinal ? 1.0 : min(1, Double(st.shadersDone) / Double(max(1, total)))
            var note = "Translated shaders go into the cache, so the game skips them during play."
            if st.shadersFinal {
                let bad = st.shadersBad ?? 0
                note = bad > 0 ? "\(fmt(bad)) do not translate yet and stay out of the cache." : "All shaders are translated into the cache."
            }
            return Presentation(icon: icon, title: title, percent: percentText(f), stage: "Step 2 of 3 · Translating shaders",
                                counts: "\(fmt(st.shadersDone)) of \(fmt(total)) · \(st.shaderSecs) s", note: note,
                                fraction: f, sweeping: false, holdBar: false, closeAfter: nil)
        }
        return Presentation(icon: icon, title: title, percent: "—", stage: "Step 2 of 3 · Reading shader containers", counts: "",
                            note: "Finding the game's shaders in its files. This takes a few seconds.", fraction: nil, sweeping: true, holdBar: false, closeAfter: nil)
    case .pipelines:
        if let toMake = st.warmToMake {
            let f = st.warmFinal ? 1.0 : (toMake > 0 ? min(1, Double(st.warmDone) / Double(toMake)) : 1.0)
            var note = "GPU pipelines the game used before are built now, outside the game."
            if st.warmFinal { note = "Pipelines the game used before are ready." }
            return Presentation(icon: icon, title: title, percent: percentText(f), stage: "Step 3 of 3 · Making GPU pipelines",
                                counts: "\(fmt(st.warmDone)) of \(fmt(toMake)) · \(st.warmSecs) s", note: note,
                                fraction: f, sweeping: false, holdBar: false, closeAfter: nil)
        }
        return Presentation(icon: icon, title: title, percent: "—", stage: "Step 3 of 3 · Preparing GPU pipelines", counts: "",
                            note: "Checking which pipelines the game used before.", fraction: nil, sweeping: true, holdBar: false, closeAfter: nil)
    case .finished:
        let ok = st.failed.isEmpty
        var parts: [String] = []
        if let total = st.shaderTotal, total > 0 || st.shadersDone > 0 { parts.append("\(fmt(st.shadersDone)) shaders") }
        if let f = st.functions { parts.append("\(fmt(f)) functions") }
        if let made = st.warmMade { parts.append("\(fmt(made)) pipelines made") }
        else if let known = st.warmKnown { parts.append("\(fmt(known)) pipelines known") }
        var notes: [String] = []
        if !st.failed.isEmpty { notes.append("\(st.failed.joined(separator: " and ")) failed") }
        if let bad = st.shadersBad, bad > 0 { notes.append("\(fmt(bad)) shaders do not translate") }
        if let crashed = st.warmCrashed, crashed > 0 { notes.append("\(fmt(crashed)) pipeline \(crashed == 1 ? "process" : "processes") ended") }
        if let refused = st.warmRefused, refused > 0 { notes.append("\(fmt(refused)) with no host pipeline") }
        // A failed step keeps the bar where it stopped and shows no percentage:
        // the card must not read as a complete compile.
        return Presentation(icon: ok ? "checkmark.circle" : "exclamationmark.triangle", title: title, percent: ok ? "100%" : "—",
                            stage: ok ? "Compile finished" : "Compile finished with errors", counts: parts.joined(separator: " · "),
                            note: notes.joined(separator: " · "), fraction: ok ? 1.0 : nil, sweeping: false, holdBar: !ok, closeAfter: ok ? 3.0 : 6.0)
    case .stopped:
        return Presentation(icon: "exclamationmark.triangle", title: title, percent: "—", stage: "Compile stopped", counts: "",
                            note: "The compile did not finish. The game starts now.", fraction: nil, sweeping: false, holdBar: true, closeAfter: 2.5)
    }
}

struct ProgressMetrics {
    let size: CGSize
    let headerRow: CGRect
    let icon: CGRect
    let bar: CGRect
    let stageRow: CGRect
    let noteRect: CGRect
}

func progressMetrics() -> ProgressMetrics {
    let width: CGFloat = 600
    let padX: CGFloat = 24
    let top: CGFloat = 20
    let headerH: CGFloat = 24
    let barY = top + headerH + 12
    let barH: CGFloat = 6
    let stageY = barY + barH + 12
    let stageH: CGFloat = 18
    let noteY = stageY + stageH + 6
    let noteH: CGFloat = 15
    let height = noteY + noteH + 18
    return ProgressMetrics(size: CGSize(width: width, height: height),
                           headerRow: CGRect(x: padX, y: top, width: width - 2 * padX, height: headerH),
                           icon: CGRect(x: padX, y: top + 2, width: 20, height: 20),
                           bar: CGRect(x: padX, y: barY, width: width - 2 * padX, height: barH),
                           stageRow: CGRect(x: padX, y: stageY, width: width - 2 * padX, height: stageH),
                           noteRect: CGRect(x: padX, y: noteY, width: width - 2 * padX, height: noteH))
}

final class ProgressView: CardView {
    let logPath: String
    let scriptPID: pid_t
    let metrics: ProgressMetrics
    var onClose: (() -> Void)?

    private var presentation = present(LogState())
    private var alive = true
    private var endsAt: Date?
    private var closed = false
    private var shown: Double = 0
    private var sweep: CGFloat = 0
    private var lastTick = CACurrentMediaTime()
    private var tickCount = 0
    private var lastStage = ""
    private var timer: Timer?

    private let titleFont = NSFont.systemFont(ofSize: 16, weight: .semibold)
    private let percentFont = NSFont.monospacedDigitSystemFont(ofSize: 16, weight: .semibold)
    private let stageFont = NSFont.systemFont(ofSize: 12.5, weight: .medium)
    private let countsFont = NSFont.monospacedDigitSystemFont(ofSize: 12.5, weight: .medium)
    private let noteFont = NSFont.systemFont(ofSize: 11.5, weight: .regular)

    init(tokens: Tokens, metrics: ProgressMetrics, logPath: String, scriptPID: pid_t) {
        self.logPath = logPath
        self.scriptPID = scriptPID
        self.metrics = metrics
        super.init(tokens: tokens, frame: CGRect(origin: .zero, size: metrics.size))
        setAccessibilityLabel("Compiling before play")
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    func start() {
        poll()
        let t = Timer(timeInterval: 1.0 / 30.0, repeats: true) { [weak self] _ in self?.tick() }
        RunLoop.main.add(t, forMode: .common)
        timer = t
    }

    func stop() {
        closed = true
        timer?.invalidate()
        timer = nil
    }

    private func scriptAlive() -> Bool {
        if scriptPID <= 1 { return false }
        if kill(scriptPID, 0) != 0 { return errno == EPERM }
        // A killed script that its launcher has not reaped yet is a zombie:
        // its PID still answers kill(pid, 0), but it writes nothing more.
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        if proc_pidinfo(scriptPID, PROC_PIDTBSDINFO, 0, &info, size) == size {
            return info.pbi_status != UInt32(SZOMB)
        }
        return true
    }

    private func poll() {
        guard !closed else { return }
        var st = LogState()
        if let data = FileManager.default.contents(atPath: logPath), let text = String(data: data, encoding: .utf8) {
            st = parseLog(text)
        }
        if alive && !scriptAlive() { alive = false }
        // Every poll reads the log afresh: once the script is gone without a
        // finished line, the compile stopped, whatever the last line says.
        if !alive && st.phase != .finished { st.phase = .stopped }
        let p = present(st)
        if p != presentation {
            presentation = p
            if p.closeAfter != nil && endsAt == nil {
                endsAt = Date().addingTimeInterval(p.closeAfter ?? 3)
            }
            needsDisplay = true
        }
    }

    private func tick() {
        guard !closed else { return }
        let now = CACurrentMediaTime()
        let dt = min(0.1, max(0, now - lastTick))
        lastTick = now
        tickCount += 1
        if tickCount % 5 == 0 { poll() }
        guard !closed else { return }
        let p = presentation
        if let endsAt, Date() >= endsAt {
            closeNow()
            return
        }
        var redraw = false
        if p.stage != lastStage {
            lastStage = p.stage
            // A new step starts its bar from the left; the result fills it.
            if p.closeAfter == nil, !p.holdBar { shown = 0 }
            redraw = true
        }
        if p.sweeping {
            sweep += CGFloat(dt / 1.25)
            if sweep >= 1 { sweep -= 1 }
            redraw = true
        } else if let target = p.fraction {
            if abs(shown - target) < 0.002 {
                if shown != target {
                    shown = target
                    redraw = true
                }
            } else {
                shown += (target - shown) * min(1, Double(dt) * 9)
                redraw = true
            }
        }
        if redraw { needsDisplay = true }
    }

    private func closeNow() {
        guard !closed else { return }
        onClose?()
    }

    override func mouseDown(with event: NSEvent) {
        if presentation.closeAfter != nil { closeNow() }
    }

    override func keyDown(with event: NSEvent) {
        if event.keyCode == 53 || event.keyCode == 36 || event.keyCode == 76 { closeNow() } else { super.keyDown(with: event) }
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        drawBanner(ctx)
        let m = metrics
        let p = presentation

        drawSymbol(p.icon, in: m.icon, pointSize: 15, weight: .semibold, color: tokens.accent)
        drawInRow(p.title, row: m.headerRow, x: m.headerRow.minX + 29, font: titleFont, color: tokens.text, alignRight: false)
        drawInRow(p.percent, row: m.headerRow, x: m.headerRow.maxX, font: percentFont, color: tokens.accent, alignRight: true)

        drawBar(ctx, rect: m.bar, fraction: p.fraction, shown: shown, sweeping: p.sweeping, sweep: sweep)

        let countsW = p.counts.isEmpty ? 0 : ceil(textSize(p.counts, font: countsFont).width)
        if !p.stage.isEmpty {
            let maxW = m.stageRow.width - (countsW > 0 ? countsW + 14 : 0)
            drawTruncated(p.stage, in: CGRect(x: m.stageRow.minX, y: m.stageRow.minY, width: max(0, maxW), height: m.stageRow.height),
                          font: stageFont, color: tokens.text.alpha(0.90))
        }
        if countsW > 0 {
            drawInRow(p.counts, row: m.stageRow, x: m.stageRow.maxX, font: countsFont, color: tokens.muted, alignRight: true)
        }
        if !p.note.isEmpty {
            drawTruncated(p.note, in: m.noteRect, font: noteFont, color: tokens.muted.alpha(min(1, tokens.muted.a * 0.82)))
        }
    }
}

final class ProgressDelegate: NSObject, NSApplicationDelegate {
    let tokens: Tokens
    let view: ProgressView
    let panel: CardPanel

    init(logPath: String, scriptPID: pid_t) {
        let loaded = loadTokens()
        tokens = loaded
        let m = progressMetrics()
        view = ProgressView(tokens: loaded, metrics: m, logPath: logPath, scriptPID: scriptPID)
        panel = makePanel(title: "Compiling before play", size: m.size, tokens: loaded, level: .floating, centerOffset: 40)
        super.init()
        view.onClose = { [weak self] in
            guard let self else { return }
            self.view.stop()
            fadeOutAndExit(self.panel, tokens: self.tokens)
        }
        attach(content: view, to: panel, tokens: loaded, size: m.size)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        showPanel(panel, tokens: tokens, key: false)
        view.start()
    }
}

// MARK: - Entry point

let arguments = CommandLine.arguments
func usage() -> Never {
    FileHandle.standardError.write(Data("usage: compile-dialog ask | progress <log> <script-pid>\n".utf8))
    exit(2)
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
// One panel that must outlive losing the front, and the launch itself (no
// window open yet): AppKit's automatic termination would otherwise quit the
// helper while it waits for an answer.
ProcessInfo.processInfo.disableAutomaticTermination("the compile dialog is open")
ProcessInfo.processInfo.disableSuddenTermination()

switch arguments.count >= 2 ? arguments[1] : "" {
case "ask":
    let delegate = AskDelegate()
    app.delegate = delegate
    withExtendedLifetime(delegate) { app.run() }
case "progress":
    guard arguments.count >= 4, let pid = Int32(arguments[3]), pid > 1 else { usage() }
    let delegate = ProgressDelegate(logPath: arguments[2], scriptPID: pid)
    app.delegate = delegate
    withExtendedLifetime(delegate) { app.run() }
default:
    usage()
}

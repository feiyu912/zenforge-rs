import AppKit
import SwiftUI

// MARK: - Themes

/// The four selectable visual themes. Raw values are persisted in
/// `UserDefaults("zf_app_theme")`.
enum AppTheme: String, CaseIterable, Identifiable, Sendable {
    case obsidian
    case warmSage
    case midnight
    case pureLight

    var id: String { rawValue }

    var title: String {
        switch self {
        case .obsidian: return "Obsidian Dark"
        case .warmSage: return "Warm Cream"
        case .midnight: return "Midnight Slate"
        case .pureLight: return "Pure Light"
        }
    }

    var subtitle: String {
        switch self {
        case .obsidian: return "Ink-black canvas, crisp light text"
        case .warmSage: return "Qoder-style cream with sage sidebar"
        case .midnight: return "Deep navy slate for late nights"
        case .pureLight: return "Bright white with cool grey sidebar"
        }
    }

    var palette: Theme.Palette {
        switch self {
        case .obsidian:
            return .init(
                canvas: Color(hex: 0x050507),
                sidebar: Color(hex: 0x111216),
                surface: Color(hex: 0x16181F),
                surfaceHover: Color(hex: 0x1D202A),
                border: Color(hex: 0x222530),
                borderSubtle: Color(hex: 0x1A1C24),
                textPrimary: Color(hex: 0xE8EAF0),
                textSecondary: Color(hex: 0x9AA0AE),
                textMuted: Color(hex: 0x626776),
                accentBlue: Color(hex: 0x4F8EF7),
                codeBg: Color(hex: 0x0D0E12),
                onAccent: Color.black,
                accentFill: Color.white,
                hover: Color(hex: 0x1D202A)
            )
        case .warmSage:
            return .init(
                canvas: Color(hex: 0xFFFFFF),
                sidebar: Color(hex: 0xE9ECD9),
                surface: Color(hex: 0xF5F6EC),
                surfaceHover: Color(hex: 0xDCE0C8),
                border: Color(hex: 0xD3D7BE),
                borderSubtle: Color(hex: 0xE2E5D5),
                textPrimary: Color(hex: 0x1D201A),
                textSecondary: Color(hex: 0x4E5546),
                textMuted: Color(hex: 0x7C8473),
                accentBlue: Color(hex: 0x5B7A46),
                codeBg: Color(hex: 0xEEF0E4),
                onAccent: Color.white,
                accentFill: Color(hex: 0x2B3226),
                hover: Color(hex: 0xDCE0C8)
            )
        case .midnight:
            return .init(
                canvas: Color(hex: 0x0B1120),
                sidebar: Color(hex: 0x131C31),
                surface: Color(hex: 0x1A2542),
                surfaceHover: Color(hex: 0x243253),
                border: Color(hex: 0x2A3A5E),
                borderSubtle: Color(hex: 0x1D2A47),
                textPrimary: Color(hex: 0xE2E8F0),
                textSecondary: Color(hex: 0x9AA8C2),
                textMuted: Color(hex: 0x647394),
                accentBlue: Color(hex: 0x60A5FA),
                codeBg: Color(hex: 0x0D1528),
                onAccent: Color.black,
                accentFill: Color.white,
                hover: Color(hex: 0x243253)
            )
        case .pureLight:
            return .init(
                canvas: Color(hex: 0xFFFFFF),
                sidebar: Color(hex: 0xF4F5F7),
                surface: Color(hex: 0xFAFAFB),
                surfaceHover: Color(hex: 0xECEEF1),
                border: Color(hex: 0xE1E4E8),
                borderSubtle: Color(hex: 0xECEEF1),
                textPrimary: Color(hex: 0x18181B),
                textSecondary: Color(hex: 0x55565E),
                textMuted: Color(hex: 0x8D8F98),
                accentBlue: Color(hex: 0x2563EB),
                codeBg: Color(hex: 0xF4F5F7),
                onAccent: Color.white,
                accentFill: Color(hex: 0x18181B),
                hover: Color(hex: 0xECEEF1)
            )
        }
    }

    var isLight: Bool {
        self == .warmSage || self == .pureLight
    }

    var colorScheme: ColorScheme {
        isLight ? .light : .dark
    }
}

// MARK: - Palette + manager

/// Dynamic design tokens for the Mac app. Values always read from the
/// active `ThemeManager` palette, so switching themes in Settings re-renders
/// every view that references a token.
enum Theme {
    struct Palette: Equatable, Sendable {
        let canvas: Color
        let sidebar: Color
        let surface: Color
        let surfaceHover: Color
        let border: Color
        let borderSubtle: Color
        let textPrimary: Color
        let textSecondary: Color
        let textMuted: Color
        let accentBlue: Color
        let codeBg: Color
        let onAccent: Color
        let accentFill: Color
        let hover: Color
    }

    nonisolated(unsafe) static var current: Palette = ThemeManager.initialPalette

    nonisolated static var canvas: Color { current.canvas }
    nonisolated static var sidebar: Color { current.sidebar }
    nonisolated static var surface: Color { current.surface }
    nonisolated static var surfaceHover: Color { current.surfaceHover }
    nonisolated static var border: Color { current.border }
    nonisolated static var borderSubtle: Color { current.borderSubtle }
    nonisolated static var textPrimary: Color { current.textPrimary }
    nonisolated static var textSecondary: Color { current.textSecondary }
    nonisolated static var textMuted: Color { current.textMuted }
    nonisolated static var accentBlue: Color { current.accentBlue }
    nonisolated static var codeBg: Color { current.codeBg }
    nonisolated static var onAccent: Color { current.onAccent }
    nonisolated static var accentFill: Color { current.accentFill }
    nonisolated static var hover: Color { current.hover }
}

/// Persisted theme selection shared by every window. Injected with
/// `.environment(themeManager)`; `Theme.*` tokens read the same instance so a
/// switch updates the whole app live.
@MainActor
@Observable
final class ThemeManager {
    nonisolated static let defaultsKey = "zf_app_theme"

    static let shared = ThemeManager()

    /// Palette for the persisted theme, computed without touching MainActor
    /// state so `Theme.*` can be read from any nonisolated view initializer.
    nonisolated static var initialPalette: Theme.Palette {
        let raw = UserDefaults.standard.string(forKey: defaultsKey) ?? ""
        return (AppTheme(rawValue: raw) ?? .obsidian).palette
    }

    var theme: AppTheme {
        didSet {
            UserDefaults.standard.set(theme.rawValue, forKey: Self.defaultsKey)
            Theme.current = theme.palette
        }
    }

    var palette: Theme.Palette { theme.palette }

    init(defaults: UserDefaults = .standard) {
        let raw = defaults.string(forKey: Self.defaultsKey) ?? ""
        theme = AppTheme(rawValue: raw) ?? .obsidian
        Theme.current = theme.palette
    }

    func select(_ newTheme: AppTheme) {
        guard newTheme != theme else { return }
        theme = newTheme
    }
}

extension Color {
    init(hex: UInt32, opacity: Double = 1) {
        let r = Double((hex >> 16) & 0xFF) / 255.0
        let g = Double((hex >> 8) & 0xFF) / 255.0
        let b = Double(hex & 0xFF) / 255.0
        self.init(.sRGB, red: r, green: g, blue: b, opacity: opacity)
    }
}

// MARK: - Cursor modifiers

extension View {
    /// Shows the macOS pointing-hand cursor while hovering this view.
    func pointingHandCursor() -> some View {
        modifier(CursorOverlayModifier(cursor: .pointingHand))
    }

    /// Shows the macOS I-beam text cursor while hovering this view.
    func iBeamCursor() -> some View {
        modifier(CursorOverlayModifier(cursor: .iBeam))
    }

    /// Shows the horizontal resize cursor while hovering this view.
    func resizeLeftRightCursor() -> some View {
        modifier(CursorOverlayModifier(cursor: .resizeLeftRight))
    }
}

/// AppKit-backed hit-testable cursor overlay.
///
/// Uses `resetCursorRects()` + `addCursorRect` so AppKit's own cursor rect
/// machinery drives the cursor (no fragile manual push/pop stack), and
/// returns `nil` from `hitTest(_:)` so the overlay never intercepts mouse
/// clicks, drags, or text selection.
struct CursorRectOverlay: NSViewRepresentable {
    let cursor: NSCursor

    func makeNSView(context: Context) -> CursorRectNSView {
        let view = CursorRectNSView()
        view.cursor = cursor
        return view
    }

    func updateNSView(_ nsView: CursorRectNSView, context: Context) {
        if nsView.cursor !== cursor {
            nsView.cursor = cursor
            nsView.window?.invalidateCursorRects(for: nsView)
        }
    }
}

final class CursorRectNSView: NSView {
    var cursor: NSCursor = .arrow {
        didSet { window?.invalidateCursorRects(for: self) }
    }

    override var isFlipped: Bool { true }

    override func resetCursorRects() {
        addCursorRect(bounds, cursor: cursor)
    }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

private struct CursorOverlayModifier: ViewModifier {
    let cursor: NSCursor

    func body(content: Content) -> some View {
        content.overlay(CursorRectOverlay(cursor: cursor).allowsHitTesting(false))
    }
}

// MARK: - Resizable splitter

/// A 7pt-wide vertical splitter: a 1px hairline that lights up and shows the
/// left-right resize cursor on hover, dragging `width` within `range`.
/// Layout width stays 1pt so there is zero gap between panes; a 7pt overlay
/// captures the drag and renders the native `↔` cursor.
struct ResizableDivider: View {
    @Environment(ThemeManager.self) private var themeManager
    @Binding var width: CGFloat
    let range: ClosedRange<CGFloat>
    /// When true the divider resizes the leading pane (sidebar); the drag
    /// delta moves it directly. When false it resizes the trailing pane
    /// (right context panel), so the delta is inverted.
    var leadingEdge: Bool = true

    @State private var dragStartWidth: CGFloat?
    @State private var hovering = false

    private let hitWidth: CGFloat = 7

    var body: some View {
        Rectangle()
            .fill(hovering || dragStartWidth != nil ? themeManager.palette.accentBlue.opacity(0.65) : themeManager.palette.border)
            .frame(width: 1)
            .frame(maxHeight: .infinity)
            .overlay {
                Color.clear
                    .frame(width: hitWidth)
                    .frame(maxHeight: .infinity)
                    .contentShape(Rectangle())
                    .onHover { inside in hovering = inside }
                    .gesture(
                        DragGesture(minimumDistance: 0, coordinateSpace: .global)
                            .onChanged { value in
                                if dragStartWidth == nil { dragStartWidth = width }
                                guard let start = dragStartWidth else { return }
                                let delta = value.translation.width
                                let candidate = leadingEdge ? start + delta : start - delta
                                width = min(max(candidate, range.lowerBound), range.upperBound)
                            }
                            .onEnded { _ in dragStartWidth = nil }
                    )
                    .overlay {
                        CursorRectOverlay(cursor: .resizeLeftRight)
                            .allowsHitTesting(false)
                    }
                    .zIndex(20)
            }
            .animation(.easeOut(duration: 0.12), value: hovering)
    }
}

// MARK: - Hairline

/// 1px hairline stroke used across cards and panels.
struct Hairline: ViewModifier {
    var color: Color = Theme.border
    var radius: CGFloat = 0

    func body(content: Content) -> some View {
        content.overlay(
            RoundedRectangle(cornerRadius: radius)
                .strokeBorder(color, lineWidth: 1)
        )
    }
}

extension View {
    func hairline(_ color: Color = Theme.border, radius: CGFloat = 0) -> some View {
        modifier(Hairline(color: color, radius: radius))
    }
}

// MARK: - Helpers

/// Compact relative timestamp ("15m", "2h", "3d").
func relativeTime(_ date: Date) -> String {
    let seconds = max(0, Int(Date().timeIntervalSince(date)))
    if seconds < 60 { return "now" }
    let minutes = seconds / 60
    if minutes < 60 { return "\(minutes)m" }
    let hours = minutes / 60
    if hours < 24 { return "\(hours)h" }
    let days = hours / 24
    if days < 7 { return "\(days)d" }
    return "\(days / 7)w"
}

/// Formats a token count as a compact label (`12.4k`, `850`).
func formatTokens(_ tokens: Int) -> String {
    if tokens >= 1_000_000 {
        return String(format: "%.1fM", Double(tokens) / 1_000_000)
    }
    if tokens >= 10_000 {
        return String(format: "%.1fk", Double(tokens) / 1_000)
    }
    if tokens >= 1_000 {
        return String(format: "%.1fk", Double(tokens) / 1_000)
    }
    return "\(tokens)"
}

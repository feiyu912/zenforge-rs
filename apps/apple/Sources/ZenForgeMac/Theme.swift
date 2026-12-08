import SwiftUI

/// Antigravity-style dark design tokens for the Mac app.
enum Theme {
    static let canvas = Color(hex: 0x050507)
    static let sidebar = Color(hex: 0x111216)
    static let surface = Color(hex: 0x16181F)
    static let surfaceHover = Color(hex: 0x1D202A)
    static let border = Color(hex: 0x222530)
    static let borderSubtle = Color(hex: 0x1A1C24)
    static let textPrimary = Color(hex: 0xE8EAF0)
    static let textSecondary = Color(hex: 0x9AA0AE)
    static let textMuted = Color(hex: 0x626776)
    static let accentBlue = Color(hex: 0x4F8EF7)
    static let codeBg = Color(hex: 0x0D0E12)
}

extension Color {
    init(hex: UInt32, opacity: Double = 1) {
        let r = Double((hex >> 16) & 0xFF) / 255.0
        let g = Double((hex >> 8) & 0xFF) / 255.0
        let b = Double(hex & 0xFF) / 255.0
        self.init(.sRGB, red: r, green: g, blue: b, opacity: opacity)
    }
}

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

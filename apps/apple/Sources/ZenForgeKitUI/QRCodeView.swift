import CoreImage
import CoreImage.CIFilterBuiltins
import SwiftUI

#if canImport(AppKit)
import AppKit
private typealias PlatformImage = NSImage
#elseif canImport(UIKit)
import UIKit
private typealias PlatformImage = UIImage
#endif

/// Renders a crisp, nearest-neighbor-scaled QR code for `string` using CoreImage.
/// The underlying generator output is a tiny matrix of pixels, so it is drawn
/// with interpolation disabled and a quiet-zone margin to stay scannable.
public struct QRCodeView: View {
    public let string: String
    public var size: CGFloat
    public var foreground: Color
    public var background: Color

    public init(
        _ string: String,
        size: CGFloat = 180,
        foreground: Color = .black,
        background: Color = .white
    ) {
        self.string = string
        self.size = size
        self.foreground = foreground
        self.background = background
    }

    public var body: some View {
        ZStack {
            background
            if let image = QRCodeRenderer.image(for: string, foreground: foreground, background: background) {
                Image(platformImage: image)
                    .interpolation(.none)
                    .antialiased(false)
                    .resizable()
                    .scaledToFit()
            } else {
                Image(systemName: "qrcode")
                    .font(.system(size: size * 0.4))
                    .foregroundStyle(.secondary)
            }
        }
        .frame(width: size, height: size)
        .padding(10)
        .background(background, in: RoundedRectangle(cornerRadius: 12))
        .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.black.opacity(0.08)))
        .accessibilityLabel("Pairing QR code")
    }
}

private enum QRCodeRenderer {
    private static let context = CIContext(options: [.useSoftwareRenderer: false])

    static func image(for string: String, foreground: Color, background: Color) -> PlatformImage? {
        guard !string.isEmpty else { return nil }
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(string.utf8)
        filter.correctionLevel = "M"
        guard let base = filter.outputImage else { return nil }

        let scaled = base.transformed(by: CGAffineTransform(scaleX: 10, y: 10))

        let fg = platformColor(foreground).ciColor
        let bg = platformColor(background).ciColor
        let tinted = scaled.applyingFilter("CIFalseColor", parameters: [
            "inputColor0": fg,
            "inputColor1": bg,
        ])

        guard let cgImage = context.createCGImage(tinted, from: tinted.extent) else { return nil }
        return PlatformImage.make(cgImage)
    }

    private static func platformColor(_ color: Color) -> PlatformColor {
        #if canImport(AppKit)
        return NSColor(color)
        #else
        return UIColor(color)
        #endif
    }
}

#if canImport(AppKit)
private typealias PlatformColor = NSColor
private extension NSImage {
    static func make(_ cgImage: CGImage) -> NSImage {
        NSImage(cgImage: cgImage, size: NSSize(width: cgImage.width, height: cgImage.height))
    }
}
private extension NSColor {
    var ciColor: CIColor { CIColor(color: self) ?? .black }
}
#elseif canImport(UIKit)
private typealias PlatformColor = UIColor
private extension UIImage {
    static func make(_ cgImage: CGImage) -> UIImage {
        UIImage(cgImage: cgImage)
    }
}
private extension UIColor {
    var ciColor: CIColor { CIColor(color: self) }
}
#endif

private extension Image {
    init(platformImage: PlatformImage) {
        #if canImport(AppKit)
        self.init(nsImage: platformImage)
        #else
        self.init(uiImage: platformImage)
        #endif
    }
}

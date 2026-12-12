import Cocoa

// Generates AppIcon.icns from native AppKit drawing (no external libraries).
// Usage: make_icon.swift <output.icns>

let args = CommandLine.arguments
guard args.count >= 2 else {
    fputs("usage: make_icon.swift <output.icns>\n", stderr)
    exit(2)
}
let outputURL = URL(fileURLWithPath: args[1])

let sage = NSColor(srgbRed: 0x2D / 255.0, green: 0x6A / 255.0, blue: 0x4F / 255.0, alpha: 1.0)
let sageLight = NSColor(srgbRed: 0x3E / 255.0, green: 0x86 / 255.0, blue: 0x66 / 255.0, alpha: 1.0)
let sageDark = NSColor(srgbRed: 0x21 / 255.0, green: 0x4F / 255.0, blue: 0x3B / 255.0, alpha: 1.0)

func drawIcon(pixels: Int) -> NSBitmapImageRep {
    let size = CGFloat(pixels)
    let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil,
        pixelsWide: pixels,
        pixelsHigh: pixels,
        bitsPerSample: 8,
        samplesPerPixel: 4,
        hasAlpha: true,
        isPlanar: false,
        colorSpaceName: .deviceRGB,
        bytesPerRow: 0,
        bitsPerPixel: 0
    )!
    rep.size = NSSize(width: size, height: size)

    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    NSGraphicsContext.current?.imageInterpolation = .high

    // macOS app icon grid: art occupies ~80% of the canvas with a soft margin.
    let margin = size * 0.098
    let rect = NSRect(x: margin, y: margin, width: size - margin * 2, height: size - margin * 2)
    let radius = rect.width * 0.2237
    let roundedPath = NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius)

    // Drop shadow
    NSGraphicsContext.saveGraphicsState()
    let shadow = NSShadow()
    shadow.shadowColor = NSColor.black.withAlphaComponent(0.28)
    shadow.shadowBlurRadius = size * 0.028
    shadow.shadowOffset = NSSize(width: 0, height: -size * 0.014)
    shadow.set()
    NSColor(srgbRed: 0.10, green: 0.22, blue: 0.17, alpha: 1.0).setFill()
    roundedPath.fill()
    NSGraphicsContext.restoreGraphicsState()

    // Base gradient: lighter top-left -> sage -> dark bottom-right
    let gradient = NSGradient(colorsAndLocations:
        (sageLight, 0.0),
        (sage, 0.48),
        (sageDark, 1.0)
    )!
    gradient.draw(in: roundedPath, angle: -62)

    // Subtle top highlight sheen
    NSGraphicsContext.saveGraphicsState()
    roundedPath.setClip()
    let sheen = NSBezierPath(ovalIn: NSRect(
        x: rect.minX - rect.width * 0.25,
        y: rect.midY + rect.height * 0.02,
        width: rect.width * 1.5,
        height: rect.height * 0.95
    ))
    NSGradient(starting: NSColor.white.withAlphaComponent(0.24), ending: NSColor.white.withAlphaComponent(0.0))?
        .draw(in: sheen, angle: -90)
    NSGraphicsContext.restoreGraphicsState()

    // Thin inner rim for crisp edge on dark backgrounds
    NSGraphicsContext.saveGraphicsState()
    let rimInset = size * 0.004
    let rimRect = rect.insetBy(dx: rimInset, dy: rimInset)
    let rim = NSBezierPath(roundedRect: rimRect, xRadius: radius - rimInset, yRadius: radius - rimInset)
    rim.lineWidth = max(size * 0.006, 1.0)
    NSColor.white.withAlphaComponent(0.16).setStroke()
    rim.stroke()
    NSGraphicsContext.restoreGraphicsState()

    // Bold white "Z" mark with subtle shadow and diagonal cut
    let initial = "Z" as NSString
    let font = NSFont.systemFont(ofSize: rect.height * 0.56, weight: .heavy)
    let attrs: [NSAttributedString.Key: Any] = [
        .font: font,
        .foregroundColor: NSColor.white,
    ]
    let textSize = initial.size(withAttributes: attrs)

    NSGraphicsContext.saveGraphicsState()
    let textShadow = NSShadow()
    textShadow.shadowColor = NSColor(srgbRed: 0.05, green: 0.16, blue: 0.11, alpha: 0.35)
    textShadow.shadowBlurRadius = size * 0.018
    textShadow.shadowOffset = NSSize(width: 0, height: -size * 0.010)
    textShadow.set()
    let textOrigin = NSPoint(
        x: rect.midX - textSize.width / 2,
        y: rect.midY - textSize.height / 2 + rect.height * 0.012
    )
    initial.draw(at: textOrigin, withAttributes: attrs)
    NSGraphicsContext.restoreGraphicsState()

    // Accent dot under the Z to echo the Sage brand
    let dotRadius = rect.width * 0.036
    let dotCenter = NSPoint(x: rect.midX, y: rect.minY + rect.height * 0.155)
    let dotRect = NSRect(
        x: dotCenter.x - dotRadius,
        y: dotCenter.y - dotRadius,
        width: dotRadius * 2,
        height: dotRadius * 2
    )
    NSGraphicsContext.saveGraphicsState()
    let dotShadow = NSShadow()
    dotShadow.shadowColor = NSColor.black.withAlphaComponent(0.22)
    dotShadow.shadowBlurRadius = size * 0.012
    dotShadow.shadowOffset = NSSize(width: 0, height: -size * 0.006)
    dotShadow.set()
    NSColor.white.withAlphaComponent(0.92).setFill()
    NSBezierPath(ovalIn: dotRect).fill()
    NSGraphicsContext.restoreGraphicsState()

    NSGraphicsContext.restoreGraphicsState()
    return rep
}

let tmpRoot = FileManager.default.temporaryDirectory
    .appendingPathComponent("zf-icon-\(UUID().uuidString)", isDirectory: true)
let iconsetURL = tmpRoot.appendingPathComponent("AppIcon.iconset", isDirectory: true)
try FileManager.default.createDirectory(at: iconsetURL, withIntermediateDirectories: true)

let variants: [(name: String, pixels: Int)] = [
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
]

for variant in variants {
    let rep = drawIcon(pixels: variant.pixels)
    guard let png = rep.representation(using: .png, properties: [:]) else {
        fputs("failed to encode \(variant.name)\n", stderr)
        exit(1)
    }
    try png.write(to: iconsetURL.appendingPathComponent(variant.name))
}

let iconutil = Process()
iconutil.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
iconutil.arguments = ["-c", "icns", iconsetURL.path, "-o", outputURL.path]
try iconutil.run()
iconutil.waitUntilExit()
try? FileManager.default.removeItem(at: tmpRoot)

if iconutil.terminationStatus != 0 {
    fputs("iconutil failed with status \(iconutil.terminationStatus)\n", stderr)
    exit(1)
}

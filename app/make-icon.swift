// Draws Disk Spacer's icon and writes AppIcon.icns next to this file.
// Run it again after changing the drawing: swift app/make-icon.swift
import AppKit

/// The icon at `size` pixels, as PNG. Drawn on Apple's 1024-point grid: an
/// 824-point rounded square with the app's own picture on it, folders as
/// bars sorted by size, the last one in the orange used for Unaccounted.
func icon(_ size: Int) -> Data {
    let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size, bitsPerSample: 8,
        samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
        bytesPerRow: 0, bitsPerPixel: 0)!
    let g = NSGraphicsContext(bitmapImageRep: rep)!.cgContext
    g.scaleBy(x: CGFloat(size) / 1024, y: CGFloat(size) / 1024)

    let body = CGPath(
        roundedRect: CGRect(x: 100, y: 100, width: 824, height: 824),
        cornerWidth: 185, cornerHeight: 185, transform: nil)
    g.saveGState()
    g.setShadow(offset: CGSize(width: 0, height: -12), blur: 24, color: CGColor(gray: 0, alpha: 0.3))
    g.addPath(body)
    g.setFillColor(CGColor(red: 0.11, green: 0.35, blue: 0.85, alpha: 1))
    g.fillPath()
    g.restoreGState()

    g.addPath(body)
    g.clip()
    let blues = [CGColor(red: 0.29, green: 0.58, blue: 1, alpha: 1), CGColor(red: 0.08, green: 0.30, blue: 0.82, alpha: 1)]
    let gradient = CGGradient(colorsSpace: CGColorSpaceCreateDeviceRGB(), colors: blues as CFArray, locations: nil)!
    g.drawLinearGradient(gradient, start: CGPoint(x: 0, y: 924), end: CGPoint(x: 0, y: 100), options: [])

    let white = CGColor(gray: 1, alpha: 1), orange = CGColor(red: 1, green: 0.62, blue: 0.04, alpha: 1)
    let bars: [(y: CGFloat, share: CGFloat, colour: CGColor)] = [(622, 1, white), (462, 0.62, white), (302, 0.34, orange)]
    for bar in bars {
        let track = CGRect(x: 220, y: bar.y, width: 584, height: 100)
        g.addPath(CGPath(roundedRect: track, cornerWidth: 50, cornerHeight: 50, transform: nil))
        g.setFillColor(CGColor(gray: 1, alpha: 0.22))
        g.fillPath()
        let fill = CGRect(x: 220, y: bar.y, width: 584 * bar.share, height: 100)
        g.addPath(CGPath(roundedRect: fill, cornerWidth: 50, cornerHeight: 50, transform: nil))
        g.setFillColor(bar.colour)
        g.fillPath()
    }
    return rep.representation(using: .png, properties: [:])!
}

let here = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
let iconset = FileManager.default.temporaryDirectory.appendingPathComponent("AppIcon.iconset")
try? FileManager.default.removeItem(at: iconset)
try FileManager.default.createDirectory(at: iconset, withIntermediateDirectories: true)
for points in [16, 32, 128, 256, 512] {
    try icon(points).write(to: iconset.appendingPathComponent("icon_\(points)x\(points).png"))
    try icon(points * 2).write(to: iconset.appendingPathComponent("icon_\(points)x\(points)@2x.png"))
}
let iconutil = Process()
iconutil.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
iconutil.arguments = ["-c", "icns", "-o", here.appendingPathComponent("AppIcon.icns").path, iconset.path]
try iconutil.run()
iconutil.waitUntilExit()
// With a folder as its only argument, also leave the PNGs there to look at.
if CommandLine.arguments.count > 1 {
    let keep = URL(fileURLWithPath: CommandLine.arguments[1])
    for name in ["icon_512x512@2x.png", "icon_16x16@2x.png", "icon_128x128.png"] {
        try? FileManager.default.removeItem(at: keep.appendingPathComponent(name))
        try FileManager.default.copyItem(at: iconset.appendingPathComponent(name), to: keep.appendingPathComponent(name))
    }
}
try? FileManager.default.removeItem(at: iconset)
exit(iconutil.terminationStatus)

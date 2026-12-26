// Draws the app icon: a car's high beam ("Fernlicht") at night.
// Usage: swift scripts/make-icon.swift assets/Fernlicht.icns
import AppKit

let space = CGColorSpace(name: CGColorSpace.sRGB)!

func color(_ hex: UInt32, _ alpha: CGFloat = 1) -> CGColor {
    CGColor(colorSpace: space, components: [
        CGFloat(hex >> 16 & 255) / 255, CGFloat(hex >> 8 & 255) / 255, CGFloat(hex & 255) / 255, alpha,
    ])!
}

func gradient(_ stops: [(CGFloat, CGColor)]) -> CGGradient {
    CGGradient(colorsSpace: space, colors: stops.map(\.1) as CFArray, locations: stops.map(\.0))!
}

/// Coordinates are for a 1024 pt canvas with the origin at the bottom left.
func draw(_ c: CGContext) {
    // Apple's icon grid: an 824 pt tile with 100 pt margins.
    let tile = CGRect(x: 100, y: 100, width: 824, height: 824)
    let shape = CGPath(roundedRect: tile, cornerWidth: 186, cornerHeight: 186, transform: nil)
    c.saveGState()
    c.setShadow(offset: CGSize(width: 0, height: -10), blur: 24, color: color(0x000000, 0.35))
    c.addPath(shape)
    c.setFillColor(color(0x0B1437))
    c.fillPath()
    c.restoreGState()

    c.addPath(shape)
    c.clip()
    c.drawLinearGradient(gradient([(0, color(0x2B4BC9)), (1, color(0x0A1030))]),
                         start: CGPoint(x: 512, y: 924), end: CGPoint(x: 512, y: 100), options: [])
    // Light spilling out of the lamp.
    let glow = CGPoint(x: 590, y: 512)
    c.drawRadialGradient(gradient([(0, color(0x7FB2FF, 0.75)), (1, color(0x7FB2FF, 0))]),
                         startCenter: glow, startRadius: 0, endCenter: glow, endRadius: 430, options: [])

    // The lamp: flat front, round back.
    let lamp = CGMutablePath()
    lamp.move(to: CGPoint(x: 560, y: 742))
    lamp.addCurve(to: CGPoint(x: 560, y: 282), control1: CGPoint(x: 516, y: 610),
                  control2: CGPoint(x: 516, y: 414))
    lamp.addCurve(to: CGPoint(x: 838, y: 512), control1: CGPoint(x: 716, y: 268),
                  control2: CGPoint(x: 838, y: 372))
    lamp.addCurve(to: CGPoint(x: 560, y: 742), control1: CGPoint(x: 838, y: 652),
                  control2: CGPoint(x: 716, y: 756))
    lamp.closeSubpath()
    c.saveGState()
    c.setShadow(offset: .zero, blur: 60, color: color(0xBFD9FF, 0.9))
    c.addPath(lamp)
    c.setFillColor(color(0xFFFFFF))
    c.fillPath()
    c.restoreGState()
    c.saveGState()
    c.addPath(lamp)
    c.clip()
    c.drawLinearGradient(gradient([(0, color(0xFFFFFF)), (1, color(0x9CC3FF))]),
                         start: CGPoint(x: 530, y: 560), end: CGPoint(x: 838, y: 420), options: [])
    c.restoreGState()

    // Five level beams: that is what sets high beam apart from low beam.
    for i in -2...2 {
        let y = 512 + CGFloat(i) * 96
        let right = 470 - (i == 0 ? 8 : 0) + CGFloat(abs(i)) * 4
        let beam = CGRect(x: 196, y: y - 21, width: right - 196, height: 42)
        c.saveGState()
        c.addPath(CGPath(roundedRect: beam, cornerWidth: 21, cornerHeight: 21, transform: nil))
        c.clip()
        c.drawLinearGradient(gradient([(0, color(0xFFFFFF, 0.25)), (0.6, color(0xFFFFFF, 1))]),
                             start: CGPoint(x: beam.minX, y: y), end: CGPoint(x: beam.maxX, y: y),
                             options: [.drawsAfterEndLocation])
        c.restoreGState()
    }
}

func png(_ size: Int) -> Data {
    let c = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
                      space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    c.interpolationQuality = .high
    c.scaleBy(x: CGFloat(size) / 1024, y: CGFloat(size) / 1024)
    draw(c)
    return NSBitmapImageRep(cgImage: c.makeImage()!).representation(using: .png, properties: [:])!
}

let out = URL(fileURLWithPath: CommandLine.arguments[1])
let set = FileManager.default.temporaryDirectory
    .appendingPathComponent("fernlicht-\(ProcessInfo.processInfo.processIdentifier).iconset")
try FileManager.default.createDirectory(at: set, withIntermediateDirectories: true)
for size in [16, 32, 128, 256, 512] {
    try png(size).write(to: set.appendingPathComponent("icon_\(size)x\(size).png"))
    try png(size * 2).write(to: set.appendingPathComponent("icon_\(size)x\(size)@2x.png"))
}
let tool = Process()
tool.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
tool.arguments = ["-c", "icns", set.path, "-o", out.path]
try tool.run()
tool.waitUntilExit()
try FileManager.default.removeItem(at: set)
exit(tool.terminationStatus)

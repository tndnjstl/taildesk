// TailDesk 클라이언트 앱 아이콘 그리기 (맥·윈도우 공용 그림)
//   swift scripts/make-client-icons.swift iconset <출력 .iconset 폴더>   → 맥 iconutil 용 PNG 묶음
//   swift scripts/make-client-icons.swift ico <출력 .ico>               → 윈도우 아이콘(PNG 압축 항목)
//   swift scripts/make-client-icons.swift png <크기> <출력 .png>        → 단일 PNG
import AppKit

/// 아이콘 한 장. inset = 가장자리 여백 비율 (맥은 여백, 윈도우는 거의 꽉 차게)
func draw(_ px: Int, inset insetRatio: CGFloat) -> Data? {
    let s = CGFloat(px)
    guard let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: px, pixelsHigh: px, bitsPerSample: 8,
                                     samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                     colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0) else { return nil }
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    NSGraphicsContext.current?.imageInterpolation = .high

    // 바탕: 둥근 사각형 + 파랑→청록 그라데이션
    let inset = s * insetRatio
    let body = NSRect(x: inset, y: inset, width: s - inset * 2, height: s - inset * 2)
    let w = body.width
    let bg = NSBezierPath(roundedRect: body, xRadius: w * 0.225, yRadius: w * 0.225)
    NSGradient(colors: [NSColor(red: 0.12, green: 0.36, blue: 0.93, alpha: 1),
                        NSColor(red: 0.05, green: 0.70, blue: 0.68, alpha: 1)])?.draw(in: bg, angle: -55)

    // 모니터
    let mw = w * 0.66, mh = w * 0.44
    let mx = body.midX - mw / 2, my = body.minY + w * 0.36
    let line = max(1.5, w * 0.05)
    let monitor = NSRect(x: mx, y: my, width: mw, height: mh)
    let frame = NSBezierPath(roundedRect: monitor.insetBy(dx: line / 2, dy: line / 2),
                             xRadius: w * 0.06, yRadius: w * 0.06)
    NSColor.white.withAlphaComponent(0.16).setFill()
    frame.fill()
    NSColor.white.setStroke()
    frame.lineWidth = line
    frame.stroke()

    // 받침
    NSColor.white.setFill()
    let neckW = w * 0.09, neckH = w * 0.09
    NSBezierPath(rect: NSRect(x: body.midX - neckW / 2, y: my - neckH + line * 0.3, width: neckW, height: neckH)).fill()
    let baseW = w * 0.32, baseH = max(1.5, w * 0.05)
    NSBezierPath(roundedRect: NSRect(x: body.midX - baseW / 2, y: my - neckH - baseH * 0.6, width: baseW, height: baseH),
                 xRadius: baseH / 2, yRadius: baseH / 2).fill()

    // 화면 안의 마우스 커서 (원격 조작)
    if px >= 24 {
        let c = w * 0.24          // 커서 높이
        let ox = body.midX - c * 0.22, oy = my + mh / 2 + c * 0.52
        let p = NSBezierPath()
        p.move(to: NSPoint(x: ox, y: oy))
        p.line(to: NSPoint(x: ox, y: oy - c))
        p.line(to: NSPoint(x: ox + c * 0.27, y: oy - c * 0.76))
        p.line(to: NSPoint(x: ox + c * 0.46, y: oy - c * 1.12))
        p.line(to: NSPoint(x: ox + c * 0.60, y: oy - c * 1.05))
        p.line(to: NSPoint(x: ox + c * 0.42, y: oy - c * 0.70))
        p.line(to: NSPoint(x: ox + c * 0.74, y: oy - c * 0.70))
        p.close()
        p.lineJoinStyle = .round
        NSColor.white.setFill()
        p.fill()
        NSColor(red: 0.08, green: 0.30, blue: 0.70, alpha: 1).setStroke()
        p.lineWidth = max(1, w * 0.012)
        p.stroke()
    }

    NSGraphicsContext.restoreGraphicsState()
    return rep.representation(using: .png, properties: [:])
}

func writeICO(_ path: String) {
    let sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    let images = sizes.compactMap { px -> (Int, Data)? in
        guard let d = draw(px, inset: px <= 32 ? 0.0 : 0.03) else { return nil }
        return (px, d)
    }
    var out = Data()
    func u16(_ v: Int) { var x = UInt16(v).littleEndian; out.append(Data(bytes: &x, count: 2)) }
    func u32(_ v: Int) { var x = UInt32(v).littleEndian; out.append(Data(bytes: &x, count: 4)) }
    u16(0); u16(1); u16(images.count)
    var offset = 6 + 16 * images.count
    for (px, data) in images {
        out.append(UInt8(px >= 256 ? 0 : px))
        out.append(UInt8(px >= 256 ? 0 : px))
        out.append(0); out.append(0)
        u16(1); u16(32)
        u32(data.count); u32(offset)
        offset += data.count
    }
    for (_, data) in images { out.append(data) }
    try! out.write(to: URL(fileURLWithPath: path))
}

let args = CommandLine.arguments
switch args.count > 1 ? args[1] : "" {
case "iconset":
    let out = args.count > 2 ? args[2] : "AppIcon.iconset"
    try? FileManager.default.createDirectory(atPath: out, withIntermediateDirectories: true)
    for (name, px) in [("16x16", 16), ("16x16@2x", 32), ("32x32", 32), ("32x32@2x", 64), ("128x128", 128),
                       ("128x128@2x", 256), ("256x256", 256), ("256x256@2x", 512), ("512x512", 512), ("512x512@2x", 1024)] {
        if let data = draw(px, inset: 0.09) { try? data.write(to: URL(fileURLWithPath: "\(out)/icon_\(name).png")) }
    }
    print("아이콘 생성: \(out)")
case "ico":
    let out = args.count > 2 ? args[2] : "taildesk.ico"
    writeICO(out)
    print("아이콘 생성: \(out)")
case "png":
    let px = Int(args.count > 2 ? args[2] : "512") ?? 512
    let out = args.count > 3 ? args[3] : "icon.png"
    if let data = draw(px, inset: 0.0) { try? data.write(to: URL(fileURLWithPath: out)) }
    print("아이콘 생성: \(out)")
default:
    print("사용법: make-client-icons.swift iconset <폴더> | ico <파일> | png <크기> <파일>")
    exit(2)
}

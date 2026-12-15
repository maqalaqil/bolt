import SwiftUI
import BoltBridge

extension NSColor {
    static func ink(_ dark: Int, _ light: Int) -> NSColor {
        NSColor(name: nil) { appearance in
            let rgb = appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua ? dark : light
            return NSColor(srgbRed: CGFloat(rgb >> 16) / 255, green: CGFloat(rgb >> 8 & 255) / 255,
                           blue: CGFloat(rgb & 255) / 255, alpha: 1)
        }
    }
}

extension Color {
    static func ink(_ dark: Int, _ light: Int) -> Color { Color(nsColor: .ink(dark, light)) }
    static let base = ink(0x101917, 0xf6f9f7)
    static let rail = ink(0x14211e, 0xecf3ef)
    static let surface = ink(0x192825, 0xffffff)
    static let console = ink(0x112420, 0x172a26)
    static let line = ink(0x31453f, 0xd4e1db)
    static let title = ink(0xf0f8f5, 0x182e28)
    static let bodyText = ink(0xd8e8e2, 0x2b4740)
    static let muted = ink(0xa5bdb5, 0x506c62)
    static let jade = ink(0x76ecc2, 0x006548)
    static let action = ink(0x78ecbe, 0x006b4e)
    static let amber = ink(0xffb979, 0xb25214)
    static let danger = ink(0xff8f97, 0xb0243a)
    static let sky = ink(0x82bcff, 0x2769aa)
    static let lilac = ink(0xc3abff, 0x7752ba)
}

extension Outcome {
    var icon: String {
        switch self {
        case .exited(0): return "checkmark.circle.fill"
        case .cancelled: return "stop.circle"
        case .timedOut: return "clock.badge.exclamationmark"
        default: return "exclamationmark.circle.fill"
        }
    }

    var tone: Color {
        switch self {
        case .exited(0): return .jade
        case .cancelled: return .muted
        case .timedOut: return .amber
        default: return .danger
        }
    }
}

extension View {
    func panel(_ color: Color = .surface) -> some View {
        let shape = RoundedRectangle(cornerRadius: 13, style: .continuous)
        return background(color).clipShape(shape).overlay(shape.strokeBorder(Color.line, lineWidth: 1))
    }
}

struct Rule: View {
    var body: some View { Rectangle().fill(Color.line).frame(height: 1) }
}

struct Tool: View {
    let icon: String
    let title: String
    let caption: String?
    let action: () -> Void
    @State private var hover = false
    @Environment(\.isEnabled) private var enabled

    init(_ icon: String, _ title: String, caption: String? = nil, action: @escaping () -> Void) {
        self.icon = icon
        self.title = title
        self.caption = caption
        self.action = action
    }

    var body: some View {
        Button(action: action) {
            HStack(spacing: 5) {
                Image(systemName: icon).font(.system(size: 14, weight: .medium))
                if let caption {
                    Text(caption).font(.system(size: 12.5, weight: .medium)).fixedSize()
                }
            }.padding(.horizontal, caption == nil ? 0 : 8)
                .frame(minWidth: 29, minHeight: 29).foregroundColor(hover && enabled ? .title : .muted)
                .background(Color.muted.opacity(hover && enabled ? 0.14 : 0), in: RoundedRectangle(cornerRadius: 6))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain).onHover { hover = $0 }
        .opacity(enabled ? 1 : 0.45).help(title).accessibilityLabel(title)
    }
}

struct ActionStyle: ButtonStyle {
    var destructive = false
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label.font(.system(size: 13, weight: .semibold))
            .foregroundColor(enabled ? (destructive ? .white : Color.ink(0x072a20, 0xffffff)) : .muted)
            .padding(.horizontal, 17).frame(height: 38)
            .background(enabled ? (destructive ? Color.ink(0xb52f42, 0xb52f42) : .action) : Color.muted.opacity(0.15),
                        in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            .opacity(configuration.isPressed ? 0.7 : 1)
            .contentShape(Rectangle())
    }
}

struct CopyTool: View {
    let text: String
    var labeled = false
    @State private var copied = false

    var body: some View {
        Tool(copied ? "checkmark" : "doc.on.doc", copied ? "Copied" : "Copy output",
             caption: labeled ? (copied ? "Copied" : "Copy") : nil) {
            NSPasteboard.general.clearContents()
            copied = NSPasteboard.general.setString(text, forType: .string)
        }
        .disabled(text.isEmpty).onChange(of: text) { _ in copied = false }
        .task(id: copied) {
            guard copied else { return }
            do { try await Task.sleep(nanoseconds: 1_500_000_000) } catch { return }
            copied = false
        }
    }
}

struct Brand: View {
    var body: some View {
        HStack(spacing: 8) {
            if Bundle.main.bundleURL.pathExtension == "app" {
                Image(nsImage: NSApplication.shared.applicationIconImage)
                    .resizable().frame(width: 44, height: 44).accessibilityHidden(true)
            } else {
                // Swift Package Manager launches the companion without an app icon.
                Image(systemName: "bolt.fill").font(.system(size: 22))
                    .foregroundColor(Color.ink(0xb4ff95, 0xb4ff95))
                    .frame(width: 36, height: 36).background(Color.ink(0x104637, 0x104637), in: RoundedRectangle(cornerRadius: 9))
                    .padding(4).accessibilityHidden(true)
            }
            Text("Bolt").font(.system(size: 25, weight: .bold)).kerning(-0.8).foregroundColor(.title)
        }
    }
}

/// A stack of translucent guest disks, drawn at display resolution.
struct GuestStack: View {
    var body: some View {
        Canvas { context, size in
            context.translateBy(x: size.width / 2, y: size.height / 2)
            let scale = min(size.width / 156, size.height / 86)
            context.scaleBy(x: scale, y: scale)
            for i in -7...7 {
                for j in -3...3 where abs(i) + abs(j) < 10 {
                    let p = CGRect(x: CGFloat(11 * i) - 1, y: CGFloat(11 * j) - 1, width: 2, height: 2)
                    context.fill(Path(ellipseIn: p), with: .color(.muted.opacity(0.34 - Double(abs(i)) * 0.032)))
                }
            }
            for i in [2, 1, 0] {
                let y = CGFloat(i * 13 - 14)
                let plate = Path { p in
                    p.move(to: CGPoint(x: -36, y: y - 3))
                    p.addLine(to: CGPoint(x: -5, y: y - 19))
                    p.addQuadCurve(to: CGPoint(x: 5, y: y - 19), control: CGPoint(x: 0, y: y - 22))
                    p.addLine(to: CGPoint(x: 36, y: y - 3))
                    p.addQuadCurve(to: CGPoint(x: 36, y: y + 3), control: CGPoint(x: 41, y: y))
                    p.addLine(to: CGPoint(x: 5, y: y + 19))
                    p.addQuadCurve(to: CGPoint(x: -5, y: y + 19), control: CGPoint(x: 0, y: y + 22))
                    p.addLine(to: CGPoint(x: -36, y: y + 3))
                    p.addQuadCurve(to: CGPoint(x: -36, y: y - 3), control: CGPoint(x: -41, y: y))
                }
                context.fill(plate, with: .color(.console))
                context.fill(plate, with: .linearGradient(Gradient(colors: [.jade.opacity(i == 0 ? 0.35 : 0.16), .jade.opacity(0.03)]),
                                                           startPoint: .init(x: -14, y: y - 15), endPoint: .init(x: 16, y: y + 17)))
                context.stroke(plate, with: .color(.jade.opacity(0.95 - Double(i) * 0.28)), lineWidth: 1.3)
            }
            let bolt = Path { p in
                p.move(to: .init(x: 2, y: -26))
                for (x, y) in [(12,-26), (3,-16), (16,-16), (-10,-2), (-5,-13), (-17,-13)] {
                    p.addLine(to: .init(x: x, y: y))
                }
                p.closeSubpath()
            }
            context.fill(bolt, with: .color(.jade))
        }.frame(width: 156, height: 86).accessibilityHidden(true)
    }
}

struct Tile: View {
    let icon: String
    var size: CGFloat = 34
    var tone: Color = .jade

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: size * 0.27, style: .continuous)
        Image(systemName: icon).font(.system(size: size * 0.46, weight: .medium))
            .foregroundColor(tone).frame(width: size, height: size)
            .background(LinearGradient(colors: [tone.opacity(0.14), tone.opacity(0.05)],
                                       startPoint: .topLeading, endPoint: .bottomTrailing), in: shape)
            .overlay(shape.strokeBorder(tone.opacity(0.14))).accessibilityHidden(true)
    }
}

/// Bolt's container, drawn at native resolution for both appearances.
struct ContainerArt: View {
    var body: some View {
        Canvas { context, size in
            context.translateBy(x: size.width / 2, y: size.height / 2)
            let scale = min(size.width / 218, size.height / 130)
            context.scaleBy(x: scale, y: scale)
            for x in -8...8 {
                for y in -4...4 where abs(x) + abs(y) < 11 {
                    let p = CGRect(x: CGFloat(12 * x) - 1, y: CGFloat(12 * y) - 1, width: 2, height: 2)
                    context.fill(Path(ellipseIn: p), with: .color(.muted.opacity(0.43 - Double(abs(x)) * 0.04)))
                }
            }
            func plane(_ points: [(CGFloat, CGFloat)]) -> Path {
                Path { path in
                    path.addLines(points.map { CGPoint(x: $0.0, y: $0.1) })
                    path.closeSubpath()
                }
            }
            let base = plane([(-69, 21), (15, -13), (70, 12), (-14, 49)])
            context.translateBy(x: 0, y: 10)
            context.fill(base, with: .color(.jade.opacity(0.07)))
            context.stroke(base, with: .color(.jade.opacity(0.31)), style: StrokeStyle(lineWidth: 1.1, dash: [3, 4]))
            context.translateBy(x: 0, y: -10)
            let outline = Color.ink(0x73e4bd, 0x0c634d)
            let faces: [(Path, Color)] = [
                (plane([(-56,-23), (13,-52), (56,-34), (-13,-5)]), .ink(0x50ba95, 0x68d7af)),
                (plane([(-56,-23), (-13,-5), (-13,39), (-56,21)]), .ink(0x0b493b, 0x0b493b)),
                (plane([(-13,-5), (56,-34), (56,10), (-13,39)]), .ink(0x12614e, 0x178067))
            ]
            for (path, color) in faces {
                context.fill(path, with: .color(color))
                context.stroke(path, with: .color(outline), style: StrokeStyle(lineWidth: 1.6, lineJoin: .round))
            }
            for i in 1...7 {
                let x = CGFloat(i) * 8.6 - 13
                let y = CGFloat(i) * -3.625 - 5
                var ridge = Path()
                ridge.move(to: CGPoint(x: x, y: y + 7))
                ridge.addLine(to: CGPoint(x: x, y: y + 37))
                context.stroke(ridge, with: .color(.black.opacity(0.24)),
                               style: StrokeStyle(lineWidth: 4.3, lineCap: .round))
                context.stroke(ridge.offsetBy(dx: 1.6, dy: 0), with: .color(.white.opacity(0.23)), lineWidth: 1.2)
            }
            let bolt = plane([(-33,-9), (-25,-6), (-36,6), (-26,10), (-43,25), (-37,10), (-46,6)])
            context.fill(bolt, with: .color(Color.ink(0xc0ff99, 0xc0ff99)))
        }.frame(width: 218, height: 130).accessibilityHidden(true)
    }
}

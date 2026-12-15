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
    static let base = ink(0x151619, 0xf7f7f8)
    static let rail = ink(0x1b1c20, 0xefeff1)
    static let surface = ink(0x222327, 0xffffff)
    static let console = ink(0x141518, 0x191a1e)
    static let line = ink(0x393b42, 0xdcdde1)
    static let title = ink(0xf6f6f7, 0x18191c)
    static let bodyText = ink(0xe0e1e5, 0x34363d)
    static let muted = ink(0xb2b4bf, 0x595c66)
    static let accentInk = ink(0xff9267, 0xa3370b)
    static let signal = ink(0xff6b32, 0xff6b32)
    static let action = ink(0xff8050, 0x202125)
    static let healthy = ink(0x66d6a1, 0x12734b)
    static let amber = ink(0xf3c56f, 0x875600)
    static let danger = ink(0xff929a, 0xb0243a)
    static let sky = ink(0x94baf4, 0x335e9b)
    static let lilac = ink(0xc2b3ef, 0x6e52a3)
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
        case .exited(0): return .healthy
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
            .foregroundColor(enabled ? (destructive ? .white : Color.ink(0x18191c, 0xffffff)) : .muted)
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
                Text("B").font(.system(size: 25, weight: .black)).italic()
                    .foregroundColor(.ink(0x18191c, 0x18191c))
                    .frame(width: 36, height: 36).background(Color.signal, in: RoundedRectangle(cornerRadius: 9))
                    .padding(4).accessibilityHidden(true)
            }
            Text("Bolt").font(.system(size: 25, weight: .bold)).kerning(-0.8).foregroundColor(.title)
        }
    }
}

struct GuestStack: View {
    var body: some View {
        Image(systemName: "server.rack").font(.system(size: 46, weight: .regular))
            .foregroundColor(.muted).frame(width: 156, height: 86).accessibilityHidden(true)
    }
}

struct Tile: View {
    let icon: String
    var size: CGFloat = 34
    var tone: Color = .accentInk

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: size * 0.27, style: .continuous)
        Image(systemName: icon).font(.system(size: size * 0.46, weight: .medium))
            .foregroundColor(tone).frame(width: size, height: size)
            .background(tone.opacity(0.09), in: shape)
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
            func plane(_ points: [(CGFloat, CGFloat)]) -> Path {
                Path { path in
                    path.addLines(points.map { CGPoint(x: $0.0, y: $0.1) })
                    path.closeSubpath()
                }
            }
            let outline = Color.ink(0xa4a7af, 0x303239)
            let faces: [(Path, Color)] = [
                (plane([(-56,-23), (13,-52), (56,-34), (-13,-5)]), .ink(0x969aa4, 0xc7c9d0)),
                (plane([(-56,-23), (-13,-5), (-13,39), (-56,21)]), .ink(0x282a31, 0x282a31)),
                (plane([(-13,-5), (56,-34), (56,10), (-13,39)]), .ink(0x4e515b, 0x666a75))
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
            for x in [-49, -40] {
                let x = CGFloat(x)
                let y = -23 + (x + 56) * 18 / 43
                context.fill(plane([(x,y), (x+5,y+2.1), (x+5,y+46.1), (x,y+44)]), with: .color(.signal))
            }
        }.frame(width: 218, height: 130).accessibilityHidden(true)
    }
}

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
    static let base = ink(0x101215, 0xf7f8fa)
    static let rail = ink(0x17191d, 0xeff1f4)
    static let surface = ink(0x191c20, 0xffffff)
    static let console = ink(0x14171b, 0xfcfdfe)
    static let line = ink(0x2c3036, 0xdde1e6)
    static let title = ink(0xf3f5f8, 0x141a24)
    static let bodyText = ink(0xcdd1db, 0x374153)
    static let muted = ink(0x99a2b1, 0x606b7b)
    static let jade = ink(0x76ecc2, 0x057954)
    static let action = ink(0x76efbc, 0x76efbc)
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
    let action: () -> Void
    @State private var hover = false
    @Environment(\.isEnabled) private var enabled

    init(_ icon: String, _ title: String, action: @escaping () -> Void) {
        self.icon = icon
        self.title = title
        self.action = action
    }

    var body: some View {
        Button(action: action) {
            Image(systemName: icon).font(.system(size: 14, weight: .medium))
                .frame(width: 29, height: 29).foregroundColor(hover && enabled ? .title : .muted)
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
            .foregroundColor(enabled ? (destructive ? .white : Color.ink(0x072a20, 0x072a20)) : .muted)
            .padding(.horizontal, 15).frame(height: 34)
            .background(enabled ? (destructive ? Color.ink(0xb52f42, 0xb52f42) : .action) : Color.muted.opacity(0.15),
                        in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            .opacity(configuration.isPressed ? 0.7 : 1)
            .contentShape(Rectangle())
    }
}

struct CopyTool: View {
    let text: String
    @State private var copied = false

    var body: some View {
        Tool(copied ? "checkmark" : "doc.on.doc", copied ? "Copied" : "Copy output") {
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
            Image(nsImage: NSApplication.shared.applicationIconImage)
                .resizable().frame(width: 43, height: 43).accessibilityHidden(true)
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

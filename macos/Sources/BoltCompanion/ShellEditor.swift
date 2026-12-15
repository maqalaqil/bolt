import SwiftUI
import AppKit
import BoltBridge

/// The ruler asks TextKit for line positions so numbers stay aligned while
/// scrolling, wrapping long lines and changing the editor's type size.
private final class LineNumbers: NSRulerView {
    override var isFlipped: Bool { true }

    override func drawHashMarksAndLabels(in rect: NSRect) {
        guard let editor = clientView as? NSTextView, let layout = editor.layoutManager,
              let container = editor.textContainer, let font = editor.font else { return }
        let text = editor.string as NSString
        let visible = layout.glyphRange(forBoundingRect: editor.visibleRect, in: container)
        let start = layout.characterRange(forGlyphRange: visible, actualGlyphRange: nil).location
        let origin = editor.textContainerOrigin
        let attributes: [NSAttributedString.Key: Any] = [
            .font: NSFont.monospacedSystemFont(ofSize: font.pointSize - 1, weight: .regular),
            .foregroundColor: NSColor.ink(0x93afa5, 0x70847c)
        ]
        func draw(_ number: Int, at position: NSPoint) {
            let label = String(number) as NSString
            let width = label.size(withAttributes: attributes).width
            let y = convert(NSPoint(x: 0, y: position.y + origin.y), from: editor).y
            label.draw(at: .init(x: ruleThickness - width - 12, y: y + 1), withAttributes: attributes)
        }
        var index = 0
        var line = 1
        while index < text.length {
            let end = NSMaxRange(text.lineRange(for: NSRange(location: index, length: 0)))
            if end > start {
                let glyph = layout.glyphIndexForCharacter(at: index)
                if glyph >= NSMaxRange(visible) { return }
                draw(line, at: layout.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil).origin)
            }
            index = end
            line += 1
        }
        if text.length == 0 || text.hasSuffix("\n") || text.hasSuffix("\r") {
            draw(line, at: layout.extraLineFragmentRect.origin)
        }
    }

    override func draw(_ dirtyRect: NSRect) {
        // AppKit can invalidate the whole enclosing panel, including the
        // editor and toolbar. Only paint inside this ruler's narrow gutter.
        NSGraphicsContext.saveGraphicsState()
        defer { NSGraphicsContext.restoreGraphicsState() }
        NSBezierPath(rect: bounds).addClip()
        NSColor.ink(0x192825, 0xffffff).setFill()
        bounds.intersection(dirtyRect).fill()
        drawHashMarksAndLabels(in: dirtyRect)
    }

    override func drawMarkers(in rect: NSRect) {}
}

private extension ShellToken {
    var color: NSColor {
        switch self {
        case .comment: return .ink(0xa4bdba, 0x59716b)
        case .string: return .ink(0x9ce7be, 0x126847)
        case .substitution: return .ink(0xffc186, 0x9e5011)
        case .command: return .ink(0x8dc7ff, 0x005db0)
        case .number: return .ink(0xffad89, 0xa13914)
        case .keyword: return .ink(0xd3afff, 0x8545c6)
        }
    }
}

struct ShellEditor: NSViewRepresentable {
    @Binding var script: String
    let editable: Bool
    let pointSize: CGFloat
    @Environment(\.colorScheme) private var scheme

    final class Coordinator: NSObject, NSTextViewDelegate {
        let text: Binding<String>
        var lastScheme: ColorScheme?
        init(_ text: Binding<String>) { self.text = text }
        func textDidChange(_ notification: Notification) {
            if let editor = notification.object as? NSTextView {
                text.wrappedValue = editor.string
                highlight(editor)
            }
        }

        func highlight(_ editor: NSTextView) {
            guard let layout = editor.layoutManager else { return }
            let entire = NSRange(location: 0, length: (editor.string as NSString).length)
            layout.removeTemporaryAttribute(.foregroundColor, forCharacterRange: entire)
            for (kind, range) in ShellToken.spans(in: editor.string) {
                layout.addTemporaryAttribute(.foregroundColor, value: kind.color, forCharacterRange: range)
            }
            editor.enclosingScrollView?.verticalRulerView?.needsDisplay = true
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator($script) }

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        guard let editor = scroll.documentView as? NSTextView else { return scroll }
        scroll.drawsBackground = false
        editor.drawsBackground = false
        editor.isRichText = false
        editor.allowsUndo = true
        editor.isAutomaticQuoteSubstitutionEnabled = false
        editor.isAutomaticDashSubstitutionEnabled = false
        editor.isAutomaticTextReplacementEnabled = false
        editor.isAutomaticSpellingCorrectionEnabled = false
        editor.isAutomaticTextCompletionEnabled = false
        editor.isContinuousSpellCheckingEnabled = false
        editor.isGrammarCheckingEnabled = false
        editor.usesFindBar = true
        editor.textContainerInset = NSSize(width: 5, height: 15)
        editor.insertionPointColor = .ink(0x76ecc2, 0x006b4e)
        editor.textColor = .ink(0xe0f2eb, 0x1b3731)
        editor.delegate = context.coordinator
        editor.setAccessibilityLabel("Shell script")
        let ruler = LineNumbers(scrollView: scroll, orientation: .verticalRuler)
        ruler.ruleThickness = 49
        ruler.clientView = editor
        scroll.verticalRulerView = ruler
        scroll.hasVerticalRuler = true
        scroll.rulersVisible = true
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let editor = scroll.documentView as? NSTextView else { return }
        var refresh = context.coordinator.lastScheme != scheme
        if editor.string != script {
            editor.breakUndoCoalescing()
            editor.string = script
            editor.undoManager?.removeAllActions(withTarget: editor)
            editor.setSelectedRange(NSRange(location: 0, length: 0))
            editor.scrollToBeginningOfDocument(nil)
            refresh = true
        }
        if editor.font?.pointSize != pointSize || editor.font?.isFixedPitch != true || refresh {
            let paragraph = NSMutableParagraphStyle()
            paragraph.lineSpacing = 5
            let font = NSFont.monospacedSystemFont(ofSize: pointSize, weight: .regular)
            editor.font = font
            editor.defaultParagraphStyle = paragraph
            let all = NSRange(location: 0, length: (editor.string as NSString).length)
            editor.textStorage?.addAttribute(.paragraphStyle, value: paragraph, range: all)
            editor.typingAttributes = [.font: font, .paragraphStyle: paragraph,
                                       .foregroundColor: NSColor.ink(0xe0f2eb, 0x1b3731)]
            context.coordinator.highlight(editor)
            context.coordinator.lastScheme = scheme
        }
        editor.isEditable = editable
    }
}

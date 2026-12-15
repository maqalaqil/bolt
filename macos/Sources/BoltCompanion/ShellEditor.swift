import SwiftUI
import AppKit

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
            .font: NSFont.monospacedDigitSystemFont(ofSize: font.pointSize - 1, weight: .regular),
            .foregroundColor: NSColor.secondaryLabelColor
        ]
        func draw(_ number: Int, at position: NSPoint) {
            let label = String(number) as NSString
            let width = label.size(withAttributes: attributes).width
            let y = convert(NSPoint(x: 0, y: position.y + origin.y), from: editor).y
            label.draw(at: .init(x: ruleThickness - width - 9, y: y + 1), withAttributes: attributes)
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

    override func drawMarkers(in rect: NSRect) {}
}

struct ShellEditor: NSViewRepresentable {
    @Binding var script: String
    let editable: Bool
    let pointSize: CGFloat

    final class Coordinator: NSObject, NSTextViewDelegate {
        let text: Binding<String>
        init(_ text: Binding<String>) { self.text = text }
        func textDidChange(_ notification: Notification) {
            if let editor = notification.object as? NSTextView {
                text.wrappedValue = editor.string
                editor.enclosingScrollView?.verticalRulerView?.needsDisplay = true
            }
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator($script) }

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        guard let editor = scroll.documentView as? NSTextView else { return scroll }
        editor.isRichText = false
        editor.allowsUndo = true
        editor.isAutomaticQuoteSubstitutionEnabled = false
        editor.isAutomaticDashSubstitutionEnabled = false
        editor.isAutomaticTextReplacementEnabled = false
        editor.isAutomaticSpellingCorrectionEnabled = false
        editor.isAutomaticTextCompletionEnabled = false
        editor.isContinuousSpellCheckingEnabled = false
        editor.isGrammarCheckingEnabled = false
        editor.textContainerInset = NSSize(width: 6, height: 13)
        editor.delegate = context.coordinator
        editor.setAccessibilityLabel("Shell command")
        let ruler = LineNumbers(scrollView: scroll, orientation: .verticalRuler)
        ruler.ruleThickness = 43
        ruler.clientView = editor
        scroll.verticalRulerView = ruler
        scroll.hasVerticalRuler = true
        scroll.rulersVisible = true
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let editor = scroll.documentView as? NSTextView else { return }
        if editor.string != script {
            editor.string = script
            editor.undoManager?.removeAllActions(withTarget: editor)
            editor.scrollToBeginningOfDocument(nil)
        }
        if editor.font?.pointSize != pointSize || editor.font?.isFixedPitch != true {
            editor.font = .monospacedSystemFont(ofSize: pointSize, weight: .regular)
        }
        editor.isEditable = editable
        scroll.verticalRulerView?.needsDisplay = true
    }
}

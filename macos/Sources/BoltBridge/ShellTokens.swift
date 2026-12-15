import Foundation

/// Visual hints only. The editor always passes the original script to /bin/sh.
public enum ShellToken: CaseIterable {
    case comment, string, substitution, command, keyword, number

    // Match quoted text and comments before classifying words inside them.
    private static let pattern = try! NSRegularExpression(pattern:
        ##"(?<!\S)#[^\r\n]*|'[^'\n]*'|"(?:\\.|[^"\\\n])*"|\$\([^()\n]*\)|\$\{[^}\n]+\}|\$[\w?]+|(?<![\w/.-])(?:echo|printf|uname|cat|id|ls|whoami|pwd|date|head|tail|test|grep|sed|awk|sleep|mkdir|cd|exit|export|for|in|do|done|if|then|else|fi|while|case|esac|[0-9]+)(?![\w/.-])"##)
    private static let substitutions = try! NSRegularExpression(pattern: #"\$\([^()\n]*\)|\$\{[^}\n]+\}|\$[\w?]+"#)
    private static let keywords: Set<String> = ["exit", "export", "for", "in", "do", "done", "if", "then", "else", "fi", "while", "case", "esac"]

    public static func spans(in script: String) -> [(ShellToken, NSRange)] {
        guard script.utf8.count <= 16_384 else { return [] }
        let source = script as NSString
        var spans = [(ShellToken, NSRange)]()
        for match in pattern.matches(in: script, range: NSRange(location: 0, length: source.length)) {
            let text = source.substring(with: match.range)
            switch text.first {
            case "#": spans.append((.comment, match.range))
            case "'", "\"":
                spans.append((.string, match.range))
                if text.first == "\"" {
                    for variable in substitutions.matches(in: script, range: match.range) {
                        spans.append((.substitution, variable.range))
                    }
                }
            case "$": spans.append((.substitution, match.range))
            default:
                let word: ShellToken = text.first?.isNumber == true ? .number : (keywords.contains(text) ? .keyword : .command)
                spans.append((word, match.range))
            }
        }
        return spans
    }
}

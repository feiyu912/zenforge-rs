import AppKit
import SwiftUI

/// Renders assistant prose as an editorial stack: fenced code blocks become
/// dark cards with a copy button, and everything else is rendered from
/// `AttributedString(markdown:)`.
struct MarkdownTextView: View {
    let text: String

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ForEach(Array(Self.blocks(of: text).enumerated()), id: \.offset) { _, block in
                switch block {
                case .code(let language, let code):
                    CodeBlockCard(language: language, code: code)
                case .prose(let markdown):
                    ProseBlock(markdown: markdown)
                }
            }
        }
    }

    enum Block {
        case prose(String)
        case code(language: String, code: String)
    }

    /// Splits markdown into alternating prose and fenced code blocks.
    static func blocks(of text: String) -> [Block] {
        var blocks: [Block] = []
        var prose: [String] = []
        var code: [String] = []
        var language = ""
        var inCode = false

        func flushProse() {
            let joined = prose.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
            if !joined.isEmpty { blocks.append(.prose(joined)) }
            prose = []
        }

        for line in text.components(separatedBy: "\n") {
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            if trimmed.hasPrefix("```") {
                if inCode {
                    blocks.append(.code(language: language, code: code.joined(separator: "\n")))
                    code = []
                    language = ""
                    inCode = false
                } else {
                    flushProse()
                    language = String(trimmed.dropFirst(3)).trimmingCharacters(in: .whitespaces)
                    inCode = true
                }
                continue
            }
            if inCode {
                code.append(line)
            } else {
                prose.append(line)
            }
        }
        if inCode {
            blocks.append(.code(language: language, code: code.joined(separator: "\n")))
        }
        flushProse()
        return blocks
    }
}

private struct ProseBlock: View {
    @Environment(ThemeManager.self) private var themeManager
    let markdown: String

    var body: some View {
        let p = themeManager.palette
        return Group {
            if let attributed = try? AttributedString(
                markdown: markdown,
                options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)
            ) {
                Text(attributed)
                    .font(.system(size: 14))
                    .foregroundStyle(p.textPrimary)
                    .lineSpacing(4)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            } else {
                Text(markdown)
                    .font(.system(size: 14))
                    .foregroundStyle(p.textPrimary)
                    .lineSpacing(4)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }
}

private struct CodeBlockCard: View {
    @Environment(ThemeManager.self) private var themeManager
    let language: String
    let code: String
    @State private var copied = false

    var body: some View {
        let p = themeManager.palette
        return VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text(language.isEmpty ? "code" : language)
                    .font(.system(size: 11.5, weight: .medium, design: .monospaced))
                    .foregroundStyle(p.textSecondary)
                Spacer()
                Button {
                    copy()
                } label: {
                    HStack(spacing: 4) {
                        Image(systemName: copied ? "checkmark" : "doc.on.doc")
                            .font(.system(size: 10.5))
                        Text(copied ? "Copied" : "Copy")
                            .font(.system(size: 11.5))
                    }
                    .foregroundStyle(copied ? p.accentBlue : p.textSecondary)
                }
                .buttonStyle(.plain)
                .pointingHandCursor()
            }
            .padding(.horizontal, 12)
            .frame(height: 32)
            .background(p.surface)

            ScrollView(.horizontal, showsIndicators: false) {
                Text(code)
                    .font(.system(size: 12.5, design: .monospaced))
                    .foregroundStyle(p.textPrimary)
                    .textSelection(.enabled)
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .background(p.codeBg)
        }
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .hairline(p.border, radius: 8)
    }

    private func copy() {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(code, forType: .string)
        copied = true
        Task {
            try? await Task.sleep(for: .seconds(1.5))
            copied = false
        }
    }
}

import AppKit
import SwiftUI
import WebKit

struct MessageContentView: View {
    let text: String

    private enum Block {
        case markdown(String), code(String, String), math(String)
    }

    private var blocks: [Block] {
        let pattern = #"```([^\n]*)\n([\s\S]*?)(?:\n?```|$)|\$\$([\s\S]+?)\$\$|\\\[([\s\S]+?)\\\]|\\\((.+?)\\\)|(?<![\\$])\$([^$\n]+?)\$"#
        guard let regex = try? NSRegularExpression(pattern: pattern) else { return [.markdown(text)] }
        var result: [Block] = []
        var index = text.startIndex
        for match in regex.matches(in: text, range: NSRange(text.startIndex..., in: text)) {
            guard let whole = Range(match.range, in: text) else { continue }
            if index < whole.lowerBound { result.append(.markdown(String(text[index..<whole.lowerBound]))) }
            if let lang = Range(match.range(at: 1), in: text), let code = Range(match.range(at: 2), in: text) {
                result.append(.code(String(text[lang]), String(text[code])))
            } else if let math = (3...6).compactMap({ Range(match.range(at: $0), in: text) }).first {
                result.append(.math(String(text[math])))
            }
            index = whole.upperBound
        }
        if index < text.endIndex { result.append(.markdown(String(text[index...]))) }
        return result
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 9) {
            ForEach(Array(blocks.enumerated()), id: \.offset) { _, block in
                switch block {
                case .markdown(let body):
                    ForEach(Array(body.components(separatedBy: "\n").enumerated()), id: \.offset) { _, line in
                        let raw = line.trimmingCharacters(in: .whitespaces)
                        if raw.hasPrefix("# "), let title = raw.split(separator: " ", maxSplits: 1).last {
                            markdown(String(title)).font(.title2.weight(.semibold))
                        } else if raw.hasPrefix("## ") || raw.hasPrefix("### ") {
                            markdown(String(raw.split(separator: " ", maxSplits: 1).last ?? "")).font(.headline)
                        } else if raw.hasPrefix("- ") || raw.hasPrefix("* ") {
                            markdown("• " + raw.dropFirst(2))
                        } else if raw.hasPrefix("> ") {
                            HStack(spacing: 8) {
                                Rectangle().fill(.tertiary).frame(width: 3)
                                markdown(String(raw.dropFirst(2))).foregroundStyle(.secondary)
                            }.fixedSize(horizontal: false, vertical: true)
                        } else if ["---", "***", "___"].contains(raw) {
                            Divider()
                        } else if !raw.isEmpty {
                            markdown(line)
                        }
                    }
                case .code(let language, let code):
                    VStack(alignment: .leading, spacing: 7) {
                        HStack {
                            Text(language.isEmpty ? "Code" : language).font(.caption).foregroundStyle(.secondary)
                            Spacer()
                            Button("Copy", systemImage: "doc.on.doc") {
                                NSPasteboard.general.clearContents()
                                NSPasteboard.general.setString(code, forType: .string)
                            }
                            .buttonStyle(.borderless).font(.caption)
                        }
                        ScrollView(.horizontal) {
                            Text(highlight(code, language: language)).font(.system(.body, design: .monospaced))
                        }
                    }
                    .padding(10).background(.quaternary, in: RoundedRectangle(cornerRadius: 8))
                case .math(let formula):
                    FormulaBlock(formula: formula)
                }
            }
        }
        .textSelection(.enabled)
        .environment(\.openURL, OpenURLAction { url in
            guard ["https", "http", "mailto"].contains(url.scheme?.lowercased() ?? "") else { return .discarded }
            return .systemAction
        })
    }

    private func markdown(_ value: String) -> Text {
        Text((try? AttributedString(markdown: value, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)))
             ?? AttributedString(value))
    }

    private func highlight(_ code: String, language: String) -> AttributedString {
        let aliases = ["js": "javascript", "ts": "javascript", "typescript": "javascript", "py": "python",
                       "rs": "rust", "sh": "bash", "zsh": "bash", "shell": "bash"]
        let keywords = [
            "swift": "let var func struct class enum protocol extension import return if else guard case switch for in while try throw throws async await public private nil true false",
            "python": "def class import from as return pass raise yield if elif else for in while with try except finally print None True False async await lambda match case",
            "javascript": "let const var function class extends import export default return if else switch case for of while try catch throw async await interface type null true false",
            "rust": "fn let mut struct enum impl trait use pub mod return if else match for in while loop async await self Self Some None Ok Err true false",
            "bash": "if then else fi for do done while case esac function export local echo return",
            "json": "true false null",
            "sql": "SELECT FROM AS WHERE JOIN ON CREATE TABLE INSERT UPDATE DELETE VALUES INTO GROUP BY ORDER LIMIT AND OR NULL"
        ]
        let label = language.lowercased().split(separator: " ").first.map(String.init) ?? ""
        let grammar = aliases[label] ?? label
        guard let words = keywords[grammar] else { return AttributedString(code) }
        let comments = grammar == "python" || grammar == "bash" ? "#[^\\n]*" :
            grammar == "sql" ? "--[^\\n]*" : #"//[^\n]*|/\*[\s\S]*?\*/"#
        let pattern = "(\(comments))|" + #"("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')|(\b\d+(?:\.\d+)?\b)|"# +
            "(\\b(?:\(words.replacingOccurrences(of: " ", with: "|")))\\b)"
        guard let lexer = try? NSRegularExpression(pattern: pattern, options: grammar == "sql" ? .caseInsensitive : []) else {
            return AttributedString(code)
        }
        var result = AttributedString()
        var position = code.startIndex
        for match in lexer.matches(in: code, range: NSRange(code.startIndex..., in: code)) {
            guard let range = Range(match.range, in: code) else { continue }
            result += AttributedString(code[position..<range.lowerBound])
            var token = AttributedString(code[range])
            token.foregroundColor = match.range(at: 1).location != NSNotFound ? .secondary :
                match.range(at: 2).location != NSNotFound ? .green :
                match.range(at: 3).location != NSNotFound ? .orange : .purple
            result += token
            position = range.upperBound
        }
        result += AttributedString(code[position...])
        return result
    }
}

private struct FormulaBlock: View {
    let formula: String
    @State private var height: CGFloat = 36

    var body: some View {
        if let url = Bundle.main.url(forResource: "math", withExtension: "html", subdirectory: "Math") {
            FormulaView(formula: formula, page: url, height: $height)
                .frame(height: height)
                .accessibilityLabel(formula)
        } else {
            Text(formula).font(.system(.body, design: .monospaced))
        }
    }
}

private struct FormulaView: NSViewRepresentable {
    let formula: String
    let page: URL
    @Binding var height: CGFloat

    func makeCoordinator() -> Coordinator { Coordinator(parent: self) }

    func makeNSView(context: Context) -> WKWebView {
        let view = WKWebView()
        view.navigationDelegate = context.coordinator
        view.underPageBackgroundColor = .clear
        view.setValue(false, forKey: "drawsBackground")
        view.loadFileURL(page, allowingReadAccessTo: page.deletingLastPathComponent())
        return view
    }

    func updateNSView(_ view: WKWebView, context: Context) {
        context.coordinator.parent = self
        context.coordinator.update(view)
    }

    final class Coordinator: NSObject, WKNavigationDelegate {
        var parent: FormulaView
        private var loaded = false
        private var rendered: String?

        init(parent: FormulaView) { self.parent = parent }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            loaded = true
            update(webView)
        }

        func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction,
                     decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
            decisionHandler(navigationAction.request.url == parent.page ? .allow : .cancel)
        }

        func update(_ view: WKWebView) {
            let value = parent.formula
            guard loaded, rendered != value else { return }
            rendered = value
            Task {
                let result = try? await view.callAsyncJavaScript("""
                    const target = document.getElementById('math');
                    if (window.katex) katex.render(formula, target, { trust: false, throwOnError: false });
                    else target.textContent = formula;
                    await document.fonts.ready;
                    return target.getBoundingClientRect().height;
                    """, arguments: ["formula": value], in: nil, contentWorld: .page)
                if self.rendered == value, let measured = result as? Double {
                    self.parent.height = max(24, ceil(measured))
                }
            }
        }
    }
}

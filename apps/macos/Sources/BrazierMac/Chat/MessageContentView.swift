import AppKit
import SwiftUI
import WebKit

struct MessageContentView: View {
    let text: String

    private enum Block {
        case markdown(String), code(String, String)
    }

    private var blocks: [Block] {
        let pattern = #"(?m)^ {0,3}```([^\n]*)\n([\s\S]*?)(?:\n?^ {0,3}```[ \t]*$|\z)"#
        guard let regex = try? NSRegularExpression(pattern: pattern) else { return [.markdown(text)] }
        var result: [Block] = []
        var index = text.startIndex
        for match in regex.matches(in: text, range: NSRange(text.startIndex..., in: text)) {
            guard let whole = Range(match.range, in: text) else { continue }
            if index < whole.lowerBound { result.append(.markdown(String(text[index..<whole.lowerBound]))) }
            if let lang = Range(match.range(at: 1), in: text), let code = Range(match.range(at: 2), in: text) {
                result.append(.code(String(text[lang]), String(text[code])))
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
                    if !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { MarkdownBlock(source: body) }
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
                    .padding(10).emberCard(9, fill: Theme.panel)
                }
            }
        }
        .textSelection(.enabled)
        .environment(\.openURL, OpenURLAction { url in
            guard ["https", "http", "mailto"].contains(url.scheme?.lowercased() ?? "") else { return .discarded }
            return .systemAction
        })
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

private struct MarkdownBlock: View {
    let source: String
    @State private var height: CGFloat = 20

    var body: some View {
        let accent = AccentSettings.shared.option
        if let url = Bundle.main.url(forResource: "math", withExtension: "html", subdirectory: "Math") {
            MarkdownDocument(source: source, page: url, height: $height,
                             accent: accent.cssColor, accentDark: accent.cssDarkColor)
                .frame(maxWidth: .infinity)
                .frame(height: height)
        } else {
            Text(source)
        }
    }
}

private struct MarkdownDocument: NSViewRepresentable {
    let source: String
    let page: URL
    @Binding var height: CGFloat
    let accent: String
    let accentDark: String

    func makeCoordinator() -> Coordinator { Coordinator(parent: self) }

    func makeNSView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.userContentController.add(context.coordinator, name: "markdownHeight")
        let view = WKWebView(frame: .zero, configuration: configuration)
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

    static func dismantleNSView(_ view: WKWebView, coordinator: Coordinator) {
        view.configuration.userContentController.removeScriptMessageHandler(forName: "markdownHeight")
    }

    final class Coordinator: NSObject, WKNavigationDelegate, WKScriptMessageHandler {
        var parent: MarkdownDocument
        private var loaded = false
        private var rendered: String?

        init(parent: MarkdownDocument) { self.parent = parent }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            loaded = true
            update(webView)
        }

        func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction,
                     decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
            if navigationAction.navigationType == .linkActivated, let url = navigationAction.request.url,
               ["https", "http", "mailto"].contains(url.scheme?.lowercased() ?? "") {
                NSWorkspace.shared.open(url)
            }
            decisionHandler(!loaded && navigationAction.request.url == parent.page ? .allow : .cancel)
        }

        func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
            if let height = message.body as? Double, height.isFinite, height > 0 {
                parent.height = ceil(height)
            }
        }

        func update(_ view: WKWebView) {
            let value = parent.source
            let accent = parent.accent
            let accentDark = parent.accentDark
            let key = "\(accent)\u{0}\(accentDark)\u{0}\(value)"
            guard loaded, rendered != key else { return }
            rendered = key
            Task {
                let result = try? await view.callAsyncJavaScript("""
                    document.documentElement.style.setProperty('--accent', accent);
                    document.documentElement.style.setProperty('--accent-dark', accentDark);
                    try {
                        return await window.renderMarkdown(source);
                    } catch {
                        const target = document.getElementById('markdown');
                        target.textContent = source;
                        return target.getBoundingClientRect().height;
                    }
                    """, arguments: ["source": value, "accent": accent, "accentDark": accentDark],
                    in: nil, contentWorld: .page)
                if self.rendered == key, let measured = result as? Double {
                    self.parent.height = max(2, ceil(measured))
                }
            }
        }
    }
}

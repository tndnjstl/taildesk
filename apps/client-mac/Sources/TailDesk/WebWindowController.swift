// 웹 클라이언트를 띄우는 창 하나 (WKWebView).
import AppKit
import UniformTypeIdentifiers
import WebKit

final class WebWindowController: NSWindowController, NSWindowDelegate, WKNavigationDelegate, WKUIDelegate, WKDownloadDelegate {
    static let autosaveName = "TailDeskMainWindow"
    static let background = NSColor(srgbRed: 0x0b / 255.0, green: 0x0d / 255.0, blue: 0x12 / 255.0, alpha: 1)

    let webView: WKWebView
    private let startURL: URL?
    private let webRoot: URL?
    private var titleObservation: NSKeyValueObservation?
    var onClose: ((WebWindowController) -> Void)?
    var onFirstLoad: ((WebWindowController) -> Void)?
    private var loadedOnce = false

    init(configuration: WKWebViewConfiguration, startURL: URL?, webRoot: URL?, restoreFrame: Bool) {
        self.startURL = startURL
        self.webRoot = webRoot
        let rect = NSRect(x: 0, y: 0, width: 1280, height: 820)
        let window = NSWindow(contentRect: rect,
                              styleMask: [.titled, .closable, .miniaturizable, .resizable],
                              backing: .buffered, defer: false)
        window.title = "TailDesk"
        window.minSize = NSSize(width: 520, height: 380)
        window.collectionBehavior.insert(.fullScreenPrimary)
        window.backgroundColor = Self.background
        window.tabbingMode = .disallowed
        window.isReleasedWhenClosed = false

        webView = WKWebView(frame: rect, configuration: configuration)
        webView.autoresizingMask = [.width, .height]
        webView.allowsBackForwardNavigationGestures = false
        webView.allowsMagnification = false
        webView.setValue(false, forKey: "drawsBackground")
        if #available(macOS 12.0, *) { webView.underPageBackgroundColor = Self.background }
        #if DEBUG
        if #available(macOS 13.3, *) { webView.isInspectable = true }
        #endif

        super.init(window: window)
        window.contentView = webView
        window.delegate = self
        webView.navigationDelegate = self
        webView.uiDelegate = self

        if restoreFrame {
            if !window.setFrameUsingName(Self.autosaveName) { window.center() }
            window.setFrameAutosaveName(Self.autosaveName)
        } else {
            window.center()
        }

        titleObservation = webView.observe(\.title, options: [.new]) { [weak self] wv, _ in
            let t = wv.title ?? ""
            self?.window?.title = t.isEmpty ? "TailDesk" : t
        }
        loadStart()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError() }

    func loadStart() {
        guard let url = startURL else {
            webView.loadHTMLString("""
            <!doctype html><html lang="ko"><head><meta charset="utf-8"><title>TailDesk</title></head>
            <body style="font-family:-apple-system,sans-serif;background:#0b0d12;color:#ccd;padding:2em">
            <h2>TailDesk</h2><p>앱 번들에 웹 클라이언트(client/dist)가 없습니다. <code>apps/client-mac/build.sh</code> 로 다시 빌드하세요.</p>
            </body></html>
            """, baseURL: nil)
            return
        }
        if url.isFileURL {
            webView.loadFileURL(url, allowingReadAccessTo: webRoot ?? url.deletingLastPathComponent())
        } else {
            webView.load(URLRequest(url: url))
        }
    }

    // MARK: 창

    func windowWillClose(_ notification: Notification) {
        titleObservation = nil
        onClose?(self)
    }

    // MARK: 탐색

    private func isAppURL(_ url: URL) -> Bool {
        if url.isFileURL {
            guard let root = webRoot?.standardizedFileURL.path else { return true }
            return url.standardizedFileURL.path.hasPrefix(root)
        }
        if let s = startURL, !s.isFileURL, url.host == s.host, url.port == s.port, url.scheme == s.scheme { return true }
        return ["about", "data", "blob"].contains(url.scheme ?? "")
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        if navigationAction.shouldPerformDownload {
            decisionHandler(.download)
            return
        }
        guard let url = navigationAction.request.url else { decisionHandler(.cancel); return }
        let mainFrame = navigationAction.targetFrame?.isMainFrame ?? true
        if mainFrame && !isAppURL(url) {
            // 앱 밖 주소(외부 링크)는 기본 브라우저로
            if ["http", "https", "mailto"].contains(url.scheme ?? "") { NSWorkspace.shared.open(url) }
            decisionHandler(.cancel)
            return
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationResponse: WKNavigationResponse,
                 decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
        decisionHandler(navigationResponse.canShowMIMEType ? .allow : .download)
    }

    func webView(_ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) {
        download.delegate = self
    }

    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload) {
        download.delegate = self
    }

    func download(_ download: WKDownload, decideDestinationUsing response: URLResponse, suggestedFilename: String,
                  completionHandler: @escaping (URL?) -> Void) {
        let dir = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
            ?? FileManager.default.homeDirectoryForCurrentUser
        let base = (suggestedFilename as NSString).deletingPathExtension
        let ext = (suggestedFilename as NSString).pathExtension
        var dest = dir.appendingPathComponent(suggestedFilename)
        var n = 1
        while FileManager.default.fileExists(atPath: dest.path) {
            dest = dir.appendingPathComponent(ext.isEmpty ? "\(base) (\(n))" : "\(base) (\(n)).\(ext)")
            n += 1
        }
        completionHandler(dest)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        if !loadedOnce {
            loadedOnce = true
            onFirstLoad?(self)
        }
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        // 웹 프로세스가 죽으면 다시 띄운다
        loadStart()
    }

    // MARK: UI (새 창·대화상자·파일 선택)

    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
                 for navigationAction: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
        if let url = navigationAction.request.url, ["http", "https", "mailto"].contains(url.scheme ?? "") {
            NSWorkspace.shared.open(url)
        }
        return nil
    }

    func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping () -> Void) {
        let alert = NSAlert()
        alert.messageText = "TailDesk"
        alert.informativeText = message
        alert.addButton(withTitle: "확인")
        present(alert) { _ in completionHandler() }
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (Bool) -> Void) {
        let alert = NSAlert()
        alert.messageText = "TailDesk"
        alert.informativeText = message
        alert.addButton(withTitle: "확인")
        alert.addButton(withTitle: "취소")
        present(alert) { completionHandler($0 == .alertFirstButtonReturn) }
    }

    func webView(_ webView: WKWebView, runJavaScriptTextInputPanelWithPrompt prompt: String, defaultText: String?,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (String?) -> Void) {
        let alert = NSAlert()
        alert.messageText = "TailDesk"
        alert.informativeText = prompt
        let field = NSTextField(frame: NSRect(x: 0, y: 0, width: 280, height: 24))
        field.stringValue = defaultText ?? ""
        alert.accessoryView = field
        alert.addButton(withTitle: "확인")
        alert.addButton(withTitle: "취소")
        alert.window.initialFirstResponder = field
        present(alert) { completionHandler($0 == .alertFirstButtonReturn ? field.stringValue : nil) }
    }

    func webView(_ webView: WKWebView, runOpenPanelWith parameters: WKOpenPanelParameters,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping ([URL]?) -> Void) {
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = parameters.allowsMultipleSelection
        panel.canChooseDirectories = parameters.allowsDirectories
        panel.canChooseFiles = true
        panel.prompt = "선택"
        if let w = window {
            panel.beginSheetModal(for: w) { completionHandler($0 == .OK ? panel.urls : nil) }
        } else {
            completionHandler(panel.runModal() == .OK ? panel.urls : nil)
        }
    }

    private func present(_ alert: NSAlert, _ done: @escaping (NSApplication.ModalResponse) -> Void) {
        if let w = window, w.isVisible {
            alert.beginSheetModal(for: w, completionHandler: done)
        } else {
            done(alert.runModal())
        }
    }
}

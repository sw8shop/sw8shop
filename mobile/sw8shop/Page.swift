import PDFKit
import SwiftUI
import UIKit
import WebKit

struct PageView: UIViewControllerRepresentable {
    func makeUIViewController(context: Context) -> PageController { PageController() }
    func updateUIViewController(_ controller: PageController, context: Context) {}
}

/// The page of the desktop window and the panels of addons, in WKWebViews, as crates/client asks for them.
/// Each view runs what the core sends only after it loaded.
final class PageController: UIViewController, WKNavigationDelegate, WKUIDelegate, WKURLSchemeHandler, PDFViewDelegate,
    UIGestureRecognizerDelegate {
    /// iOS puts a row with arrows and a check mark above the keyboard of a web view. It takes the room of the chat.
    private final class Web: WKWebView {
        override var inputAccessoryView: UIView? { nil }
    }

    private final class Shown {
        let web: WKWebView
        var loaded = false
        var queue: [(String, UInt64?)] = []
        /// When its web process ended in the last minute.
        var ends: [Date] = []
        /// The views over its frames that show a PDF.
        var pdfs: [UInt64: PDFView] = [:]
        init(_ web: WKWebView) { self.web = web }
    }

    /// Without it the configuration would keep the controller forever.
    private final class Messages: NSObject, WKScriptMessageHandler {
        weak var page: PageController?
        func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
            page?.posted(message)
        }
    }

    /// WebKit gives a microphone only to a page with an https address. Nothing is ever loaded from this one.
    private static let address = URL(string: "https://sw8shop.invalid/")!

    private let core = Model.shared.core
    private var host: Shown!
    private var panels: [UInt64: Shown] = [:]
    /// What a panel asked for and waits for. WebKit ends the app when a task that it stopped gets an answer, so a
    /// stopped one and those of a closed panel are not here. `got` takes the file when the core has it.
    private var parts: [UInt64: (panel: UInt64, task: any WKURLSchemeTask, got: (HTTPURLResponse, Data) -> Void)] = [:]
    private var lastPart: UInt64 = 0
    /// The keys that a terminal needs and iOS's keyboard does not have.
    private let keys = UIStackView()
    private var keysHeight: NSLayoutConstraint!
    /// Hides and shows the keyboard.
    private let keyboard = UIButton(type: .system)
    private var typing = false
    /// Of the terminal in view, from the page: `starting` while its program takes no key, else `ready`. Empty: none.
    private var terminal = ""
    private var recording: NSKeyValueObservation?

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = UIColor(hex: 0xefe3cd)
        host = Shown(make(scheme: false))
        keys.axis = .horizontal
        keys.distribution = .fillEqually
        keys.backgroundColor = UIColor(hex: 0xf8efdf)
        for (title, key, shift) in [("esc", "Escape", false), ("tab", "Tab", false), ("⇧tab", "Tab", true),
                                     ("↑", "ArrowUp", false), ("↓", "ArrowDown", false), ("←", "ArrowLeft", false),
                                     ("→", "ArrowRight", false), ("^C", "c", false)] {
            let button = UIButton(type: .system, primaryAction: UIAction(title: title) { [weak self] _ in
                let mods = key == "c" ? "{ctrl: true}" : shift ? "{shift: true}" : "{}"
                self?.host.web.evaluateJavaScript("sw8Key('\(key)', \(mods))")
            })
            button.tintColor = UIColor(hex: 0x33251b)
            keys.addArrangedSubview(button)
        }
        // It sends nothing to the terminal, so a line sets it apart from the keys.
        keyboard.addAction(UIAction { [weak self] _ in if let self { show(keyboard: !typing) } }, for: .touchUpInside)
        keyboard.tintColor = UIColor(hex: 0x33251b)
        let line = UIView()
        line.backgroundColor = UIColor(hex: 0xe0d2b8)
        line.translatesAutoresizingMaskIntoConstraints = false
        keyboard.addSubview(line)
        keys.addArrangedSubview(keyboard)
        for sub in [host.web, keys] as [UIView] {
            sub.translatesAutoresizingMaskIntoConstraints = false
            view.addSubview(sub)
        }
        let safe = view.safeAreaLayoutGuide
        NSLayoutConstraint.activate([
            line.leadingAnchor.constraint(equalTo: keyboard.leadingAnchor),
            line.centerYAnchor.constraint(equalTo: keyboard.centerYAnchor),
            line.widthAnchor.constraint(equalToConstant: 1),
            line.heightAnchor.constraint(equalToConstant: 24),
            host.web.topAnchor.constraint(equalTo: safe.topAnchor),
            host.web.leadingAnchor.constraint(equalTo: safe.leadingAnchor),
            host.web.trailingAnchor.constraint(equalTo: safe.trailingAnchor),
            host.web.bottomAnchor.constraint(equalTo: keys.topAnchor),
            keys.leadingAnchor.constraint(equalTo: safe.leadingAnchor),
            keys.trailingAnchor.constraint(equalTo: safe.trailingAnchor),
            // The page gets shorter while the keyboard is up, so its message box stays above it.
            keys.bottomAnchor.constraint(equalTo: view.keyboardLayoutGuide.topAnchor),
        ])
        keysHeight = keys.heightAnchor.constraint(equalToConstant: 0)
        keysHeight.isActive = true
        drawKeys()
        for (name, up) in [(UIResponder.keyboardWillShowNotification, true), (UIResponder.keyboardWillHideNotification, false)] {
            NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                self?.host.web.evaluateJavaScript("document.body.classList.toggle('typing', \(up))")
                self?.typing = up
                self?.drawKeys()
            }
        }
        let swipe = UIPanGestureRecognizer(target: self, action: #selector(swiped))
        swipe.delegate = self
        host.web.addGestureRecognizer(swipe)
        // iOS would lock the phone during a long recording, and that stops it.
        recording = host.web.observe(\.microphoneCaptureState) { web, _ in
            UIApplication.shared.isIdleTimerDisabled = web.microphoneCaptureState == .active
        }
        load(host)
        Model.shared.page = self
    }

    private func drawKeys() {
        let shows = !terminal.isEmpty && !Model.shared.dark
        keys.isHidden = !shows
        keysHeight.constant = shows ? 44 : 0
        for key in keys.arrangedSubviews where key !== keyboard {
            key.alpha = terminal == "ready" ? 1 : 0.5
            key.isUserInteractionEnabled = terminal == "ready"
        }
        keyboard.setImage(UIImage(systemName: typing ? "keyboard.chevron.compact.down" : "keyboard"), for: .normal)
        keyboard.accessibilityLabel = typing ? "Hide the keyboard" : "Show the keyboard"
    }

    /// A script from here counts as a touch of the user. Without one iOS opens no keyboard for a field with the focus.
    private func show(keyboard on: Bool) { host.web.evaluateJavaScript("sw8Keyboard(\(on))") }

    /// The page scrolls too.
    func gestureRecognizer(_ swipe: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool { true }

    /// A swipe down on the chat closes the keyboard, as in Messages.
    @objc private func swiped(_ swipe: UIPanGestureRecognizer) {
        guard swipe.state == .began, swipe.velocity(in: host.web).y > abs(swipe.velocity(in: host.web).x) else { return }
        let at = swipe.location(in: host.web)
        host.web.evaluateJavaScript(
            "if (document.elementFromPoint(\(at.x), \(at.y))?.closest('#items')) document.activeElement?.blur()")
    }

    /// The page asks the core to draw all of it when it is ready.
    private func load(_ shown: Shown) {
        shown.loaded = false
        shown.pdfs.values.forEach { $0.removeFromSuperview() }
        shown.pdfs = [:]
        if shown === host {
            let page = sw8_page()!
            shown.web.loadHTMLString(String(cString: page), baseURL: Self.address)
            sw8_free(page)
        } else {
            shown.web.load(URLRequest(url: URL(string: "addon://panel/")!))
        }
    }

    private func make(scheme: Bool) -> WKWebView {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        let messages = Messages()
        messages.page = self
        config.userContentController.add(messages, name: "ipc")
        // The page of the window posts its messages like this in wry.
        let ipc = "window.ipc = { postMessage: (m) => window.webkit.messageHandlers.ipc.postMessage(String(m)) };"
        config.userContentController.addUserScript(
            WKUserScript(source: ipc, injectionTime: .atDocumentStart, forMainFrameOnly: true))
        if scheme {
            config.setURLSchemeHandler(self, forURLScheme: "addon")
            config.userContentController.add(messages, name: "pdf")
            // A video with `playsinline` plays in the panel, not full screen.
            config.allowsInlineMediaPlayback = true
            // A panel is made for the window. Without this WebKit lays it out 980 points wide and shrinks it. The user can
            // zoom a picture, but WebKit must not zoom in on a field with small text: the rest of the panel goes out of sight.
            let viewport = """
                const meta = document.createElement("meta");
                meta.name = "viewport";
                const zooms = (on) => { meta.content = "width=device-width, initial-scale=1" + (on ? "" : ", maximum-scale=1"); };
                zooms(true);
                document.head.append(meta);
                addEventListener("focusin", () => zooms(false));
                addEventListener("focusout", () => zooms(true));
                """
            config.userContentController.addUserScript(
                WKUserScript(source: viewport, injectionTime: .atDocumentEnd, forMainFrameOnly: true))
        } else {
            config.userContentController.add(messages, name: "picture")
            config.userContentController.add(messages, name: "dark")
            config.userContentController.add(messages, name: "terminal")
        }
        let web = Web(frame: .zero, configuration: config)
        web.navigationDelegate = self
        web.uiDelegate = self
        web.allowsLinkPreview = false
        web.isOpaque = false
        web.backgroundColor = .clear
        web.scrollView.bounces = false
        web.scrollView.contentInsetAdjustmentBehavior = .never
        #if DEBUG
        web.isInspectable = true
        #endif
        return web
    }

    func receive(_ message: [String: Any]) {
        let panel = (message["panel"] as? NSNumber)?.uint64Value
        switch message["do"] as? String {
        case "script":
            guard let shown = panel.map({ panels[$0] }) ?? host else { return }
            let script = message["script"] as? String ?? ""
            let done = (message["done"] as? NSNumber)?.uint64Value
            if shown.loaded { run(script, done, in: shown.web) } else { shown.queue.append((script, done)) }
        case "panel_open":
            guard let panel else { return }
            panels[panel]?.web.removeFromSuperview()
            let shown = Shown(make(scheme: true))
            panels[panel] = shown
            view.addSubview(shown.web)
            place(shown.web, message["area"])
            load(shown)
        case "save":
            guard let path = message["path"] as? String else { return }
            let done = (message["done"] as? NSNumber)?.uint64Value ?? 0
            Export.show(URL(fileURLWithPath: path), from: self) { [core] in sw8_done(core, done, "null") }
        case "panel_place":
            if let web = panel.flatMap({ panels[$0]?.web }) { place(web, message["area"]) }
        case "panel_close":
            guard let panel else { return }
            parts = parts.filter { $0.value.panel != panel }
            panels.removeValue(forKey: panel)?.web.removeFromSuperview()
        default: break
        }
    }

    /// `area` is in the points of the host page. Without it the panel is hidden.
    private func place(_ web: WKWebView, _ area: Any?) {
        guard let area = area as? [String: Double], let x = area["x"], let y = area["y"],
              let width = area["width"], let height = area["height"] else {
            web.isHidden = true
            return
        }
        let origin = host.web.frame.origin
        web.frame = CGRect(x: origin.x + x, y: origin.y + y, width: width, height: height)
        web.isHidden = false
    }

    /// The core waits for `done` of a screen before it sends the next one, so it always comes.
    private func run(_ script: String, _ done: UInt64?, in web: WKWebView) {
        web.evaluateJavaScript(script) { [core] result, _ in
            guard let done else { return }
            let json = result.flatMap { try? JSONSerialization.data(withJSONObject: $0, options: .fragmentsAllowed) }
            sw8_done(core, done, json.map { String(decoding: $0, as: UTF8.self) } ?? "null")
        }
    }

    private func shown(_ web: WKWebView) -> (UInt64?, Shown)? {
        if web === host.web { return (nil, host) }
        return panels.first { $0.value.web === web }.map { ($0.key, $0.value) }
    }

    fileprivate func posted(_ message: WKScriptMessage) {
        // A frame inside a page could act for it.
        guard message.frameInfo.isMainFrame, let web = message.webView, let (panel, shown) = shown(web) else { return }
        if message.name == "dark" {
            Model.shared.dark = message.body as? Bool ?? false
            // The page ends below the clock and above the home line.
            view.backgroundColor = UIColor(hex: Model.shared.dark ? 0x2b2019 : 0xefe3cd)
            return drawKeys()
        }
        guard let body = message.body as? String else { return }
        switch message.name {
        case "terminal":
            let opens = terminal.isEmpty && !body.isEmpty
            terminal = body
            drawKeys()
            if opens { show(keyboard: true) }
        case "pdf": place(body, shown)
        case "picture": Pictures.show(body, from: self)
        default:
            if let panel { sw8_panel(core, panel, body) } else { sw8_host(core, body) }
        }
    }

    /// A message of `Pdf.follow`.
    private func place(_ message: String, _ shown: Shown) {
        guard let message = (try? JSONSerialization.jsonObject(with: Data(message.utf8))) as? [String: Any],
              let id = (message["id"] as? NSNumber)?.uint64Value, let pdf = shown.pdfs[id] else { return }
        if message["shows"] as? Bool != true {
            pdf.removeFromSuperview()
            shown.pdfs[id] = nil
        }
        let area = message["area"] as? [String: Double]
        pdf.isHidden = area == nil
        if let area { pdf.frame = CGRect(x: area["x"]!, y: area["y"]!, width: area["width"]!, height: area["height"]!) }
    }

    /// A link in a PDF opens as one of the page does: only https, in Safari.
    func pdfViewWillClick(onLink sender: PDFView, with url: URL) {
        if url.scheme == "https" { UIApplication.shared.open(url) }
    }

    func webView(_ web: WKWebView, didFinish navigation: WKNavigation!) {
        guard let (_, shown) = shown(web), !shown.loaded else { return }
        shown.loaded = true
        shown.queue.forEach { run($0.0, $0.1, in: web) }
        shown.queue = []
    }

    /// iOS ends the process of a view while the app is in the background. The view stays blank until it loads again.
    /// Content that ends the process itself would load again without end and drain the battery, so after three ends
    /// in a minute the user decides.
    func webViewWebContentProcessDidTerminate(_ web: WKWebView) {
        guard let (_, shown) = shown(web) else { return }
        shown.ends = shown.ends.filter { $0.timeIntervalSinceNow > -60 } + [Date()]
        if shown.ends.count <= 3 { return load(shown) }
        let again = UIButton(configuration: .bordered(), primaryAction: UIAction(title: "This page stopped. Try again") {
            [weak self, weak shown] action in
            (action.sender as? UIView)?.removeFromSuperview()
            guard let self, let shown else { return }
            shown.ends = []
            load(shown)
        })
        again.tintColor = UIColor(hex: 0x33251b)
        again.translatesAutoresizingMaskIntoConstraints = false
        web.addSubview(again)
        NSLayoutConstraint.activate([
            again.centerXAnchor.constraint(equalTo: web.centerXAnchor),
            again.centerYAnchor.constraint(equalTo: web.centerYAnchor),
        ])
    }

    /// Only the page itself and the files of a panel load: a link opens through the core in Safari.
    func webView(_ web: WKWebView, decidePolicyFor action: WKNavigationAction) async -> WKNavigationActionPolicy {
        let url = action.request.url
        // `load` navigates to the address of the page. A link to it would leave the page.
        if web === host.web, url == Self.address, action.navigationType == .other { return .allow }
        // A panel shows a foreign HTML file in a sandboxed `srcdoc` frame, whose origin has no scheme. A link there
        // resolves against the panel's address, and following it would load the panel into the frame.
        let from = action.sourceFrame
        let foreign = !from.isMainFrame && from.securityOrigin.protocol.isEmpty
        if url?.absoluteString.hasPrefix("about:srcdoc") == true { return .allow }
        return url?.absoluteString == "about:blank" || url?.scheme == "addon" && !foreign ? .allow : .cancel
    }

    /// Only the page of the window records. iOS itself asks the user once for the app.
    func webView(_ web: WKWebView, decideMediaCapturePermissionsFor origin: WKSecurityOrigin, initiatedBy frame: WKFrameInfo,
                 type: WKMediaCaptureType) async -> WKPermissionDecision {
        web === host.web && frame.isMainFrame && type == .microphone ? .grant : .deny
    }

    func webView(_ web: WKWebView, runOpenPanelWith field: WKOpenPanelParameters, initiatedByFrame frame: WKFrameInfo,
                 completionHandler: @escaping ([URL]?) -> Void) {
        Picker(several: field.allowsMultipleSelection, done: completionHandler).show(from: self)
    }

    func webView(_ web: WKWebView, start task: any WKURLSchemeTask) {
        guard let url = task.request.url, let (id, shown) = shown(web), let panel = id else { return }
        // A part of a file comes from the project's computer, so the core answers later.
        if url.path.hasPrefix("/part/") {
            lastPart += 1
            let part = lastPart
            if Pdf.isPdf(url.path) { return pdf(part, url, task, panel, shown) }
            parts[part] = (panel, task, { [weak self] in self?.finish(part, $0, $1) })
            return ask(part, url, task.request.value(forHTTPHeaderField: "Range"), panel)
        }
        var len = 0
        guard let file = sw8_panel_file(core, panel, url.path.isEmpty ? "/" : url.path, &len) else {
            task.didReceive(HTTPURLResponse(url: url, statusCode: 404, httpVersion: "HTTP/1.1", headerFields: nil)!)
            task.didFinish()
            return
        }
        let bytes = Data(bytes: file, count: len)
        sw8_free_bytes(file, len)
        let nul = bytes.firstIndex(of: 0)!
        let headers = ["Content-Type": String(decoding: bytes[..<nul], as: UTF8.self),
                       "Content-Security-Policy": String(cString: sw8_panel_policy())]
        task.didReceive(HTTPURLResponse(url: url, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: headers)!)
        task.didReceive(bytes[(nul + 1)...])
        task.didFinish()
    }

    private func ask(_ part: UInt64, _ url: URL, _ range: String?, _ panel: UInt64) {
        sw8_panel_part(core, panel, url.path, range, part) { part, head, headLen, body, bodyLen in
            let (head, body) = (Data(bytes: head!, count: headLen), Data(bytes: body!, count: bodyLen))
            DispatchQueue.main.async { Model.shared.page?.answer(part, head, body) }
        }
    }

    private func answer(_ part: UInt64, _ head: Data, _ body: Data) {
        guard let (_, task, got) = parts[part], let url = task.request.url,
              let head = (try? JSONSerialization.jsonObject(with: head)) as? [String: Any],
              let status = head["status"] as? Int else { return }
        got(HTTPURLResponse(url: url, statusCode: status, httpVersion: "HTTP/1.1",
                            headerFields: head["headers"] as? [String: String])!, body)
    }

    private func finish(_ part: UInt64, _ response: HTTPURLResponse, _ body: Data) {
        guard let task = parts.removeValue(forKey: part)?.task else { return }
        task.didReceive(response)
        task.didReceive(body)
        task.didFinish()
    }

    private func pdf(_ part: UInt64, _ url: URL, _ task: any WKURLSchemeTask, _ panel: UInt64, _ shown: Shown) {
        parts[part] = (panel, task, { [weak self] response, data in
            guard response.statusCode == 200 else { self?.finish(part, response, data); return }
            // A long PDF would hold the page.
            DispatchQueue.global(qos: .userInitiated).async {
                let document = PDFDocument(data: data)
                DispatchQueue.main.async {
                    guard let self, self.parts[part] != nil else { return }
                    self.finish(part, HTTPURLResponse(url: url, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: [
                        "Content-Type": "text/html", "Content-Security-Policy": "default-src 'none'; style-src 'unsafe-inline'",
                    ])!, Pdf.frame(document))
                    guard let document else { return }
                    let pdf = Pdf.view(document)
                    pdf.delegate = self
                    shown.pdfs[part] = pdf
                    shown.web.addSubview(pdf)
                    shown.web.evaluateJavaScript(Pdf.follow(url, part))
                }
            }
        })
        ask(part, url, nil, panel)
    }

    func webView(_ web: WKWebView, stop task: any WKURLSchemeTask) {
        parts = parts.filter { $0.value.task !== task }
    }
}


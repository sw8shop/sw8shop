import PDFKit
import WebKit

/// A PDF in a frame of a panel. WebKit draws only its first page there, so the frame stays empty and iOS's own view of
/// the PDF lies over it.
enum Pdf {
    /// `path` is `/part/` and the hex of the JSON that `partUrl` in app/ui/boot.js writes.
    static func isPdf(_ path: String) -> Bool {
        let hex = Array(path.utf8.dropFirst("/part/".utf8.count))
        let json = stride(from: 0, to: hex.count - 1, by: 2).compactMap { UInt8(String(decoding: hex[$0..<$0 + 2], as: UTF8.self), radix: 16) }
        return ((try? JSONSerialization.jsonObject(with: Data(json))) as? [String: Any])?["type"] as? String == "application/pdf"
    }

    /// What the frame shows under the view. The colors are the sheet and the muted text of app/ui/tokens.css.
    static func frame(_ document: PDFDocument?) -> Data {
        Data("""
            <!doctype html><meta charset=utf-8>
            <body style="margin: 16px; background: #fffaf0; color: #665039; font: 13px ui-rounded, system-ui">
            \(document == nil ? "No preview: the phone cannot show this PDF." : "")
            """.utf8)
    }

    @MainActor
    static func view(_ document: PDFDocument) -> PDFView {
        let view = PDFView()
        view.backgroundColor = UIColor(hex: 0xfffaf0)
        view.autoScales = true
        view.document = document
        view.isHidden = true
        return view
    }

    /// Tells the message handler `pdf` where the frame with `url` is, each time that changes, until it shows something
    /// else. Without `area` the view hides: the frame is not in sight, or the panel shows something above it, which
    /// would be under the view.
    static func follow(_ url: URL, _ id: UInt64) -> String {
        """
        (() => {
          const frame = [...document.querySelectorAll("iframe")].find((frame) => frame.src === "\(url.absoluteString)");
          let last;
          const look = () => {
            const shows = !!frame?.isConnected && frame.src === "\(url.absoluteString)";
            const { x, y, width, height } = frame?.getBoundingClientRect() ?? {};
            const free = shows && [0.02, 0.35, 0.65, 0.98].every((down) => [0.05, 0.5, 0.95].every((right) =>
              document.elementFromPoint(x + width * right, y + height * down) === frame));
            const { scale, offsetLeft, offsetTop } = visualViewport;
            const area = { x: (x - offsetLeft) * scale, y: (y - offsetTop) * scale, width: width * scale, height: height * scale };
            const now = JSON.stringify({ id: \(id), shows, area: free ? area : null });
            if (now !== last) window.webkit.messageHandlers.pdf.postMessage(last = now);
            if (shows) requestAnimationFrame(look);
          };
          look();
        })()
        """
    }
}

// window.taildeskNative 다리 (docs/PROTOCOL.md 5장).
// 페이지 → window.webkit.messageHandlers.taildesk.postMessage({op, arg}) → Promise 로 답을 받는다.
import AppKit
import WebKit

final class NativeBridge: NSObject, WKScriptMessageHandlerWithReply {
    static let handlerName = "taildesk"

    /// 문서 시작 시 넣는 스크립트: Promise 모양의 window.taildeskNative
    static let userScriptSource = """
    (function () {
      "use strict";
      if (window.taildeskNative) return;
      var h = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.\(handlerName);
      if (!h) return;
      function call(op, arg) { return h.postMessage({ op: op, arg: arg === undefined ? null : arg }); }
      window.taildeskNative = {
        platform: "macos",
        app: "mac-app",
        peers: function () {
          return call("peers").then(function (r) { return Array.isArray(r) ? r : null; }, function () { return null; });
        },
        clipboardRead: function () {
          return call("clipboardRead").then(function (r) { return typeof r === "string" ? r : ""; });
        },
        clipboardWrite: function (text) {
          return call("clipboardWrite", text == null ? "" : String(text)).then(function () {});
        }
      };
    })();
    """

    static func userScript() -> WKUserScript {
        WKUserScript(source: userScriptSource, injectionTime: .atDocumentStart, forMainFrameOnly: true)
    }

    private let work = DispatchQueue(label: "taildesk.bridge", qos: .userInitiated, attributes: .concurrent)

    func userContentController(_ userContentController: WKUserContentController,
                               didReceive message: WKScriptMessage,
                               replyHandler: @escaping (Any?, String?) -> Void) {
        guard let body = message.body as? [String: Any], let op = body["op"] as? String else {
            replyHandler(nil, "잘못된 요청")
            return
        }
        switch op {
        case "peers":
            work.async {
                let peers = Tailscale.peers()
                DispatchQueue.main.async {
                    replyHandler(peers.map { $0 as Any } ?? NSNull(), nil)
                }
            }
        case "clipboardRead":
            replyHandler(NSPasteboard.general.string(forType: .string) ?? "", nil)
        case "clipboardWrite":
            let text = (body["arg"] as? String) ?? ""
            let pb = NSPasteboard.general
            pb.clearContents()
            pb.setString(text, forType: .string)
            replyHandler(NSNull(), nil)
        default:
            replyHandler(nil, "알 수 없는 요청: \(op)")
        }
    }
}

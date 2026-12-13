// 앱 수명·메뉴·창 관리.
//
// 키 처리: WKWebView 가 첫 응답자이면 Cmd 조합키도 먼저 웹 페이지가 받는다 (페이지가 preventDefault 하면
// 메뉴 단축키가 실행되지 않음). 그래서 원격 조작 중인 뷰어는 Cmd+C/V/W/R … 를 원격으로 보낼 수 있고,
// 대시보드(preventDefault 안 함)에서는 평소처럼 메뉴가 동작한다. Cmd+Q 만은 항상 앱 종료.
// Cmd+Tab·Cmd+Space 같은 시스템 단축키는 macOS 가 먼저 가져가므로 앱이 받을 수 없다.
import AppKit
import WebKit

final class AppDelegate: NSObject, NSApplicationDelegate {
    private var controllers: [WebWindowController] = []
    private let bridge = NativeBridge()
    private var keyMonitor: Any?
    private let args = CommandLine.arguments
    /// App Nap·타이머 늦추기 방지 (다른 앱으로 전환해도 원격 연결 유지). 시스템 잠자기는 막지 않는다.
    private var keepAwake: NSObjectProtocol?

    // MARK: 시작

    func applicationDidFinishLaunching(_ notification: Notification) {
        keepAwake = ProcessInfo.processInfo.beginActivity(
            options: [.userInitiatedAllowingIdleSystemSleep, .latencyCritical],
            reason: "TailDesk 원격 연결 유지")
        NSApp.mainMenu = buildMenu()
        installKeyMonitor()
        let c = newWindowController(restoreFrame: true)
        if args.contains("--selftest") || args.contains("--keytest") {
            c.onFirstLoad = { [weak self] c in
                DispatchQueue.main.asyncAfter(deadline: .now() + 2.5) { self?.runSelfTest(c) }
            }
        }
        NSApp.activate(ignoringOtherApps: true)
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }

    func applicationSupportsSecureRestorableState(_ app: NSApplication) -> Bool { true }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag { newWindowController(restoreFrame: true) }
        return true
    }

    /// 시작 주소: --url <주소> 또는 TAILDESK_CLIENT_URL(개발 서버 등), 없으면 번들 안 web/index.html
    private func startURL() -> (URL?, URL?) {
        if let i = args.firstIndex(of: "--url"), i + 1 < args.count, let u = URL(string: args[i + 1]) {
            return (u, nil)
        }
        if let s = ProcessInfo.processInfo.environment["TAILDESK_CLIENT_URL"], !s.isEmpty, let u = URL(string: s) {
            return (u, nil)
        }
        guard let res = Bundle.main.resourceURL else { return (nil, nil) }
        let root = res.appendingPathComponent("web", isDirectory: true)
        let index = root.appendingPathComponent("index.html")
        guard FileManager.default.fileExists(atPath: index.path) else { return (nil, nil) }
        // --route "#/view/hp-windows" : 시작 화면 (시험용)
        if let i = args.firstIndex(of: "--route"), i + 1 < args.count {
            let r = args[i + 1]
            if let u = URL(string: index.absoluteString + (r.hasPrefix("#") ? r : "#" + r)) { return (u, root) }
        }
        return (index, root)
    }

    private func makeConfiguration() -> WKWebViewConfiguration {
        let cfg = WKWebViewConfiguration()
        cfg.websiteDataStore = .default()
        cfg.mediaTypesRequiringUserActionForPlayback = []
        cfg.suppressesIncrementalRendering = false
        if #available(macOS 12.3, *) { cfg.preferences.isElementFullscreenEnabled = true }
        cfg.preferences.javaScriptCanOpenWindowsAutomatically = false
        // 창이 가려지거나 다른 앱이 앞에 와도 웹뷰를 멈추거나(suspend) 늦추지(throttle) 않는다 → 원격 연결 유지
        if #available(macOS 14.0, *) { cfg.preferences.inactiveSchedulingPolicy = .none }
        // --no-bridge: 다리 없이 (시험용 — 예: 윈도우 앱 서버를 --url 로 열어 볼 때)
        if !args.contains("--no-bridge") {
            cfg.userContentController.addUserScript(NativeBridge.userScript())
            cfg.userContentController.addScriptMessageHandler(bridge, contentWorld: .page, name: NativeBridge.handlerName)
        }
        return cfg
    }

    @discardableResult
    private func newWindowController(restoreFrame: Bool) -> WebWindowController {
        let (url, root) = startURL()
        let c = WebWindowController(configuration: makeConfiguration(), startURL: url, webRoot: root,
                                    restoreFrame: restoreFrame && controllers.isEmpty)
        if !controllers.isEmpty, let last = controllers.last?.window, let w = c.window {
            w.setFrameTopLeftPoint(w.cascadeTopLeft(from: NSPoint(x: last.frame.minX, y: last.frame.maxY)))
        }
        c.onClose = { [weak self] c in self?.controllers.removeAll { $0 === c } }
        controllers.append(c)
        c.showWindow(nil)
        c.window?.makeFirstResponder(c.webView)
        return c
    }

    /// Cmd+Q 는 웹 페이지가 가로채더라도 항상 종료
    private func installKeyMonitor() {
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            if mods == .command && event.keyCode == 12 /* kVK_ANSI_Q */ {
                NSApp.terminate(nil)
                return nil
            }
            return event
        }
    }

    // MARK: 메뉴 동작

    @objc func newWindow(_ sender: Any?) { newWindowController(restoreFrame: false) }

    private var activeController: WebWindowController? {
        controllers.first { $0.window === NSApp.keyWindow } ?? controllers.first { $0.window === NSApp.mainWindow }
    }

    @objc func reloadPage(_ sender: Any?) { activeController?.webView.reload() }

    @objc func reloadFromStart(_ sender: Any?) { activeController?.loadStart() }

    @objc func actualSize(_ sender: Any?) { activeController?.webView.pageZoom = 1 }
    @objc func zoomIn(_ sender: Any?) { if let w = activeController?.webView { w.pageZoom = min(3, w.pageZoom + 0.1) } }
    @objc func zoomOut(_ sender: Any?) { if let w = activeController?.webView { w.pageZoom = max(0.5, w.pageZoom - 0.1) } }

    @objc func showAbout(_ sender: Any?) {
        let v = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?"
        NSApp.orderFrontStandardAboutPanel(options: [
            .applicationName: "TailDesk",
            .applicationVersion: v,
            .credits: NSAttributedString(string: "테일넷 안에서만 쓰는 원격 데스크톱 클라이언트"),
        ])
    }

    private func buildMenu() -> NSMenu {
        let main = NSMenu()
        func item(_ title: String, _ action: Selector?, _ key: String = "", _ mods: NSEvent.ModifierFlags = .command,
                  target: AnyObject? = nil) -> NSMenuItem {
            let it = NSMenuItem(title: title, action: action, keyEquivalent: key)
            it.keyEquivalentModifierMask = mods
            if let t = target { it.target = t }
            return it
        }
        func submenu(_ title: String, _ items: [NSMenuItem]) -> NSMenu {
            let m = NSMenu(title: title)
            items.forEach { m.addItem($0) }
            let holder = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            holder.submenu = m
            main.addItem(holder)
            return m
        }

        // 앱
        let services = NSMenu(title: "서비스")
        let servicesItem = NSMenuItem(title: "서비스", action: nil, keyEquivalent: "")
        servicesItem.submenu = services
        NSApp.servicesMenu = services
        _ = submenu("TailDesk", [
            item("TailDesk에 관하여", #selector(showAbout(_:)), target: self),
            .separator(),
            servicesItem,
            .separator(),
            item("TailDesk 가리기", #selector(NSApplication.hide(_:)), "h"),
            item("기타 가리기", #selector(NSApplication.hideOtherApplications(_:)), "h", [.command, .option]),
            item("모두 보기", #selector(NSApplication.unhideAllApplications(_:))),
            .separator(),
            item("TailDesk 종료", #selector(NSApplication.terminate(_:)), "q"),
        ])

        // 파일
        _ = submenu("파일", [
            item("새 창", #selector(newWindow(_:)), "n", target: self),
            .separator(),
            item("창 닫기", #selector(NSWindow.performClose(_:)), "w"),
        ])

        // 편집 (대시보드의 입력칸용. 뷰어가 preventDefault 하면 원격으로 간다)
        _ = submenu("편집", [
            item("실행 취소", Selector(("undo:")), "z"),
            item("실행 복귀", Selector(("redo:")), "z", [.command, .shift]),
            .separator(),
            item("오려두기", #selector(NSText.cut(_:)), "x"),
            item("복사", #selector(NSText.copy(_:)), "c"),
            item("붙여넣기", #selector(NSText.paste(_:)), "v"),
            item("모두 선택", #selector(NSText.selectAll(_:)), "a"),
        ])

        // 보기
        var viewItems: [NSMenuItem] = [
            item("새로 고침", #selector(reloadPage(_:)), "r", target: self),
            item("처음 화면으로", #selector(reloadFromStart(_:)), "r", [.command, .shift], target: self),
            .separator(),
            item("실제 크기", #selector(actualSize(_:)), "0", target: self),
            item("확대", #selector(zoomIn(_:)), "=", target: self),
            item("축소", #selector(zoomOut(_:)), "-", target: self),
            .separator(),
            item("전체 화면", #selector(NSWindow.toggleFullScreen(_:)), "f", [.command, .control]),
        ]
        #if DEBUG
        viewItems.append(.separator())
        viewItems.append(item("웹 인스펙터: 창에서 오른쪽 클릭 → 요소 검사", nil))
        #endif
        _ = submenu("보기", viewItems)

        // 창
        let windowMenu = submenu("창", [
            item("최소화", #selector(NSWindow.performMiniaturize(_:)), "m"),
            item("확대/축소", #selector(NSWindow.performZoom(_:))),
            .separator(),
            item("모두 앞으로 가져오기", #selector(NSApplication.arrangeInFront(_:))),
        ])
        NSApp.windowsMenu = windowMenu
        return main
    }

    // MARK: 자체 시험 (--selftest / --keytest, 결과를 표준출력으로)

    private func runSelfTest(_ c: WebWindowController) {
        let js = """
        const r = { href: location.href, secure: isSecureContext, rtc: typeof RTCPeerConnection,
                    native: !!window.taildeskNative, uuid: typeof (crypto && crypto.randomUUID), title: document.title };
        try { localStorage.setItem('__td', '1'); r.localStorage = localStorage.getItem('__td') === '1'; localStorage.removeItem('__td'); }
        catch (e) { r.localStorage = 'err ' + e; }
        try { r.h264Receive = RTCRtpReceiver.getCapabilities('video').codecs.filter(c => /h264/i.test(c.mimeType)).length; }
        catch (e) { r.h264Receive = 'err ' + e; }
        try { const pc = new RTCPeerConnection({ iceServers: [] }); pc.addTransceiver('video', { direction: 'recvonly' });
              pc.createDataChannel('t'); const o = await pc.createOffer(); r.offerHasH264 = /H264/i.test(o.sdp); pc.close(); }
        catch (e) { r.offer = 'err ' + e; }
        if (window.taildeskNative) {
          r.platform = taildeskNative.platform; r.app = taildeskNative.app;
          try { const p = await taildeskNative.peers(); r.peers = p ? p.length : p; r.peer0 = p && p[0]; } catch (e) { r.peers = 'err ' + e; }
          try { r.clipboardReadType = typeof (await taildeskNative.clipboardRead()); } catch (e) { r.clipboardReadType = 'err ' + e; }
        }
        r.text = ((document.body && document.body.innerText) || '').slice(0, 600);
        return JSON.stringify(r);
        """
        // --eval "<자바스크립트>" : 자체 시험에서 추가로 실행할 코드 (진단용, await 가능)
        if let i = args.firstIndex(of: "--eval"), i + 1 < args.count {
            let extra = args[i + 1]
            c.webView.callAsyncJavaScript(extra, arguments: [:], in: nil, in: .page) { result in
                switch result {
                case .success(let v): print("EVAL \(v)")
                case .failure(let e): print("EVAL 오류 \(e)")
                }
                fflush(stdout)
            }
        }
        c.webView.callAsyncJavaScript(js, arguments: [:], in: nil, in: .page) { [weak self] result in
            switch result {
            case .success(let v): print("SELFTEST \(v)")
            case .failure(let e): print("SELFTEST 오류 \(e)")
            }
            self?.captureWindow(c, to: "/tmp/taildesk-mac-selftest.png")
            fflush(stdout)
            if self?.args.contains("--keytest") == true {
                self?.runKeyTest(c)
            } else if self?.args.contains("--route") == true {
                self?.runVideoTest(c, round: 0)
            } else if self?.args.contains("--selftest-exit") == true {
                NSApp.terminate(nil)
            }
        }
    }

    /// 창만 캡처 (다른 창에 가려져 있어도).
    /// 터미널에서 실행했을 때만 screencapture(터미널의 화면 기록 권한)를 쓰고, 그 밖에는 웹뷰 스냅샷
    /// (앱이 화면 기록 권한을 요청하지 않게. 단 스냅샷에는 영상(video) 층이 빠질 수 있다).
    private func captureWindow(_ c: WebWindowController, to path: String) {
        guard ProcessInfo.processInfo.environment["TERM"] != nil else {
            c.webView.takeSnapshot(with: nil) { image, _ in
                guard let tiff = image?.tiffRepresentation, let rep = NSBitmapImageRep(data: tiff),
                      let png = rep.representation(using: .png, properties: [:]) else { return }
                try? png.write(to: URL(fileURLWithPath: path))
                print("웹뷰 스냅샷: \(path)")
            }
            return
        }
        guard let n = c.window?.windowNumber else { return }
        let task = Process()
        task.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
        task.arguments = ["-x", "-o", "-l", String(n), path]
        try? task.run()
        task.waitUntilExit()
        print("창 캡처: \(path)")
    }

    /// 뷰어 화면의 <video> 상태 (영상 수신 확인). 3초 간격으로 4번.
    private func runVideoTest(_ c: WebWindowController, round: Int) {
        let js = """
        const v = document.querySelector('video');
        if (!v) return JSON.stringify({ video: null, text: (document.body.innerText || '').slice(0, 300) });
        const q = v.getVideoPlaybackQuality ? v.getVideoPlaybackQuality() : null;
        return JSON.stringify({ w: v.videoWidth, h: v.videoHeight, t: Math.round(v.currentTime * 10) / 10,
          frames: q ? q.totalVideoFrames : null, dropped: q ? q.droppedVideoFrames : null,
          paused: v.paused, ready: v.readyState, hasStream: !!v.srcObject });
        """
        DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in
            c.webView.callAsyncJavaScript(js, arguments: [:], in: nil, in: .page) { result in
                if case .success(let v) = result { print("VIDEOTEST[\(round)] \(v)") } else { print("VIDEOTEST[\(round)] 오류 \(result)") }
                fflush(stdout)
                if round == 2 { self?.captureWindow(c, to: "/tmp/taildesk-mac-viewer.png") }
                if round < 3 { self?.runVideoTest(c, round: round + 1) }
                else if self?.args.contains("--selftest-exit") == true { NSApp.terminate(nil) }
            }
        }
    }

    /// Cmd 조합키가 메뉴보다 먼저 페이지로 가는지 확인: 페이지가 preventDefault 하면 창이 닫히지 않아야 한다.
    private func runKeyTest(_ c: WebWindowController) {
        NSApp.activate(ignoringOtherApps: true)
        c.window?.makeKeyAndOrderFront(nil)
        c.window?.makeFirstResponder(c.webView)
        let setup = """
        window.__tdKeys = [];
        window.addEventListener('keydown', function (e) {
          window.__tdKeys.push((e.metaKey ? 'Meta+' : '') + e.code);
          if (e.metaKey) e.preventDefault();
        }, true);
        true;
        """
        c.webView.evaluateJavaScript(setup) { _, _ in
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
                guard let w = c.window else { return }
                let keys: [(String, UInt16)] = [("w", 13), ("c", 8), ("v", 9), ("r", 15), ("m", 46), ("h", 4)]
                for (i, (ch, code)) in keys.enumerated() {
                    DispatchQueue.main.asyncAfter(deadline: .now() + Double(i) * 0.6) {
                        for type in [NSEvent.EventType.keyDown, .keyUp] {
                            if let ev = NSEvent.keyEvent(with: type, location: .zero, modifierFlags: .command,
                                                         timestamp: ProcessInfo.processInfo.systemUptime,
                                                         windowNumber: w.windowNumber, context: nil,
                                                         characters: ch, charactersIgnoringModifiers: ch,
                                                         isARepeat: false, keyCode: code) {
                                // 실제 입력처럼 이벤트 큐로 (currentEvent 가 맞게)
                                NSApp.postEvent(ev, atStart: false)
                            }
                        }
                    }
                }
                DispatchQueue.main.asyncAfter(deadline: .now() + Double(keys.count) * 0.6 + 1.0) {
                    c.webView.evaluateJavaScript("JSON.stringify(window.__tdKeys || null)") { v, _ in
                        print("KEYTEST page=\(v ?? "nil") windowVisible=\(w.isVisible) miniaturized=\(w.isMiniaturized) hidden=\(NSApp.isHidden)")
                        fflush(stdout)
                        if self.args.contains("--selftest-exit") { NSApp.terminate(nil) }
                    }
                }
            }
        }
    }
}

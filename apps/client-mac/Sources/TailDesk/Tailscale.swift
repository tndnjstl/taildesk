// tailscale CLI 로 테일넷 기기 목록 얻기 → 네이티브 다리 peers() 모양 (docs/PROTOCOL.md 5장).
import Foundation

enum Tailscale {
    static let candidates = [
        "/usr/local/bin/tailscale",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/opt/homebrew/bin/tailscale",
    ]

    static func binary() -> String? {
        candidates.first { FileManager.default.isExecutableFile(atPath: $0) }
    }

    /// `tailscale status --json` 결과 JSON. 실패하면 nil. (메인 스레드에서 부르지 말 것)
    static func statusJSON(timeout: TimeInterval = 5) -> [String: Any]? {
        guard let bin = binary() else { return nil }
        let p = Process()
        p.executableURL = URL(fileURLWithPath: bin)
        p.arguments = ["status", "--json"]
        let out = Pipe()
        p.standardOutput = out
        p.standardError = FileHandle.nullDevice
        p.standardInput = FileHandle.nullDevice
        do { try p.run() } catch { return nil }

        // 출력은 따로 읽어야 파이프가 차서 멈추지 않는다
        var data = Data()
        let reader = DispatchQueue(label: "taildesk.tailscale.read")
        let done = DispatchSemaphore(value: 0)
        reader.async {
            data = out.fileHandleForReading.readDataToEndOfFile()
            done.signal()
        }
        if done.wait(timeout: .now() + timeout) == .timedOut {
            p.terminate()
            return nil
        }
        p.waitUntilExit()
        guard !data.isEmpty,
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        return obj
    }

    private static func peer(_ node: [String: Any], isSelf: Bool) -> [String: Any]? {
        let dns = ((node["DNSName"] as? String) ?? "").trimmingCharacters(in: CharacterSet(charactersIn: "."))
        var name = (node["HostName"] as? String) ?? ""
        if name.isEmpty { name = dns.split(separator: ".").first.map(String.init) ?? "" }
        let ips = (node["TailscaleIPs"] as? [String]) ?? []
        let ip = ips.first { $0.contains(".") && !$0.contains(":") } ?? ""
        if name.isEmpty && ip.isEmpty { return nil }
        return [
            "name": name,
            "dnsName": dns,
            "ip": ip,
            "os": (node["OS"] as? String) ?? "",
            "online": isSelf ? true : ((node["Online"] as? Bool) ?? false),
            "isSelf": isSelf,
        ]
    }

    /// 기기 목록 (자기 자신 먼저, 나머지 이름순). tailscale 을 못 쓰면 nil.
    static func peers() -> [[String: Any]]? {
        guard let status = statusJSON() else { return nil }
        var out: [[String: Any]] = []
        if let me = status["Self"] as? [String: Any], let p = peer(me, isSelf: true) { out.append(p) }
        let others = ((status["Peer"] as? [String: Any]) ?? [:]).values
            .compactMap { $0 as? [String: Any] }
            .compactMap { peer($0, isSelf: false) }
            .sorted { (($0["name"] as? String) ?? "").localizedCaseInsensitiveCompare(($1["name"] as? String) ?? "") == .orderedAscending }
        out.append(contentsOf: others)
        return out
    }
}

import Foundation
import Network
import Security
import SwiftUI
import UserNotifications

/// mobile/core, which runs the client of the desktop window's page. Its messages go to the page.
final class Model: NSObject, ObservableObject, UNUserNotificationCenterDelegate {
    static let shared = Model()

    /// The page asked to add a computer.
    @Published var adding = false
    /// For another address of a computer that is here already: its name, user and port.
    private(set) var login: (name: String, user: String, port: Int)?
    @Published var privacy = false
    /// The call screen covers the page, dark to the edges.
    @Published var dark = false
    /// The user's computers on Tailscale, from the connected ones.
    @Published private(set) var devices: [Device] = []
    /// `Found` of the core: why there can be no row.
    @Published private(set) var found = ""
    let core: UnsafeMutableRawPointer
    let call = Call()
    weak var page: PageController? {
        didSet { waiting.forEach { page?.receive($0) }; waiting = [] }
    }
    private let network = NWPathMonitor()
    /// What came before the page was there.
    private var waiting: [[String: Any]] = []

    private override init() {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let first = !UserDefaults.standard.bool(forKey: "installed")
        UserDefaults.standard.set(true, forKey: "installed")
        // iOS keeps the Keychain of a deleted app. Without a computer that knows it, the key is of an earlier install.
        let seed = Model.seed(new: first && !FileManager.default.fileExists(atPath: dir.appending(path: "hosts.json").path))
        // A write to a connection that a computer closed would end the app. The core sees the error instead.
        signal(SIGPIPE, SIG_IGN)
        core = seed.withUnsafeBytes { seed in
            sw8_start(dir.path, seed.bindMemory(to: UInt8.self).baseAddress, { _, data, len in
                let json = Data(bytes: data!, count: len)
                DispatchQueue.main.async { Model.shared.receive(json) }
            }, nil)
        }
        super.init()
        call.tell = { [core] id, told in
            let json = try! JSONSerialization.data(withJSONObject: told)
            sw8_call(core, id.uuidString, String(decoding: json, as: UTF8.self))
        }
        // Also when a VPN such as Tailscale goes on.
        network.pathUpdateHandler = { [core] path in if path.status == .satisfied { sw8_network(core) } }
        network.start(queue: .main)
        let center = UNUserNotificationCenter.current()
        center.delegate = self
        // The numbers of the notices start again with the app, so a tap on an old one would open another agent.
        center.removeAllDeliveredNotifications()
    }

    private func receive(_ json: Data) {
        guard let message = (try? JSONSerialization.jsonObject(with: json)) as? [String: Any] else { return }
        switch message["do"] as? String {
        case "add_computer":
            login = (message["user"] as? String).map { (message["name"] as? String ?? "", $0, message["port"] as? Int ?? 22) }
            (devices, found, adding) = ([], "", true)
        case "privacy": privacy = true
        case "devices":
            found = message["found"] as? String ?? ""
            devices = (message["devices"] as? [[String: Any]] ?? []).compactMap {
                guard let name = $0["name"] as? String, let address = $0["address"] as? String else { return nil }
                return Device(name: name, address: address, online: $0["online"] as? Bool ?? false)
            }
        case "allow_notices":
            let core = UInt(bitPattern: self.core)
            // iOS asks the user only once. After that it gives the same answer at once.
            UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound]) { allowed, _ in
                sw8_notices_allowed(UnsafeRawPointer(bitPattern: core), allowed)
            }
        case "notify":
            let content = UNMutableNotificationContent()
            content.title = message["title"] as? String ?? ""
            content.body = message["text"] as? String ?? ""
            content.sound = .default
            if let image = message["image"] as? String,
               let picture = try? UNNotificationAttachment(identifier: "", url: URL(fileURLWithPath: image)) {
                content.attachments = [picture]
            }
            let id = (message["id"] as? NSNumber)?.stringValue ?? ""
            UNUserNotificationCenter.current().add(UNNotificationRequest(identifier: id, content: content, trigger: nil))
        case "open_link":
            // `app-settings` is the page of this app in Settings.
            if let url = URL(string: message["url"] as? String ?? ""), ["https", "http", "mailto", "app-settings"].contains(url.scheme) {
                UIApplication.shared.open(url)
            }
        case "call_output": call.output.press(from: page, at: page?.view)
        case let what? where what.hasPrefix("call_"):
            guard let id = UUID(uuidString: message["id"] as? String ?? "") else { return }
            let on = message["on"] as? Bool ?? false
            switch what {
            case "call_start": call.start(id, handle: message["handle"] as? String ?? "", name: message["name"] as? String ?? "")
            case "call_offer": call.renew(id)
            case "call_answer": call.answer(id, message["answer"] as? String ?? "")
            case "call_mute": call.mute(id, on)
            case "call_hold": call.hold(id, on)
            default: call.end(id, failed: message["reason"] is String)
            }
        default:
            if let page { page.receive(message) } else { waiting.append(message) }
        }
    }

    /// iOS shows nothing by itself while the app is in front.
    func userNotificationCenter(_ center: UNUserNotificationCenter,
                                willPresent notification: UNNotification) async -> UNNotificationPresentationOptions {
        [.banner, .list, .sound]
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse) async {
        if let id = UInt64(response.notification.request.identifier) { sw8_notice_opened(core, id) }
    }

    struct Device: Equatable { let name: String; let address: String; let online: Bool }

    /// The phone's SSH key: 32 random bytes in the Keychain, never in a backup or on another device.
    private static func seed(new: Bool) -> Data {
        let item: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "sw8shop",
            kSecAttrAccount as String: "ssh-ed25519",
        ]
        if new { SecItemDelete(item as CFDictionary) }
        var found: CFTypeRef?
        var query = item
        query[kSecReturnData as String] = true
        // sw8_start reads 32 bytes. A shorter seed would make it read memory that is not the key.
        if SecItemCopyMatching(query as CFDictionary, &found) == errSecSuccess, let seed = found as? Data, seed.count == 32 {
            return seed
        }
        var seed = Data(count: 32)
        let made = seed.withUnsafeMutableBytes { SecRandomCopyBytes(kSecRandomDefault, 32, $0.baseAddress!) }
        precondition(made == errSecSuccess, "no random bytes")
        var add = item
        add[kSecValueData as String] = seed
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let saved = SecItemAdd(add as CFDictionary, nil)
        precondition(saved == errSecSuccess, "the Keychain refused the key: \(saved)")
        return seed
    }

    struct HostKey: Equatable { let key: String; let fingerprint: String }
    enum Paired { case done, confirm(HostKey), password, command, failed(String) }

    /// What the user of a computer runs there to let this phone in without a password.
    var command: String {
        let text = sw8_allow(core)!
        defer { sw8_free(text) }
        return String(cString: text)
    }

    /// Lets this phone in on a computer, and the page connects it. The password is used once there and not kept.
    /// Without `hostKey` it only gives the computer's key to `confirm`. A computer that does not know this phone needs the
    /// `password`, or its user runs the `command` there.
    @MainActor
    func pair(host: String, port: Int, user: String, password: String, hostKey: String?) async -> Paired {
        let core = UInt(bitPattern: self.core)
        var pair: [String: Any] = ["host": host, "port": port, "user": user, "password": password]
        pair["host_key"] = hostKey
        let json = String(decoding: try! JSONSerialization.data(withJSONObject: pair), as: UTF8.self)
        let answer: [String: Any] = await Task.detached {
            let text = sw8_pair(UnsafeMutableRawPointer(bitPattern: core), json)!
            defer { sw8_free(text) }
            return (try? JSONSerialization.jsonObject(with: Data(bytes: text, count: strlen(text)))) as? [String: Any] ?? [:]
        }.value
        if let key = answer["host_key"] as? String {
            return .confirm(HostKey(key: key, fingerprint: answer["fingerprint"] as? String ?? ""))
        }
        if let needs = answer["needs"] as? String { return needs == "password" ? .password : .command }
        if let error = answer["error"] as? String { return .failed(error) }
        return .done
    }
}

/// The colors of app/ui/tokens.css.
enum Palette {
    static let frame = Color(hex: 0xefe3cd)
    static let text = Color(hex: 0x33251b)
    static let error = Color(hex: 0xad2f28)
    static let line = Color(hex: 0xe0d2b8)
    static let sheet = Color(hex: 0xfffaf0)
    static let muted = Color(hex: 0x665039)
}

extension UIColor {
    convenience init(hex: UInt32) {
        self.init(red: CGFloat(hex >> 16 & 0xff) / 255, green: CGFloat(hex >> 8 & 0xff) / 255,
                  blue: CGFloat(hex & 0xff) / 255, alpha: 1)
    }
}

extension Color {
    init(hex: UInt32) { self.init(uiColor: UIColor(hex: hex)) }
}

/// The Macs on this network with Remote Login on: it advertises `_ssh._tcp` over Bonjour.
final class Nearby: NSObject, ObservableObject, NetServiceBrowserDelegate, NetServiceDelegate {
    struct Mac: Identifiable, Equatable {
        let name: String
        let host: String
        let port: Int
        var id: String { name }
    }

    @Published private(set) var macs: [Mac] = []
    private let browser = NetServiceBrowser()
    /// A service is resolved only while something holds it.
    private var found: [NetService] = []

    override init() {
        super.init()
        browser.delegate = self
        browser.searchForServices(ofType: "_ssh._tcp.", inDomain: "local.")
    }

    deinit { browser.stop() }

    func netServiceBrowser(_ browser: NetServiceBrowser, didFind service: NetService, moreComing: Bool) {
        service.delegate = self
        found.append(service)
        service.resolve(withTimeout: 10)
    }

    func netServiceBrowser(_ browser: NetServiceBrowser, didRemove service: NetService, moreComing: Bool) {
        found.removeAll { $0 == service }
        macs.removeAll { $0.name == service.name }
    }

    func netServiceDidResolveAddress(_ sender: NetService) {
        guard let host = sender.hostName else { return }
        // A Mac on Wi-Fi and Ethernet is found twice under one name.
        macs.removeAll { $0.name == sender.name }
        macs.append(Mac(name: sender.name, host: host.hasSuffix(".") ? String(host.dropLast()) : host, port: sender.port))
        macs.sort { $0.name < $1.name }
    }
}

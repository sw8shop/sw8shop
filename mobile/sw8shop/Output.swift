import AVFAudio
import os
import UIKit
import WebRTC

/// Where the sound of a call plays. iOS's own call screen, a headset and a car change it too, so the route of iOS is the
/// truth, and this only remembers what must come back when the session is set again.
final class Output {
    enum Place: Equatable { case iphone, speaker, device(String) }

    /// Gets the `Route` of the core.
    var tell: ([String: Any]) -> Void = { _ in }
    /// The app is in front.
    var watched = false { didSet { ear() } }
    private(set) var active = false
    private var chosen: Place?
    private var problem: String?
    /// The newest change that was asked for. Its result counts, and not the steps on the way.
    private var change = 0
    private var changing = false
    /// The session waits for WebRTC, and the app must not.
    private let queue = DispatchQueue(label: "output")
    private let log = Logger(subsystem: "sw8shop", category: "output")
    private var session: AVAudioSession { .sharedInstance() }

    /// Before iOS starts the call: a session that changes during the call loses the loudspeaker, and iOS's call screen
    /// then shows it wrong. These are WebRTC's own values, so it finds nothing to change.
    func prepare() {
        (chosen, problem, changing) = (nil, nil, false)
        do {
            try session.setCategory(.playAndRecord, mode: .voiceChat, options: [.allowBluetoothHFP])
            let values = RTCAudioSessionConfiguration.webRTC()
            try session.setPreferredSampleRate(values.sampleRate)
            try session.setPreferredIOBufferDuration(values.ioBufferDuration)
        } catch {
            log.error("prepare: \(Call.text(error), privacy: .public)")
        }
    }

    func activated(_ on: Bool) {
        active = on
        if on, let chosen { choose(chosen) } else { report() }
    }

    func press(from owner: UIViewController?, at key: UIView?) {
        let devices = devices
        guard !devices.isEmpty, let owner, let key else { return choose(shown == .speaker ? .iphone : .speaker) }
        let sheet = UIAlertController(title: nil, message: nil, preferredStyle: .actionSheet)
        let places = [("iPhone", Place.iphone), ("Speaker", .speaker)] + devices.map { ($0.portName, .device($0.uid)) }
        for (name, place) in places {
            // iOS has no public way to check a row.
            let title = place == shown ? "✓ \(name)" : name
            sheet.addAction(UIAlertAction(title: title, style: .default) { [weak self] _ in self?.choose(place) })
        }
        sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        sheet.popoverPresentationController?.sourceView = key
        owner.present(sheet, animated: true)
    }

    func changed(_ reason: AVAudioSession.RouteChangeReason) {
        log.notice("route \(self.session.currentRoute.outputs.map(\.portType.rawValue), privacy: .public), reason \(reason.rawValue)")
        guard active else { return }
        // Also in the middle of a change: WebRTC can set the session again when the sound starts.
        if reason == .categoryChange, let chosen, chosen != place { return choose(chosen) }
        if changing { return }
        switch reason {
        case .override, .newDeviceAvailable, .oldDeviceUnavailable:
            // The user at iOS's own call screen, or a device that came or went.
            (chosen, problem) = (place, nil)
        default:
            if let chosen, chosen != place { return choose(chosen) }
        }
        report()
    }

    private var devices: [AVAudioSessionPortDescription] {
        (session.availableInputs ?? []).filter { $0.portType != .builtInMic }
    }

    private var place: Place {
        guard let port = session.currentRoute.outputs.first else { return .iphone }
        return switch port.portType {
        case .builtInSpeaker: .speaker
        case .builtInReceiver: .iphone
        // The sound and the microphone of one device can have two ids, and the choice is one of a microphone.
        default: .device(session.currentRoute.inputs.first { $0.portType != .builtInMic }?.uid ?? port.uid)
        }
    }

    var atEar: Bool { active && place == .iphone }

    /// Before iOS gives the call its sound, the wish.
    private var shown: Place { active ? place : chosen ?? .iphone }

    private func choose(_ wish: Place) {
        (chosen, problem) = (wish, nil)
        guard active else { return report() }
        change += 1
        changing = true
        let mine = change
        queue.async { [self] in
            let rtc = RTCAudioSession.sharedInstance()
            rtc.lockForConfiguration()
            var failure: String?
            do {
                let inputs = session.availableInputs ?? []
                switch wish {
                case .speaker: try rtc.overrideOutputAudioPort(.speaker)
                case .iphone, .device:
                    try rtc.overrideOutputAudioPort(.none)
                    let input = inputs.first { wish == .iphone ? $0.portType == .builtInMic : wish == .device($0.uid) }
                    if let input { try rtc.setPreferredInput(input) }
                }
            } catch {
                failure = Call.text(error)
            }
            rtc.unlockForConfiguration()
            // A Bluetooth device needs a moment.
            let wait = if case .device = wish { 2.0 } else { 0.5 }
            DispatchQueue.main.asyncAfter(deadline: .now() + (failure == nil ? wait : 0)) { [self] in
                guard mine == change, active else { return }
                changing = false
                if place != wish {
                    let what = switch wish {
                    case .speaker: "The speaker did not turn on"
                    case .iphone: "The sound did not go to the iPhone"
                    case .device: "The sound did not go to the device"
                    }
                    let now = session.currentRoute.outputs.first?.portType.rawValue ?? "no output"
                    problem = "\(what): \(failure ?? "iOS kept \(now).")"
                    log.error("\(self.problem ?? "", privacy: .public)")
                }
                chosen = place
                report()
            }
        }
    }

    private func report() {
        var name: String?
        if active, case .device = place { name = session.currentRoute.outputs.first?.portName }
        tell(["route": ["speaker": shown == .speaker, "name": name ?? NSNull(), "choice": !devices.isEmpty,
                        "problem": problem ?? NSNull()] as [String: Any]])
        ear()
    }

    /// The display goes off at the ear, as in the Phone app.
    private func ear() { UIDevice.current.isProximityMonitoringEnabled = watched && atEar }
}

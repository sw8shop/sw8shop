import AVFAudio
import CallKit
import LiveCommunicationKit
import WebRTC

/// The call with an agent, as a call of iOS: its own screen when locked, Recents, headset and car. The sound goes over
/// WebRTC to the other end, and nothing here changes it. The core carries only the offer and the answer.
final class Call: NSObject {
    /// One connection. A call whose sound broke off gets another one.
    private final class Sound {
        /// Its own: a connection that closes stops every other work of its factory for some seconds.
        let factory: RTCPeerConnectionFactory
        let peer: RTCPeerConnection
        let microphone: RTCAudioTrack
        /// The other end wants one. What comes through it is not used.
        let data: RTCDataChannel
        var talkOver = TalkOver()
        var volume = 1.0
        var offered = false
        var stands = false

        init(_ factory: RTCPeerConnectionFactory, _ peer: RTCPeerConnection, _ microphone: RTCAudioTrack, _ data: RTCDataChannel) {
            (self.factory, self.peer, self.microphone, self.data) = (factory, peer, microphone, data)
        }
    }

    /// Makes the voice quiet when the user talks over it: the other end stops it only seconds later. One step each 100 ms.
    private struct TalkOver {
        /// Not 0: WebRTC measures the level of the voice after its volume, and the rule must hear when it stops.
        static let quiet = 0.005
        private var from = 0.0, loud = 0, last = -Double.infinity, heard = -Double.infinity, cut = false

        /// The levels go from 0 to 1, and the result is the volume of the voice.
        mutating func step(_ now: Double, mine: Double, theirs: Double) -> Double {
            if theirs > 0.01 { heard = now }
            if mine > 0.03 {
                if now - last > 0.3 { (from, loud) = (now, 0) }
                (loud, last) = (loud + 1, now)
            }
            let speaks = now - last <= 0.3
            // The voice stopped, or the other end did not take the user's sound for speech. A level fades for a while, so only a
            // step with that sound cuts: a cough does not.
            if cut, now - heard >= 0.6 || now - last >= 2 {
                cut = false
            } else if last == now, now - from >= 0.5, loud >= 4, now - heard < 0.6 {
                cut = true
            }
            return cut ? Self.quiet : speaks && loud >= 2 ? 0.2 : 1
        }
    }

    private struct Open {
        let id: UUID
        /// Not before the core asks for it: a call from Recents first waits for its computer.
        var sound: Sound?
        var wanted: Bool
        var started: Date?
        var connected = false
        var muted = false
        var held = false
    }

    /// Gets a `Told` of the core.
    var tell: (UUID, [String: Any]) -> Void = { _, _ in }
    private var open: Open?
    let output = Output()
    /// Connections that still close. WebRTC keeps their microphone until then.
    private var closing = 0
    private var levels: Timer?
    /// When the app left the front. `nil`: it is there.
    private var left: Date? = .distantPast
    private let others = CXCallObserver()
    private let manager = ConversationManager(configuration: .init(
        ringtoneName: nil, iconTemplateImageData: nil, maximumConversationGroups: 1,
        maximumConversationsPerConversationGroup: 1, includesConversationInRecents: true, supportsVideo: false,
        supportedHandleTypes: [.generic]))

    override init() {
        super.init()
        manager.delegate = self
        others.setDelegate(self, queue: .main)
        // iOS turns the sound of a call on and off, not WebRTC.
        RTCAudioSession.sharedInstance().useManualAudio = true
        RTCAudioSession.sharedInstance().add(self)
        output.tell = { [weak self] in if let self, let id = open?.id { tell(id, $0) } }
        // Of an app that crashed.
        for old in manager.conversations { manager.reportConversationEvent(.conversationEnded(Date(), .failed), for: old) }
    }

    /// Whom each name in Recents means: the handle of the core, also after a rename. iOS 27 shows the value of a `Handle`
    /// and never its `displayName` (Apple forum thread 849718), so the value is the name.
    private static var called: [String: String] {
        get { UserDefaults.standard.dictionary(forKey: "called") as? [String: String] ?? [:] }
        set { UserDefaults.standard.set(newValue, forKey: "called") }
    }

    func start(_ id: UUID, handle: String, name: String) {
        Self.called[name] = handle
        if open?.id == id {
            open?.wanted = true
            // From Recents, where it can have an older name.
            if let conversation = conversation(id) {
                let update = Conversation.Update(members: [Handle(type: .generic, value: name)])
                manager.reportConversationEvent(.conversationUpdated(update), for: conversation)
            }
            return dial()
        }
        begin(id, name: name, wanted: true)
    }

    /// From Recents. `ask` tells the core, and is false when the handle is not ours. An old entry can have the handle in
    /// place of a name.
    func again(_ name: String, ask: (UUID, String) -> Bool) {
        let id = UUID()
        begin(id, name: name, wanted: false)
        if !ask(id, Self.called[name] ?? name) { end(id, failed: true) }
    }

    /// The same call with a new sound: iOS keeps its screen and gets no second entry in Recents.
    func renew(_ id: UUID) {
        guard open?.id == id else { return }
        close()
        dial()
    }

    func answer(_ id: UUID, _ sdp: String) {
        guard open?.id == id, let sound = open?.sound else { return }
        sound.peer.setRemoteDescription(RTCSessionDescription(type: .answer, sdp: sdp)) { [weak self] error in
            guard let error else { return }
            DispatchQueue.main.async {
                if self?.open?.sound === sound { self?.fail(id, "The call does not connect: \(Self.text(error))") }
            }
        }
        // A connection that does not stand by then will not. The way through ssh logs in first, which takes seconds in a
        // slow mobile network.
        DispatchQueue.main.asyncAfter(deadline: .now() + 20) { [self] in
            if open?.sound === sound, !sound.stands { gone() }
        }
    }

    // Through iOS, so its screen and the page have one state.
    func mute(_ id: UUID, _ on: Bool) { ask(MuteConversationAction(conversationUUID: id, isMuted: on)) }
    func hold(_ id: UUID, _ on: Bool) { ask(PauseConversationAction(conversationUUID: id, isPaused: on)) }

    /// The core ended it.
    func end(_ id: UUID, failed: Bool) {
        if let conversation = conversation(id) {
            manager.reportConversationEvent(.conversationEnded(Date(), failed ? .failed : .remoteEnded), for: conversation)
        }
        if open?.id == id { silence() }
    }

    func watched(_ on: Bool) {
        left = on ? nil : left ?? Date()
        output.watched = on
    }

    private func begin(_ id: UUID, name: String, wanted: Bool) {
        if let old = open?.id { end(old, failed: false) }
        open = Open(id: id, wanted: wanted)
        output.prepare()
        let timer = Timer(timeInterval: 0.1, repeats: true) { [weak self] _ in self?.measure() }
        // Also while a list scrolls.
        RunLoop.main.add(timer, forMode: .common)
        levels = timer
        Task { @MainActor in
            guard await AVAudioApplication.requestRecordPermission() else {
                return fail(id, "sw8shop may not use the microphone. Allow it in Settings > sw8shop.", microphone: true)
            }
            guard open?.id == id else { return }
            do {
                try await manager.perform([StartConversationAction(
                    conversationUUID: id, handles: [Handle(type: .generic, value: name)], isVideo: false)])
            } catch {
                fail(id, "iOS did not start the call: \(Self.text(error))")
            }
        }
    }

    /// With the code, for a report.
    static func text(_ error: Error) -> String {
        let error = error as NSError
        return "\(error.localizedDescription) (\(error.domain) \(error.code))"
    }

    /// The call ended here, and the core does not know it yet. The page shows the reason.
    private func fail(_ id: UUID, _ reason: String, microphone: Bool = false) {
        guard open?.id == id else { return }
        end(id, failed: true)
        tell(id, ["ended": ["reason": reason, "microphone": microphone]])
    }

    /// The connection does not stand. A call that had one gets another, see `renew`.
    private func gone() {
        guard let open, let sound = open.sound else { return }
        sound.stands = false
        if open.connected { return tell(open.id, ["sound": false]) }
        let found = [.connected, .completed].contains(sound.peer.iceConnectionState)
        sound.peer.statistics { [weak self] report in
            let pairs = report.statistics.values.filter { $0.type == "candidate-pair" }
            let sum = { (name: String) in pairs.compactMap { ($0.values[name] as? NSNumber)?.intValue }.reduce(0, +) }
            let kinds = Set(report.statistics.values.filter { $0.type == "local-candidate" }
                .compactMap { ($0.values["address"] as? String).map { $0.contains(":") ? "IPv6" : "IPv4" } }).sorted()
            // For a report.
            let facts = "\(kinds.isEmpty ? "no address" : kinds.joined(separator: " and ")), \(pairs.count) ways, "
                + "\(sum("requestsSent")) asked, \(sum("responsesReceived")) answered"
            DispatchQueue.main.async {
                guard self?.open?.sound === sound else { return }
                self?.fail(open.id, found ? "The sound did not start, but the computer was found. Call again. (\(facts))"
                    : "The sound found no way to the computer. Call again, or try it on another network, such as Wi-Fi. (\(facts))")
            }
        }
    }

    private func silence() {
        levels?.invalidate()
        close()
        open = nil
        hear()
    }

    private func close() {
        guard let sound = open?.sound else { return }
        open?.sound = nil
        closing += 1
        hear()
        sound.microphone.isEnabled = false
        // It can take seconds, and the app must not stand still for them.
        DispatchQueue.global().async { [self] in
            sound.peer.close()
            DispatchQueue.main.async { [self] in
                closing -= 1
                hear()
            }
        }
    }

    /// The microphone and the speaker of the phone, on or off. Never on for a connection that closes.
    private func hear() {
        RTCAudioSession.sharedInstance().isAudioEnabled = output.active && closing == 0 && open != nil
    }

    private func conversation(_ id: UUID) -> Conversation? { manager.conversations.first { $0.uuid == id } }

    private func ask(_ action: ConversationAction) {
        guard open?.id == action.conversationUUID else { return }
        Task { @MainActor in try? await manager.perform([action]) }
    }

    /// When iOS has started the call and the core wants its offer.
    private func dial() {
        guard let open, open.wanted, open.sound == nil, conversation(open.id) != nil else { return }
        let config = RTCConfiguration()
        config.sdpSemantics = .unifiedPlan
        // A phone that changes its network keeps the call.
        config.continualGatheringPolicy = .gatherContinually
        let none = RTCMediaConstraints(mandatoryConstraints: nil, optionalConstraints: nil)
        let factory = RTCPeerConnectionFactory()
        guard let peer = factory.peerConnection(with: config, constraints: none, delegate: self),
              let data = peer.dataChannel(forLabel: "oai-events", configuration: RTCDataChannelConfiguration()) else {
            return fail(open.id, "The sound did not start.")
        }
        let microphone = factory.audioTrack(with: factory.audioSource(with: none), trackId: "microphone")
        peer.add(microphone, streamIds: ["call"])
        self.open?.sound = Sound(factory, peer, microphone, data)
        apply()
        let failed = { [weak self] (error: Error?) in
            DispatchQueue.main.async {
                if self?.open?.sound?.peer === peer { self?.fail(open.id, "The sound did not start\(error.map { ": \(Self.text($0))" } ?? ".")") }
            }
        }
        peer.offer(for: none) { offer, error in
            guard let offer else { return failed(error) }
            peer.setLocalDescription(offer) { if let error = $0 { failed(error) } }
        }
    }

    private func apply() {
        guard let open, let sound = open.sound else { return }
        sound.microphone.isEnabled = !open.muted && !open.held
        for receiver in sound.peer.receivers { receiver.track?.isEnabled = !open.held }
    }

    private func measure() {
        guard let sound = open?.sound, sound.stands else { return }
        sound.peer.statistics { [weak self] report in
            let level = { (type: String) in
                report.statistics.values.filter { $0.type == type }.compactMap { ($0.values["audioLevel"] as? NSNumber)?.doubleValue }.max() ?? 0
            }
            let (mine, theirs) = (level("media-source"), level("inbound-rtp"))
            DispatchQueue.main.async { [self] in
                guard let self, let open = self.open, open.sound === sound else { return }
                self.heard(open, sound, mine: open.muted || open.held ? 0 : mine, theirs: theirs / sound.volume)
            }
        }
    }

    private func heard(_ open: Open, _ sound: Sound, mine: Double, theirs: Double) {
        let volume = sound.talkOver.step(ProcessInfo.processInfo.systemUptime, mine: mine, theirs: theirs)
        if volume != sound.volume {
            sound.volume = volume
            for receiver in sound.peer.receivers { (receiver.track as? RTCAudioTrack)?.source.volume = volume }
        }
        if left == nil { tell(open.id, ["level": ["mine": mine, "theirs": min(theirs, 1)]]) }
    }
}

extension Call: ConversationManagerDelegate {
    func conversationManager(_ manager: ConversationManager, perform action: ConversationAction) {
        DispatchQueue.main.async { [self] in
            let id = action.conversationUUID
            guard open?.id == id else { return action.fail() }
            switch action {
            case let start as StartConversationAction:
                open?.started = Date()
                start.fulfill(dateStarted: Date())
                // The conversation is there after this.
                DispatchQueue.main.async { [self] in dial() }
            case let mute as MuteConversationAction:
                open?.muted = mute.isMuted
                apply()
                mute.fulfill()
                tell(id, ["muted": mute.isMuted])
            case let pause as PauseConversationAction:
                open?.held = pause.isPaused
                apply()
                pause.fulfill()
                tell(id, ["held": pause.isPaused])
            case let end as EndConversationAction:
                // Nobody hangs up that fast.
                let refused = open?.started.map { $0.timeIntervalSinceNow > -1 } ?? true
                // With the app in front iOS shows no key of its own to hang up. The button locks the phone at the same moment.
                let locked = output.atEar && left.map { $0.timeIntervalSinceNow > -1 } ?? true
                let reason = refused ? "iOS ended the call as soon as it started." : locked ? "iOS ended the call. The side button does that while "
                    + "the sound is at the ear. Turn on the speaker first, or turn on Settings > Accessibility > Touch > Prevent Lock to End Call." : nil
                silence()
                end.fulfill(dateEnded: Date())
                tell(id, ["ended": ["reason": reason ?? NSNull()] as [String: Any]])
            default: action.fail()
            }
        }
    }

    func conversationManager(_ manager: ConversationManager, conversationChanged conversation: Conversation) {
        DispatchQueue.main.async { [self] in if open?.id == conversation.uuid { dial() } }
    }

    func conversationManager(_ manager: ConversationManager, didActivate audioSession: AVAudioSession) {
        RTCAudioSession.sharedInstance().audioSessionDidActivate(audioSession)
        DispatchQueue.main.async { [self] in
            output.activated(true)
            hear()
        }
    }

    func conversationManager(_ manager: ConversationManager, didDeactivate audioSession: AVAudioSession) {
        RTCAudioSession.sharedInstance().audioSessionDidDeactivate(audioSession)
        RTCAudioSession.sharedInstance().isAudioEnabled = false
        DispatchQueue.main.async { [self] in
            output.activated(false)
            hear()
        }
    }

    func conversationManager(_ manager: ConversationManager, timedOutPerforming action: ConversationAction) {
        let id = action.conversationUUID
        guard action is StartConversationAction else { return }
        DispatchQueue.main.async { [self] in fail(id, "iOS did not start the call in time.") }
    }

    func conversationManagerDidReset(_ manager: ConversationManager) {
        DispatchQueue.main.async { [self] in if let id = open?.id { fail(id, "iOS ended the call.") } }
    }

    func conversationManagerDidBegin(_ manager: ConversationManager) {}
}

extension Call: RTCAudioSessionDelegate {
    func audioSessionDidChangeRoute(_ session: RTCAudioSession, reason: AVAudioSession.RouteChangeReason,
                                    previousRoute: AVAudioSessionRouteDescription) {
        DispatchQueue.main.async { [self] in output.changed(reason) }
    }

    func audioSession(_ session: RTCAudioSession, audioUnitStartFailedWithError error: Error) {
        DispatchQueue.main.async { [self] in
            if let id = open?.id { fail(id, "The sound of the call did not start: \(Self.text(error))") }
        }
    }
}

extension Call: CXCallObserverDelegate {
    /// After an ordinary phone call that put ours on hold, iOS does not always continue it.
    func callObserver(_ observer: CXCallObserver, callChanged call: CXCall) {
        if call.hasEnded, let open, open.held, call.uuid != open.id { hold(open.id, false) }
    }
}

extension Call: RTCPeerConnectionDelegate {
    func peerConnection(_ peer: RTCPeerConnection, didChange state: RTCPeerConnectionState) {
        DispatchQueue.main.async { [self] in
            guard let open, let sound = open.sound, sound.peer === peer else { return }
            switch state {
            case .connected:
                sound.stands = true
                apply()
                if !open.connected {
                    self.open?.connected = true
                    if let conversation = conversation(open.id) {
                        var update = Conversation.Update()
                        update.capabilities = .pausing
                        manager.reportConversationEvent(.conversationUpdated(update), for: conversation)
                        manager.reportConversationEvent(.conversationConnected(Date()), for: conversation)
                    }
                    DispatchQueue.main.asyncAfter(deadline: .now() + 5) { [self] in
                        if !output.active, self.open?.held == false { fail(open.id, "iOS did not turn on the sound of the call.") }
                    }
                }
                tell(open.id, ["sound": true])
            case .disconnected, .failed: gone()
            default: break
            }
        }
    }

    /// The offer carries the addresses of the phone. Their search never ends for a phone that can change its network, and
    /// those of now come together, within some milliseconds.
    func peerConnection(_ peer: RTCPeerConnection, didGenerate candidate: RTCIceCandidate) {
        DispatchQueue.main.async { [self] in
            guard let id = open?.id, let sound = open?.sound, sound.peer === peer, !sound.offered else { return }
            sound.offered = true
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) { [self] in
                if open?.sound === sound, let sdp = peer.localDescription?.sdp { tell(id, ["offer": sdp]) }
            }
        }
    }

    func peerConnection(_ peer: RTCPeerConnection, didChange state: RTCSignalingState) {}
    func peerConnection(_ peer: RTCPeerConnection, didAdd stream: RTCMediaStream) {}
    func peerConnection(_ peer: RTCPeerConnection, didRemove stream: RTCMediaStream) {}
    func peerConnectionShouldNegotiate(_ peer: RTCPeerConnection) {}
    func peerConnection(_ peer: RTCPeerConnection, didChange state: RTCIceConnectionState) {}
    func peerConnection(_ peer: RTCPeerConnection, didChange state: RTCIceGatheringState) {}
    func peerConnection(_ peer: RTCPeerConnection, didRemove candidates: [RTCIceCandidate]) {}
    func peerConnection(_ peer: RTCPeerConnection, didOpen channel: RTCDataChannel) {}
}

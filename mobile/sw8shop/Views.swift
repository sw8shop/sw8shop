import Intents
import SwiftUI

@main
struct Sw8shopApp: App {
    /// The `PrivacyView.version` that the user agreed to.
    @AppStorage("privacy") private var agreed = 0

    var body: some Scene {
        WindowGroup {
            if agreed < PrivacyView.version {
                PrivacyView { agreed = PrivacyView.version }
            } else {
                MainView()
            }
        }
    }
}

/// Its model starts the core, which connects to the computers.
private struct MainView: View {
    @StateObject private var model = Model.shared
    @Environment(\.scenePhase) private var phase

    var body: some View {
        PageView()
            .ignoresSafeArea()
            .sheet(isPresented: $model.adding, onDismiss: { sw8_host(model.core, #"{"do":"add_computer_closed"}"#) }) {
                AddComputerView().environmentObject(model).tint(Palette.text)
            }
            .sheet(isPresented: $model.privacy) { PrivacyView() }
            // For the clock. The page itself has no dark colors.
            .preferredColorScheme(model.dark ? .dark : .light)
            .onChange(of: phase, initial: true) {
                sw8_focus(model.core, phase == .active)
                model.call.watched(phase == .active)
            }
            .onContinueUserActivity("INStartCallIntent") { activity in
                let intent = activity.interaction?.intent as? INStartCallIntent
                guard let person = intent?.contacts?.first, let name = person.personHandle?.value else { return }
                model.call.again(name) { sw8_call_again(model.core, $0.uuidString, $1) }
            }
    }
}

struct AddComputerView: View {
    /// What the computer asks for, one thing at a time.
    private enum Step: Equatable { case start, confirm(Model.HostKey), password, command }
    private enum Field { case host, user, password }

    @EnvironmentObject private var model: Model
    @Environment(\.dismiss) private var dismiss
    @StateObject private var nearby = Nearby()
    @State private var mac: Nearby.Mac?
    @State private var host = ""
    @State private var user = ""
    @State private var password = ""
    @FocusState private var types: Field?
    @State private var step = Step.start
    /// The host key that the user confirmed for this computer.
    @State private var hostKey: String?
    /// The computer takes a password, also while the command shows.
    @State private var takesPassword = false
    @State private var problem: String?
    @State private var connecting = false
    /// Where the sentence about what this phone gets ends, and where the keyboard begins, from the top of the screen.
    @State private var sentenceEnd = CGFloat.infinity
    @State private var keyboard = CGFloat.infinity
    /// `Connect` was pressed while that sentence was out of sight, and showed it.
    @State private var told = false

    /// The network names a Mac as its user does, and Tailscale by its host name.
    private var tailscale: [Model.Device] {
        func label(_ host: String) -> String { host.prefix { $0 != "." }.lowercased() }
        let here = Set(nearby.macs.flatMap { [$0.name.lowercased(), label($0.host)] })
        let others = model.devices.filter { !here.contains($0.name.lowercased()) && !here.contains(label($0.address)) }
        return others.filter(\.online) + others.filter { !$0.online }
    }

    private var title: String { model.login.map { "Another address for \($0.name)" } ?? "Add a remote sw8shop" }

    private var name: String { mac?.name ?? (host.isEmpty ? "the other computer" : host) }

    private var aboutTailscale: String? {
        if !tailscale.isEmpty { return "Tailscale must be on on this iPhone too." }
        return switch model.found {
        case "nobody": "Your Tailscale computers show here when a computer is connected."
        case "all": "No other Tailscale computers. The rest are connected already or in the list above."
        default: nil
        }
    }

    private func row(_ found: Nearby.Mac, _ note: String? = nil) -> some View {
        Button {
            mac = found
            host = ""
            restart()
        } label: {
            HStack {
                Text(found.name)
                Spacer()
                if let note { Text(note).font(.footnote).foregroundStyle(.secondary) }
                if mac == found { Image(systemName: "checkmark") }
            }
        }
    }

    var body: some View {
        NavigationStack {
            ScrollViewReader { scroll in
                Form {
                    Group {
                        // iOS's own large title shows through Cancel and Connect when the keyboard scrolls the form.
                        Text(title)
                            .font(.title.bold())
                            .accessibilityAddTraits(.isHeader)
                            .listRowBackground(Color.clear)
                            .listRowInsets(EdgeInsets(top: 0, leading: 0, bottom: 16, trailing: 0))
                        computers
                        Section {
                            TextField("User name", text: $user)
                                .focused($types, equals: .user)
                                .id("user")
                                .onChange(of: user) { restart() }
                        } header: {
                            Text("User name there")
                        } footer: {
                            Text("This phone gets control of sw8shop on \(name). Through its agents and terminals it can run commands "
                                + "and read and change files there.")
                                .foregroundStyle(Palette.text)
                                .onGeometryChange(for: CGFloat.self) { $0.frame(in: .global).maxY } action: { sentenceEnd = $0 }
                        }
                        asked.id("step")
                    }
                    .disabled(connecting)
                    if connecting {
                        Text("Connecting to \(name)… This can take a minute.").id("news")
                    } else if let problem {
                        Text(problem).foregroundStyle(Palette.error).id("news")
                    }
                }
                // So the last line does not touch the keyboard.
                .contentMargins(.bottom, 32, for: .scrollContent)
                // The keyboard, and computers that are found later, would cover the field.
                .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardDidShowNotification)) {
                    keyboard = ($0.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect)?.minY ?? .infinity
                    show(scroll)
                }
                .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardDidHideNotification)) { _ in keyboard = .infinity }
                .onChange(of: types) { show(scroll) }
                .onChange(of: told) { show(scroll) }
                .onChange(of: nearby.macs.count + tailscale.count) { show(scroll) }
                .onChange(of: step) { next(scroll) }
                .onChange(of: connecting) { next(scroll) }
            }
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .scrollContentBackground(.hidden)
            .background(Palette.frame.ignoresSafeArea())
            .navigationTitle(title)
            .onAppear {
                guard let login = model.login else { return }
                (user, types) = (login.user, .host)
            }
            .navigationBarTitleDisplayMode(.inline)
            .toolbarBackground(Palette.frame, for: .navigationBar)
            .toolbarBackground(.visible, for: .navigationBar)
            .toolbar {
                // The title of the bar would be cut between the buttons.
                ToolbarItem(placement: .principal) { Text("") }
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button(step == .command || problem != nil ? "Connect again" : "Connect") { press() }
                        .disabled(connecting || (mac == nil && host.isEmpty) || user.isEmpty || (step == .password && password.isEmpty))
                }
            }
        }
    }

    private var computers: some View {
        Section {
            ForEach(nearby.macs) { row($0) }
            ForEach(tailscale, id: \.address) { found in
                row(Nearby.Mac(name: found.name, host: found.address, port: 22), found.online ? "Tailscale" : "Offline")
                    .disabled(!found.online)
            }
            TextField("Other host, like mypc.local", text: $host)
                .keyboardType(.URL)
                .focused($types, equals: .host)
                .id("host")
                .onChange(of: host) {
                    // Empty: a row was tapped.
                    guard !host.isEmpty else { return }
                    mac = nil
                    restart()
                }
        } header: {
            Text("Computer")
        } footer: {
            Text("Macs on this network show up here when Remote Login is on in System Settings > General > Sharing. "
                + "Type the name of any other computer."
                + (aboutTailscale.map { " " + $0 } ?? ""))
        }
    }

    @ViewBuilder private var asked: some View {
        switch step {
        case .start: EmptyView()
        case .confirm(let shown):
            Section {
                // One line: iOS hyphenates a wrapped word, and a hyphen is no part of a fingerprint.
                Text(shown.fingerprint)
                    .font(.system(.footnote, design: .monospaced))
                    .lineLimit(1)
                    .minimumScaleFactor(0.5)
                    // Larger text would cut it.
                    .dynamicTypeSize(...DynamicTypeSize.large)
                    .textSelection(.enabled)
                Button("Connect to this computer") {
                    hostKey = shown.key
                    Task { await connect() }
                }
            } header: {
                Text("Is this your computer?")
            } footer: {
                Text("On that computer, ssh-keyscan -t ed25519 localhost | ssh-keygen -lf - shows its host key. "
                    + "Connect only if they match.")
            }
        case .password:
            Section {
                SecureField("Password", text: $password).focused($types, equals: .password)
                Button("No password there?") { (step, problem) = (.command, nil) }.font(.footnote)
            } header: {
                Text("Password on \(name)")
            } footer: {
                Text("Once, to add this phone's key. After that no password is needed.")
            }
        case .command:
            Section {
                ScrollView(.horizontal) {
                    Text(model.command).font(.system(.caption, design: .monospaced)).lineLimit(1).textSelection(.enabled)
                }
                Button("Copy") { UIPasteboard.general.string = model.command }
                if takesPassword { Button("Use the password") { (step, problem) = (.password, nil) }.font(.footnote) }
            } header: {
                Text("Run this in a terminal on \(name)")
            } footer: {
                Text("It lets this phone in. Use a terminal outside sw8shop. On Windows, open it with Run as administrator.")
            }
        }
    }

    private func show(_ scroll: ScrollViewProxy) {
        withAnimation {
            switch types {
            case .host: scroll.scrollTo("host", anchor: .center)
            // The sentence stands under it.
            case .user: scroll.scrollTo("user", anchor: .top)
            case .password: scroll.scrollTo("step", anchor: .center)
            case nil: break
            }
        }
    }

    private func next(_ scroll: ScrollViewProxy) {
        // While it connects the form takes no focus.
        if step == .password, !connecting, problem == nil { types = .password }
        // What is new is there after this.
        DispatchQueue.main.async {
            withAnimation { scroll.scrollTo(connecting || problem != nil ? "news" : "step", anchor: .center) }
        }
    }

    /// For another computer or user.
    private func restart() { (step, hostKey, password, takesPassword, problem, told) = (.start, nil, "", false, nil, false) }

    private func press() {
        // A key can open the door with this press, so the user sees first what it opens.
        if step == .start, !told, sentenceEnd > min(keyboard, UIScreen.main.bounds.height) {
            (told, types) = (true, .user)
        } else {
            Task { await connect() }
        }
    }

    private func connect() async {
        connecting = true
        defer { connecting = false }
        // The keyboard would cover the answer.
        types = nil
        problem = nil
        let paired = await model.pair(
            host: mac?.host ?? host, port: mac?.port ?? model.login?.port ?? 22, user: user,
            password: step == .password ? password : "", hostKey: hostKey)
        switch paired {
        case .done: dismiss()
        case .confirm(let shown): step = .confirm(shown)
        case .password where step != .command: (step, takesPassword) = (.password, true)
        case .command where step != .command: step = .command
        case .password, .command: problem = "\(name) does not let this phone in yet. Run the command there first."
        case .failed(let why): problem = why
        }
    }
}

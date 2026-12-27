import SafariServices
import SwiftUI

/// Says who gets what the user sends. Before the first yes nothing connects, and later it shows as a sheet.
struct PrivacyView: View {
    /// One more when a later version sends something to somebody new. Then the user is asked again.
    static let version = 1
    private static let policy = URL(string: "https://sw8shop.com/privacy")!

    /// `nil`: the user has agreed already and reads it again.
    var agree: (() -> Void)?
    @Environment(\.dismiss) private var dismiss
    @AccessibilityFocusState private var atTitle: Bool
    @State private var showsPolicy = false
    @State private var showsLicences = false
    /// Text is hidden behind the button.
    @State private var goesOn = false

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                Image("Mark").resizable().scaledToFit().frame(width: 40, height: 40).accessibilityHidden(true)
                Text("What you send goes to your agents")
                    .font(.title2.bold())
                    .accessibilityAddTraits(.isHeader)
                    .accessibilityFocused($atTitle)
                part("Messages, pictures and files",
                     "They go to your own computer. From there they go to the company behind the agent you write to: "
                        + "Anthropic for Claude Code, OpenAI for Codex, Google for Antigravity. They get them under your own "
                        + "account with them.")
                part("Your voice",
                     "In a call with a Codex agent, your voice goes to OpenAI. In a call with any other agent, and when you "
                        + "dictate, your computer turns it into text, and only the text goes to the agent's company.")
                part("sw8shop", "We have no server and get nothing.")
                VStack(alignment: .leading, spacing: 0) {
                    Button("Privacy policy") { showsPolicy = true }.frame(minHeight: 44)
                    if agree == nil { Button("Licences") { showsLicences = true }.frame(minHeight: 44) }
                }
                .underline()
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(24)
        }
        .onScrollGeometryChange(for: Bool.self) { $0.visibleRect.maxY < $0.contentSize.height - 1 } action: { goesOn = $1 }
        .safeAreaInset(edge: .bottom) {
            VStack(spacing: 8) {
                Button { agree?() ?? dismiss() } label: {
                    Text(agree == nil ? "Done" : "Agree and continue")
                        .font(.headline)
                        .frame(maxWidth: .infinity, minHeight: 50)
                        .background(Palette.text, in: RoundedRectangle(cornerRadius: 12))
                        .foregroundStyle(Palette.sheet)
                }
                if agree != nil {
                    Text("Without this, the app cannot talk to your agents.")
                        .font(.footnote)
                        .foregroundStyle(Palette.muted)
                        .multilineTextAlignment(.center)
                }
            }
            .padding(.horizontal, 24)
            .padding(.vertical, 12)
            .background(Palette.sheet)
            .overlay(alignment: .top) { if goesOn { Palette.line.frame(height: 1) } }
        }
        .background(Palette.sheet)
        .foregroundStyle(Palette.text)
        .tint(Palette.text)
        .preferredColorScheme(.light)
        .onAppear { atTitle = true }
        .sheet(isPresented: $showsPolicy) { Browser(url: Self.policy).ignoresSafeArea() }
        .sheet(isPresented: $showsLicences) { LicencesView() }
    }

    private func part(_ title: String, _ text: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(.headline).accessibilityAddTraits(.isHeader)
            Text(text)
        }
    }
}

/// The texts of all code of others in this app. scripts/core.sh writes them.
private struct LicencesView: View {
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            LicenceText()
                .ignoresSafeArea(edges: .bottom)
                .background(Palette.sheet)
                .navigationTitle("Licences")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
        .tint(Palette.text)
        .preferredColorScheme(.light)
    }
}

/// SwiftUI's own text lays out all of it at once, and it is too long for that.
private struct LicenceText: UIViewRepresentable {
    func makeUIView(context: Context) -> UITextView {
        let view = UITextView()
        view.isEditable = false
        view.backgroundColor = .clear
        view.textColor = UIColor(Palette.text)
        view.font = UIFontMetrics(forTextStyle: .caption1).scaledFont(for: .monospacedSystemFont(ofSize: 12, weight: .regular))
        view.adjustsFontForContentSizeCategory = true
        view.textContainerInset = UIEdgeInsets(top: 16, left: 12, bottom: 32, right: 12)
        view.text = Bundle.main.url(forResource: "Licences", withExtension: "txt").flatMap { try? String(contentsOf: $0, encoding: .utf8) }
        return view
    }

    func updateUIView(_ view: UITextView, context: Context) {}
}

private struct Browser: UIViewControllerRepresentable {
    let url: URL

    func makeUIViewController(context: Context) -> SFSafariViewController { SFSafariViewController(url: url) }
    func updateUIViewController(_ browser: SFSafariViewController, context: Context) {}
}

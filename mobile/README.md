# sw8shop for iPhone

The phone shows the window's own page, `app/ui/host.html`, and the addon panels in WKWebViews. The Rust core
(`core/`) runs `sw8-client` from `crates/client`, the code that connects the window's page to the daemons, over the
phone's own SSH link (`core/src/link.rs`). Swift adds only what the phone needs for itself: the Add a remote sw8shop
sheet, the keys of a terminal, calls, the viewer of the chat's pictures, and iOS's own view of a PDF over the frame that
shows it in a panel (`sw8shop/Pdf.swift`), because WebKit draws only the first page in a frame.

```sh
mobile/scripts/setup.sh        # once: rustup, the iOS targets and Zig in .tools/
open mobile/sw8shop.xcodeproj  # Xcode builds core/ in its "Rust core" phase (scripts/core.sh)
mobile/scripts/testflight.sh   # archive and upload to TestFlight, for internal testers only
mobile/scripts/testflight.sh external   # a build for the open beta
```

`WebRTC/Package.swift` pins the WebRTC library by its version and checksum. Xcode downloads it at the first build.
`WebRTC/LICENSES.txt` has the texts for it and the libraries in it. A new version needs them anew: the list is
`tools_webrtc/libs/generate_licenses.py` in WebRTC, and its `DEPS` names the revisions. `scripts/core.sh` adds the texts of
the Rust crates, and the app shows all under Privacy > Licences.

The Simulator needs no Apple account. For a device or TestFlight, write `DEVELOPMENT_TEAM = ` and the id of your own team
into `Team.xcconfig` beside this file, which git ignores, and use a bundle id of your own in the project.

This folder is outside the Cargo workspace and the release scripts. `scripts/check.sh` does not build it.
Zig builds Ghostty VT for iOS only in ReleaseFast, which `scripts/core.sh` sets. The upload needs an App Store
Connect API key with the Admin role in `ASC_KEY_PATH`, `ASC_KEY_ID` and `ASC_ISSUER_ID`: xcodebuild cannot use the
Apple account of Xcode's window.

The UI tests in `UITests/Screens.swift` save screenshots to the folder in `TEST_RUNNER_SHOTS`:

- `testPair` adds a Mac that Bonjour shows. Its comment says what that Mac must do.
- `testSteps` runs the steps in `TEST_RUNNER_STEPS`, to look at a screen while it is made.

```sh
mkdir -p /tmp/shots
TEST_RUNNER_SHOTS=/tmp/shots TEST_RUNNER_STEPS='wait:3;shot:list' xcodebuild test -project mobile/sw8shop.xcodeproj -scheme sw8shop \
  -destination 'platform=iOS Simulator,name=iPhone 18 Pro' -only-testing:UITests/Screens/testSteps
```

## How the phone reaches a computer

- Over SSH to `sw8shop peer serve`, like the `Link` of `crates/peer` on the desktop. No daemon opens a port.
- The phone makes its own Ed25519 key and keeps it in its Keychain, only on this device.
- Add a remote sw8shop lists the Macs with Remote Login on, from their `_ssh._tcp` Bonjour service, or takes a typed
  host, such as the name of a Windows PC. The phone tries its key first. A computer that does not know it asks for the
  user's password once, and the phone runs `sw8shop peer allow iPhone <key>` there and does not keep the password. That
  command writes the `authorized_keys` line: with `restrict` and a forced command, the key can only run
  `sw8shop peer serve`.
- A computer that takes no password over SSH gets that command to paste in a terminal there instead. The same line works
  in sh, cmd and PowerShell.
- Before anything else goes out, the user confirms the fingerprint of the computer's host key, because
  Bonjour and DNS can name another computer. That key is pinned in `hosts.json`. Another key later stops the
  connection until the user removes the computer and adds it again.
- After `allow`, a new login with the key must work before `sw8-client` saves the computer.
- Each computer has its own SSH connection, which carries every channel of the page. One that is away shows
  why in the page and leaves the others alone. It tries again after 1 s, up to every 30 s, and at once when
  the app comes to the front or the phone changes its network.
- A computer can have several addresses, such as one at home and one on Tailscale. Each try starts at all of them, and
  the first at which the right computer answers wins.

## Where the phone differs from the window

- The keyboard opens with a terminal. While one is in view, a row of keys sends Escape, Tab, Shift-Tab, the arrows and
  Ctrl-C through `window.sw8Key`, and its last key hides and shows the keyboard.
- While the keyboard is up, the page's body has the class `typing`, and the page hides its bar. iOS's own row above
  the keyboard is off. A swipe down on the chat closes the keyboard.
- Nothing that a panel draws can lie over a PDF: while a menu is above it, the view of the PDF hides.
- A long press on a row of the list opens its menu. A path is typed where the window has a folder dialog.
- `Add a remote sw8shop` also lists the user's computers on Tailscale, as the connected computers see them.
- Notices show as iOS's own notifications, only while the app runs. There is no push.
- A call with an agent is a call of iOS (`sw8shop/Call.swift`), through LiveCommunicationKit: its call screen, Recents,
  headset and car. Its sound goes over WebRTC in the app, because iOS stops the page of a locked phone. iOS shows only
  the value of a handle, so that is PROJECT/AGENT, and the app remembers which agent it was, also after a rename. The
  Simulator has no call screen and ends each call at once.
- Panels get the width of the device.

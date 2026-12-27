#!/bin/sh
# testflight.sh [external]: archives the iOS app and uploads it to TestFlight. Without `external` Apple gives the build
# only to internal testers, for ever. An external build can go to the open beta after Apple's review.
# Xcode signs it automatically for the team in ../Team.xcconfig. That needs Xcode's signed-in Apple account, or an
# App Store Connect API key in ASC_KEY_PATH, ASC_KEY_ID and ASC_ISSUER_ID.
set -eu
case "${1:-}" in
  '') internal=true ;;
  external) internal=false ;;
  *) echo "usage: testflight.sh [external]" >&2; exit 2 ;;
esac
cd "$(dirname "$0")/.."
[ -f Team.xcconfig ] || { echo "testflight.sh: put your Apple team into mobile/Team.xcconfig, see README.md" >&2; exit 1; }
version=$(sed -n 's/^version = "\(.*\)"/\1/p' ../Cargo.toml | head -n 1)
build=$(date -u +%Y%m%d%H%M)
out=$(mktemp -d /tmp/sw8-ios-XXXXXX)
trap 'rm -rf "$out"' EXIT
set -- -allowProvisioningUpdates
if [ -n "${ASC_KEY_PATH:-}" ]; then
  set -- "$@" -authenticationKeyPath "$ASC_KEY_PATH" -authenticationKeyID "$ASC_KEY_ID" \
    -authenticationKeyIssuerID "$ASC_ISSUER_ID"
fi
# Xcode would ask the Keychain for a login to download WebRTC, and wait at a dialog.
xcodebuild -project sw8shop.xcodeproj -scheme sw8shop -configuration Release -destination generic/platform=iOS \
  -archivePath "$out/sw8shop.xcarchive" MARKETING_VERSION="$version" CURRENT_PROJECT_VERSION="$build" "$@" \
  -packageAuthorizationProvider netrc archive
cat > "$out/export.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>method</key><string>app-store-connect</string>
  <key>destination</key><string>upload</string>
  <key>signingStyle</key><string>automatic</string>
  <key>testFlightInternalTestingOnly</key><$internal/>
</dict>
</plist>
PLIST
xcodebuild -exportArchive -archivePath "$out/sw8shop.xcarchive" -exportOptionsPlist "$out/export.plist" \
  -exportPath "$out/export" "$@"
echo "Uploaded sw8shop $version ($build). TestFlight shows it after Apple has processed it."

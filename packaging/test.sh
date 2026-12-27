#!/bin/sh
# Tests the public installer of macOS and `sw8shop install` with this build, a fake earlier sw8shop, a private
# HOME and a key that exists only here. Run it after `cargo build -p sw8shop`.
set -eu
cd "$(dirname "$0")"
here=$PWD
new=${CARGO_TARGET_DIR:-$here/../target}/debug/sw8shop
[ -x "$new" ] || { echo "build sw8shop first: cargo build -p sw8shop" >&2; exit 1; }
# Short, because macOS limits a socket path.
t=$(mktemp -d /tmp/sw8-XXXXXX)
cli=$t/home/.local/bin/sw8shop
trap '"$cli" daemon stop >/dev/null 2>&1 || true; rm -rf "$t"' EXIT
unset SW8SHOP_HOME SSH_CONNECTION SW8SHOP_TERMINAL
export HOME="$t/home" COPYFILE_DISABLE=1 SW8SHOP_DISCOVERY=off
# The PATH has no folder of the real user, and a `curl` that takes the public source from the test feed.
PATH=$HOME/bin:$t/fake:/usr/bin:/bin:/usr/sbin:/sbin
mkdir -p "$HOME/bin" "$t/feed" "$t/fake" "$t/release/sw8shop.app/Contents/MacOS"
cat >"$t/fake/curl" <<F
#!/bin/sh
while [ \$# -gt 1 ]; do [ "\$1" != -o ] || out=\$2; shift; done
case "\$1" in
  https://sw8shop.com/updates/stable/*) cat "$t/feed/\${1##*/}" >"\$out" ;;
  *) echo "unexpected \$1" >&2; exit 1 ;;
esac
F
chmod +x "$t/fake/curl"
fail() { echo "FAILED: $1" >&2; exit 1; }

ssh-keygen -q -t ed25519 -N '' -f "$t/key"
ssh-keygen -q -t ed25519 -N '' -f "$t/other"
installer() { sed "s|@KEYS@|sw8shop $(cat "$t/key.pub")|" "$here/bootstrap.sh"; }
sign() { rm -f "$t/feed/SHA256SUMS.sig" && ssh-keygen -q -Y sign -f "$1" -n sw8shop-release "$t/feed/SHA256SUMS" 2>/dev/null; }
# The release: this build, and an app that nobody starts.
cp "$new" "$t/release/sw8shop"
cp /usr/bin/true "$t/release/sw8shop.app/Contents/MacOS/sw8-app"
tar -czf "$t/feed/sw8shop-1.0.0-macos-arm64.tar.gz" -C "$t/release" sw8shop
tar -czf "$t/feed/sw8shop-app-1.0.0-macos-arm64.tar.gz" -C "$t/release" sw8shop.app
echo '{"version":"1.0.0"}' >"$t/feed/release.json"
(cd "$t/feed" && shasum -a 256 -- * >"$t/sums" && mv "$t/sums" SHA256SUMS)
sign "$t/key"
version=$("$new" --version)

# earlier <whether its daemon starts>: a fake earlier sw8shop, whose daemon runs while the file `daemon` exists.
earlier() {
  cat >"$cli" <<F
#!/bin/sh
case "\$*" in
  --version) echo "sw8shop 0.0.1" ;;
  "daemon status") [ -e "$HOME/daemon" ] ;;
  "daemon stop") rm "$HOME/daemon" ;;
  "project ls") [ -e "$HOME/daemon" ] || { $1 && touch "$HOME/daemon"; } ;;
esac
F
  chmod +x "$cli"
  touch "$HOME/daemon"
}
is() { [ "$("$cli" --version)" = "$1" ] || fail "$2"; }
# The daemon reads the result of an update from the last line.
last() { [ "$(tail -1 "$t/log")" = "$1" ] || { cat "$t/log"; fail "the last line is not $1"; }; }
refused() {
  if installer | sh >"$t/log" 2>&1; then fail "accepted: $1"; fi
  grep -qF "$2" "$t/log" || { cat "$t/log"; fail "$1"; }
}

# Cut off, without a signature, with another key or with a changed file, it changes nothing.
installer | sed '$d' | sh 2>/dev/null || true
mv "$t/feed/SHA256SUMS.sig" "$t/sig"
refused "no signature" "cannot download SHA256SUMS.sig"
sign "$t/other"
refused "another key" "no valid signature"
mv "$t/sig" "$t/feed/SHA256SUMS.sig"
cp "$t/feed/release.json" "$t/json"
echo >>"$t/feed/release.json"
refused "a changed file" "not the signed file"
mv "$t/json" "$t/feed/release.json"
[ ! -e "$HOME/.local" ] || fail "a refused installer did something"

# The first install starts nothing and changes no shell profile. The next one links into the PATH.
installer | PATH=$t/fake:/usr/bin:/bin:/usr/sbin:/sbin sh >"$t/log" 2>&1 || { cat "$t/log"; fail "first install"; }
grep -q zprofile "$t/log" || { cat "$t/log"; fail "no hint for the PATH"; }
is "$version" "first install"
[ -d "$HOME/Applications/sw8shop.app" ] || fail "no app"
! "$cli" daemon status >/dev/null 2>&1 || fail "it started a daemon"
[ -z "$(find "$HOME" -maxdepth 1 -name '.z*')" ] || fail "it changed a shell profile"
[ -z "$(find "$HOME/.local/bin" -name '.sw8shop-*')" ] || fail "leftovers"
installer | sh >/dev/null
[ "$HOME/bin/sw8shop" -ef "$cli" ] || fail "not reachable by name"

# Over a running daemon it stops that one and starts the new one, also over its own.
earlier true
installer | sh >"$t/log" 2>&1
last "installed $version"
[ ! -e "$HOME/daemon" ] || fail "the earlier daemon runs"
installer | sh >"$t/log" 2>&1
last "installed $version"
"$cli" daemon status >/dev/null || fail "the new daemon does not run"
"$cli" daemon stop >/dev/null

# Over SSH the new daemon could not start, so nothing changes.
earlier true
(export SSH_CONNECTION=x; refused "an install over SSH" "over SSH, or in an agent or a terminal of sw8shop, update with: sw8shop update")
is "sw8shop 0.0.1" "an install over SSH"
[ -e "$HOME/daemon" ] || fail "an install over SSH stopped the daemon"

# When the new daemon does not start, the earlier one comes back, and the last line says why.
echo broken >"$HOME/.sw8shop/state.db"
refused "a daemon that does not start" "sw8shop: the daemon did not start: "
tail -1 "$t/log" | grep -q "^sw8shop: the daemon did not start: " || { cat "$t/log"; fail "the last line has no reason"; }
is "sw8shop 0.0.1" "rollback"
[ -e "$HOME/daemon" ] || fail "the earlier daemon does not run"
earlier false
refused "two daemons that do not start" "and the daemon is stopped: run any sw8shop command on this computer, or open the app"

# The uninstall keeps the data, and refuses in an agent and from another program than the installed one.
rm -f "$HOME/.sw8shop/state.db" "$HOME/daemon"
installer | sh >/dev/null
"$cli" project ls >/dev/null
entry=$HOME/Library/LaunchAgents/com.sw8shop.login.plist
[ "$("$cli" settings start-at-login)" = off ] || fail "start at login is on by itself"
[ "$("$cli" settings start-at-login on)" = on ] || fail "start at login"
plutil -lint -s "$entry" || fail "the entry for the login"
"$cli" daemon stop >/dev/null
for i in 0 1 2; do plutil -extract "ProgramArguments.$i" raw "$entry"; done | tr '\n' '\0' | xargs -0 env >/dev/null
"$cli" daemon status >/dev/null || fail "the entry for the login starts no daemon"
! SW8SHOP_TERMINAL=x "$cli" uninstall 2>/dev/null || fail "an uninstall in an agent"
! "$new" uninstall 2>/dev/null || fail "an uninstall by another program"
"$cli" uninstall >"$t/log" 2>&1 || { cat "$t/log"; fail "uninstall"; }
! "$new" daemon status >/dev/null 2>&1 || fail "the daemon runs after the uninstall"
for left in "$HOME/bin/sw8shop" "$cli" "$entry" "$HOME/Applications/sw8shop.app"; do
  [ ! -e "$left" ] && [ ! -L "$left" ] || fail "the uninstall left $left"
done
[ -e "$HOME/.sw8shop/state.db" ] || fail "the uninstall removed the data"
echo "installer: ok"

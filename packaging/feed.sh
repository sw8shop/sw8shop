#!/bin/sh
# For tests only: a signed update source with a key that exists only in <folder>.
#   sh packaging/feed.sh <folder> <version> <sw8shop> [<sw8shop home> [<addon folder>...]]
# <folder>/feed holds the release <version> with <sw8shop> as its command line tool and no app, so the HOME
# of the update must have no Applications/sw8shop.app. A path without spaces, for its file:// URL.
# <folder>/feed/addons/<id> lists each <addon folder> as an official addon, with the entry that <sw8shop>
# makes, and release.json names those ids.
# <folder>/allowed_signers trusts its key. With a home, it writes <home>/update/url and allowed_signers, so
# that `sw8shop update` and the addon requests of that home take this source. It reads and writes nothing else.
set -eu
folder=$1 version=$2 cli=$3 home=${4-}
shift $(($# < 4 ? $# : 4))
mkdir -p "$folder/feed/addons" "$folder/tool"
folder=$(cd "$folder" && pwd)
cp "$cli" "$folder/tool/sw8shop"
COPYFILE_DISABLE=1 tar -czf "$folder/feed/sw8shop-$version-macos-arm64.tar.gz" -C "$folder/tool" sw8shop
[ -e "$folder/key" ] || ssh-keygen -q -t ed25519 -N '' -C test -f "$folder/key"
echo "sw8shop $(cat "$folder/key.pub")" >"$folder/allowed_signers"
sign() { rm -f SHA256SUMS.sig && shasum -a 256 "$@" >SHA256SUMS && ssh-keygen -q -Y sign -f "$folder/key" -n sw8shop-release SHA256SUMS 2>/dev/null; }

addons=$folder/feed/addons
rm -f "$folder"/tool/entries-*
ids=
for addon; do
  entry=$("$cli" --json addon digest "$addon")
  field() { echo "$entry" | plutil -extract "$1" raw -o - -; }
  id=$(field id)
  mkdir -p "$addons/$id"
  rm -rf "$folder/tool/sw8shop-addon-$id" && cp -R "$addon" "$folder/tool/sw8shop-addon-$id"
  COPYFILE_DISABLE=1 tar -czf "$addons/$id/sw8shop-addon-$id-$(field version)-$(field target).tar.gz" \
    -C "$folder/tool" "sw8shop-addon-$id"
  echo "$entry" >>"$folder/tool/entries-$id"
  case " $ids " in *" $id "*) ;; *) ids="$ids $id" ;; esac
done
for id in $ids; do
  echo "{\"addons\":[$(paste -sd, - <"$folder/tool/entries-$id")]}" >"$addons/$id/addons.json"
  (cd "$addons/$id" && sign addons.json sw8shop-addon-*.tar.gz)
done
named=$(for id in $ids; do printf '"%s"\n' "$id"; done | paste -sd, -)
echo "{\"version\":\"$version\",\"protocol\":99,\"commit\":\"test\",\"addons\":[$named]}" >"$folder/feed/release.json"
(cd "$folder/feed" && sign release.json "sw8shop-$version-macos-arm64.tar.gz")
if [ -n "$home" ]; then
  mkdir -p "$home/update"
  echo "file://$folder/feed" >"$home/update/url"
  cp "$folder/allowed_signers" "$home/update/allowed_signers"
fi

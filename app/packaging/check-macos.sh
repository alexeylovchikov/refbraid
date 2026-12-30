#!/bin/sh
# Looks at the built .dmg: it opens, both architectures are inside, the signature holds, the
# version is the one expected and the program starts and draws its window.
#   sh packaging/check-macos.sh <file.dmg> [folder for the picture of the window]
set -e
cd "$(dirname "$0")/.."
dmg="$1"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
work=$(mktemp -d)
shots="${2:-$work/shots}"
mkdir -p "$work/dmg" "$work/home" "$work/tmp" "$shots"
# The .dmg is let go first: its folder must be empty before the temporary one is removed.
trap 'hdiutil detach -quiet "$work/dmg" 2>/dev/null; rmdir "$work/dmg" && rm -rf "${work:?}"' EXIT
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$work/dmg" "$dmg"
app="$work/dmg/RefBraid.app"
bin="$app/Contents/MacOS/refbraid"
archs=$(lipo -archs "$bin")
echo "Architectures: $archs"
for a in arm64 x86_64; do
  case " $archs " in *" $a "*) ;; *) echo "No $a in the program." >&2; exit 1 ;; esac
done
codesign --verify --deep --strict --verbose=2 "$app"
plutil -lint "$app/Contents/Info.plist"
inside=$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")
[ "$inside" = "$version" ] || { echo "The application says $inside, Cargo.toml says $version." >&2; exit 1; }
sips -g pixelWidth "$app/Contents/Resources/RefBraid.icns"
"$bin" --help
# With folders of its own, so the settings of this computer are neither read nor changed.
start=$(date +%s)
HOME="$work/home" XDG_CONFIG_HOME="$work/home" TMPDIR="$work/tmp" "$bin" --screenshot "$shots/macos.png"
echo "The picture took $(( $(date +%s) - start )) s (20 or more: drawn without a window)."
test -s "$shots/macos.png"

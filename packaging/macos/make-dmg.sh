#!/usr/bin/env bash
# Builds Rustich.app and the disk image you drag it out of.
#
#   bash packaging/macos/make-dmg.sh
#
# libmpv comes from Homebrew (`brew install mpv`); the bundle carries its own
# copy of it and of every library it loads, with the install names pointed at
# their neighbours, so the Mac it is installed on needs neither mpv nor
# Homebrew. MPV_LIB_DIR=/some/lib points the script at another copy.
#
# The result is dist/Rustich.app and dist/Rustich-macos-<arch>.dmg. That disk
# image's name is the one src/update.rs looks for, so it has to stay as it is.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
if [ -z "$version" ]; then
    echo "error: Cargo.toml has no version" >&2
    exit 1
fi

arch="$(uname -m)"
app="$root/dist/Rustich.app"
dmg="$root/dist/Rustich-macos-$arch.dmg"
bundle_lib="$app/Contents/MacOS"

find_libmpv() {
    local prefix=""
    if command -v brew >/dev/null 2>&1; then
        prefix="$(brew --prefix mpv 2>/dev/null || true)"
    fi
    local candidate
    for candidate in \
        "${MPV_LIB_DIR:-}/libmpv.2.dylib" \
        "${prefix:+$prefix/lib/libmpv.2.dylib}" \
        /opt/homebrew/lib/libmpv.2.dylib \
        /usr/local/lib/libmpv.2.dylib \
        /opt/local/lib/libmpv.2.dylib; do
        if [ -n "$candidate" ] && [ -f "$candidate" ]; then
            echo "$candidate"
            return 0
        fi
    done
    return 1
}

# The first of the given folders that has this library in it.
find_dylib() {
    local name="$1" dir
    shift
    for dir in "$@"; do
        if [ -n "$dir" ] && [ -f "$dir/$name" ]; then
            printf '%s/%s\n' "$(cd "$dir" && pwd -P)" "$name"
            return 0
        fi
    done
    return 1
}

echo "==> Rustich $version for macOS $arch"
cargo build --release

libmpv="$(find_libmpv || true)"
if [ -z "$libmpv" ]; then
    echo "error: libmpv.2.dylib was not found. Install it with: brew install mpv" >&2
    exit 1
fi
echo "==> libmpv: $libmpv"
mpv_version=""
if command -v brew >/dev/null 2>&1; then
    mpv_version="$(brew list --versions mpv 2>/dev/null | awk '{print $2}')"
fi

rm -rf "$app" "$dmg"
mkdir -p "$bundle_lib" "$app/Contents/Resources"

cp target/release/rustich "$bundle_lib/Rustich"
chmod 755 "$bundle_lib/Rustich"
cp assets/icon.icns "$app/Contents/Resources/AppIcon.icns"
cp assets/FontAwesome-LICENSE.txt "$app/Contents/Resources/FontAwesome-LICENSE.txt"

# --- libmpv and everything it loads -----------------------------------------
# A Homebrew libmpv points at /opt/homebrew/... for each library it needs, and
# those point at theirs in turn. Copying the library alone would leave a bundle
# that works on this Mac and on no other. Each one is copied next to the
# executable and pointed at its neighbour instead: that is the folder the app
# looks in first, and @loader_path is where the library doing the loading is.
sources=""
copied=" "
copied_name=""

copy_dylib() {
    local source="$1"
    local real base dep resolved dep_name
    real="$(cd "$(dirname "$source")" && pwd -P)/$(basename "$source")"
    base="$(basename "$real")"
    copied_name="$base"

    case "$copied" in
        *" $base "*) return 0 ;;
    esac
    copied="$copied$base "
    sources="$sources $real"

    cp -p "$real" "$bundle_lib/$base"
    chmod u+w "$bundle_lib/$base"
    install_name_tool -id "@loader_path/$base" "$bundle_lib/$base"

    while IFS= read -r dep; do
        [ -n "$dep" ] || continue
        case "$dep" in
            # The system's own libraries are on every Mac, and are not ours to
            # copy.
            /usr/lib/* | /System/* | /Library/Apple/*) continue ;;
            @loader_path/*) continue ;;
        esac

        case "$dep" in
            @rpath/*)
                resolved="$(find_dylib "$(basename "$dep")" \
                    "$(dirname "$real")" \
                    "$(dirname "$(dirname "$real")")/lib" \
                    /opt/homebrew/lib /usr/local/lib || true)"
                ;;
            *)
                resolved="$dep"
                ;;
        esac

        if [ -z "${resolved:-}" ] || [ ! -f "$resolved" ]; then
            echo "error: $(basename "$real") needs $dep, which was not found" >&2
            exit 1
        fi

        copy_dylib "$resolved"
        dep_name="$copied_name"
        install_name_tool -change "$dep" "@loader_path/$dep_name" "$bundle_lib/$base"
    done < <(otool -L "$real" | tail -n +2 | awk '{print $1}')

    codesign --force --sign - "$bundle_lib/$base" >/dev/null
    copied_name="$base"
}

copy_dylib "$libmpv"
echo "==> $(printf '%s' "$copied" | wc -w | tr -d ' ') libraries are in the bundle"

# What the bundle actually needs. A Homebrew library is built for the macOS it
# was bottled or built on, and dyld refuses to load one whose minimum is newer
# than the system: saying 11.0 because the Rust binary is would promise a launch
# that fails before the window opens. The newest requirement wins.
minos_of() {
    # awk stops at the first match, which can close the pipe on otool before
    # it finishes writing; under pipefail that would end the whole script, so
    # otool's own exit is not the function's.
    { otool -l "$1" 2>/dev/null || true; } | awk '
        /LC_BUILD_VERSION/ { build = 1; next }
        build && /minos/ { print $2; exit }
        /LC_VERSION_MIN_MACOSX/ { old = 1; next }
        old && /version/ { print $2; exit }
    '
}
min_macos="11.0"
for file in "$bundle_lib"/*; do
    required="$(minos_of "$file")"
    if [ -n "$required" ]; then
        min_macos="$(printf '%s\n%s\n' "$min_macos" "$required" | sort -V | tail -1)"
    fi
done

# A Homebrew library can name a minimum newer than the macOS it is installed on
# (it follows the SDK rather than the system), and LaunchServices compares this
# string strictly: the app is refused before it starts, even though dyld loads
# the same library happily. The bundle cannot claim to need a newer macOS than
# the one that built it, so a higher figure is brought back to this system.
os_version="$(sw_vers -productVersion)"
if [ "${min_macos%%.*}" -gt "${os_version%%.*}" ]; then
    echo "error: a copied library needs macOS $min_macos; this Mac is $os_version." >&2
    echo "       Build on a Mac at least that new, or the app cannot load it." >&2
    exit 1
fi
if [ "$(printf '%s\n%s\n' "$min_macos" "$os_version" | sort -V | tail -1)" = "$min_macos" ] \
    && [ "$min_macos" != "$os_version" ]; then
    echo "==> a library asks for $min_macos, newer than this Mac's $os_version; using $os_version"
    min_macos="$os_version"
fi
echo "==> requires macOS $min_macos or newer"

sed -e "s/__VERSION__/$version/g" -e "s/__MIN_MACOS__/$min_macos/g" \
    packaging/macos/Info.plist > "$app/Contents/Info.plist"

# Homebrew keeps each formula's licence files beside its Cellar, and a GPL
# library that travels in a bundle travels with its licence.
license_root="$app/Contents/Resources/licenses"
for source in $sources; do
    case "$source" in
        */Cellar/*/*/*)
            formula="$(printf '%s' "$source" | sed -E 's#.*/Cellar/([^/]+)/.*#\1#')"
            stage="$(printf '%s' "$source" | sed -E 's#(.*/Cellar/[^/]+/[^/]+)/.*#\1#')"
            if [ -d "$stage" ] && [ ! -d "$license_root/$formula" ]; then
                mkdir -p "$license_root/$formula"
                find "$stage" -maxdepth 1 -type f \
                    \( -iname 'COPYING*' -o -iname 'LICENSE*' -o -iname 'NOTICE*' -o -iname 'COPYRIGHT*' \) \
                    -exec cp {} "$license_root/$formula/" \;
            fi
            ;;
    esac
done
if [ -d "$license_root" ]; then
    find "$license_root" -type d -empty -delete 2>/dev/null || true
fi
if [ -d "$license_root" ] && [ -z "$(ls -A "$license_root")" ]; then
    rmdir "$license_root"
fi

{
    echo "Rustich $version"
    echo
    echo "Rustich is MIT licensed. It has no decoder of its own: the picture is"
    echo "decoded by libmpv, and libmpv loads the libraries listed below. They are"
    echo "copied into this bundle from Homebrew, so the app runs on a Mac that has"
    echo "neither Homebrew nor mpv installed."
    echo
    echo "mpv / libmpv${mpv_version:+ $mpv_version} — GPL-2.0-or-later (LGPL-2.1-or-later builds exist)"
    echo "  https://mpv.io   source: https://github.com/mpv-player/mpv"
    echo "FFmpeg — LGPL-2.1-or-later, or GPL where a GPL-only part is built in"
    echo "  https://ffmpeg.org   source: https://github.com/FFmpeg/FFmpeg"
    echo "libass — ISC"
    echo "  https://github.com/libass/libass"
    echo "libplacebo — LGPL-2.1-or-later"
    echo "  https://github.com/haasn/libplacebo"
    echo
    echo "The licence text Homebrew installs with each formula is in"
    echo "Contents/Resources/licenses/<formula>/; the projects above name theirs at"
    echo "the links."
    echo
    echo "Bundled libraries:"
    for name in $copied; do
        echo "  $name"
    done
} > "$app/Contents/Resources/THIRD-PARTY.txt"

# --- sign and pack ----------------------------------------------------------
# Ad hoc, because there is no developer certificate here: enough for macOS to
# run the app, not enough to skip Gatekeeper's first-launch question on a Mac
# that downloaded it.
xattr -cr "$app"
codesign --force --sign - "$bundle_lib/Rustich" >/dev/null
codesign --force --sign - "$app" >/dev/null
codesign --verify --deep --strict "$app"
echo "==> signed ad hoc; bundle verified"

stage="$(mktemp -d "${TMPDIR:-/tmp}/rustich-dmg.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
cp -R "$app" "$stage/Rustich.app"
ln -s /Applications "$stage/Applications"

hdiutil create -quiet -volname "Rustich" -srcfolder "$stage" -ov -format UDZO "$dmg"
hdiutil verify "$dmg" >/dev/null

echo "==> $app"
echo "==> $dmg ($(du -h "$dmg" | cut -f1))"

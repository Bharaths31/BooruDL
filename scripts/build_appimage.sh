#!/usr/bin/env bash
# Builds dist/BooruDL-x86_64.AppImage.
#
#   scripts/build_appimage.sh               build the AppImage
#   APPDIR_ONLY=1 scripts/build_appimage.sh only assemble dist/BooruDL.AppDir
#
# appimagetool is taken from $APPIMAGETOOL, else from PATH, else downloaded
# once into ~/.cache/booru-dl-build/. Set APPIMAGETOOL_SHA256 to check the
# download. File times are pinned to SOURCE_DATE_EPOCH (default: the
# modification time of Cargo.lock) so repeated builds of the same source
# give the same image.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

ARCH="x86_64"
OUT="${OUT:-$ROOT/dist}"
APPDIR="$OUT/BooruDL.AppDir"
IMAGE="$OUT/BooruDL-$ARCH.AppImage"
TOOL_URL="${APPIMAGETOOL_URL:-https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-$ARCH.AppImage}"
TOOL_CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/booru-dl-build/appimagetool-$ARCH.AppImage"

export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(stat -c %Y Cargo.lock)}"

echo "==> cargo build --release"
cargo build --release --locked

BIN="target/release/booru-dl"
if command -v strip >/dev/null; then
    strip --strip-all "$BIN"
fi

# Portability guard: TLS must be compiled in, never taken from the system.
if ldd "$BIN" | grep -Eq 'lib(crypto|ssl)'; then
    echo "error: $BIN links a system TLS library:" >&2
    ldd "$BIN" | grep -E 'lib(crypto|ssl)' >&2
    exit 1
fi

echo "==> assembling $APPDIR"
rm -rf "$APPDIR"
install -Dm755 "$BIN" "$APPDIR/usr/bin/booru-dl"
install -Dm755 packaging/AppRun "$APPDIR/AppRun"
install -Dm644 packaging/booru-dl.desktop "$APPDIR/booru-dl.desktop"
install -Dm644 packaging/booru-dl.desktop "$APPDIR/usr/share/applications/booru-dl.desktop"
install -Dm644 packaging/booru-dl.svg "$APPDIR/booru-dl.svg"
install -Dm644 packaging/booru-dl.svg "$APPDIR/usr/share/icons/hicolor/scalable/apps/booru-dl.svg"
ln -s booru-dl.svg "$APPDIR/.DirIcon"
find "$APPDIR" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +

if command -v desktop-file-validate >/dev/null; then
    desktop-file-validate "$APPDIR/booru-dl.desktop"
fi

if [ -n "${APPDIR_ONLY:-}" ]; then
    echo "==> AppDir ready: $APPDIR (run $APPDIR/AppRun to try it)"
    exit 0
fi

TOOL="${APPIMAGETOOL:-$(command -v appimagetool || true)}"
if [ -z "$TOOL" ]; then
    TOOL="$TOOL_CACHE"
    if [ ! -x "$TOOL" ]; then
        echo "==> downloading appimagetool from $TOOL_URL"
        mkdir -p "$(dirname "$TOOL")"
        curl -fL --retry 3 -o "$TOOL.tmp" "$TOOL_URL"
        if [ -n "${APPIMAGETOOL_SHA256:-}" ]; then
            echo "$APPIMAGETOOL_SHA256  $TOOL.tmp" | sha256sum -c -
        fi
        chmod +x "$TOOL.tmp"
        mv "$TOOL.tmp" "$TOOL"
    fi
fi

if [ ! -x "$TOOL" ]; then
    echo "error: $TOOL is not executable; run: chmod +x $TOOL" >&2
    exit 1
fi
echo "==> $TOOL"
rm -f "$IMAGE"
# Extract-and-run lets appimagetool (itself an AppImage) work without FUSE.
APPIMAGE_EXTRACT_AND_RUN=1 ARCH="$ARCH" "$TOOL" --no-appstream "$APPDIR" "$IMAGE"

echo "==> built $IMAGE"
sha256sum "$IMAGE"

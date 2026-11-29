#!/bin/sh
# Builds target/appimage/lmux-<version>-x86_64.AppImage from a release build.
#
# Packaging uses linuxdeploy, which you download yourself:
#   https://github.com/linuxdeploy/linuxdeploy/releases
# Pass its path in LINUXDEPLOY, or put it on PATH as `linuxdeploy`.
set -eu

cd "$(dirname "$0")/.."
arch=$(uname -m)
if [ "$arch" != x86_64 ]; then
    echo "appimage.sh: only x86_64 is set up (found $arch)" >&2
    exit 1
fi

tool=${LINUXDEPLOY:-$(command -v linuxdeploy || true)}
if [ -z "$tool" ] || [ ! -x "$tool" ]; then
    echo "appimage.sh: linuxdeploy not found; set LINUXDEPLOY to an executable copy" >&2
    exit 1
fi
tool=$(readlink -f "$tool")

cargo build --release --locked

version=${LMUX_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)}
out=$PWD/target/appimage
appdir=$out/AppDir
rm -rf "$appdir"
mkdir -p "$out"

# No arguments opens the app; anything else is a CLI command.
cat >"$out/AppRun" <<'RUN'
#!/bin/sh
APPDIR=${APPDIR:-$(dirname "$(readlink -f "$0")")}
export APPDIR
exec "$APPDIR/usr/bin/lmux" "$@"
RUN
chmod +x "$out/AppRun"

# linuxdeploy's own strip cannot read newer system libraries; the binaries are
# already stripped by the release profile. Extract-and-run avoids needing FUSE.
cd "$out"
NO_STRIP=1 APPIMAGE_EXTRACT_AND_RUN=1 ARCH=$arch \
    LDAI_OUTPUT="lmux-$version-$arch.AppImage" LINUXDEPLOY_OUTPUT_VERSION="$version" \
    "$tool" --appdir "$appdir" \
    --executable ../release/lmux-app \
    --executable ../release/lmux \
    --executable ../release/lmuxd \
    --desktop-file ../../dist/lmux.desktop \
    --icon-file ../../dist/lmux.svg \
    --custom-apprun AppRun \
    --output appimage

echo "Built $out/lmux-$version-$arch.AppImage"

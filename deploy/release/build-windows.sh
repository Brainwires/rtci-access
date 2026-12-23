#!/usr/bin/env bash
# Build + package + publish the RTCI Access / ReachMyDevice Windows (x86_64) host release artifacts.
#
# Runs in Git Bash / MSYS2 on a Windows host (or GitHub Actions `windows-latest`).
# Produces, in ./dist:
#   - zip archive:   rmd-<version>-windows-x86_64.zip  (contains bin/rtci-accessd.exe + bin/rmdd.exe)
#   - raw binaries:  rtci-accessd-windows-x86_64.exe, rmdd-windows-x86_64.exe
#   - installer:     install.ps1
#   - SHA256SUMS-windows-x86_64 + .minisig for every artifact
# then creates/updates the GitHub Release v<version> and uploads them all.
#
# Usage:
#   deploy/release/build-windows.sh [VERSION]
#   RMD_NO_UPLOAD=1 deploy/release/build-windows.sh   # build only, no gh upload

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

ARCH="${RMD_WIN_ARCH:-x86_64}"
case "$ARCH" in
  x86_64|amd64) ARCH="x86_64"; TARGET="${RMD_WIN_TARGET:-x86_64-pc-windows-msvc}" ;;
  arm64|aarch64) ARCH="arm64"; TARGET="${RMD_WIN_TARGET:-aarch64-pc-windows-msvc}" ;;
  *) die "unsupported RMD_WIN_ARCH: $ARCH (use x86_64 or arm64)" ;;
esac
VERSION="$(resolve_version "${1:-}")"

log "RTCI Access Windows release build — version $VERSION, target $TARGET"
cd "$REPO_ROOT"
require_cmd cargo "install Rust via rustup"

reset_dist

# --- 1. Compile ------------------------------------------------------------
log "Building release host binary (rmd-host -> rtci-accessd.exe) for $TARGET"
rustup target add "$TARGET" >/dev/null 2>&1 || true
cargo build --release --locked --target "$TARGET" -p rmd-host

BINDIR="target/$TARGET/release"
HOST_EXE="$BINDIR/rtci-accessd.exe"
[[ -f "$HOST_EXE" ]] || die "missing built binary: $HOST_EXE"

# --- 2. Raw binaries + installer -------------------------------------------
cp "$HOST_EXE" "$DIST_DIR/rtci-accessd-windows-$ARCH.exe"
cp "$HOST_EXE" "$DIST_DIR/rmdd-windows-$ARCH.exe"
cp "$REL_DIR/install.ps1" "$DIST_DIR/install.ps1"

# --- 3. Zip archive (expected by install.ps1) ------------------------------
STAGE="$(mktemp -d)"
PKG="rmd-$VERSION-windows-$ARCH"
mkdir -p "$STAGE/$PKG/bin"
cp "$HOST_EXE" "$STAGE/$PKG/bin/rtci-accessd.exe"
cp "$HOST_EXE" "$STAGE/$PKG/bin/rmdd.exe"
for f in README.md LICENSE NOTICE CHANGELOG.md; do
  [[ -f "$f" ]] || die "missing $f (must ship in the archive)"
  cp "$f" "$STAGE/$PKG/"
done

ZIP_OUT="$DIST_DIR/$PKG.zip"
if command -v zip >/dev/null 2>&1; then
  ( cd "$STAGE" && zip -qr "$ZIP_OUT" "$PKG" )
elif command -v powershell.exe >/dev/null 2>&1; then
  powershell.exe -NoProfile -Command "Compress-Archive -Path '$STAGE\\$PKG' -DestinationPath '$ZIP_OUT' -Force"
elif command -v pwsh >/dev/null 2>&1; then
  pwsh -NoProfile -Command "Compress-Archive -Path '$STAGE/$PKG' -DestinationPath '$ZIP_OUT' -Force"
else
  python3 -c '
import pathlib, sys, zipfile
root = pathlib.Path(sys.argv[1])
out = pathlib.Path(sys.argv[2])
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as zf:
    for p in sorted(root.rglob("*")):
        if p.is_file():
            zf.write(p, p.relative_to(root.parent))
' "$STAGE/$PKG" "$ZIP_OUT"
fi
rm -rf "$STAGE"
log "Zip archive: $PKG.zip"

# --- 4. Sign + checksum + publish ------------------------------------------
sign_all
write_checksums "SHA256SUMS-windows-$ARCH"
log "Artifacts in $DIST_DIR:"; ls -la "$DIST_DIR"

publish_release "$VERSION"
log "Done: RTCI Access $VERSION (windows-$ARCH)"

#!/usr/bin/env bash
# Build + package + publish the RTCI Access / ReachMyDevice macOS release artifacts.
#
# Run on a Mac (Apple Silicon or Intel). Linux CANNOT produce these — a real .app
# and .dmg need macOS tooling. Produces, in ./dist:
#   - raw binaries:  rtci-accessd-macos-<arch>, rtci-access-macos-<arch>
#                    (plus legacy rmdd-macos-<arch>, rmd-macos-<arch> aliases)
#   - tarball:       rmd-<version>-macos-<arch>.tar.gz  (bin/rtci-accessd, bin/rtci-access + rmdd/rmd symlinks)
#   - app + dmg:     ReachMyDevice-<version>-<arch>.dmg (contains "ReachMyDevice Viewer.app")
#   - SHA256SUMS-macos-<arch> + a .minisig for every artifact
# then creates/updates the GitHub Release v<version> and uploads them.
#
# Apple code signing: every binary, the .app and the .dmg are signed with a
# "Developer ID Application" identity from the keychain (hardened runtime, secure
# timestamp, a stable identifier per program), so macOS keeps a user's Local Network,
# Accessibility and Screen Recording grants across upgrades (an ad-hoc signature
# changes every build, and macOS then treats each release as a new app).
#   RMD_CODESIGN_IDENTITY  the identity (default: the first "Developer ID Application")
#   RMD_NO_CODESIGN=1      skip Apple signing (artifacts ad-hoc signed, as before)
#   RMD_NOTARY_PROFILE     a notarytool keychain profile (`xcrun notarytool
#                          store-credentials <name>`); when set, the .dmg and the
#                          binaries are notarized and the .dmg stapled
#
# Usage:
#   deploy/release/build-macos.sh [VERSION]
#   RMD_NO_UPLOAD=1 deploy/release/build-macos.sh   # build only, no gh upload

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

[[ "$(uname -s)" == "Darwin" ]] || die "build-macos.sh must run on macOS"

# Default to the arch this Mac can build AND run (tested). Apple Silicon ->
# arm64; Intel -> x86_64. Override with RMD_MAC_ARCH=arm64|x86_64 to
# cross-build the other arch (produces a binary you cannot run/test here).
if [[ -n "${RMD_MAC_ARCH:-}" ]]; then
  ARCH="$RMD_MAC_ARCH"
elif [[ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" == "1" ]]; then
  ARCH="arm64"
else
  ARCH="x86_64"
fi
case "$ARCH" in
  arm64)  TARGET="aarch64-apple-darwin" ;;
  x86_64) TARGET="x86_64-apple-darwin" ;;
  *) die "unsupported RMD_MAC_ARCH: $ARCH (use arm64 or x86_64)" ;;
esac
VERSION="$(resolve_version "${1:-}")"
BINS=(rmd-host rmd-viewer)   # cargo package names
# Cargo [[bin]] output name produced in target/<triple>/release/.
cargobin() { case "$1" in rmd-host) echo rtci-accessd ;; rmd-viewer) echo rtci-access ;; *) echo "$1" ;; esac; }
# Legacy Unix-style CLI alias kept for installer & user script compatibility.
binname() { case "$1" in rmd-host) echo rmdd ;; rmd-viewer) echo rmd ;; *) echo "$1" ;; esac; }

log "ReachMyDevice macOS release build — version $VERSION, target $TARGET"
cd "$REPO_ROOT"
require_cmd cargo "install Rust via rustup"
# protoc is no longer needed — the protocol crate compiles its schema with the
# pure-Rust `protox` at build time.
require_cmd hdiutil "part of macOS"

reset_dist

# --- 1. Compile ------------------------------------------------------------
log "Building release binaries (${BINS[*]}) for $TARGET"
# Ensure the target toolchain is present — this is what lets one Mac cross-build
# the *other* arch (the Apple SDK ships both x86_64 and arm64 slices).
rustup target add "$TARGET" >/dev/null 2>&1 || true
PKGARGS=(); for b in "${BINS[@]}"; do PKGARGS+=(-p "$b"); done
# --locked: the lockfile is the release (a resolver change must be a commit).
cargo build --release --locked --target "$TARGET" "${PKGARGS[@]}"
BINDIR="target/$TARGET/release"

# --- 1b. Apple code signing -------------------------------------------------
CODESIGN_ID=""
if [[ -z "${RMD_NO_CODESIGN:-}" ]]; then
  CODESIGN_ID="${RMD_CODESIGN_IDENTITY:-$(security find-identity -v -p codesigning 2>/dev/null \
    | sed -nE 's/.*"(Developer ID Application: [^"]+)".*/\1/p' | head -1)}"
  [[ -n "$CODESIGN_ID" ]] || warn "no Developer ID Application identity — artifacts stay ad-hoc signed"
fi
# apple_sign <path> <identifier> [entitlements]
apple_sign() {
  [[ -n "$CODESIGN_ID" ]] || return 0
  local args=(--force --options runtime --timestamp --identifier "$2" --sign "$CODESIGN_ID")
  [[ -n "${3:-}" ]] && args+=(--entitlements "$3")
  codesign "${args[@]}" "$1" || die "codesign failed: $1"
  codesign --verify --strict --verbose=1 "$1" || die "signature does not verify: $1"
}
if [[ -n "$CODESIGN_ID" ]]; then
  log "Signing with: $CODESIGN_ID"
  apple_sign "$BINDIR/rtci-accessd" dev.reachmy.rmdd "$REL_DIR/rmdd.entitlements"
  apple_sign "$BINDIR/rtci-access" dev.reachmy.rmd
fi

# --- 2. Raw binaries -------------------------------------------------------
for b in "${BINS[@]}"; do
  cb="$(cargobin "$b")"
  bn="$(binname "$b")"
  [[ -x "$BINDIR/$cb" ]] || die "missing built binary: $BINDIR/$cb"
  cp "$BINDIR/$cb" "$DIST_DIR/$bn-macos-$ARCH"
  [[ "$cb" != "$bn" ]] && cp "$BINDIR/$cb" "$DIST_DIR/$cb-macos-$ARCH"
done

# --- 3. Tarball ------------------------------------------------------------
STAGE="$(mktemp -d)"
PKG="rmd-$VERSION-macos-$ARCH"
mkdir -p "$STAGE/$PKG/bin"
for b in "${BINS[@]}"; do
  cb="$(cargobin "$b")"
  bn="$(binname "$b")"
  install -m 0755 "$BINDIR/$cb" "$STAGE/$PKG/bin/$cb"
  [[ "$cb" != "$bn" ]] && ln -sf "$cb" "$STAGE/$PKG/bin/$bn"
done
install -m 0755 deploy/install-host.sh "$STAGE/$PKG/install-host.sh"
# The licence travels with the binaries (Elastic-2.0: LICENSE + NOTICE); a
# missing file is a broken release, not a warning (readiness audit 1.12).
for f in README.md LICENSE NOTICE CHANGELOG.md; do
  [[ -f "$f" ]] || die "missing $f (must ship in the tarball)"
  cp "$f" "$STAGE/$PKG/"
done
tar -C "$STAGE" -czf "$DIST_DIR/$PKG.tar.gz" "$PKG"
rm -rf "$STAGE"
log "Tarball: $PKG.tar.gz"

# --- 4. Viewer .app bundle -------------------------------------------------
APPNAME="ReachMyDevice Viewer"
APPDIR="$(mktemp -d)/$APPNAME.app"
mkdir -p "$APPDIR/Contents/MacOS" "$APPDIR/Contents/Resources"
install -m 0755 "$BINDIR/rtci-access" "$APPDIR/Contents/MacOS/rtci-access"
ln -sf rtci-access "$APPDIR/Contents/MacOS/rmd"

ICON_TAG=""
if [[ -f "$REL_DIR/assets/ReachMyDevice.icns" ]]; then
  cp "$REL_DIR/assets/ReachMyDevice.icns" "$APPDIR/Contents/Resources/ReachMyDevice.icns"
  ICON_TAG='<key>CFBundleIconFile</key><string>ReachMyDevice</string>'
fi

cat > "$APPDIR/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>ReachMyDevice Viewer</string>
  <key>CFBundleDisplayName</key><string>ReachMyDevice Viewer</string>
  <key>CFBundleIdentifier</key><string>dev.reachmy.viewer</string>
  <key>CFBundleExecutable</key><string>rtci-access</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  $ICON_TAG
</dict>
</plist>
PLIST
# The bundle signature seals Info.plist and the executable (re-signed as the bundle).
apple_sign "$APPDIR" dev.reachmy.viewer

# --- 5. DMG ----------------------------------------------------------------
DMGROOT="$(mktemp -d)"
cp -R "$APPDIR" "$DMGROOT/"
ln -s /Applications "$DMGROOT/Applications"
DMG="$DIST_DIR/ReachMyDevice-$VERSION-$ARCH.dmg"
log "Building DMG"
hdiutil create -volname "ReachMyDevice $VERSION" -srcfolder "$DMGROOT" \
  -ov -format UDZO "$DMG" >/dev/null
rm -rf "$DMGROOT" "$(dirname "$APPDIR")"
apple_sign "$DMG" "dev.reachmy.viewer.dmg"

# --- 5b. Notarization (optional) ---------------------------------------------
if [[ -n "$CODESIGN_ID" && -n "${RMD_NOTARY_PROFILE:-}" ]]; then
  log "Notarizing the .dmg"
  xcrun notarytool submit "$DMG" --keychain-profile "$RMD_NOTARY_PROFILE" --wait \
    || die "notarization of the .dmg failed"
  xcrun stapler staple "$DMG" || die "stapling the .dmg failed"
  # A bare binary cannot be stapled; notarizing it lets Gatekeeper's online check pass.
  NDIR="$(mktemp -d)"
  NZIP="$NDIR/rmd-binaries.zip"
  ditto -c -k --keepParent "$BINDIR/rtci-accessd" "$NZIP"
  ditto -c -k "$BINDIR/rtci-access" "$NZIP.rmd.zip"
  xcrun notarytool submit "$NZIP" --keychain-profile "$RMD_NOTARY_PROFILE" --wait \
    || die "notarization of rtci-accessd failed"
  xcrun notarytool submit "$NZIP.rmd.zip" --keychain-profile "$RMD_NOTARY_PROFILE" --wait \
    || die "notarization of rtci-access failed"
  rm -rf "$NDIR"
elif [[ -n "$CODESIGN_ID" ]]; then
  warn "RMD_NOTARY_PROFILE not set — signed but not notarized (a downloaded .dmg still meets Gatekeeper's warning)"
fi

# --- 6. Optional SBOM ------------------------------------------------------
if command -v cargo-cyclonedx >/dev/null 2>&1; then
  cargo cyclonedx --format json --all --override-filename "$DIST_DIR/rmd-sbom-macos-$ARCH" \
    >/dev/null 2>&1 || warn "SBOM generation failed (skipping)"
fi

# --- 7. Sign + checksum + publish -----------------------------------------
sign_all
write_checksums "SHA256SUMS-macos-$ARCH"
log "Artifacts in $DIST_DIR:"; ls -la "$DIST_DIR"

publish_release "$VERSION"
log "Done: ReachMyDevice $VERSION (macos-$ARCH)"

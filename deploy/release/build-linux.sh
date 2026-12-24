#!/usr/bin/env bash
# Build + package + publish the RTCI Access / ReachMyDevice Linux release artifacts.
#
# Runs locally on a Linux build host (e.g. biscuits), triggered by bd-webhook on
# a version-tag push. Produces, in ./dist:
#   - raw binaries:      rtci-accessd-linux-<arch>, rtci-access-linux-<arch>,
#                        rtci-access-rendezvous-linux-<arch>
#                        (plus legacy rmdd-linux-<arch>, rmd-linux-<arch>,
#                        rmd-rendezvous-linux-<arch> compatibility aliases)
#   - tarball:           rmd-<version>-linux-<arch>.tar.gz  (bin/rtci-access* + rmdd/rmd symlinks)
#   - Debian packages:   rmd-host_<version>_<deb-arch>.deb, rmd-rendezvous_..._<deb-arch>.deb
#   - SHA256SUMS-linux-<arch> + a .minisig for every artifact
# then creates/updates the GitHub Release v<version> and uploads them all.
#
# Usage:
#   deploy/release/build-linux.sh [VERSION]        # VERSION defaults to workspace version
#   RMD_NO_UPLOAD=1 deploy/release/build-linux.sh   # build only, no gh upload
#
# Build deps (Debian/Ubuntu): rustup toolchain, nasm (rav1e/rav1d SIMD),
# pkg-config, libx11-dev libxext-dev libxtst-dev libxdamage-dev libxcb1-dev
# libxkbcommon-dev libwayland-dev. No protobuf-compiler (protox is pure Rust).
# cargo-deb is auto-installed if missing.

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

# Build for the host's arch by default (biscuits=x86_64, an Orange Pi/RPi=arm64);
# override with RMD_LINUX_ARCH=x86_64|arm64. For a portable arm64 binary that also
# runs on Raspberry Pi OS, run this inside a Debian *bookworm* arm64 environment
# (older glibc) rather than a bleeding-edge distro.
ARCH="${RMD_LINUX_ARCH:-$(uname -m)}"
case "$ARCH" in
  x86_64|amd64)  ARCH="x86_64"; TARGET="x86_64-unknown-linux-gnu" ;;
  aarch64|arm64) ARCH="arm64";  TARGET="aarch64-unknown-linux-gnu" ;;
  *) echo "unsupported linux arch: $ARCH (use x86_64 or arm64)" >&2; exit 1 ;;
esac
VERSION="$(resolve_version "${1:-}")"
BINS=(rmd-host rmd-viewer rmd-rendezvous)   # cargo package names
# Cargo [[bin]] output name produced in target/<triple>/release/.
cargobin() {
  case "$1" in
    rmd-host) echo rtci-accessd ;;
    rmd-viewer) echo rtci-access ;;
    rmd-rendezvous) echo rtci-access-rendezvous ;;
    *) echo "$1" ;;
  esac
}
# Legacy Unix-style CLI alias kept for installer & user script compatibility.
binname() { case "$1" in rmd-host) echo rmdd ;; rmd-viewer) echo rmd ;; *) echo "$1" ;; esac; }

log "ReachMyDevice Linux release build — version $VERSION, target $TARGET"
cd "$REPO_ROOT"
require_cmd cargo "install Rust via rustup"
# protoc is no longer needed — the protocol crate compiles its schema with the
# pure-Rust `protox` at build time.

reset_dist

# --- 1. Compile ------------------------------------------------------------
# Cross-compile to a foreign arch with `cross` (Docker; see Cross.toml), which
# pulls in the :arch dev libs; build natively with cargo otherwise.
BUILDER="cargo"
case "$(uname -m)-$ARCH" in
  x86_64-arm64|amd64-arm64|aarch64-x86_64) BUILDER="cross" ;;
esac
if [[ "$BUILDER" == cross ]]; then
  require_cmd cross "cargo install cross  (needs Docker)"
  log "Cross-compiling to $TARGET with cross"
else
  log "Building natively for $TARGET"
fi
log "Release binaries (${BINS[*]})"
PKGARGS=(); for b in "${BINS[@]}"; do PKGARGS+=(-p "$b"); done
# --locked: the lockfile is the release (a resolver change must be a commit).
"$BUILDER" build --release --locked --target "$TARGET" "${PKGARGS[@]}"

BINDIR="target/$TARGET/release"

# --- 2. Raw binaries -------------------------------------------------------
for b in "${BINS[@]}"; do
  cb="$(cargobin "$b")"
  bn="$(binname "$b")"
  [[ -x "$BINDIR/$cb" ]] || die "missing built binary: $BINDIR/$cb"
  cp "$BINDIR/$cb" "$DIST_DIR/$bn-linux-$ARCH"
  [[ "$cb" != "$bn" ]] && cp "$BINDIR/$cb" "$DIST_DIR/$cb-linux-$ARCH"
done

# --- 3. Tarball ------------------------------------------------------------
STAGE="$(mktemp -d)"
PKG="rmd-$VERSION-linux-$ARCH"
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

# --- 4. Debian packages ----------------------------------------------------
if ! command -v cargo-deb >/dev/null 2>&1; then
  log "Installing cargo-deb"
  cargo install cargo-deb --locked
fi
# When cross-compiling, the host `strip` can't strip the foreign binary, so
# cargo-deb aborts — skip stripping for cross builds (the binary is already
# unstripped from the cross toolchain; a slightly larger .deb is fine).
DEB_ARGS=()
[[ "$BUILDER" == cross ]] && DEB_ARGS+=(--no-strip)
for pkg in rmd-host rmd-rendezvous; do
  log "Building .deb for $pkg"
  # --no-build: reuse the release binaries we just compiled.
  cargo deb -p "$pkg" --no-build --target "$TARGET" "${DEB_ARGS[@]}" --output "$DIST_DIR/" \
    || warn "cargo deb failed for $pkg (skipping)"
done

# --- 5. Optional SBOM ------------------------------------------------------
if command -v cargo-cyclonedx >/dev/null 2>&1; then
  cargo cyclonedx --format json --all --override-filename "$DIST_DIR/rmd-sbom-linux-$ARCH" \
    >/dev/null 2>&1 || warn "SBOM generation failed (skipping)"
fi

# --- 6. Sign + checksum + publish -----------------------------------------
sign_all
write_checksums "SHA256SUMS-linux-$ARCH"
log "Artifacts in $DIST_DIR:"; ls -la "$DIST_DIR"

publish_release "$VERSION"
log "Done: ReachMyDevice $VERSION (linux-$ARCH)"

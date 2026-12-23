#!/bin/sh
# ReachMyDevice installer. Re-runnable: on rerun it upgrades when a newer version
# is available, or reports that the latest is already installed.
#
#   curl -fsSL https://reachmy.dev/install.sh | sh
#
# It offers two install methods:
#   * prebuilt  — download the latest signed release for your OS/arch (default)
#   * source    — build from source (runs a system-requirements check first)
# When run interactively it prompts; when piped it uses the prebuilt binaries.
#
# Installs the client `rmd` + the host daemon `rmdd` into ~/.local/bin (no sudo)
# and adds that directory to your PATH. Then validates the binaries run.
#
# Env overrides:
#   RMD_MODE=prebuilt|source   install method (default: prompt, else prebuilt)
#   RMD_PREFIX=/custom         install prefix (binaries go in $PREFIX/bin)
#   RMD_VERSION=v0.2.0         pin a specific release (prebuilt mode)
#   RMD_SRC=/path/to/checkout  build from an existing checkout (source mode)
#   RMD_FORCE=1                reinstall even if already up to date, or DOWNGRADE
#   RMD_NO_PATH=1              don't modify shell rc files
#   RMD_GH_REPO=owner/repo     source repo (default: Brainwires/reachmydevice)
#   RMD_ALLOW_UNSIGNED=1       accept a release without an offline-key signature
#                              check (SHA-256 checksum from the same release only;
#                              see "Verify the download" below). Off by default.
#   RMD_RELEASE_BASE=<url>     where the release assets are (tests: a file:// dir)

set -eu

GH_REPO="${RMD_GH_REPO:-rtci-dev/rtci-access}"
PREFIX="${RMD_PREFIX:-$HOME/.local}"
BINDIR="$PREFIX/bin"

# Pinned minisign public key (filled by deploy/release/setup-keys.sh).
MINISIGN_PUB="RWQnk2aLGipco6JBuLuYSY8TCxq9PCnKfwJqXyWRWEGrsW71VOB47bxl"

say()  { printf '\033[1;32m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m!!\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31mxx\033[0m %s\n' "$*" >&2; exit 1; }

need() { command -v "$1" >/dev/null 2>&1; }
have_cc() { need cc || need clang || need gcc; }

TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
fetch() { if need curl; then curl -fsSL "$1" -o "$2"; else wget -q "$1" -O "$2"; fi; }
fetch_stdout() { if need curl; then curl -fsSL "$1"; else wget -qO- "$1"; fi; }

need uname || die "uname not found"

usage() {
  cat <<EOF
ReachMyDevice installer — installs the client 'rmd' + host daemon 'rmdd'.

Usage:
  curl -fsSL https://reachmy.dev/install.sh | sh                 # install (prompts method)
  curl -fsSL https://reachmy.dev/install.sh | sh -s -- [options]
  ./install.sh [options]

Options:
  --prebuilt     install prebuilt signed binaries (default)
  --source       build from source (runs a system-requirements check first)
  --force        reinstall even if already up to date
  --uninstall    remove rmd/rmdd, the installer's PATH entry, and any service unit
  --help, -h     show this help

Env: RMD_PREFIX (default ~/.local), RMD_VERSION, RMD_SRC, RMD_NO_PATH,
     RMD_PURGE (also remove ~/.config/rmd on uninstall), RMD_GH_REPO.
Linux setup (host only): RMD_NO_INPUT_SETUP=1 skips native-input (uinput) setup;
     RMD_SETUP_DISPLAY=1 also arms display persistence (edits the bootloader,
     needs a reboot — off by default).

Installs into \$RMD_PREFIX/bin (default ~/.local/bin) — no sudo. Re-running
upgrades to the latest version, or reports that you're already up to date.
EOF
}

# Parse flags (also settable via env). Args arrive via `sh -s -- <flags>` when piped.
DO_UNINSTALL=""
for a in "$@"; do
  case "$a" in
    --help|-h)   usage; exit 0 ;;
    --uninstall) DO_UNINSTALL=1 ;;
    --source)    RMD_MODE=source ;;
    --prebuilt)  RMD_MODE=prebuilt ;;
    --force)     RMD_FORCE=1 ;;
    *) warn "ignoring unknown option: $a" ;;
  esac
done

# Remove binaries, the PATH entry we added, and any service unit. Keeps ~/.config/rmd
# unless RMD_PURGE is set (it holds device tokens / keys).
uninstall() {
  say "Uninstalling ReachMyDevice"
  removed=""
  for b in rmd rmdd rmd-rendezvous; do
    if [ -e "$BINDIR/$b" ]; then rm -f "$BINDIR/$b"; removed="$removed $b"; fi
  done
  [ -n "$removed" ] && say "Removed:$removed from $BINDIR" || say "No binaries in $BINDIR"
  for RC in "$HOME/.zshrc" "$HOME/.bashrc" "$HOME/.profile"; do
    [ -f "$RC" ] || continue
    if grep -qF "Added by the ReachMyDevice installer" "$RC" 2>/dev/null; then
      tmp="$(mktemp)"
      awk 'skip==1 && index($0,".local/bin"){skip=0; next}
           /# Added by the ReachMyDevice installer/{skip=1; next} {print}' "$RC" > "$tmp" && mv "$tmp" "$RC"
      say "Removed PATH entry from $RC"
    fi
  done
  case "$PLAT" in
    macos)
      PL="$HOME/Library/LaunchAgents/com.brainwires.rmd-host.plist"
      [ -f "$PL" ] && { launchctl unload "$PL" 2>/dev/null || true; rm -f "$PL"; say "Removed launchd agent"; } ;;
    linux)
      U="$HOME/.config/systemd/user/rmd-host.service"
      [ -f "$U" ] && { systemctl --user disable --now rmd-host 2>/dev/null || true; rm -f "$U"; systemctl --user daemon-reload 2>/dev/null || true; say "Removed systemd unit"; } ;;
  esac
  CFG="${XDG_CONFIG_HOME:-$HOME/.config}/rmd"
  if [ -d "$CFG" ]; then
    if [ -n "${RMD_PURGE:-}" ]; then rm -rf "$CFG"; say "Removed config $CFG"
    else say "Kept config $CFG  (RMD_PURGE=1 to also remove device tokens/keys)"; fi
  fi
  say "Uninstall complete."
  exit 0
}

need curl || need wget || die "need curl or wget"

# --- Detect platform -------------------------------------------------------
OS="$(uname -s)"; MACH="$(uname -m)"
case "$OS" in
  Linux)  PLAT="linux" ;;
  Darwin) PLAT="macos" ;;
  MINGW*|MSYS*|CYGWIN*|Windows_NT) die "Windows is build-from-source only — see https://github.com/$GH_REPO#build" ;;
  *) die "unsupported OS: $OS" ;;
esac
case "$MACH" in
  x86_64|amd64)  ARCH="x86_64" ;;
  arm64|aarch64) ARCH="arm64" ;;
  *) ARCH="$MACH" ;;
esac
SLUG="$PLAT-$ARCH"
# Platforms we publish prebuilt binaries for. linux-arm64 covers arm64 SBCs
# (Orange Pi 5B, Raspberry Pi 4/5 on a 64-bit OS).
PREBUILT_OK=0
case "$SLUG" in linux-x86_64|linux-arm64|macos-x86_64|macos-arm64) PREBUILT_OK=1 ;; esac

# Uninstall short-circuits everything else (needs $PLAT + $BINDIR, now set).
if [ -n "$DO_UNINSTALL" ]; then uninstall; fi

# --- Choose install method -------------------------------------------------
# Prefer prebuilt binaries (no toolchain needed). Build from source only when the
# user asks (--source / RMD_MODE=source) or no prebuilt exists for this platform.
# The build-requirements check runs ONLY in source mode, so it never blocks a
# prebuilt install.
MODE="${RMD_MODE:-}"
if [ -z "$MODE" ]; then
  if [ "$PREBUILT_OK" = 1 ]; then
    MODE=prebuilt
  else
    MODE=source
    warn "No prebuilt binary is published for $SLUG — falling back to a source build."
    warn "Prebuilt platforms: linux-x86_64, linux-arm64, macos-x86_64, macos-arm64.  (Pass --source to force a build.)"
  fi
fi

# --- Installed version (for the re-runnable upgrade check) ------------------
installed_version() { # -> prints version string or empty
  for b in rmd rmdd; do
    if [ -x "$BINDIR/$b" ]; then "$BINDIR/$b" --version 2>/dev/null | awk '{print $2; exit}'; return; fi
  done
  for b in rmd rmdd; do
    if need "$b"; then "$b" --version 2>/dev/null | awk '{print $2; exit}'; return; fi
  done
}
# Refuse to replace a newer installed version with an older release unless
# RMD_FORCE=1: a rollback to a version with known holes must be a deliberate act,
# not something a stale or substituted release listing achieves (M2).
refuse_downgrade() { # target-version
  cur="$(installed_version || true)"
  [ -n "$cur" ] && [ "$cur" != "$1" ] || return 0
  # Version sort (GNU and BSD sort both take -V); if unavailable, skip the check.
  oldest="$(printf '%s\n%s\n' "$1" "$cur" | sort -V 2>/dev/null | head -n1 || true)"
  if [ -n "$oldest" ] && [ "$oldest" = "$1" ] && [ -z "${RMD_FORCE:-}" ]; then
    die "refusing to DOWNGRADE ReachMyDevice $cur -> $1 (set RMD_FORCE=1 if you really mean to)"
  fi
}
skip_if_current() { # target-version
  cur="$(installed_version || true)"
  if [ -n "$cur" ] && [ "$cur" = "$1" ] && [ -z "${RMD_FORCE:-}" ]; then
    say "ReachMyDevice $cur is already installed and up to date. Nothing to do."
    say "(Re-run with RMD_FORCE=1 to reinstall.)"
    exit 0
  fi
  if [ -n "$cur" ]; then say "Upgrading ReachMyDevice $cur -> $1"; else say "Installing ReachMyDevice $1"; fi
}

# Does the release at $1 (tag) publish an asset named $2? (HEAD request.)
release_has_asset() { # tag asset
  if need curl; then curl -fsSLI "https://github.com/$GH_REPO/releases/download/$1/$2" >/dev/null 2>&1
  else wget -q --spider "https://github.com/$GH_REPO/releases/download/$1/$2" 2>/dev/null; fi
}

# The newest of the latest ten releases that publishes $1 (an asset name pattern
# with VERSION for the version), for when the latest release is still being
# uploaded by another build host or lacks this platform. Prints the tag.
newest_release_with() { # tarball-pattern (uses VERSION placeholder)
  rel_json="$(fetch_stdout "$API/releases?per_page=10" || true)"
  for t in $(printf '%s' "$rel_json" | grep '"tag_name"' | sed -E 's/.*"tag_name" *: *"([^"]+)".*/\1/'); do
    asset="$(printf '%s' "$1" | sed "s/VERSION/${t#v}/")"
    if release_has_asset "$t" "$asset"; then printf '%s' "$t"; return 0; fi
  done
  return 1
}

installed=""

# --- Prebuilt path ---------------------------------------------------------
install_prebuilt() {
  API="https://api.github.com/repos/$GH_REPO"
  PINNED=""
  if [ -n "${RMD_VERSION:-}" ]; then TAG="$RMD_VERSION"; case "$TAG" in v*) : ;; *) TAG="v$TAG" ;; esac; PINNED=1
  else
    say "Resolving latest release of $GH_REPO"
    # /releases/latest is the newest published, non-prerelease, non-draft release.
    # `grep` (no -m1) reads all of printf's output before `head` takes the first
    # line — `grep -m1` would close the pipe early and make printf complain.
    rel_json="$(fetch_stdout "$API/releases/latest" || true)"
    TAG="$(printf '%s' "$rel_json" | grep '"tag_name"' | head -n1 | sed -E 's/.*"tag_name" *: *"([^"]+)".*/\1/')"
    [ -n "$TAG" ] || die "could not resolve a release from $GH_REPO"
  fi
  VER="${TAG#v}"
  SLUG_TARBALL="rmd-VERSION-$SLUG.tar.gz"
  # The latest release may still be being uploaded by the other build hosts (or
  # lack this platform): fall back to the newest release that has our tarball.
  if [ -z "$PINNED" ] && [ -z "${RMD_RELEASE_BASE:-}" ] && ! release_has_asset "$TAG" "rmd-$VER-$SLUG.tar.gz"; then
    warn "$TAG has no $SLUG build (yet); looking for the newest release that does"
    TAG="$(newest_release_with "$SLUG_TARBALL" || true)"
    [ -n "$TAG" ] || die "no release of $GH_REPO publishes a $SLUG build — try RMD_MODE=source"
    VER="${TAG#v}"
  fi
  refuse_downgrade "$VER"
  skip_if_current "$VER"
  say "Prebuilt install ($SLUG), release $TAG"

  TARBALL="rmd-$VER-$SLUG.tar.gz"
  BASE="${RMD_RELEASE_BASE:-https://github.com/$GH_REPO/releases/download/$TAG}"
  cd "$TMP"
  say "Downloading $TARBALL"
  fetch "$BASE/$TARBALL" "$TARBALL" || die "no $SLUG build in $TAG — try RMD_MODE=source"

  # Verify the download (M2). The release is signed with an OFFLINE key whose
  # public half is pinned in this script; the signature is what authenticates the
  # tarball against a compromised release listing / GitHub account. So a verifier
  # is REQUIRED: minisign (apt/brew/pkg: `minisign`) or rsign2 (`cargo install
  # rsign2`). Only RMD_ALLOW_UNSIGNED=1 accepts the weaker SHA-256 checksum that
  # is published next to the tarball (same origin: it proves the download is
  # intact, not that the release is genuine). The signature's trusted comment
  # must name this exact tarball, so a validly signed OLDER artifact re-uploaded
  # under a newer tag is refused too.
  verify_signature() { # tool
    fetch "$BASE/$TARBALL.minisig" "$TARBALL.minisig" 2>/dev/null \
      || die "no signature ($TARBALL.minisig) published for $TARBALL — refusing to install"
    case "$1" in
      minisign) out="$(minisign -Vm "$TARBALL" -x "$TARBALL.minisig" -P "$MINISIGN_PUB" 2>&1)" || die "SIGNATURE VERIFICATION FAILED — aborting
$out" ;;
      rsign)    out="$(rsign verify -P "$MINISIGN_PUB" -x "$TARBALL.minisig" "$TARBALL" 2>&1)" || die "SIGNATURE VERIFICATION FAILED — aborting
$out" ;;
    esac
    comment="$(printf '%s\n' "$out" | sed -n 's/^[Tt]rusted comment: *//p' | head -n1)"
    case "$comment" in
      *"$TARBALL"*) say "Verified: $1 signature (trusted comment names $TARBALL)." ;;
      "ReachMyDevice release"*)
        # Releases before the per-file trusted comment. Only acceptable when the
        # user pinned the version themselves (RMD_VERSION), never for "latest".
        [ -n "$PINNED" ] || die "the signature's trusted comment does not name $TARBALL (an older artifact re-uploaded?) — refusing"
        warn "legacy signature (no per-file trusted comment) accepted for the pinned $TAG" ;;
      *) die "the signature's trusted comment does not name $TARBALL (got: '$comment') — refusing" ;;
    esac
  }
  if need minisign; then verify_signature minisign
  elif need rsign;  then verify_signature rsign
  elif [ "${RMD_ALLOW_UNSIGNED:-}" = 1 ]; then
    warn "RMD_ALLOW_UNSIGNED=1: skipping the offline-key signature check."
    sums="SHA256SUMS-$SLUG"
    fetch "$BASE/$sums" "$sums" 2>/dev/null || die "no $sums published — refusing to install without any verification"
    want="$(grep " $TARBALL\$" "$sums" | awk '{print $1}')"
    if need sha256sum; then got="$(sha256sum "$TARBALL" | awk '{print $1}')"; else got="$(shasum -a 256 "$TARBALL" | awk '{print $1}')"; fi
    [ -n "$want" ] && [ "$want" = "$got" ] || die "CHECKSUM MISMATCH — refusing to install"
    say "Verified: SHA-256 checksum (same-origin; integrity only)."
  else
    die "no signature verifier found. Install minisign (Debian/Ubuntu: sudo apt-get install minisign;
    macOS: brew install minisign) or rsign2 (cargo install rsign2) and re-run.
    To proceed with only a same-origin SHA-256 checksum (NOT recommended), re-run with RMD_ALLOW_UNSIGNED=1."
  fi

  tar xzf "$TARBALL"
  SRC="rmd-$VER-$SLUG/bin"; [ -d "$SRC" ] || die "unexpected archive layout"
  mkdir -p "$BINDIR"
  # Install under the Unix names; accept rtci-accessd/rtci-access, rmdd/rmd, and pre-rename layouts.
  if   [ -f "$SRC/rmdd" ];         then install -m 0755 "$SRC/rmdd" "$BINDIR/rmdd"; installed="$installed rmdd"
  elif [ -f "$SRC/rtci-accessd" ]; then install -m 0755 "$SRC/rtci-accessd" "$BINDIR/rmdd"; installed="$installed rmdd"
  elif [ -f "$SRC/rmd-host" ];     then install -m 0755 "$SRC/rmd-host" "$BINDIR/rmdd"; installed="$installed rmdd"; fi
  if   [ -f "$SRC/rmd" ];          then install -m 0755 "$SRC/rmd" "$BINDIR/rmd"; installed="$installed rmd"
  elif [ -f "$SRC/rtci-access" ];  then install -m 0755 "$SRC/rtci-access" "$BINDIR/rmd"; installed="$installed rmd"
  elif [ -f "$SRC/rmd-viewer" ];   then install -m 0755 "$SRC/rmd-viewer" "$BINDIR/rmd"; installed="$installed rmd"; fi
  say "Installed:$installed -> $BINDIR"
}

# --- Source path -----------------------------------------------------------
check_source_reqs() {
  say "Checking build requirements"
  missing=""
  need cargo || missing="$missing rust(cargo)"
  need git   || missing="$missing git"
  have_cc    || missing="$missing c-compiler"
  if [ "$PLAT" = linux ]; then
    if need pkg-config; then
      pkg-config --exists x11 xtst xext 2>/dev/null || missing="$missing x11-dev-libs"
      # Wayland screen capture (PipeWire/portal) — its bindgen needs clang too.
      pkg-config --exists libpipewire-0.3 libspa-0.2 2>/dev/null || missing="$missing pipewire-dev-libs"
      need clang || missing="$missing clang"
    else missing="$missing pkg-config"; fi
  fi
  need nasm || warn "nasm not found — recommended for the default H.264 codec build."
  if [ -n "$missing" ]; then
    die "missing build requirements:$missing

  Install them, then re-run:
    Rust (all platforms):  https://rustup.rs   (curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh)
    macOS  C compiler + git:  xcode-select --install
    Linux (Debian/Ubuntu):  sudo apt-get install -y build-essential pkg-config git nasm clang \\
                              libx11-dev libxext-dev libxtst-dev libxdamage-dev libxcb1-dev \\
                              libxkbcommon-dev libwayland-dev libpipewire-0.3-dev libspa-0.2-dev"
  fi
  say "All build requirements present."
}
install_source() {
  check_source_reqs
  SRCDIR="${RMD_SRC:-}"
  if [ -z "$SRCDIR" ]; then
    SRCDIR="$TMP/src"
    say "Cloning $GH_REPO (with submodules)…"
    git clone --depth 1 --recurse-submodules "https://github.com/$GH_REPO" "$SRCDIR" >/dev/null 2>&1 \
      || die "git clone failed"
  else
    ( cd "$SRCDIR" && git submodule update --init --recursive >/dev/null 2>&1 || true )
  fi
  VER="$(grep -m1 -E '^version *= *"' "$SRCDIR/Cargo.toml" | sed -E 's/.*"([^"]+)".*/\1/')"
  [ -n "$VER" ] || VER="source"
  skip_if_current "$VER"
  say "Building rmdd + rmd from source (release) — this takes a few minutes…"
  ( cd "$SRCDIR" && cargo build --release --locked -p rmd-host -p rmd-viewer ) || die "cargo build failed"
  mkdir -p "$BINDIR"
  if   [ -f "$SRCDIR/target/release/rtci-accessd" ]; then install -m 0755 "$SRCDIR/target/release/rtci-accessd" "$BINDIR/rmdd"
  else install -m 0755 "$SRCDIR/target/release/rmdd" "$BINDIR/rmdd"; fi
  if   [ -f "$SRCDIR/target/release/rtci-access" ];  then install -m 0755 "$SRCDIR/target/release/rtci-access" "$BINDIR/rmd"
  else install -m 0755 "$SRCDIR/target/release/rmd"  "$BINDIR/rmd"; fi
  installed="rmdd rmd"
  say "Installed: rmdd rmd -> $BINDIR"
}

# --- Run the chosen method -------------------------------------------------
case "$MODE" in
  prebuilt) install_prebuilt ;;
  source)   install_source ;;
  *) die "unknown RMD_MODE: $MODE (use prebuilt|source)" ;;
esac

# --- Ensure ~/.local/bin is on PATH (no sudo) ------------------------------
PATH_NOTE=""
case ":$PATH:" in
  *":$BINDIR:"*) say "$BINDIR is already on your PATH." ;;
  *)
    if [ -n "${RMD_NO_PATH:-}" ]; then
      warn "$BINDIR is not on your PATH. Add:  export PATH=\"$BINDIR:\$PATH\""
    else
      case "${SHELL:-}" in */zsh) RC="$HOME/.zshrc" ;; */bash) RC="$HOME/.bashrc" ;; *) RC="$HOME/.profile" ;; esac
      LINE="export PATH=\"$BINDIR:\$PATH\""
      if [ -f "$RC" ] && grep -qF "$BINDIR" "$RC" 2>/dev/null; then :; else
        printf '\n# Added by the ReachMyDevice installer\n%s\n' "$LINE" >> "$RC"
        say "Added $BINDIR to your PATH in $RC"
      fi
      PATH_NOTE="Open a new terminal (or run: source $RC) to use rmd/rmdd."
    fi
    export PATH="$BINDIR:$PATH" ;;   # so validation below works this session
esac

# --- macOS: clear the Gatekeeper quarantine flag ---------------------------
# Releases since 0.9.1 are Developer ID-signed and notarized, so Gatekeeper
# accepts them; older pinned releases (RMD_VERSION) are not. Downloading sets
# com.apple.quarantine either way. We've already verified the download against
# the pinned signing key, so clear it on exactly what we installed. xattr is
# non-interactive and a no-op when the flag isn't present. (No effect elsewhere.)
if [ "$PLAT" = macos ]; then
  for b in $installed; do xattr -dr com.apple.quarantine "$BINDIR/$b" 2>/dev/null || true; done
fi

# --- Validate --------------------------------------------------------------
say "Validating install"
ok=1
for b in $installed; do
  if v="$("$BINDIR/$b" --version 2>/dev/null)"; then say "  ✓ $v  ($BINDIR/$b)"; else warn "  ✗ $b failed to run"; ok=0; fi
done
[ "$ok" = 1 ] || die "validation failed — the binaries did not run"

# --- Linux: native input setup (uinput) ------------------------------------
# rmdd injects remote keyboard/mouse through a uinput virtual device — native on
# X11 AND every Wayland compositor (reaches native-Wayland windows, no per-app
# consent prompt). That needs one-time access to /dev/uinput, which requires root,
# so `rmdd setup-linux input` installs a udev rule via sudo. It's idempotent (a
# re-run detects the rule WITHOUT sudo and won't prompt) and non-fatal here: skip
# with RMD_NO_INPUT_SETUP=1, and if skipped/declined input falls back to X11 XTest
# (which can't reach native-Wayland windows).
if [ "$PLAT" = linux ] && [ -z "${RMD_NO_INPUT_SETUP:-}" ]; then
  case " $installed " in
    *" rmdd "*)
      say "Configuring native input (uinput) — sudo may prompt once (skipped if already configured)"
      "$BINDIR/rmdd" setup-linux input || warn "Native input setup skipped; run  rmdd setup-linux input  later (until then input uses X11 XTest)." ;;
  esac
fi

# --- Linux: display persistence (opt-in) -----------------------------------
# Making the desktop survive a monitor unplug edits the bootloader (kernel params
# to force the connector) and needs a REBOOT, so it never runs by default. Opt in
# with RMD_SETUP_DISPLAY=1; you can always run `rmdd setup-linux display` later.
if [ "$PLAT" = linux ] && [ "${RMD_SETUP_DISPLAY:-}" = 1 ]; then
  case " $installed " in
    *" rmdd "*)
      say "Configuring display persistence (survive monitor unplug) — sudo may prompt; needs a reboot"
      "$BINDIR/rmdd" setup-linux display || warn "Display persistence setup skipped; run  rmdd setup-linux display  later." ;;
  esac
fi

# --- Auto-start rmdd as a background service -------------------------------
# FRESH install: offer to set up the platform unit (systemd --user on Linux,
# launchd agent on macOS) via `rmdd enable`; the service runs bare rmdd, which
# idles until configured (`rmdd set …`), so enabling before setup never
# restart-loops.
# UPGRADE (a unit already exists): don't re-ask — the just-installed binary is on
# disk but the *running* daemon is still the old one, so restart it into the new
# version. Controlled by RMD_SERVICE (1/yes = set up / restart, 0/no = leave
# alone); unset → prompt on a fresh install, auto-restart on an upgrade.
case " $installed " in
  *" rmdd "*)
    case "$PLAT" in
      macos) svc_unit="$HOME/Library/LaunchAgents/com.brainwires.rmd-host.plist" ;;
      linux) svc_unit="$HOME/.config/systemd/user/rmd-host.service" ;;
      *)     svc_unit="" ;;
    esac

    if [ -n "$svc_unit" ] && [ -f "$svc_unit" ]; then
      # A service already exists (typical on upgrade). The running daemon keeps
      # executing the old binary until it's reloaded, so restart it — no prompt.
      case "${RMD_SERVICE:-}" in
        0|no|NO|off)
          say "Left the existing rmdd service untouched (RMD_SERVICE=0)."
          say "It keeps running the previous binary until you  rmdd restart." ;;
        *)
          say "Restarting the rmdd service into $VER"
          if "$BINDIR/rmdd" restart; then
            say "Service restarted — now running $VER."
            [ "$PLAT" = macos ] && say "macOS: the stable signing identifiers keep your Accessibility grant; if macOS asks again, re-grant it (System Settings ▸ Privacy)."
          else
            warn "Couldn't restart the service — run  rmdd restart  yourself."
          fi ;;
      esac
    else
      # No service yet — offer to set one up (first-time only).
      ans="${RMD_SERVICE:-}"
      if [ -z "$ans" ]; then
        if [ -r /dev/tty ]; then
          printf '\033[1;32m==>\033[0m Set up rmdd to auto-start as a background service (systemd/launchd)? [y/N] '
          read ans < /dev/tty || ans=""
        else
          ans="n"
        fi
      fi
      case "$ans" in
        y|Y|yes|YES|on|1)
          say "Enabling the rmdd background service"
          if "$BINDIR/rmdd" enable; then
            say "Service enabled — it idles until you configure it:"
            say "  rmdd set rendezvous_url wss://<host>/ws  &&  rmdd set token <token>  &&  rmdd restart"
          else
            warn "Couldn't enable the service automatically — run  rmdd enable  yourself."
          fi ;;
        *)
          say "Skipped service setup.  Enable later with:  rmdd enable" ;;
      esac
    fi ;;
esac

say "Done.  Run  rmd  to view a device — or  rmdd  on the machine you want to control."
[ -z "$PATH_NOTE" ] || say "$PATH_NOTE"

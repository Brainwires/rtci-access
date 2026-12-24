#!/usr/bin/env bash
# Notarize the macOS artifacts of a published release, from any Mac whose keychain holds
# a notarytool profile (`xcrun notarytool store-credentials`, or an App Store Connect API
# key profile). Nothing is modified: no stapling, so the release's SHA256SUMS and minisign
# signatures stay valid; Gatekeeper finds the ticket online on first open.
#
# Usage: RMD_NOTARY_PROFILE=<profile> deploy/release/notarize-published.sh <version>
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"
VERSION="$(resolve_version "${1:-}")"
PROFILE="${RMD_NOTARY_PROFILE:?set RMD_NOTARY_PROFILE to a notarytool keychain profile}"
require_cmd gh; require_cmd xcrun
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
cd "$WORK"
gh release download "v$VERSION" -R "$GH_REPO" \
  -p "ReachMyDevice-$VERSION-*.dmg" \
  -p "rtci-access-macos-*" -p "rtci-accessd-macos-*" \
  -p "rmd-macos-*" -p "rmdd-macos-*" \
  -p "SHA256SUMS-macos-*"
rm -f ./*.minisig
for sums in SHA256SUMS-macos-*; do
  shasum -a 256 -c "$sums" --ignore-missing >/dev/null || die "checksum mismatch in $sums"
done
shopt -s nullglob
for f in ReachMyDevice-"$VERSION"-*.dmg rtci-access-macos-* rtci-accessd-macos-* rmd-macos-* rmdd-macos-*; do
  [[ "$f" == *.minisig || "$f" == SHA256SUMS* ]] && continue
  codesign --verify --strict "$f" 2>/dev/null || die "$f is not validly signed; notarization would be refused"
  sub="$f"; [[ "$f" == *.dmg ]] || { ditto -c -k "$f" "$f.zip"; sub="$f.zip"; }
  log "Notarizing $f"
  out="$(xcrun notarytool submit "$sub" --keychain-profile "$PROFILE" --wait 2>&1)"
  printf '%s\n' "$out" | grep -E '^\s*(id|status):' | sed 's/^/    /'
  printf '%s\n' "$out" | grep -qE 'status: Accepted' || die "notarization of $f was not accepted"
done
log "All macOS artifacts of v$VERSION notarized."

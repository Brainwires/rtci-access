#!/usr/bin/env bash
# Verify that a published GitHub release is COMPLETE: every platform we ship has
# its tarball, its minisign signature and its checksum file. The release pipeline
# builds per host and each host uploads what it built, so a failed arm64 build
# left v0.6.0 … v0.9.4 without a linux-arm64 asset and nobody noticed for 14
# releases (readiness audit 1.1). Run this after the last build host has
# uploaded (rmd-ci does), and before announcing: it exits non-zero and names
# what is missing.
#
#   deploy/release/check-release.sh v0.9.5            # all expected platforms
#   RMD_EXPECTED_SLUGS="linux-x86_64 macos-arm64" …    # override the set
#
# Needs curl. Uses unauthenticated HEAD requests against the release's download
# URLs (no API token).
set -euo pipefail

TAG="${1:?usage: check-release.sh <tag>}"
case "$TAG" in v*) : ;; *) TAG="v$TAG" ;; esac
VER="${TAG#v}"
GH_REPO="${RMD_GH_REPO:-rtci-dev/rtci-access}"
BASE="https://github.com/$GH_REPO/releases/download/$TAG"
SLUGS="${RMD_EXPECTED_SLUGS:-linux-x86_64 linux-arm64 macos-x86_64 macos-arm64}"

missing=0
have() { curl -fsSLI "$BASE/$1" >/dev/null 2>&1; }
for slug in $SLUGS; do
  case "$slug" in
    windows-*) ext="zip" ;;
    *)         ext="tar.gz" ;;
  esac
  for asset in "rmd-$VER-$slug.$ext" "rmd-$VER-$slug.$ext.minisig" "SHA256SUMS-$slug" "SHA256SUMS-$slug.minisig"; do
    if have "$asset"; then printf 'ok      %s\n' "$asset"
    else printf 'MISSING %s\n' "$asset" >&2; missing=$((missing + 1)); fi
  done
done
if [ "$missing" -gt 0 ]; then
  echo "release $TAG is INCOMPLETE: $missing asset(s) missing (see above)" >&2
  exit 1
fi
echo "release $TAG is complete for: $SLUGS"

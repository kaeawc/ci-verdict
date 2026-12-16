#!/usr/bin/env bash
# Both actions of this repository: gets the released binary that binary.json pins, checks it, and puts it on the PATH of
# the steps that follow.
#
# Env: RUNNER_TEMP, RUNNER_OS, RUNNER_ARCH, GITHUB_PATH.
set -euo pipefail

pins=$(dirname "${BASH_SOURCE[0]}")/../binary.json
case $RUNNER_OS-$RUNNER_ARCH in
  Linux-X64) target=x86_64-unknown-linux-musl ;;
  Linux-ARM64) target=aarch64-unknown-linux-musl ;;
  macOS-ARM64) target=aarch64-apple-darwin ;;
  *) echo "::error title=ci-verdict::no binary for $RUNNER_OS on $RUNNER_ARCH" && exit 1 ;;
esac
version=$(awk -F'"' '/"version":/ { print $4; exit }' "$pins")
releases=$(awk -F'"' '/"releases":/ { print $4; exit }' "$pins")
expected=$(awk -v target="\"$target\":" '$1 == target { gsub(/[",]/, "", $2); print $2; exit }' "$pins")
[[ -n "$version" && -n "$releases" ]] || { echo "::error title=ci-verdict::binary.json has no version or releases"; exit 1; }
[[ -n "$expected" ]] || { echo "::error title=ci-verdict::binary.json pins nothing for $target"; exit 1; }

dir=$(mktemp -d "$RUNNER_TEMP/ci-verdict-XXXXXX")
curl -fsSL --retry 3 --max-time 60 -o "$dir/archive" \
  "$releases/v$version/ci-verdict-$target-v$version.tar.gz"
# macOS has no sha256sum, and a small container no shasum.
if command -v sha256sum >/dev/null; then actual=$(sha256sum "$dir/archive"); else actual=$(shasum -a 256 "$dir/archive"); fi
if [[ "${actual%% *}" != "$expected" ]]; then
  echo "::error title=ci-verdict::v$version for $target has SHA-256 ${actual%% *}, not the pinned $expected"
  exit 1
fi
mkdir "$dir/bin"
tar -xzf "$dir/archive" -C "$dir/bin" ci-verdict
rm "$dir/archive"
echo "$dir/bin" >>"$GITHUB_PATH"

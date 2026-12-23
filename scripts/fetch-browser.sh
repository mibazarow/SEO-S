#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
target="$root/src-tauri/resources/browser"

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) platform="mac-arm64"; binary="$target/chrome-headless-shell-mac-arm64/chrome-headless-shell" ;;
  Darwin-x86_64) platform="mac-x64"; binary="$target/chrome-headless-shell-mac-x64/chrome-headless-shell" ;;
  Linux-x86_64) platform="linux64"; binary="$target/chrome-headless-shell-linux64/chrome-headless-shell" ;;
  *) echo "unsupported platform: $(uname -s)-$(uname -m)" >&2; exit 1 ;;
esac

if [ -x "$binary" ] && [ "${1:-}" != "--force" ]; then
  echo "browser already present: $binary"
  exit 0
fi

json="$(curl -fsSL https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json)"
url="$(printf '%s' "$json" | python3 -c '
import json, sys
platform = sys.argv[1]
data = json.load(sys.stdin)
items = data["channels"]["Stable"]["downloads"]["chrome-headless-shell"]
for item in items:
    if item["platform"] == platform:
        print(item["url"])
        break
' "$platform")"
zip="$(mktemp -t seo-s-chrome).zip"
trap 'rm -f "$zip"' EXIT
curl -fL --progress-bar "$url" -o "$zip"
mkdir -p "$target"
unzip -q -o "$zip" -d "$target"
chmod +x "$binary"
echo "installed: $binary"

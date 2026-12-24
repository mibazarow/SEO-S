#!/usr/bin/env bash
# Собирает локальный Lighthouse в src-tauri/resources/lighthouse:
# node + node_modules/lighthouse. Приложение запускает его через встроенный Chromium.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
target="$root/src-tauri/resources/lighthouse"
node_src="${NODE_BINARY:-$(command -v node.exe || command -v node || true)}"
node_name="node"
case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) node_name="node.exe" ;;
esac

if [ -z "$node_src" ] || [ ! -x "$node_src" ]; then
  echo "Не найден node. Установите Node.js или задайте NODE_BINARY." >&2
  exit 1
fi

mkdir -p "$target"
if [ ! -x "$target/$node_name" ] || [ "${1:-}" = "--force" ]; then
  cp -L "$node_src" "$target/$node_name"
  chmod +x "$target/$node_name"
  license_candidate="$(dirname "$(readlink -f "$node_src" 2>/dev/null || echo "$node_src")")/../LICENSE"
  if [ -f "$license_candidate" ]; then
    cp "$license_candidate" "$target/NODE-LICENSE"
  fi
fi

if [ ! -f "$target/node_modules/lighthouse/cli/index.js" ] || [ "${1:-}" = "--force" ]; then
  if ! command -v npm >/dev/null 2>&1; then
    echo "Не найден npm для установки lighthouse." >&2
    exit 1
  fi
  work="$(mktemp -d "${TMPDIR:-/tmp}/seo-s-lighthouse.XXXXXX")"
  trap 'rm -rf "$work"' EXIT
  (
    cd "$work"
    npm init -y >/dev/null 2>&1
    npm install --omit=dev --no-audit --no-fund --silent lighthouse
  )
  rm -rf "$target/node_modules" "$target/package.json" "$target/package-lock.json"
  cp -R "$work/node_modules" "$target/node_modules"
fi

echo "Lighthouse готов: $target"
"$target/$node_name" "$target/node_modules/lighthouse/cli/index.js" --version
du -sh "$target/$node_name" "$target/node_modules"

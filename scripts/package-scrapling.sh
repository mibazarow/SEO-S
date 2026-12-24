#!/usr/bin/env bash
# Собирает standalone sidecar scrapling-mcp и кладёт браузерное окружение
# Patchright в src-tauri/resources/scrapling/browsers. После сборки sidecar
# самодостаточен: пользователю не нужны Python, pip или установленные браузеры.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
target="$root/src-tauri/resources/scrapling"
browsers="$target/browsers"
venv="${SCRAPLING_PYTHON:-/Users/mb/Documents/MCP_SERVERS_LOCAL/scrapper.mcp/.venv/bin/python}"
playwright_cache="${PLAYWRIGHT_CACHE:-$HOME/Library/Caches/ms-playwright}"

if [ ! -x "$venv" ]; then
  echo "Не найден Python окружения Scrapling: $venv" >&2
  echo "Задайте SCRAPLING_PYTHON или установите scrapling[ai] в отдельное окружение." >&2
  exit 1
fi

if [ -x "$target/scrapling-mcp" ] && [ -d "$browsers" ] && [ "${1:-}" != "--force" ]; then
  echo "scrapling sidecar уже собран: $target/scrapling-mcp"
  exit 0
fi

if ! "$venv" -c "import PyInstaller" >/dev/null 2>&1; then
  if command -v uv >/dev/null 2>&1; then
    uv pip install --python "$venv" --quiet pyinstaller
  else
    "$venv" -m pip install --quiet pyinstaller
  fi
fi

work="$(mktemp -d -t seo-s-scrapling)"
trap 'rm -rf "$work"' EXIT
cat > "$work/scrapling_mcp_entry.py" <<'PY'
import sys
from scrapling.cli import mcp

if __name__ == "__main__":
    sys.exit(mcp())
PY

"$venv" -m PyInstaller \
  --noconfirm --clean --onefile \
  --name scrapling-mcp \
  --collect-all scrapling \
  --collect-all patchright \
  --collect-all playwright \
  --collect-all playwright_blocker \
  --collect-all browserforge \
  --collect-all apify_fingerprint_datapoints \
  --collect-all tld \
  --collect-all curl_cffi \
  --hidden-import scrapling.core.ai.server \
  --hidden-import scrapling.core.ai._browser_actions \
  --distpath "$target" \
  --workpath "$work/build" \
  --specpath "$work" \
  "$work/scrapling_mcp_entry.py"

chmod +x "$target/scrapling-mcp"

if [ ! -d "$playwright_cache" ]; then
  echo "Не найден кэш браузеров Patchright: $playwright_cache" >&2
  echo "Выполните: $venv -m patchright install chromium" >&2
  exit 1
fi
rm -rf "$browsers"
mkdir -p "$browsers"
for dir in "$playwright_cache"/chromium-* "$playwright_cache"/chromium_headless_shell-*; do
  [ -d "$dir" ] || continue
  cp -R "$dir" "$browsers/"
done
if [ -z "$(ls -A "$browsers")" ]; then
  echo "В кэше $playwright_cache не найдены chromium-* / chromium_headless_shell-*" >&2
  exit 1
fi

echo "sidecar собран: $target/scrapling-mcp"
echo "браузеры упакованы: $browsers"
du -sh "$target/scrapling-mcp" "$browsers"

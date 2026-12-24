#!/usr/bin/env bash
# Собирает standalone sidecar scrapling-mcp и кладёт браузерное окружение
# Patchright в src-tauri/resources/scrapling/browsers. После сборки sidecar
# самодостаточен: пользователю не нужны Python, pip или установленные браузеры.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
target="$root/src-tauri/resources/scrapling"
browsers="$target/browsers"
venv="${SCRAPLING_PYTHON:-$(command -v python3 || command -v python || true)}"
playwright_cache="${PLAYWRIGHT_CACHE:-}"
if [ -z "$playwright_cache" ]; then
  case "$(uname -s)" in
    Darwin) playwright_cache="$HOME/Library/Caches/ms-playwright" ;;
    MINGW*|MSYS*|CYGWIN*) playwright_cache="${LOCALAPPDATA:-$HOME/AppData/Local}/ms-playwright" ;;
    *) playwright_cache="${XDG_CACHE_HOME:-$HOME/.cache}/ms-playwright" ;;
  esac
fi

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

work="$(mktemp -d "${TMPDIR:-/tmp}/seo-s-scrapling.XXXXXX")"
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

built="$target/scrapling-mcp"
if [ ! -f "$built" ] && [ -f "$target/scrapling-mcp.exe" ]; then
  built="$target/scrapling-mcp.exe"
fi
if [ ! -f "$built" ]; then
  echo "PyInstaller не создал scrapling-mcp в $target" >&2
  exit 1
fi
chmod +x "$built"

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

echo "sidecar собран: $built"
echo "браузеры упакованы: $browsers"
du -sh "$built" "$browsers"

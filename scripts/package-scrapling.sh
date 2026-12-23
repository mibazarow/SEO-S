#!/usr/bin/env bash
# Собирает standalone sidecar scrapling-mcp в src-tauri/resources/scrapling.
# Требования: локальное окружение Scrapling (SCRAPLING_PYTHON) или uv,
# а также PyInstaller внутри этого окружения. Браузеры Scrapling ставятся
# командой `scrapling install` и должны лежать рядом с ресурсами (см. ТЗ).
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
target="$root/src-tauri/resources/scrapling"
venv="${SCRAPLING_PYTHON:-/Users/mb/Documents/MCP_SERVERS_LOCAL/scrapper.mcp/.venv/bin/python}"

if [ ! -x "$venv" ]; then
  echo "Не найден Python окружения Scrapling: $venv" >&2
  echo "Задайте SCRAPLING_PYTHON или установите scrapling[ai] в отдельное окружение." >&2
  exit 1
fi

if [ -x "$target/scrapling-mcp" ] && [ "${1:-}" != "--force" ]; then
  echo "scrapling sidecar already present: $target/scrapling-mcp"
  exit 0
fi

if ! "$venv" -c "import PyInstaller" >/dev/null 2>&1; then
  "$venv" -m pip install --quiet pyinstaller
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
  --distpath "$target" \
  --workpath "$work/build" \
  --specpath "$work" \
  "$work/scrapling_mcp_entry.py"

chmod +x "$target/scrapling-mcp"
echo "sidecar собран: $target/scrapling-mcp"
echo "Напоминание: браузерное окружение Scrapling ставится через 'scrapling install' и упаковывается отдельно."

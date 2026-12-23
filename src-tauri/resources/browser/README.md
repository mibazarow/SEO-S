# Встроенный Chrome

Сюда кладётся `chrome-headless-shell` для целевой платформы. Бинарник не
коммитится, потому что весит больше 100 МБ.

- macOS arm64: `chrome-headless-shell-mac-arm64/chrome-headless-shell`
- macOS x64: `chrome-headless-shell-mac-x64/chrome-headless-shell`
- Windows x64: `chrome-headless-shell-win64/chrome-headless-shell.exe`
- Linux x64: `chrome-headless-shell-linux64/chrome-headless-shell`

Скачать: https://googlechromelabs.github.io/chrome-for-testing/

- macOS/Linux: `./scripts/fetch-browser.sh`
- Windows: `powershell -ExecutionPolicy Bypass -File scripts/fetch-browser.ps1`
Если файла нет, приложение падает обратно на системный Chrome/Edge.

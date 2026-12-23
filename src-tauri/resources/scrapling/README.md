# Встроенный MCP Scrapling

Сюда кладётся standalone-sidecar `scrapling-mcp` для целевой платформы.
Приложение само запускает его как MCP-сервер (stdio) и не требует установки
Python, MCP-серверов или браузеров у пользователя.

Сборка sidecar (macOS/Linux):

```bash
./scripts/package-scrapling.sh
```

Скрипт использует локальное окружение Scrapling (или `SCRAPLING_PYTHON`) и
PyInstaller. После сборки проверьте:

```bash
./src-tauri/resources/scrapling/scrapling-mcp --help
```

Если sidecar ещё не собран, приложение ищет `scrapling-mcp` в `PATH`, в
переменной `SEO_S_SCRAPLING_MCP` и в настройках (поле «Путь к Scrapling MCP»).
Без sidecar приложение продолжает работать: HTTP-краулер и Chromium доступны,
а для защищённых сайтов Scrapling честно сообщает, что не найден.

# Локальный Lighthouse

Приложение запускает Lighthouse CLI локально на встроенном Chromium
(`resources/browser/chrome-headless-shell`). Запросы к PageSpeed Insights и
серверам Google не используются: передаётся `CHROME_PATH` на встроенный
браузер, отчёт пишется в рабочую область.

Сборка окружения (Node + `node_modules/lighthouse`):

```bash
./scripts/package-lighthouse.sh
```

Проверка:

```bash
./src-tauri/resources/lighthouse/node \
  ./src-tauri/resources/lighthouse/node_modules/lighthouse/cli/index.js --version
```

Если окружение не собрано, приложение продолжает работать без Lighthouse;
инструмент `lighthouse_audit` честно сообщает, что локальный Lighthouse не найден.

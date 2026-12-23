# SEO-S

Десктопное приложение для SEO-аудита сайта с ИИ-агентом. Полное ТЗ — в [`SPEC.md`](SPEC.md).

Стек: **Tauri 2 + Rust** (tokio), UI на HTML/CSS/TS + Vite, локальная **SQLite**.
В комплекте встроенный Chromium (`chrome-headless-shell`), системный промпт и
171 SEO-скилл из папки [`Skills/`](Skills/README.md).

## Быстрый старт (разработка)

Нужны: Node.js (только для сборки фронта), Rust (cargo/rustc), Xcode Command
Line Tools на macOS.

```bash
cd ui && npm install && npm run build && cd ..
cd src-tauri && cargo build
```

Запуск в режиме разработки (нужен `@tauri-apps/cli` или установленный `cargo tauri`):

```bash
cd ui && npm run dev
# в другом терминале:
cd src-tauri && cargo tauri dev
```

Собрать приложение целиком: `npx @tauri-apps/cli build` из корня (или
`cargo tauri build` в `src-tauri`).

## Первый запуск

1. Приложение предложит подключить OpenAI-совместимую модель: API endpoint,
   API key, модель (список подтягивается из `/models` или вводится вручную),
   окно контекста (если провайдер не сообщил — 240 000, можно поправить).
   Подойдёт и локальный OpenAI-совместимый сервер (LM Studio, vLLM, Ollama).
2. Нажмите «Новая сессия», вставьте ссылку на сайт — заголовок сессии станет
   доменом, агент запустит аудит.
3. После аудита в чате появится краткая сводка, а в папке сессии — общий
   PDF-отчёт. Его можно сохранить на Рабочий стол или в любую папку.
4. Дальше можно общаться с агентом: «переанализируй», «проверь все товары»,
   «напиши title для этих страниц», «сделай PDF для копирайтера» и т.п.

## Что уже работает

- Подключение модели (OpenAI-совместимый `/models`, `/chat/completions`,
  streaming, tool calling, ретраи, fallback окна контекста 240 000).
- Агентный цикл «LLM → инструменты → LLM»: `tool_search`, ядро инструментов,
  сжатие контекста структурированной сводкой, обрезка старых результатов,
  защита от prompt injection, отмена задач.
- Аудит: обнаружение URL по sitemap и ссылкам, проверка `robots.txt` и
  `sitemap.xml` (включая битый sitemap), группировка по шаблонам, выборка
  страниц, разбор HTML, детерминированные проверки (title/description/H1/
  canonical/alt/JSON-LD/скорость/тонкий контент/редиректы/ошибки/HTTPS и др.),
  рендер JS и замеры через Chromium, лестница User-Agent (SEO-S → браузерный →
  Scrapling → Chromium).
- Сессии, история чата, трекер находок (`open/fixed/ignored`, статусы прогона
  `new/still_open/fixed/regressed`), переанализ и сравнение прогонов, память.
- PDF-отчёт (один общий, читаемый, с доказательствами, приоритетами, метками
  «кому» и статусами), дополнительные документы по запросу (PDF/MD/CSV).
- Скиллы: 171 `SKILL.md` синхронизируется в БД, компактный каталог в промпте,
  `skill_search`/`use_skill`/`skill_read`/`skill_save`, добавление своих.
- Встроенный Scrapling MCP клиент (stdio) и пользовательские MCP (HTTP);
  встроенный Chromium из `resources/browser` или системный Chrome.
- UI в стилистике `S-DevOPS-S`: онбординг, сайдбар сессий, чат со стримингом,
  вкладки «Проблемы», «Документы», «Настройки», прогресс аудита и «Стоп».

## Рабочая область

По умолчанию `~/SEO-S_WORKAREA/` (переопределяется переменной `SEO_S_WORKAREA`):

```
config/secrets.json      endpoint и токен модели (права 0600)
config/settings.json     модель, окно контекста, папка PDF, путь к Scrapling
data/app.db              SQLite (сессии, сообщения, аудиты, находки, скиллы)
skills/                  ваши собственные SKILL.md
sessions/s-<id>/...      артефакты страниц, скриншоты, PDF-отчёты
logs/app.log             краткие логи
```

## Компоненты поставки

- `src-tauri/resources/browser/` — `chrome-headless-shell` (в репозитории лежит
  версия для macOS arm64; для других платформ скачайте `./scripts/fetch-browser.sh`).
- `src-tauri/resources/skills/` — 171 скилл (копия `Skills/`).
- `src-tauri/resources/prompts/system.md` — системный промпт агента.
- `src-tauri/resources/scrapling/` — место для standalone-sidecar `scrapling-mcp`.
  Сборка: `./scripts/package-scrapling.sh` (нужен локальный Python-окружение
  Scrapling или `SCRAPLING_PYTHON`); без sidecar приложение продолжает работать
  через HTTP/Chromium и системный Chrome.

## Проверки

```bash
cd src-tauri && cargo test
# живой тест аудита example.com + PDF (сеть + Chromium):
cd src-tauri && cargo test live_audit_example_com -- --ignored --nocapture
cd ui && npm run build
```

## Что пока не сделано / риски

- Standalone-сборка Scrapling sidecar скриптом `scripts/package-scrapling.sh`
  подготовлена, но не запускалась в этой сессии (нужен PyInstaller и упаковка
  браузерного окружения Scrapling). На этой машине приложение использует
  локальную dev-установку Scrapling как fallback.
- Сборка и проверка под Windows/Linux не выполнялись (код кроссплатформенный,
  но ресурсы браузера/Scrapling под эти платформы нужно докачать).
- Часть инструментов браузера (консоль/сеть/CDP-действия) в первой версии
  ограничена: доступны открытие/рендер, скриншот и замеры; `browser_console`/
  `browser_act` не вынесены отдельными инструментами.
- Визуальный дымовой тест GUI вручную не проводился: проверены сборка UI,
  юнит/интеграционные тесты Rust и живой прогон аудита с генерацией PDF.

Подробности решений и открытые вопросы — в `SPEC.md` (раздел 23).

# CONTEXT — SEO-S (сжатый контекст сессии)

Дата: 2026-12-23. Проект: `S-SEO-S` (рабочая директория сессии — `S-SITE-S`, код в `S-SEO-S`).

## Что это
**SEO-S** — десктопное кроссплатформенное приложение (Tauri 2 + Rust + HTML/TS Vite) для
тотального SEO-аудита сайта ИИ-агентом. Пользователь создаёт сессию (заголовок = домен),
кидает ссылку — агент обходит сайт снаружи, собирает факты, делает один общий читаемый
PDF-отчёт с находками, доказательствами, приоритетами и метками «кому» (программист,
копирайтер, контент-менеджер, маркетолог, владелец), а дальше можно общаться в чате:
«переанализируй», «проверь все товары», «сделай PDF для копирайтера» и т.д.

Идентификатор сборки: `ru.seo.s`. Полное ТЗ: `SPEC.md` (~1200 строк, версия 1.1).
Пользовательский README: `README.md`.

## Ключевые решения (зафиксированы в SPEC)
- **Модель**: один OpenAI-совместимый endpoint (адрес + токен + модель), потоковый SSE,
  tool calling, `/models` для списка моделей; окно контекста определяется само, fallback
  **240 000**; локальные endpoint (LM Studio/vLLM/Ollama) подходят, токен может быть пустым.
- **Агент**: свой цикл LLM→инструменты→LLM, `tool_search`/`tool_describe`, ядро инструментов,
  сжатие контекста структурированной сводкой (`summary.rs`), обрезка старых tool-результатов,
  защита от prompt injection (результаты оборачиваются как `<untrusted_tool_result>`).
- **Аудит**: sitemap — артефакт для проверки (может быть битым), обход по sitemap + ссылкам;
  группировка URL по шаблонам, выборка 3–5 страниц на шаблон (настраивается, малые сайты
  целиком), полный обход — отдельной задачей; лестница User-Agent: `SEO-S-Auditor/1.0` →
  браузерный UA/заголовки → Chromium/Scrapling stealth (`solve_cloudflare`) → честный предел.
- **Глаза**: свой HTTP-краулер (`reqwest` + анти-SSRF), встроенный Chromium
  (`chrome-headless-shell` в `src-tauri/resources/browser/` или системный Chrome), встроенный
  MCP Scrapling (stdio-клиент; в `src-tauri/resources/scrapling/` лежат собранный
  sidecar и браузеры Patchright, `PLAYWRIGHT_BROWSERS_PATH` передаётся при запуске).
- **Сессии**: сколько угодно, независимые, заголовок = домен; хранятся чат, аудиты, находки,
  PDF, память. «Переанализируй» проверяет старые находки (статусы `new/still_open/fixed/regressed`),
  делает новый PDF, старые сохраняются.
- **Отчёт**: один общий PDF на аудит (простой читаемый, A4, кириллица), генерируется через
  Chromium `printToPDF`; хранится в сессии, «Сохранить как…» через диалог Tauri (по умолчанию
  Рабочий стол). Доп. документы — PDF/MD/CSV по запросу.
- **Долгий аудит**: только при открытом окне; при закрытии/сне прерывается, автопродолжения нет.
- **Скиллы**: 172 `SKILL.md` (171 из 10 MIT-репозиториев + собственный `seo-s-report-pdf`) в `Skills/` (см. `Skills/README.md`),
  синхронизируются в БД; компактный каталог в промпте, `skill_search`/`use_skill`/`skill_read`/
  `skill_save`; коллизии имён разрешаются суффиксом репозитория.
- **Системный промпт**: `src-tauri/prompts/system.md` (эталон — приложение D в `SPEC.md`).
- **Бизнес-анализ**: агент даёт бизнес-рекомендации (`marketer`/`owner`) и может задавать
  уточняющие вопросы через `question`, не останавливая обход.

## Структура проекта
```
S-SEO-S/
  SPEC.md                 полное ТЗ (23 раздела + приложения A–D)
  README.md               запуск, обзор, ограничения
  CONTEXT.md              этот файл
  Skills/                 172 SKILL.md (171 из 10 MIT-репозиториев + seo-s-report-pdf) + README.md
  scripts/
    fetch-browser.sh      скачать chrome-headless-shell под платформу
    package-scrapling.sh  сборка standalone sidecar scrapling-mcp + браузеров
    package-lighthouse.sh сборка локального Lighthouse (node + lighthouse)
  ui/                     Vite + TS UI (index.html, src/main.ts, src/markdown.ts, src/styles.css)
  src-tauri/
    Cargo.toml, tauri.conf.json, capabilities/default.json, icons/
    prompts/system.md
    resources/browser/    chrome-headless-shell-mac-arm64 (205 МБ) + README
    resources/skills/     копия Skills/ для бандла
    resources/prompts/system.md
    resources/scrapling/  scrapling-mcp + browsers/ (Chromium) + README
    resources/lighthouse/ node + node_modules/lighthouse для локального Lighthouse
    src/
      lib.rs / main.rs    Tauri setup, AppState, команды
      commands.rs         tauri-команды (сессии, чат, аудит, находки, документы, настройки, скиллы, компоненты)
      workspace.rs        рабочая область ~/SEO-S_WORKAREA (env SEO_S_WORKAREA), secrets.json 0600, settings.json
      store.rs            SQLite (rusqlite WAL), миграции v1, CRUD
      llm.rs              OpenAI-совместимый клиент (models, SSE stream, tool_calls, retry)
      agent.rs            ChatRuntime, run_chat, цикл, контекст, сжатие, события chat-*, tool_*
      context.rs          только estimate_tokens (остальное вычищено при рефакторинге)
      summary.rs          StructuredSummary + validate
      net.rs              анти-SSRF, fetch_url/fetch_html, лестница UA
      urls.rs             нормализация URL, шаблоны, выборка
      analyzer.rs         разбор HTML (scraper), robots/sitemap, детерминированные находки
      audit.rs            run_audit, прогресс audit-event, переанализ, compare_audits
      browser.rs          headless Chrome: fetch_page, screenshot, metrics, html_to_pdf
      mcp.rs              stdio MCP клиент (Scrapling) + HTTP MCP пользователей
      report.rs           HTML-шаблон отчёта, escape, PDF, доп. документы
      skills.rs           парсер SKILL.md, sync, каталог, skill_read, skill_save
      tools.rs            реестр 40+ инструментов, JSON-схемы, валидатор, execute_tool
      error.rs
```

## Как запускать/проверять
```bash
cd ui && npm install && npm run build
cd ../src-tauri && cargo test            # 35 passed, 2 ignored
cargo clippy --all-targets               # чисто
cargo fmt --check                        # чисто
# живые тесты (сеть + Chromium + Scrapling):
cargo test live_audit_example_com -- --ignored --nocapture
cargo test live_scrapling_lists_tools -- --ignored --nocapture
# сборка приложения (только релиз, debug не собирать):
cd .. && cargo tauri build               # -> src-tauri/target/release/bundle/macos/SEO-S.app + dmg
```
Рабочая область по умолчанию `~/SEO-S_WORKAREA/` (можно задать `SEO_S_WORKAREA`).
Секреты — `config/secrets.json` (0600), настройки — `config/settings.json`, БД — `data/app.db`.

## Состояние на конец сессии
- Реализованы этапы 1–7 ТЗ в объёме рабочего MVP: онбординг, сессии, чат со стримингом,
  агент с инструментами, аудит, находки/переанализ, PDF, документы, настройки, скиллы,
  MCP Scrapling, Chromium/PDF, бандл macOS.
- Проверки: 35 юнит/интеграционных тестов + 2 `#[ignore]` (оба проходят вживую), clippy 0,
  fmt clean; живой аудит `example.com` даёт 7 находок и PDF; Scrapling отдаёт 17 инструментов;
  `cargo tauri build --debug` собирает `.app` и `.dmg`; бандл запускается и синхронизирует 172 скилла.
- **Git**: локальный репозиторий инициализирован; чекпойнт `54c2789`
  (`checkpoint: SEO-S перед рефакторингом`). Изменения рефакторинга лежат **в рабочем дереве,
  не закоммичены** (готовое сообщение: `refactor: full cleanup pass — dead code, warnings, formatting`).
  В корне есть неотслеживаемый `YouTube Cover.png`, появившийся во время сессии — НЕ трогать.
- **Рефакторинг**: убраны мёртвый код (`context.rs` 380→34 строки, `advance_coverage`,
  `templates_with_examples` и т.п.), дублирование (`map_artifact`, `timestamp`, `ChatRuntime`),
  предупреждения clippy, выполнен `cargo fmt`; добавлены 3 адресных `allow(too_many_arguments)`.
  Тесты уменьшились 39→35 за счёт удаления 4 тестов удалённого мёртвого кода.

## Найденные, но НЕ исправленные проблемы (FOUND, NOT TOUCHED)
1. `report.rs:79` — `reaudit = audit.id > 1` использует глобальный ID, а не число прогонов
   сессии; первый аудит не-первой сессии помечается «повторным».
2. `net.rs:144` — redirect policy не резолвит DNS редиректа: возможен SSRF через внутренний
   хост на редиректе.
3. `browser.rs:113` — Chromium не фильтрует приватные подресурсы (проверяется только URL
   навигации).
4. `tools.rs:1064` — `report_save_as` принимает произвольный `target_dir` из аргументов агента.
5. `workspace.rs:198` — права 0600 на секреты только под Unix, на Windows ACL не ставятся.

## Что осталось / риски
- Scrapling sidecar и браузеры Patchright собраны и встроены в поставку для macOS arm64;
  для других платформ их нужно собрать отдельно.
- Сборка/проверка под Windows/Linux не выполнялась; ресурсы браузера/Scrapling под них не
  скачаны.
- Реальный провайдер с фронтирной моделью не тестировался: цикл агента проверен mock-SSE
  сервером с tool calling; живой аудит проверен без LLM-шага.
- В браузере нет отдельных инструментов `browser_console`/`browser_network`/`browser_act`
  (есть open/render, screenshot, metrics).
- Крупные файлы `tools.rs`, `store.rs`, `analyzer.rs`, `agent.rs` не разбиты на подмодули.
- `context.rs` больше не содержит сборку секций контекста из ТЗ (агент собирает промпт в
  `build_system_prompt`), это сознательное удаление мёртвого кода.
- Debug-сборку приложения не собирать; артефакты debug в `src-tauri/target/debug` не удалять.

## Правила/привычки работы с этим пользователем
- Общение и комментарии в коде — по-русски; без иероглифов.
- Любой код — через скилл `ponytail` (минимальное полное решение); рефакторинг — через
  `refactoring`; для багов — `diagnosing-bugs`; безопасность — `security-audit`.
- Коммиты крупные и редкие; **не пушить** без явной просьбы. Секреты не светить в чат/логи.
- Не трогать чужие/неотслеживаемые файлы.

# Skills — готовые SEO-скиллы для нашего агента

Собрано 22.12.2026 из открытых репозиториев (только лицензия MIT).
Формат — Agent Skills: папка со `SKILL.md` (описание + инструкции) и, где нужно,
`references/`, `scripts/`, `assets/`.

## Что лежит

| Папка | Источник | Лицензия | Скиллов | Чем полезна |
|---|---|---|---|---|
| `claude-seo/` | [AgriciDaniel/claude-seo](https://github.com/AgriciDaniel/claude-seo) | MIT | 30 (+8 расширений) | Самый полный набор: технический аудит, контент/E-E-A-T, schema, sitemap, скорость, GEO/AEO, e-commerce, отчёты PDF/HTML. |
| `seo-skills-illyism/` | [Illyism/seo-skills](https://github.com/Illyism/seo-skills) | MIT | 32 | Аудиты + on-page, перелинковка, заголовки, копирайтинг, контент, GEO/AEO, Search Console. |
| `seo-agent-skills-akootahq/` | [akootahq/seo-agent-skills](https://github.com/akootahq/seo-agent-skills) | MIT | 26 | Цикл «аудит → фикс → проверка фикса», бренд-контекст, page-check, отчёт клиенту. |
| `seo-geo-skills-rankxai/` | [rankxai/seo-geo-skills](https://github.com/rankxai/seo-geo-skills) | MIT | 2 | Проверки с оценкой доказательности: доступ AI-краулеров, sitemap, обход сайта, GSC. |
| `yandex-seo-rdsolod/` | [rdsolod-ui/claude-yandex-seo](https://github.com/rdsolod-ui/claude-yandex-seo) | MIT | 1 | Глубокий скилл под Яндекс: Вебмастер, Метрика, поведенческие/коммерческие факторы, региональность, фильтры, ИКС, GEO под Алису. Русскоязычный. |
| `ru-seo-skill-denis/` | [deniskobyalko-tech/ru-seo-skill](https://github.com/deniskobyalko-tech/ru-seo-skill) | MIT | 1 | Доказательный SEO-аудит для RU-рынка (T-E-E-A, сигналы Google, Яндекс) + чек-лист запуска по 152-ФЗ/РКН. |
| `claude-seo-geo-sorank/` | [Thibaultbm/claude-seo-geo](https://github.com/Thibaultbm/claude-seo-geo) | MIT | 27 | SEO+GEO аудит на 15 категорий, PDF-отчёт (правила вёрстки и проверяемых утверждений), конкурентный анализ, schema, страницы под контент, падение трафика, AI-сайтбилдеры. |
| `seo-skills-kitful/` | [Kitful/seo-skills](https://github.com/Kitful/seo-skills) | MIT | 22 | Контент и копирайтинг: brief, статья без «ИИ-следа», title, описание товара, FAQ, перелинковка, обновление контента. |
| `claude-seo-skills-jakelabate/` | [JakeLabate/Claude-SEO-Skills](https://github.com/JakeLabate/Claude-SEO-Skills) | MIT | 20 | Детальные технические аудиты с чек-листами и обоснованиями: canonical, meta, schema, sitemap, robots, редиректы, заголовки, CWV, soft-404, каннибализация. |
| `claude-seo-skills-socialscript/` | [social-script/claude-seo-skills](https://github.com/social-script/claude-seo-skills) | MIT | 2 | Контент под Google и AI-ответы + правила веб-копирайтинга (тон, боли клиента, заголовки, CTA, без выдуманных фактов). |
| `seo-s-report-pdf/` | собственный скилл SEO-S | — | 1 | Печатная вёрстка и редактура PDF-отчётов: спокойный документный стиль, A4, типографика, структура и читаемость без визуального шума. |

Итого: **172 файла `SKILL.md`**: 171 из открытых репозиториев (в каждой папке
сохранён оригинальный `LICENSE`) и 1 собственный скилл `seo-s-report-pdf`.

## Что вырезано при копировании

Чтобы не тащить мусор в проект, удалены `.git`, CI-конфиги, тесты, скриншоты,
install-скрипты, примеры, картинки-ассеты и evals. Сами скиллы, их `references/`
и справки на месте. Скрипты внутри скиллов не запускаются приложением — они
оставлены как справочный материал.

## На заметку

- Скрипты из репозиториев **не запускались и не проверялись** — в приложении
  исполняемого кода скиллов нет, используются только инструкции и чек-листы.
- Часть скиллов рассчитана на внешние API (DataForSEO, Ahrefs, GSC, PageSpeed,
  Wordstat). Без ключей они не работают, но их методики и чек-листы полезны.
- Скилл `seo-audit-pdf` (Sorank) требует «красивый» фиксированный PDF; в нашем
  приложении приоритет у ТЗ: один простой читаемый PDF без дизайнерских изысков,
  но правила «каждое утверждение измерено» и «блок не рвётся между страницами»
  берём на вооружение.
- Отдельный репозиторий `mozgii/mozgii-library-skills-seo` (34 скилла, включая
  Яндекс) **не взят**: лицензия PolyForm Noncommercial. Его темы закрыты
  `yandex-seo-rdsolod` и `ru-seo-skill-denis`.
- `Horosheff/google-yandex-seo-skill` не взят: скилл завязан на встроенные
  Node-скрипты, а мы их не исполняем; полезные темы уже покрыты другими наборами.
- Свои скиллы можно добавлять прямо в эту папку отдельными подпапками с
  `SKILL.md`.

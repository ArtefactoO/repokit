# repokit

Статический CLI на Rust с `tree-sitter` для навигации, проверки документации и архитектурных границ в полиглотных репозиториях (Go, TypeScript/TSX, Python, Rust, SQL, OpenAPI, ADR).

На машине разработчика и в CI не требуются Rust, Python или Node. В репозиторий кладется обертка `scripts/repokit`, которая сама скачивает нужный бинарь под ОС и архитектуру из GitHub Releases в `~/.cache/repokit/<version>/` и сверяет `SHA256SUMS.txt`.

## Быстрое подключение к репозиторию

1. Скачайте обертку в свой проект:

```sh
mkdir -p scripts
curl -fsSL https://raw.githubusercontent.com/ArtefactoO/repokit/main/wrapper/repokit -o scripts/repokit
chmod +x scripts/repokit
```

2. Инициализируйте каркас (автодетект стека, `.repokit.toml`, `AGENTS.md`, `CLAUDE.md`, Stop-хуки для Claude/Codex и первый `docs/CODEMAP.md`):

```sh
./scripts/repokit init
```

3. Проверьте список рекомендаций и приведите в порядок сгенерированный `.repokit.toml`:

```sh
./scripts/repokit audit
./scripts/repokit sync
```

После этого любой разработчик или агент делает `git clone` и сразу запускает `./scripts/repokit check` без ручной установки тулзы.

## Основные команды

| Команда | Что делает | Когда вызывать |
|---|---|---|
| `./scripts/repokit init` | Определяет стек и создает стартовые `.repokit.toml`, `AGENTS.md`, `CLAUDE.md`, агентские Stop-хуки и `docs/CODEMAP.md` | Один раз при подключении к репо |
| `./scripts/repokit sync` | Перегенерирует `docs/CODEMAP.md` и сразу запускает `doc-lint` + `arch-lint` | Перед коммитом после правок |
| `./scripts/repokit check` | Проверяет актуальность `docs/CODEMAP.md`, `doc-lint` и `arch-lint` без записи файлов | В агентских Stop-хуках и в CI |
| `./scripts/repokit audit` | Неблокирующий чеклист пробелов (наличие `AGENTS.md`, доменных `AGENTS.md`, хуков, CI, правил `arch_lint` и лимита god-файлов) | При настройке репо и раз в спринт |
| `./scripts/repokit impact --base origin/main` | Показывает измененные модули, транзитивный blast radius по графу импортов, задетые фронт-потребители API и доки для ревью | Перед ревью и при крупных рефакторингах |
| `./scripts/repokit symbols <query>` | Быстрый поиск символов по живому `tree-sitter` индексу | Когда нужно найти тип/функцию без LSP |
| `./scripts/repokit doctor` | Проверяет обязательные и опциональные CLI-инструменты из `.repokit.toml` | При онбординге нового разработчика |

## Что проверяет `repokit check`

- **Карта кода (`codemap --check`):** дерево модулей по явному allowlist, экспортируемые типы/интерфейсы/функции, граф зависимостей модулей, React-роуты, UI-примитивы, CSS-токены, связка `web -> API`, эндпоинты из OpenAPI и Go `http.ServeMux`, таблицы из SQL-миграций, имена переменных из `.env.example`, скрипты `package.json` и индекс ADR.
- **Документация (`doc-lint`):** лимит строк для корневого и доменных `AGENTS.md`, битые относительные ссылки, битые пути к файлам в бэктиках, запрет `file:line` в прозе (эскейп `<!-- ref-line-ok -->`) и валидация YAML front-matter `anchors: [...]` по живому `tree-sitter` индексу.
- **Архитектура, размер, дубли, env и комментарии (`arch-lint`):**
  - запрещенные импорты между модулями и запрещенные regex-шаблоны (например, сырой `fetch(` или хардкод цветов в UI, эскейп `// arch-ok`);
  - запрет циклических зависимостей между модулями (`forbid_cycles = true`, с `allow_cycle_modules`);
  - синхронность переменных окружения из кода с `.env.example` (`[arch_lint.env_sync]`);
  - AST-детектор дублирующихся функций от N строк через `tree-sitter` (`[arch_lint.duplicates]`);
  - бюджет строк на файл (`[arch_lint.file_size]` с храповиком `allow_max`);
  - гигиена комментариев (`[arch_lint.comments]`: лимит длины блока, запрет баннеров, мертвые ссылки на `docs/` и `ADR-NNNN`, опциональные теги `WHY:` / `INVARIANT:` / `SECURITY:`).
- **Аудит (`audit`):** неблокирующий чеклист пробелов (покрытие `AGENTS.md`, хуки, CI, циклы и неиспользуемые модули-сироты).

## Интеграция с CI

### GitHub Actions

```yaml
jobs:
  repokit:
    runs-on: ubuntu-24.04
    timeout-minutes: 5
    steps:
      - uses: actions/checkout@v5
      - run: ./scripts/repokit check
```

### GitLab CI

```yaml
repokit:
  image: alpine:3.21
  script:
    - apk add --no-cache curl tar
    - ./scripts/repokit check
```

## Интеграция с агентами (Antigravity, Claude Code и Codex)

Команда `repokit init` автоматически создает Stop-хуки, которые при наличии изменений в рабочем дереве обновляют `docs/CODEMAP.md` и проверяют `doc-lint` + `arch-lint` за ~0.15с:

- `.agents/hooks.json` (Antigravity: `../scripts/repokit hook-stop --format agy --sync`, возвращает строгий JSON `{}` или `{"decision":"continue","reason":"..."}`)
- `.claude/settings.json` (Claude Code: `./scripts/repokit hook-stop --format claude --sync`)
- `.codex/hooks.json` (Codex: `./scripts/repokit hook-stop --format codex --sync`)

В корневой `AGENTS.md` достаточно добавить две короткие строки:

```markdown
- Начинай с [docs/CODEMAP.md](docs/CODEMAP.md): карта модулей, зависимостей, UI-роутов, токенов, API и таблиц БД.
- Перед коммитом запусти `./scripts/repokit sync` (обновляет `docs/CODEMAP.md` и проверяет `doc-lint` + `arch-lint`).
```

## Примеры `.repokit.toml`

Готовые шаблоны под разные стеки лежат в [examples/](examples/):

- [examples/go-ts.toml](examples/go-ts.toml): Go backend + React/Vite SPA + PostgreSQL + OpenAPI + ADR.
- [examples/python-tsx.toml](examples/python-tsx.toml): Python API + React/Expo frontend.
- [examples/rust-ts.toml](examples/rust-ts.toml): Rust workspace/crates + TypeScript клиенты/воркеры + SQL.

## Обновление версии в проекте

Поменяйте тег в строке `REPOKIT_VERSION` внутри `scripts/repokit` вашего проекта. При следующем запуске обертка сама скачает новую версию в кэш и проверит `SHA256SUMS.txt`.

## Планы и идеи

Кандидаты в следующие релизы и отложенные идеи собраны в [TODO.md](TODO.md).

## Сборка из исходников

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

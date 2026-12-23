# repokit

Единый статический CLI на Rust с `tree-sitter` для навигации, проверки документации и архитектурных границ в полиглотных репозиториях (Go, TypeScript/TSX, Python, Rust, SQL, OpenAPI, ADR).

## Возможности

- `repokit init`: определяет стек проекта и создает стартовые `.repokit.toml`, `AGENTS.md`, `CLAUDE.md`, агентские Stop-хуки и `docs/CODEMAP.md`.
- `repokit audit`: неблокирующий чеклист пробелов в гигиене репозитория (доки, доменные `AGENTS.md`, хуки, CI, правила `arch_lint` и лимит на god-файлы).
- `repokit codemap [--check]`: генерирует компактный `docs/CODEMAP.md` по явному allowlist директорий (модули, экспортируемые символы, граф зависимостей модулей, React-роуты, UI-примитивы, CSS-токены, HTTP API из OpenAPI и Go mux, таблицы из SQL-миграций, переменные из `.env.example`, скрипты `package.json`, ADR).
- `repokit doc-lint`: проверяет лимит строк `AGENTS.md`, относительные ссылки, пути в бэктиках, запрет `file:line` и якоря `anchors` в YAML front-matter по живому `tree-sitter` индексу.
- `repokit arch-lint`: проверяет запрещенные импорты между модулями, запрещенные шаблоны и бюджет строк на файл (`[arch_lint.file_size]` с храповиком `allow_max` против god-файлов).
- `repokit check`: запускает `codemap --check`, `doc-lint` и `arch-lint` одним вызовом (обычно ~0.1с).
- `repokit sync`: перегенерирует `CODEMAP.md` и сразу прогоняет `doc-lint` и `arch-lint`.
- `repokit impact [--base <ref>]`: показывает задетые модули, транзитивный blast radius по графу зависимостей, задетые фронт-потребители API и документы для проверки.
- `repokit symbols <query>`: поиск символов по живому индексу без LSP.
- `repokit doctor`: проверка обязательных и опциональных локальных инструментов из `.repokit.toml`.

## Подключение к проекту без ручной установки

Скопируйте [wrapper/repokit](wrapper/repokit) в `scripts/repokit` вашего репозитория и создайте `.repokit.toml` в корне:

```sh
chmod +x scripts/repokit
./scripts/repokit sync
./scripts/repokit check
```

При первом запуске `scripts/repokit` скачивает нужную версию бинаря из GitHub Releases в `~/.cache/repokit/<version>/repokit`, проверяет SHA-256 и дальше запускает его локально из кэша. На машине разработчика и в CI не требуются Rust, Python или Node.

## Минимальный `.repokit.toml`

```toml
[project]
name = "my-service"
summary = "Короткое описание сервиса"

[codemap]
output = "docs/CODEMAP.md"
include_dirs = ["cmd", "internal", "web/src"]
exclude_patterns = ["_test.go", ".test.ts", ".test.tsx"]
openapi = "web/openapi.json"
migrations_dir = "migrations"
adrs_dir = "docs/adr"
env_file = ".env.example"
package_json = "web/package.json"

[frontend]
routes_file = "web/src/main.tsx"
primitives_files = ["web/src/components/ui.tsx"]
token_files = ["web/src/theme.css"]
api_scan_dirs = ["web/src/api", "web/src/routes", "web/src/components"]

[doc_lint]
include = ["AGENTS.md", "README.md", "docs/**/*.md", "internal/*/AGENTS.md", "web/AGENTS.md"]
max_agents_lines = 80
max_domain_agents_lines = 45

[[arch_lint.rules]]
name = "ui-components-no-routes"
from = ["web/src/components/**"]
forbid_imports = ["web/src/routes"]
reason = "UI-компоненты не должны зависеть от страниц"
```

## Сборка из исходников

```sh
cargo test
cargo build --release
```

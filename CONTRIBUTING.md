# Contributing to mcBrowser

Open an issue for significant changes. Include build or test results with a pull request. Contributions use the project license in [LICENSE](LICENSE).

## Сборка из исходников

Для разработки установите инструменты сборки Tauri для своей ОС, Rust stable, Node из `.node-version` и pnpm из `package.json`. Из корня проекта выполните

```sh
pnpm install --frozen-lockfile
pnpm tauri dev
```

Для образа Apple Silicon используйте `pnpm tauri build --bundles dmg`, для Windows x64 — `pnpm tauri build --bundles nsis`. Перед сборкой проект подготавливает компоненты в `src-tauri/runtime/` и сверяет SHA-256 с [закреплёнными дистрибутивами](packaging/desktop-runtimes.json). Проверенные файлы можно использовать повторно.

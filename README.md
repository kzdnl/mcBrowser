# mcBrowser

mcBrowser — менеджер постоянных браузерных профилей для Windows и macOS. Приложение на Rust, Tauri 2 и React использует собственный облачный сервис. Вход по коду из письма создаёт сессию устройства. Для разблокировки облачного хранилища нужен отдельный пароль.

## Запуск

Установите зависимости Tauri для своей ОС, Rust stable, Node из `.node-version` и pnpm из `package.json`. Из корня проекта выполните:

```sh
pnpm install --frozen-lockfile
pnpm tauri dev
```

На Apple Silicon команда `pnpm tauri build --bundles dmg` собирает образ для macOS. На Windows x64 команда `pnpm tauri build --bundles nsis` собирает установщик.

Сервис аккаунтов расположен в `account-api/`. Конфигурация сервера и инструкции развёртывания находятся в `deploy/`. Форматы профилей и порядок восстановления описаны в [документации mcBrowser](docs/mcbrowser.md). Исходный код приложения доступен под [AGPL-3.0](LICENSE).

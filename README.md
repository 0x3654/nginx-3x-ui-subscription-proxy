<p align="center">
  <h1>nginx-3x-ui-subscription-proxy</h1>
  <p><b>One subscription URL for all your 3x-ui servers</b></p>
  <p>Merges subscriptions from several <a href="https://github.com/MHSanaei/3x-ui">3x-ui</a> panels into a single endpoint: configs are concatenated, traffic stats and profile headers are aggregated, and a dead or slow panel never stalls the client. One static Rust binary in a 5 MB image.</p>
  <p>
    <a href="#quick-start">Quick start</a> ·
    <a href="#before--after">Before / after</a> ·
    <a href="#features">Features</a> ·
    <a href="#configuration">Configuration</a> ·
    <a href="#how-it-works">How it works</a> ·
    <a href="#building-and-testing">Building & testing</a> ·
    <a href="#русский">Русский</a>
  </p>
  <p>
    <a href="https://github.com/0x3654/nginx-3x-ui-subscription-proxy/actions/workflows/build.yml"><img src="https://img.shields.io/github/actions/workflow/status/0x3654/nginx-3x-ui-subscription-proxy/build.yml?style=for-the-badge&logo=githubactions&label=build" alt="Build"></a>
    <a href="https://github.com/0x3654/nginx-3x-ui-subscription-proxy/actions/workflows/tests.yml"><img src="https://img.shields.io/github/actions/workflow/status/0x3654/nginx-3x-ui-subscription-proxy/tests.yml?style=for-the-badge&logo=githubactions&label=smoke%20tests" alt="Smoke tests"></a>
    <a href="https://github.com/0x3654/nginx-3x-ui-subscription-proxy/pkgs/container/nginx-3x-ui-subscription-proxy"><img src="https://img.shields.io/badge/ghcr.io-0x3654%2Fnginx--3x--ui--subscription--proxy-2496ED?style=for-the-badge&logo=docker&label=image" alt="Image"></a>
    <img src="https://img.shields.io/badge/image%20size-5%20MB-2ea44f?style=for-the-badge" alt="Image size">
    <img src="https://img.shields.io/badge/linux-amd64%20%7C%20arm64-blue?style=for-the-badge&logo=linux" alt="Platforms">
    <img src="https://img.shields.io/badge/rust-1.100%20%7C%20axum%20%7C%20rustls-DEA5DD?style=for-the-badge&logo=rust" alt="Rust">
    <img src="https://img.shields.io/badge/license-MIT-green?style=for-the-badge" alt="License">
  </p>
  <p><sub>OpenResty + Lua up to <b>v1.0.0</b> (last image 2026-11-22) · Rust since <b>v2.0.0</b>, 2026-12-23</sub></p>
</p>

> [!NOTE]
> Started as a fork of [apa4h/nginx-3x-ui-subscription-proxy](https://github.com/apa4h/nginx-3x-ui-subscription-proxy) (OpenResty + Lua). Rewritten in Rust on 2026-12-23 with the same environment contract, the same log lines and byte-identical responses. The Lua build lives in the git history up to commit `95d26ce`.

# English

## Before / after

Drop-in replacement for the OpenResty image: same variables, same endpoints (`/<SUB>/<sub_id>`, `/healthz`), same access and error log lines. Measured on a 960 MB VPS (production, amd64) and locally (arm64, fake upstream, TLS on).

| | OpenResty + Lua (v1.0.0) | Rust (v2.0.0) |
|---|---|---|
| Image on disk, amd64 | 235 MB | 5 MB |
| Image to pull, compressed | 64 MB | 1.6 MB |
| RSS at rest, production VPS | 11.9 MiB | 1.1 MiB |
| RSS at rest / under load, benchmark | 6.5 / 8.0 MiB | 2.3 / 2.8 MiB |
| Processes | 3 (tini, nginx master, worker) | 1, serving as uid 65534 |
| Cold start to the first `200` | ~200 ms | ~150 ms |
| Shell in the image | yes (alpine) | no (`FROM scratch`) |
| Upstream HTTPS check | certificate chain, no host name | chain + host name |
| TLS for clients | HTTP/1.1 | HTTP/1.1 + HTTP/2 |
| Access log | stdout, common log format | the same |
| CPU per request / per TLS handshake | 0.35 / 2.2 ms | 0.54 / 4.0 ms |

> [!IMPORTANT]
> The image has no shell and no package manager: there is nothing to `docker exec` into. The binary runs its own `HEALTHCHECK` (`healthcheck` subcommand) and writes only to stdout and stderr.

> [!NOTE]
> CPU per request is slightly higher than with nginx (rustls/ring against OpenSSL). For a service that is hit a few times a day that is noise; the wins are memory (3x less) and image size (50x less).

### Flow

[![Flow](https://i.postimg.cc/pX59gV8h/temp-Image1-Z8b-SK.avif)](https://postimg.cc/8jDPvSZN)

## Features

| | |
|---|---|
| Parallel fetch | every panel is asked at the same time, each capped by `FETCH_TIMEOUT_MS` (2 s): the client waits for the slowest panel, not for the sum |
| Merge | base64 bodies are decoded, concatenated in `SERVERS` order and encoded back |
| Traffic stats | `Subscription-Userinfo`: upload and download summed, total and expire are the minimum across panels |
| Profile headers | `Profile-Title`, `Profile-Update-Interval`, `Announce`, `Support-Url`, `Profile-Web-Page-Url` taken from the first panel that sends them |
| Happ routing | `Routing-Enable` / `Routing` emitted only when a panel has rules |
| Resilience | 400/404 from a panel is a warning (the sub id is unknown there); `502` only when no panel returned a config |
| TLS | optional termination with a mounted certificate (`TLS_MODE=on`); upstream TLS verified against the system CA bundle |
| Footprint | one static musl binary on `scratch`, linux/amd64 and linux/arm64 |

## Header processing

### Subscription-Userinfo

Aggregated over all panels that returned a config:

- `upload`: sum of upload traffic
- `download`: sum of download traffic
- `total`: minimum quota across panels, so the client never shows more than the tightest limit
- `expire`: minimum expiry across panels; `0` means unlimited and never wins the minimum

### Profile headers

The first panel in `SERVERS` order that sends a header wins:

- `Profile-Title`, `Profile-Update-Interval`: profile name and update interval
- `Announce`: announcement text (base64-prefixed, as 3x-ui sends it; understood by Happ and v2raytun)
- `Support-Url`, `Profile-Web-Page-Url`: shown by clients as buttons
- `Routing-Enable` / `Routing`: Happ routing rules (the "Advanced" subscription setting in 3x-ui). 3x-ui always sends `Routing-Enable` (true/false) and adds `Routing` only when rules exist; the proxy emits the pair only when at least one panel provides rules, with `Routing-Enable: true`. An explicit `false` means the same to a client as no header, and a naive pass-through could pair one panel's `false` with another panel's rules.

### Resilience

- Upstreams are fetched in parallel, each capped at `FETCH_TIMEOUT_MS`; a timeout or an error on one panel never blocks the others.
- An unknown sub id on a panel (400 on 3x-ui v3.0, 404 since v3.4) is a warning, the merge continues.
- Any other unexpected status is a warning too; the proxy answers `502 No configs available` only when no panel yielded a config.

## Important notes

1. Every client must have the same **subscription ID** on all your panels.
2. Subscription encryption must be enabled on all 3x-ui panels.

## Quick start

```bash
git clone https://github.com/0x3654/nginx-3x-ui-subscription-proxy.git
cd nginx-3x-ui-subscription-proxy
cp .env.template .env
# edit .env
docker compose up -d
```

The compose file pulls `ghcr.io/0x3654/nginx-3x-ui-subscription-proxy:latest`, so updates arrive with `docker compose pull && docker compose up -d`.

## Configuration

| Variable | Description |
|----------|-------------|
| `TLS_MODE` | `on` terminates TLS with the certificate mounted at `/etc/nginx/ssl/` (see below), `off` serves plain HTTP. Default: `off`. |
| `PATH_SSL_KEY` | Host directory with `fullchain.pem` and `privkey.pem` (a certbot `live` directory), used by the compose file for the mounts. |
| `SITE_HOST` | Domain name, informational (the proxy answers on any `Host`). |
| `SITE_PORT` | Port the proxy listens on (e.g. `443`, `2097`). Default: `443`. |
| `SERVERS` | 3x-ui subscription base URLs, whitespace separated; the sub id is appended to each one as is. |
| `SUB` | Static path segment in front of the sub id. Default: `sub`. |
| `FETCH_TIMEOUT_MS` | Per-upstream request budget (connect + send + read), milliseconds. Default: `2000`. |
| `VERIFY_UPSTREAM_TLS` | Verify upstream certificates and host names against the system CA bundle. Default: `on`; `off` for self-signed panels. |

### Subscription URL format

```
https://subserver.example:2097/sub/subscription_ID
```

- `subserver.example` and the port come from `SITE_HOST` / `SITE_PORT`
- `sub` is the `SUB` value
- `subscription_ID` is the client's sub id in 3x-ui, the same on every panel

### Example

```dotenv
PATH_SSL_KEY=/etc/letsencrypt/live/sub.example.com
SITE_HOST=sub.example.com
SITE_PORT=443
SERVERS="https://server1.com/sub/ https://server2.com/sub/"
SUB=sub
TLS_MODE=on
```

## TLS certificate

> [!NOTE]
> Certbot runs on the **host**, not in the container. The container only mounts the generated files.

1. Stop the container while certbot needs port 80: `docker compose down`
2. Issue the certificate on the host: `sudo certbot certonly --standalone -d sub.example.com`
3. Point `PATH_SSL_KEY` at `/etc/letsencrypt/live/sub.example.com` and set `TLS_MODE=on`
4. `docker compose up -d`

The compose file mounts `fullchain.pem` and `privkey.pem` read-only. The key is read once at start as root (certbot's `privkey.pem` is `0600`), then the process drops to uid 65534. Renewed certificates need a restart:

```cron
0 3 * * * cd /path/to/nginx-3x-ui-subscription-proxy && docker compose restart
```

## How it works

1. `GET /<SUB>/<sub_id>` - for every `SERVERS` entry the proxy requests `<entry> + <sub_id>` in parallel (HTTP/1.1, no redirects, `FETCH_TIMEOUT_MS` budget each).
2. Every body that decodes as base64 is a config: configs are concatenated in `SERVERS` order, stats and headers are aggregated, the result is encoded back and sent with the passthrough headers. No configs at all - `502 No configs available`.
3. `GET /healthz` answers `200 ok`, anything else `404`.
4. Logs: an access line per request on stdout (common log format plus the time spent), `warn` and `error` lines on stderr with the nginx-style timestamps.
5. `SIGTERM` (docker stop) stops accepting new connections and lets running requests finish for up to 5 seconds.

## Building and testing

```bash
# image; unit tests run as a build stage, a failed test fails the build
docker build -t nginx-3x-ui-subscription-proxy .

# smoke suite: a fake 3x-ui upstream in python and 10 cases - merge, 400/404,
# timeouts, 500, parallel fetch, healthz, a custom CA, a self-signed panel
tests/run.sh

# unit tests alone
docker run --rm -v "$PWD":/build -w /build rust:1.100-alpine3.22 cargo test --release

# run a local build with your .env and certificates (tags it as the published
# image locally, so compose picks it up without pulling)
docker build -t ghcr.io/0x3654/nginx-3x-ui-subscription-proxy:latest .
docker compose up -d --pull never
```

### Project structure

```
.
├── src/main.rs          # the whole proxy: env, upstream fetch, merge, TLS server, healthcheck
├── Cargo.toml
├── Cargo.lock
├── Dockerfile           # rust:alpine (tests, then release) -> scratch
├── tests/
│   ├── run.sh           # hermetic docker smoke suite
│   └── upstream.py      # fake 3x-ui upstream
├── .github/workflows/
│   ├── build.yml        # ghcr.io image, amd64 + arm64, on push to main and v*.*.* tags
│   └── tests.yml        # smoke suite on pushes and pull requests to main
├── docker-compose.yml   # published image, .env, certificate mounts
├── .env.template
└── README.md
```

## License

MIT. See `LICENSE`.

## Contributing

Issues and pull requests are welcome.

---

# Русский

<p align="center">
  <p><b>Одна ссылка подписки для всех ваших серверов 3x-ui</b></p>
  <p>Объединяет подписки с нескольких панелей <a href="https://github.com/MHSanaei/3x-ui">3x-ui</a> в один эндпоинт: конфиги склеиваются, статистика трафика и заголовки профиля агрегируются, а зависшая или мёртвая панель не тормозит клиента. Один статический бинарник на Rust в образе на 5 МБ.</p>
  <p><sub>OpenResty + Lua до <b>v1.0.0</b> (последний образ 22.11.2026) · Rust с <b>v2.0.0</b>, 23.12.2026</sub></p>
</p>

> [!NOTE]
> Начался как форк [apa4h/nginx-3x-ui-subscription-proxy](https://github.com/apa4h/nginx-3x-ui-subscription-proxy) (OpenResty + Lua). 23.12.2026 переписан на Rust с тем же контрактом переменных, теми же строками логов и побайтно теми же ответами. Lua-сборка осталась в истории git до коммита `95d26ce`.

## Было / стало

Замена образа OpenResty без изменений конфигурации: те же переменные, те же эндпоинты (`/<SUB>/<sub_id>`, `/healthz`), те же строки access- и error-лога. Замеры на VPS с 960 МБ (прод, amd64) и локально (arm64, фейковый апстрим, TLS включён).

| | OpenResty + Lua (v1.0.0) | Rust (v2.0.0) |
|---|---|---|
| Образ на диске, amd64 | 235 МБ | 5 МБ |
| Скачать, сжатый | 64 МБ | 1.6 МБ |
| RSS в покое, прод VPS | 11.9 MiB | 1.1 MiB |
| RSS в покое / под нагрузкой, бенчмарк | 6.5 / 8.0 MiB | 2.3 / 2.8 MiB |
| Процессы | 3 (tini, master nginx, worker) | 1, работает от uid 65534 |
| Холодный старт до первого `200` | ~200 мс | ~150 мс |
| Shell в образе | есть (alpine) | нет (`FROM scratch`) |
| Проверка HTTPS апстримов | цепочка сертификатов, без имени хоста | цепочка + имя хоста |
| TLS для клиентов | HTTP/1.1 | HTTP/1.1 + HTTP/2 |
| Access-log | stdout, common log format | тот же |
| CPU на запрос / на TLS-рукопожатие | 0.35 / 2.2 мс | 0.54 / 4.0 мс |

> [!IMPORTANT]
> В образе нет ни shell, ни пакетного менеджера: `docker exec` внутрь нечего. Бинарь сам выполняет свой `HEALTHCHECK` (подкоманда `healthcheck`) и пишет только в stdout и stderr.

> [!NOTE]
> CPU на запрос чуть выше, чем у nginx (rustls/ring против OpenSSL). Для сервиса, к которому обращаются несколько раз в день, это шум; выигрыш - память (в 3 раза меньше) и размер образа (в 50 раз меньше).

### Схема работы

[![Схема работы](https://i.postimg.cc/pX59gV8h/temp-Image1-Z8b-SK.avif)](https://postimg.cc/8jDPvSZN)

## Возможности

| | |
|---|---|
| Параллельный опрос | все панели опрашиваются одновременно, у каждой бюджет `FETCH_TIMEOUT_MS` (2 с): клиент ждёт самую медленную панель, а не сумму |
| Склейка | base64-тела декодируются, склеиваются в порядке `SERVERS` и кодируются обратно |
| Статистика | `Subscription-Userinfo`: upload и download суммируются, total и expire - минимум по панелям |
| Заголовки профиля | `Profile-Title`, `Profile-Update-Interval`, `Announce`, `Support-Url`, `Profile-Web-Page-Url` берутся у первой панели, которая их прислала |
| Маршрутизация Happ | `Routing-Enable` / `Routing` выводятся только когда у какой-то панели есть правила |
| Отказоустойчивость | 400/404 от панели - предупреждение (там не знают этот sub id); `502` только если ни одна панель не отдала конфиг |
| TLS | опциональное терминирование смонтированным сертификатом (`TLS_MODE=on`); TLS апстримов проверяется по системному бандлу CA |
| Размер | один статический musl-бинарник на `scratch`, linux/amd64 и linux/arm64 |

## Обработка заголовков

### Subscription-Userinfo

Агрегируется по всем панелям, отдавшим конфиг:

- `upload`: сумма исходящего трафика
- `download`: сумма входящего трафика
- `total`: минимальная квота по панелям, чтобы клиент не показал больше самого строгого лимита
- `expire`: минимальный срок по панелям; `0` означает unlimited и никогда не выигрывает минимум

### Заголовки профиля

Побеждает первая панель в порядке `SERVERS`, приславшая заголовок:

- `Profile-Title`, `Profile-Update-Interval`: название профиля и интервал обновления
- `Announce`: текст анонса (с base64-префиксом, как шлёт 3x-ui; понимают Happ и v2raytun)
- `Support-Url`, `Profile-Web-Page-Url`: клиенты показывают их кнопками
- `Routing-Enable` / `Routing`: правила маршрутизации Happ («Advanced» в настройках подписки 3x-ui). 3x-ui шлёт `Routing-Enable` всегда (true/false), а `Routing` только при настроенных правилах; прокси выводит пару только когда хоть одна панель прислала правила, с `Routing-Enable: true`. Явный `false` для клиента равен отсутствию заголовка, а наивный passthrough мог бы склеить `false` одной панели с правилами другой.

### Отказоустойчивость

- Апстримы опрашиваются параллельно, у каждого бюджет `FETCH_TIMEOUT_MS`; таймаут или ошибка одной панели не блокирует остальные.
- Неизвестный sub id на панели (400 в 3x-ui v3.0, 404 начиная с v3.4) - предупреждение, склейка продолжается.
- Прочие неожиданные статусы тоже логируются предупреждением; `502 No configs available` возвращается только если ни одна панель не отдала конфиг.

## Важные замечания

1. У каждого клиента должен быть одинаковый **subscription ID** на всех панелях.
2. Шифрование подписки должно быть включено на всех панелях 3x-ui.

## Быстрый старт

```bash
git clone https://github.com/0x3654/nginx-3x-ui-subscription-proxy.git
cd nginx-3x-ui-subscription-proxy
cp .env.template .env
# отредактируйте .env
docker compose up -d
```

Compose тянет `ghcr.io/0x3654/nginx-3x-ui-subscription-proxy:latest`, обновления - через `docker compose pull && docker compose up -d`.

## Настройка

| Переменная | Описание |
|------------|-----------|
| `TLS_MODE` | `on` - терминировать TLS сертификатом, смонтированным в `/etc/nginx/ssl/` (см. ниже), `off` - plain HTTP. По умолчанию: `off`. |
| `PATH_SSL_KEY` | Каталог хоста с `fullchain.pem` и `privkey.pem` (live-каталог certbot), используется compose для монтирования. |
| `SITE_HOST` | Доменное имя, информационное (прокси отвечает на любой `Host`). |
| `SITE_PORT` | Порт, на котором слушает прокси (например, `443`, `2097`). По умолчанию: `443`. |
| `SERVERS` | Базовые URL подписок 3x-ui через пробел; sub id дописывается к каждой как есть. |
| `SUB` | Статический сегмент пути перед sub id. По умолчанию: `sub`. |
| `FETCH_TIMEOUT_MS` | Бюджет на запрос к апстриму (connect + send + read), мс. По умолчанию: `2000`. |
| `VERIFY_UPSTREAM_TLS` | Проверять сертификаты и имена хостов апстримов по системному бандлу CA. По умолчанию: `on`; `off` для самоподписанных панелей. |

### Формат ссылки подписки

```
https://subserver.example:2097/sub/subscription_ID
```

- `subserver.example` и порт - из `SITE_HOST` / `SITE_PORT`
- `sub` - значение `SUB`
- `subscription_ID` - sub id клиента в 3x-ui, одинаковый на всех панелях

### Пример

```dotenv
PATH_SSL_KEY=/etc/letsencrypt/live/sub.example.com
SITE_HOST=sub.example.com
SITE_PORT=443
SERVERS="https://server1.com/sub/ https://server2.com/sub/"
SUB=sub
TLS_MODE=on
```

## TLS-сертификат

> [!NOTE]
> Certbot запускается на **хосте**, не в контейнере. Контейнер только монтирует готовые файлы.

1. Остановите контейнер, пока certbot нужен порт 80: `docker compose down`
2. Выпустите сертификат на хосте: `sudo certbot certonly --standalone -d sub.example.com`
3. Укажите `PATH_SSL_KEY=/etc/letsencrypt/live/sub.example.com` и `TLS_MODE=on`
4. `docker compose up -d`

Compose монтирует `fullchain.pem` и `privkey.pem` только для чтения. Ключ читается один раз при старте от root (`privkey.pem` у certbot с правами `0600`), затем процесс сбрасывает привилегии до uid 65534. Обновлённый сертификат требует перезапуска:

```cron
0 3 * * * cd /path/to/nginx-3x-ui-subscription-proxy && docker compose restart
```

## Как это работает

1. `GET /<SUB>/<sub_id>` - по каждой записи `SERVERS` прокси параллельно запрашивает `<запись> + <sub_id>` (HTTP/1.1, без редиректов, бюджет `FETCH_TIMEOUT_MS` на каждую).
2. Каждое тело, которое декодируется как base64, - конфиг: конфиги склеиваются в порядке `SERVERS`, статистика и заголовки агрегируются, результат кодируется обратно и отдаётся со сквозными заголовками. Ни одного конфига - `502 No configs available`.
3. `GET /healthz` отвечает `200 ok`, всё остальное - `404`.
4. Логи: строка доступа на каждый запрос в stdout (common log format плюс время обработки), строки `warn` и `error` в stderr с nginx-подобными временными метками.
5. `SIGTERM` (docker stop) прекращает принимать новые соединения и даёт текущим запросам завершиться до 5 секунд.

## Сборка и тесты

```bash
# образ; юнит-тесты идут стадией сборки, упавший тест валит сборку
docker build -t nginx-3x-ui-subscription-proxy .

# дымовой набор: фейковый апстрим 3x-ui на python и 10 кейсов - склейка, 400/404,
# таймауты, 500, параллельный опрос, healthz, свой CA, самоподписанная панель
tests/run.sh

# только юнит-тесты
docker run --rm -v "$PWD":/build -w /build rust:1.100-alpine3.22 cargo test --release

# локальная сборка с вашим .env и сертификатами (тег как у публикуемого образа,
# чтобы compose взял его без скачивания)
docker build -t ghcr.io/0x3654/nginx-3x-ui-subscription-proxy:latest .
docker compose up -d --pull never
```

### Структура проекта

```
.
├── src/main.rs          # весь прокси: окружение, опрос апстримов, склейка, TLS-сервер, healthcheck
├── Cargo.toml
├── Cargo.lock
├── Dockerfile           # rust:alpine (тесты, затем релиз) -> scratch
├── tests/
│   ├── run.sh           # герметичный docker-набор
│   └── upstream.py      # фейковый апстрим 3x-ui
├── .github/workflows/
│   ├── build.yml        # образ в ghcr.io, amd64 + arm64, при push в main и по тегам v*.*.*
│   └── tests.yml        # дымовой набор на push и pull request в main
├── docker-compose.yml   # публикуемый образ, .env, монтирование сертификатов
├── .env.template
└── README.md
```

## Лицензия

MIT. См. `LICENSE`.

## Внесение изменений

Issues и pull requests приветствуются.

//! nginx-3x-ui-subscription-proxy in Rust.
//!
//! Merges 3x-ui subscriptions from several servers into one endpoint.
//! A port of the former OpenResty/Lua build (v1.0.0, see the git history up
//! to commit 95d26ce): same environment contract, same log lines, same
//! response shapes. One static binary, no runtime files except the system
//! CA bundle.
//!
//!   GET /<SUB>/<sub_id>[/]   parallel fetch of <SERVERS entry> + <sub_id>,
//!                            base64 bodies concatenated, stats aggregated
//!   GET /healthz             liveness for HEALTHCHECK and monitoring
//!   anything else            404

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::body::Body;
use axum::Router;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use futures_util::future::join_all;
use reqwest::Client;
use tokio::signal::unix::{SignalKind, signal};

/// Same paths the OpenResty build mounted the certificate into.
const CERT_FILE: &str = "/etc/nginx/ssl/fullchain.pem";
const KEY_FILE: &str = "/etc/nginx/ssl/privkey.pem";
/// The OpenResty build served plain HTTP as 65534 (nginx workers too).
const UNPRIV_UID: u32 = 65534;
/// Upstream bodies are kilobytes; this only stops a rogue upstream from
/// exhausting memory on a 1 GB VPS.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

// ---------------------------------------------------------------------------
// configuration
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct Config {
    /// SERVERS: whitespace-separated base URLs; the sub id is appended as is
    servers: Vec<String>,
    /// SERVERS was not set at all (the Lua build answers 500 then, not 502)
    servers_unset: bool,
    /// SUB: path prefix in front of the sub id
    sub: String,
    /// SITE_PORT
    port: u16,
    /// TLS_MODE: everything but "off" enables TLS, as the esh template did
    tls: bool,
    /// FETCH_TIMEOUT_MS: per-upstream budget
    timeout: Duration,
    /// VERIFY_UPSTREAM_TLS: "off" disables certificate verification
    verify: bool,
}

impl Config {
    fn from_env() -> Self {
        let servers_raw = std::env::var("SERVERS");
        let servers_unset = servers_raw.is_err();
        let servers = servers_raw
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let port = std::env::var("SITE_PORT")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(443);
        let timeout_ms = std::env::var("FETCH_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(2000);
        Self {
            servers,
            servers_unset,
            sub: std::env::var("SUB").unwrap_or_else(|_| "sub".into()),
            port,
            tls: std::env::var("TLS_MODE").unwrap_or_else(|_| "off".into()) != "off",
            timeout: Duration::from_millis(timeout_ms),
            verify: std::env::var("VERIFY_UPSTREAM_TLS").unwrap_or_else(|_| "on".into()) != "off",
        }
    }
}

struct App {
    cfg: Config,
    client: Client,
}

// ---------------------------------------------------------------------------
// logging: nginx error_log style on stderr
// ---------------------------------------------------------------------------

fn log(level: &str, msg: &str) {
    eprintln!("{} [{}] {}", now_string(), level, msg);
}

/// Display of the error plus every source below it (reqwest hides the TLS
/// cause two levels down).
fn err_chain(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(err) = source {
        out.push_str(": ");
        out.push_str(&err.to_string());
        source = err.source();
    }
    out
}

fn now_string() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}/{m:02}/{d:02} {:02}:{:02}:{:02}", rem / 3600, rem / 60 % 60, rem % 60)
}

/// Common log format timestamp: 23/Dec/2026:14:30:19 +0000
fn clf_time() -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    format!("{d:02}/{}/{y}:{:02}:{:02}:{:02} +0000", MONTHS[(m - 1) as usize], rem / 3600, rem / 60 % 60, rem % 60)
}

/// Howard Hinnant's days-to-civil algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ---------------------------------------------------------------------------
// upstream handling (port of fetch_one + the aggregation loop)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Entry {
    config: Option<String>,
    upload: u64,
    download: u64,
    total: u64,
    expire: u64,
    profile_title: Option<String>,
    update_interval: Option<String>,
    announce: Option<String>,
    support_url: Option<String>,
    web_page_url: Option<String>,
    routing: Option<String>,
}

async fn fetch_one(client: &Client, base_url: &str, sub_id: &str, timeout: Duration) -> Entry {
    let mut entry = Entry::default();
    let url = format!("{base_url}{sub_id}");

    // no redirects, as the Lua cosocket client
    let res = match client.get(&url).send().await {
        Ok(res) => res,
        Err(err) => {
            if err.is_timeout() {
                log("error", &format!("Error fetching from {url}: timeout ({} ms budget)", timeout.as_millis()));
            } else {
                log("error", &format!("Error fetching from {url}: {}", err_chain(&err)));
            }
            return entry;
        }
    };

    let status = res.status().as_u16();
    if status == 200 {
        if let Some(userinfo) = header_str(res.headers(), "subscription-userinfo") {
            entry.upload = number_after(&userinfo, "upload=");
            entry.download = number_after(&userinfo, "download=");
            entry.total = number_after(&userinfo, "total=");
            let expire = number_after(&userinfo, "expire=");
            if expire > 0 {
                // expire=0 means unlimited, use earliest real expiration date
                entry.expire = expire;
            }
        }
        entry.profile_title = header_str(res.headers(), "profile-title");
        entry.update_interval = header_str(res.headers(), "profile-update-interval");
        entry.announce = header_str(res.headers(), "announce");
        entry.support_url = header_str(res.headers(), "support-url");
        entry.web_page_url = header_str(res.headers(), "profile-web-page-url");
        entry.routing = header_str(res.headers(), "routing");

        let oversized = res
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok())
            .is_some_and(|len| len > MAX_BODY_BYTES);
        let body = if oversized {
            log("error", &format!("Error fetching from {url}: body larger than {MAX_BODY_BYTES} bytes"));
            return entry;
        } else {
            match res.bytes().await {
                Ok(body) => body,
                Err(err) => {
                    log("error", &format!("Error fetching from {url}: {err}"));
                    return entry;
                }
            }
        };
        if body.len() > MAX_BODY_BYTES {
            log("error", &format!("Error fetching from {url}: body larger than {MAX_BODY_BYTES} bytes"));
            return entry;
        }
        match decode_base64(&body) {
            Some(decoded) => entry.config = Some(decoded),
            None => log("error", &format!("Failed to decode base64 from {url}")),
        }
    } else if status == 400 || status == 404 {
        // 3x-ui: unknown sub id — 400 in v3.0.x, 404 after the subscription
        // refactoring in v3.4
        log("warn", &format!("No such client on {url}"));
    } else {
        log("warn", &format!("Unexpected status {status} from {url}"));
    }
    entry
}

/// First header value as text (lossy: the Lua build passed bytes through).
fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
}

/// `upload=(%d+)`: the first run of digits after the key, 0 when absent.
fn number_after(s: &str, key: &str) -> u64 {
    s.find(key)
        .and_then(|i| {
            let digits: String = s[i + key.len()..].chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        })
        .unwrap_or(0)
}

/// ngx.decode_base64 was OpenSSL based: it tolerated line breaks and
/// missing padding. Same here, anything else is a failure.
fn decode_base64(input: &[u8]) -> Option<String> {
    let compact: Vec<u8> = input.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
    STANDARD
        .decode(&compact)
        .or_else(|_| STANDARD_NO_PAD.decode(&compact))
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
}

#[derive(Debug, Default)]
struct Aggregate {
    configs: Vec<String>,
    upload: u64,
    download: u64,
    total_quota: u64,
    expire: u64,
    profile_title: Option<String>,
    update_interval: Option<String>,
    announce: Option<String>,
    support_url: Option<String>,
    web_page_url: Option<String>,
    routing: Option<String>,
}

impl Aggregate {
    /// Entries without a decoded config contribute nothing, not even their
    /// stats or headers (as in the Lua loop).
    fn push(&mut self, e: Entry) {
        let Some(config) = e.config else { return };
        self.configs.push(config);
        self.upload += e.upload;
        self.download += e.download;
        if e.total > 0 {
            self.total_quota = if self.total_quota == 0 { e.total } else { self.total_quota.min(e.total) };
        }
        if e.expire > 0 {
            self.expire = if self.expire == 0 { e.expire } else { self.expire.min(e.expire) };
        }
        // passthrough headers: first upstream (in SERVERS order) wins
        self.profile_title = self.profile_title.take().or(e.profile_title);
        self.update_interval = self.update_interval.take().or(e.update_interval);
        self.announce = self.announce.take().or(e.announce);
        self.support_url = self.support_url.take().or(e.support_url);
        self.web_page_url = self.web_page_url.take().or(e.web_page_url);
        self.routing = self.routing.take().or(e.routing);
    }

    fn into_response(self) -> axum::response::Response {
        if self.configs.is_empty() {
            return text(StatusCode::BAD_GATEWAY, "No configs available\n");
        }
        // merged without a separator between configs, base64 of the whole
        let encoded = STANDARD.encode(self.configs.concat());
        let mut res = ResponseBuilder::ok("text/plain; charset=utf-8", encoded);
        let headers = res.headers_mut();
        for (name, value) in [
            ("profile-title", self.profile_title),
            ("profile-update-interval", self.update_interval),
            ("announce", self.announce),
            ("support-url", self.support_url),
            ("profile-web-page-url", self.web_page_url),
        ] {
            if let Some(value) = value {
                put_header(headers, name, &value);
            }
        }
        // Happ routing: 3x-ui sends Routing-Enable always, Routing only when
        // rules exist. Emit the pair only when rules are there: an explicit
        // "false" equals an absent header for the client.
        if let Some(routing) = self.routing {
            put_header(headers, "routing-enable", "true");
            put_header(headers, "routing", &routing);
        }
        if self.upload > 0 || self.download > 0 {
            put_header(
                headers,
                "subscription-userinfo",
                &format!("upload={}; download={}; total={}; expire={}", self.upload, self.download, self.total_quota, self.expire),
            );
        }
        res
    }
}

fn put_header(headers: &mut HeaderMap, name: &'static str, value: &str) {
    match HeaderValue::from_bytes(value.as_bytes()) {
        Ok(value) => {
            headers.insert(HeaderName::from_static(name), value);
        }
        Err(_) => log("warn", &format!("Skipping header {name}: not a valid header value")),
    }
}

// ---------------------------------------------------------------------------
// HTTP server
// ---------------------------------------------------------------------------

fn text(status: StatusCode, body: &'static str) -> axum::response::Response {
    ResponseBuilder::new(status, "application/octet-stream", body.len(), Body::from(body))
}

struct ResponseBuilder;

impl ResponseBuilder {
    fn new(status: StatusCode, content_type: &'static str, len: usize, body: Body) -> axum::response::Response {
        axum::http::Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, content_type)
            // set explicitly as the Lua handler did; the access log reads it
            .header(header::CONTENT_LENGTH, len)
            .body(body)
            .expect("static response parts")
    }

    fn ok(content_type: &'static str, body: String) -> axum::response::Response {
        Self::new(StatusCode::OK, content_type, body.len(), Body::from(body))
    }
}

/// nginx wrote an access log line per request to stdout (healthz excluded,
/// `access_log off` there); same here, common log format plus the time spent.
// The request is only read before the first await: `&Request<Body>` held
// across an await makes the future `!Send` (Body is not Sync).
async fn handle(State(app): State<Arc<App>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, req: Request) -> axum::response::Response {
    let started = std::time::Instant::now();
    let path = req.uri().path().to_owned();
    let (method, version) = (req.method().clone(), req.version());
    let ua = header_str(req.headers(), "user-agent").unwrap_or_else(|| "-".into());
    let referer = header_str(req.headers(), "referer").unwrap_or_else(|| "-".into());

    let res = match sub_id_for(&app.cfg.sub, &path) {
        Some(sub_id) => serve_sub(&app, &sub_id).await,
        None if path == "/healthz" => text(StatusCode::OK, "ok\n"),
        None => text(StatusCode::NOT_FOUND, "404 Not Found\n"),
    };

    if path != "/healthz" {
        let len = header_str(res.headers(), "content-length").unwrap_or_else(|| "-".into());
        println!(
            "{} - - [{}] \"{} {} {:?}\" {} {} \"{}\" \"{}\" took {}ms",
            peer.ip(),
            clf_time(),
            method,
            path,
            version,
            res.status().as_u16(),
            len,
            referer,
            ua,
            started.elapsed().as_millis()
        );
    }
    res
}

/// location ~ ^/<SUB>/([^/]+)/?$ — a literal prefix, then the sub id.
fn sub_id_for(sub: &str, path: &str) -> Option<String> {
    let prefix = format!("/{sub}/");
    path.strip_prefix(&prefix)
        .map(|rest| rest.strip_suffix('/').unwrap_or(rest))
        .filter(|id| !id.is_empty() && !id.contains('/'))
        .map(str::to_owned)
}

async fn serve_sub(app: &App, sub_id: &str) -> axum::response::Response {
    if app.cfg.servers_unset {
        log("error", "No servers found in environment variable");
        return text(StatusCode::INTERNAL_SERVER_ERROR, "500 Internal Server Error\n");
    }
    // all upstreams in parallel: the budget is the slowest one, not the sum
    let fetches = app
        .cfg
        .servers
        .iter()
        .map(|base| fetch_one(&app.client, base, sub_id, app.cfg.timeout));
    let entries = join_all(fetches).await;
    let mut agg = Aggregate::default();
    for entry in entries {
        agg.push(entry);
    }
    agg.into_response()
}

// ---------------------------------------------------------------------------
// process plumbing
// ---------------------------------------------------------------------------

/// nginx model: the master binds the port and reads the key as root, then
/// the traffic is handled unprivileged.
fn drop_privileges() {
    // SAFETY: plain setgroups/setgid/setuid syscalls, no pointers kept
    unsafe {
        if libc::geteuid() != 0 {
            return;
        }
        let failed = libc::setgroups(0, std::ptr::null()) != 0
            || libc::setgid(UNPRIV_UID) != 0
            || libc::setuid(UNPRIV_UID) != 0;
        if failed {
            log("error", &format!("Failed to drop privileges to {UNPRIV_UID}: {}", std::io::Error::last_os_error()));
        }
    }
}

/// SIGTERM (docker stop) or SIGINT: stop accepting, let in-flight requests
/// finish for up to 5 s.
fn spawn_shutdown(handle: axum_server::Handle) {
    tokio::spawn(async move {
        shutdown_signal().await;
        handle.graceful_shutdown(Some(Duration::from_secs(5)));
    });
}

async fn shutdown_signal() {
    let term = async {
        match signal(SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(err) => {
                log("error", &format!("Cannot listen for SIGTERM: {err}"));
                std::future::pending::<()>().await;
            }
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => log("notice", "SIGINT received, shutting down"),
        _ = term => log("notice", "SIGTERM received, shutting down"),
    }
}

/// HEALTHCHECK: wget tried plain first, then https without verification.
async fn healthcheck(port: u16) -> bool {
    let Ok(client) = Client::builder()
        .timeout(Duration::from_secs(2))
        .danger_accept_invalid_certs(true)
        .build()
    else {
        return false;
    };
    for scheme in ["http", "https"] {
        let url = format!("{scheme}://127.0.0.1:{port}/healthz");
        if let Ok(res) = client.get(&url).send().await
            && res.status() == StatusCode::OK
        {
            return true;
        }
    }
    false
}

fn ca_bundle_present() -> bool {
    std::fs::metadata("/etc/ssl/certs/ca-certificates.crt").is_ok_and(|m| m.len() > 0)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        // HEALTHCHECK CMD: no shell in the image, the binary checks itself
        Some("healthcheck") => {
            let port = std::env::var("SITE_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(443);
            let ok = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|rt| rt.block_on(healthcheck(port)))
                .unwrap_or(false);
            return if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE };
        }
        Some("ca-bundle") => {
            return if ca_bundle_present() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
        }
        _ => {}
    }

    let cfg = Config::from_env();
    // ring on purpose: builds as plain C on musl, no bindgen/cmake in the
    // image; the deprecated notice is about post-quantum algorithms only
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = match Client::builder()
        .timeout(cfg.timeout)
        .redirect(reqwest::redirect::Policy::none())
        .http1_only()
        .danger_accept_invalid_certs(!cfg.verify)
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            log("error", &format!("Cannot build the upstream client: {err}"));
            return ExitCode::FAILURE;
        }
    };
    log(
        "notice",
        &format!(
            "listening on 0.0.0.0:{} ({}), {} upstream(s), timeout {} ms, upstream TLS verify {}",
            cfg.port,
            if cfg.tls { "tls" } else { "plain http" },
            cfg.servers.len(),
            cfg.timeout.as_millis(),
            if cfg.verify { "on" } else { "off" }
        ),
    );
    let port = cfg.port;
    let tls = cfg.tls;
    let app = Arc::new(App { cfg, client });
    let router = Router::new().fallback(handle).with_state(app);

    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(err) => {
            log("error", &format!("Cannot start the runtime: {err}"));
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(async move {
        let addr = SocketAddr::from(([0, 0, 0, 0], port));
        // bind() binds right here and the TLS config reads the key files:
        // both still as root, as the nginx master did
        let serve: std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send>> = if tls {
            let config = match axum_server::tls_rustls::RustlsConfig::from_pem_file(CERT_FILE, KEY_FILE).await {
                Ok(config) => config,
                Err(err) => {
                    log("error", &format!("Cannot load {CERT_FILE} / {KEY_FILE}: {err}"));
                    return ExitCode::FAILURE;
                }
            };
            let handle = axum_server::Handle::new();
            let server = axum_server::bind_rustls(addr, config).handle(handle.clone());
            spawn_shutdown(handle);
            Box::pin(server.serve(router.into_make_service_with_connect_info::<SocketAddr>()))
        } else {
            let handle = axum_server::Handle::new();
            let server = axum_server::bind(addr).handle(handle.clone());
            spawn_shutdown(handle);
            Box::pin(server.serve(router.into_make_service_with_connect_info::<SocketAddr>()))
        };
        drop_privileges();

        match serve.await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                log("error", &format!("Server failed: {err}"));
                ExitCode::FAILURE
            }
        }
    });
    result
}

// ---------------------------------------------------------------------------
// tests: run by the Dockerfile before the release binary is produced
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(config: &str) -> Entry {
        Entry { config: Some(config.into()), ..Default::default() }
    }

    #[test]
    fn userinfo_numbers() {
        let ui = "upload=100; download=200; total=2147483648; expire=0";
        assert_eq!(number_after(ui, "upload="), 100);
        assert_eq!(number_after(ui, "download="), 200);
        assert_eq!(number_after(ui, "total="), 2147483648);
        assert_eq!(number_after(ui, "expire="), 0);
        assert_eq!(number_after("download=5", "upload="), 0, "download= must not match upload=");
        assert_eq!(number_after("", "upload="), 0);
    }

    #[test]
    fn base64_lenient_like_ngx() {
        assert_eq!(decode_base64(b"dmxlc3M6Ly9h"), Some("vless://a".into()));
        assert_eq!(decode_base64(b"dmxlc3M6\nLy9h\n"), Some("vless://a".into()));
        assert_eq!(decode_base64(b"dmxlc3M6Ly9hCg=="), Some("vless://a\n".into()));
        assert_eq!(decode_base64(b""), Some(String::new()));
        assert_eq!(decode_base64(b"not base64!!"), None);
        assert_eq!(decode_base64(b"/w=="), None, "valid base64, invalid utf-8");
    }

    #[test]
    fn aggregate_sums_mins_and_first_header_wins() {
        let mut a = Aggregate::default();
        let mut e1 = entry("one\n");
        e1.upload = 100;
        e1.download = 200;
        e1.total = 2147483648;
        e1.expire = 1900000000;
        e1.profile_title = Some("first".into());
        let mut e2 = entry("two\n");
        e2.upload = 50;
        e2.download = 150;
        e2.total = 1073741824;
        e2.expire = 0;
        e2.profile_title = Some("second".into());
        e2.announce = Some("base64:x".into());
        let mut dead = Entry { upload: 9, total: 5, announce: Some("dead".into()), ..Default::default() };
        dead.expire = 17;
        a.push(e1);
        a.push(e2);
        a.push(dead);
        assert_eq!(a.configs, ["one\n", "two\n"]);
        assert_eq!((a.upload, a.download, a.total_quota, a.expire), (150, 350, 1073741824, 1900000000));
        assert_eq!(a.profile_title.as_deref(), Some("first"));
        assert_eq!(a.announce.as_deref(), Some("base64:x"), "a config-less entry brings no headers");
    }

    #[test]
    fn min_only_over_positive_values() {
        let mut a = Aggregate::default();
        let mut e1 = entry("x");
        e1.total = 10;
        e1.expire = 50;
        let mut e2 = entry("y");
        e2.total = 0;
        e2.expire = 20;
        a.push(e1);
        a.push(e2);
        assert_eq!((a.total_quota, a.expire), (10, 20), "total=0 (unlimited) must not win the minimum");
    }

    #[tokio::test]
    async fn response_headers_and_body() {
        let mut a = Aggregate::default();
        let mut e = entry("vless://a\n");
        e.upload = 1;
        e.download = 2;
        e.total = 7;
        e.expire = 9;
        e.routing = Some("1,domain:geosite:private".into());
        a.push(e);
        let res = a.into_response();
        assert_eq!(res.status(), StatusCode::OK);
        let headers = res.headers();
        assert_eq!(headers[header::CONTENT_TYPE], "text/plain; charset=utf-8");
        assert_eq!(headers["subscription-userinfo"], "upload=1; download=2; total=7; expire=9");
        assert_eq!(headers["routing-enable"], "true");
        assert_eq!(headers["routing"], "1,domain:geosite:private");
        assert!(headers.get("announce").is_none());
        let body = res.into_body();
        let bytes = axum::body::to_bytes(body, 1024).await.unwrap();
        assert_eq!(bytes, STANDARD.encode("vless://a\n"));
    }

    #[test]
    fn no_configs_is_502() {
        let mut a = Aggregate::default();
        a.push(Entry { upload: 5, ..Default::default() });
        let res = a.into_response();
        assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    }

    #[test]
    fn sub_id_extraction() {
        assert_eq!(sub_id_for("sub", "/sub/abc").as_deref(), Some("abc"));
        assert_eq!(sub_id_for("sub", "/sub/abc/").as_deref(), Some("abc"));
        assert_eq!(sub_id_for("sub", "/sub/"), None);
        assert_eq!(sub_id_for("sub", "/sub/a/b"), None);
        assert_eq!(sub_id_for("sub", "/sub"), None);
        assert_eq!(sub_id_for("sub", "/other/abc"), None);
        assert_eq!(sub_id_for("x9y", "/x9y/abc/").as_deref(), Some("abc"));
        assert_eq!(sub_id_for("su", "/sub/abc"), None, "prefix is a full segment, not a string prefix");
    }

    #[test]
    fn header_value_bytes() {
        let mut headers = HeaderMap::new();
        put_header(&mut headers, "announce", "base64:0J7QsdGK");
        assert_eq!(headers["announce"], "base64:0J7QsdGK");
        put_header(&mut headers, "announce", "line\r\nbreak");
        assert_eq!(headers["announce"], "base64:0J7QsdGK", "an invalid value never replaces a good one");
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(20_819), (2027, 1, 1));
    }
}

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod control;
#[cfg(windows)]
mod desktop;
mod lan;
mod mp4;
mod platform;
mod stream;
#[cfg(windows)]
mod update;

use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, Path, Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::net::TcpListener;

#[derive(Clone)]
pub struct App(Arc<Inner>);

pub struct Inner {
    lan: lan::Lan,
    port: u16,
    local_port: u16,
    name: String,
    ffmpeg: PathBuf,
    ffmpeg_ready: bool,
    diagnostics: bool,
    addresses: Vec<String>,
    session: Mutex<Option<Arc<stream::Session>>>,
    session_ids: AtomicU64,
    measure_job: tokio::sync::Semaphore,
    http: reqwest::Client,
}

impl std::ops::Deref for App {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl App {
    fn current(&self) -> Option<Arc<stream::Session>> {
        self.session.lock().unwrap().clone()
    }
}

#[derive(Debug)]
pub struct ApiError(StatusCode, String);

impl std::fmt::Display for ApiError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.1)
    }
}

impl ApiError {
    fn bad(message: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, message.into())
    }

    fn network(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            return Self(
                StatusCode::GATEWAY_TIMEOUT,
                "Устройство не ответило вовремя.".into(),
            );
        }
        Self(
            StatusCode::BAD_GATEWAY,
            "Устройство недоступно или занято. Проверьте адрес и состояние LanScreenRust.".into(),
        )
    }

    fn waiting() -> Self {
        Self(
            StatusCode::SERVICE_UNAVAILABLE,
            "Поток ещё не готов.".into(),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

#[derive(Serialize)]
struct Info {
    name: String,
    session: Option<stream::Summary>,
}

async fn info(State(app): State<App>) -> Json<Info> {
    Json(Info {
        name: app.name.clone(),
        session: app.current().map(|session| session.summary()),
    })
}

async fn config(State(app): State<App>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "name": app.name,
        "addresses": app.addresses,
        "port": app.port,
        "ffmpeg": app.ffmpeg_ready,
        "diagnostics": app.diagnostics,
        "measurements": *app.lan.peers.lock().unwrap(),
    }))
}

async fn sources() -> Result<Json<platform::Sources>, ApiError> {
    tokio::task::spawn_blocking(platform::sources)
        .await
        .map(Json)
        .map_err(|_| ApiError::bad("Не удалось обновить список источников."))
}

async fn start(
    State(app): State<App>,
    Json(mut settings): Json<stream::Settings>,
) -> Result<Json<stream::Summary>, ApiError> {
    if !app.ffmpeg_ready {
        return Err(ApiError::bad(
            "FFmpeg не найден. Положите ffmpeg.exe рядом с LanScreenRust и перезапустите приложение.",
        ));
    }
    settings.validate(app.diagnostics)?;
    if settings.auto {
        let budget = app
            .lan
            .peers
            .lock()
            .unwrap()
            .values()
            .map(lan::Measurement::budget)
            .reduce(f64::min);
        if let Some(budget) = budget {
            settings.adjust(budget)?;
        }
    }
    let id = app.session_ids.fetch_add(1, Ordering::Relaxed);
    let session = Arc::new(stream::Session::new(id, settings));
    if let Some(old) = app.session.lock().unwrap().replace(session.clone()) {
        old.stop.cancel();
    }
    tokio::spawn(stream::run(app, session.clone()));
    Ok(Json(session.summary()))
}

async fn stop(State(app): State<App>) -> StatusCode {
    if let Some(session) = app.session.lock().unwrap().take() {
        session.stop.cancel();
    }
    StatusCode::NO_CONTENT
}

#[derive(Deserialize)]
struct BufferSetting {
    buffer_ms: u32,
}

async fn set_buffer(
    State(app): State<App>,
    Json(input): Json<BufferSetting>,
) -> Result<StatusCode, ApiError> {
    app.current()
        .ok_or_else(|| ApiError::bad("Трансляция ещё не запущена."))?
        .set_buffer(input.buffer_ms)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn media(State(app): State<App>, Path(kind): Path<String>) -> Result<Response, ApiError> {
    let session = app.current().ok_or_else(ApiError::waiting)?;
    let viewers = (kind == "video").then(|| session.viewers.clone());
    let stream = session
        .track(&kind)
        .and_then(|track| track.subscribe(viewers))
        .ok_or_else(ApiError::waiting)?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], stream).into_response())
}

async fn proxy_info(
    State(app): State<App>,
    Query(target): Query<lan::Target>,
) -> Result<Response, ApiError> {
    proxy(app, &target.url, "/api/info", false).await
}

async fn proxy_media(
    State(app): State<App>,
    Path(kind): Path<String>,
    Query(target): Query<lan::Target>,
) -> Result<Response, ApiError> {
    if !matches!(kind.as_str(), "video" | "system" | "mic") {
        return Err(ApiError::bad("Неизвестная дорожка."));
    }
    proxy(app, &target.url, &format!("/media/{kind}"), true).await
}

async fn proxy(app: App, url: &str, path: &str, stream: bool) -> Result<Response, ApiError> {
    let url = app.lan.target(url)?;
    let request = app.http.get(format!("{url}{path}"));
    let response = tokio::time::timeout(Duration::from_secs(5), request.send())
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::GATEWAY_TIMEOUT,
                "Устройство не ответило.".into(),
            )
        })?
        .map_err(ApiError::network)?;
    if stream {
        if !response.status().is_success() {
            return Err(ApiError::waiting());
        }
        return Ok((
            [(header::CONTENT_TYPE, "application/octet-stream")],
            Body::from_stream(response.bytes_stream()),
        )
            .into_response());
    }
    let status = response.status();
    let bytes = tokio::time::timeout(Duration::from_secs(3), response.bytes())
        .await
        .map_err(|_| ApiError::waiting())?
        .map_err(ApiError::network)?;
    if bytes.len() > 64 * 1024 {
        return Err(ApiError::bad("Устройство вернуло слишком большой ответ."));
    }
    Ok((status, [(header::CONTENT_TYPE, "application/json")], bytes).into_response())
}

async fn local_only(State(app): State<App>, request: Request, next: Next) -> Response {
    let authority = format!("127.0.0.1:{}", app.local_port);
    let origin = format!("http://{authority}");
    let headers = request.headers();
    if headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        != Some(authority.as_str())
        || headers
            .get(header::ORIGIN)
            .is_some_and(|value| value != origin.as_str())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

async fn lan_only(
    State(app): State<App>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    if !matches!(from.ip(), std::net::IpAddr::V4(ip) if app.lan.allows(ip)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

async fn page_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY, header::HeaderValue::from_static(
        "default-src 'self'; style-src 'self'; media-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'",
    ));
    response
}

async fn dashboard() -> Html<&'static str> {
    Html(include_str!("../web/dashboard.html"))
}

async fn viewer() -> Html<&'static str> {
    Html(include_str!("../web/viewer.html"))
}

fn assets() -> Router<App> {
    Router::new()
        .route(
            "/icon.png",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/png")],
                    include_bytes!("../assets/icon.png").as_slice(),
                )
            }),
        )
        .route(
            "/control.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../web/control.js"),
                )
            }),
        )
        .route(
            "/style.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../web/style.css"),
                )
            }),
        )
        .route(
            "/dashboard.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../web/dashboard.js"),
                )
            }),
        )
        .route(
            "/viewer.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../web/viewer.js"),
                )
            }),
        )
        .route(
            "/icons.svg",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/svg+xml")],
                    include_str!("../web/icons.svg"),
                )
            }),
        )
}

struct Options {
    port: u16,
    local_port: u16,
    ffmpeg: Option<PathBuf>,
    launch: bool,
    diagnostics: bool,
}

impl Options {
    fn parse() -> Result<Option<Self>, String> {
        let mut options = Self {
            port: 42040,
            local_port: 42041,
            ffmpeg: None,
            launch: true,
            diagnostics: false,
        };
        let mut args = std::env::args_os().skip(1);
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--help" | "-h") => {
                    println!(
                        "LanScreenRust [--port 42040] [--local-port 42041] [--ffmpeg path] [--no-open] [--diagnostics]"
                    );
                    return Ok(None);
                }
                Some("--port" | "--local-port") => {
                    let port = args
                        .next()
                        .and_then(|value| value.to_str()?.parse::<u16>().ok())
                        .ok_or("Недопустимый порт.")?;
                    if arg == "--port" {
                        if port == 0 {
                            return Err("Порт просмотра должен быть больше нуля.".into());
                        }
                        options.port = port;
                    } else {
                        options.local_port = port;
                    }
                }
                Some("--ffmpeg") => {
                    options.ffmpeg = Some(
                        args.next()
                            .map(PathBuf::from)
                            .ok_or("Укажите путь к FFmpeg.")?,
                    )
                }
                Some("--no-open") => options.launch = false,
                Some("--diagnostics") => options.diagnostics = true,
                #[cfg(windows)]
                Some("--clean-update-helper") => {
                    args.next();
                }
                _ => return Err(format!("Неизвестный параметр {:?}", arg)),
            }
        }
        Ok(Some(options))
    }
}

#[tokio::main]
async fn main() {
    #[cfg(windows)]
    if let Some(result) = update::run_if_helper() {
        if let Err(error) = result {
            eprintln!("LanScreenRust · {error}");
        }
        return;
    }
    #[cfg(windows)]
    update::clean_helper();
    if let Err(error) = boot().await {
        eprintln!("LanScreenRust · {error}");
        std::process::exit(1);
    }
}

async fn boot() -> Result<(), Box<dyn std::error::Error>> {
    let Some(options) = Options::parse()? else {
        return Ok(());
    };
    platform::dpi_aware();
    let local = TcpListener::bind((Ipv4Addr::LOCALHOST, options.local_port)).await?;
    let local_port = local.local_addr()?.port();
    let mut listeners = Vec::new();
    let mut subnets = Vec::new();
    for subnet in lan::interfaces() {
        match TcpListener::bind((subnet.ip, options.port)).await {
            Ok(listener) => {
                listeners.push(listener);
                subnets.push(subnet);
            }
            Err(error) => eprintln!("{}:{} · {error}", subnet.ip, options.port),
        }
    }
    let ffmpeg = stream::ffmpeg_path(options.ffmpeg);
    let app = App(Arc::new(Inner {
        addresses: subnets
            .iter()
            .map(|net| format!("http://{}:{}", net.ip, options.port))
            .collect(),
        lan: lan::Lan::new(subnets),
        port: options.port,
        local_port,
        name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "LanScreenRust".into()),
        ffmpeg_ready: stream::available(&ffmpeg).await,
        ffmpeg,
        diagnostics: options.diagnostics,
        session: Mutex::default(),
        session_ids: AtomicU64::new(1),
        measure_job: tokio::sync::Semaphore::new(1),
        http: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .build()?,
    }));

    let shared = assets()
        .route("/api/info", get(info))
        .route("/media/{kind}", get(media));
    #[cfg(windows)]
    let shared = shared.route(
        "/api/control",
        post(control::handle).layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
    );
    let tests = Router::new()
        .route("/test/ping", get(lan::ping))
        .route("/test/download", get(lan::download))
        .route("/test/upload", post(lan::upload))
        .route("/test/report", post(lan::report));
    let public = shared
        .clone()
        .merge(tests.clone())
        .route("/", get(viewer))
        .layer(middleware::from_fn_with_state(app.clone(), lan_only))
        .layer(middleware::from_fn(page_headers))
        .with_state(app.clone());
    for listener in listeners {
        let public = public.clone();
        tokio::spawn(async move {
            if let Err(error) = axum::serve(
                listener,
                public.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            {
                eprintln!("LAN · {error}");
            }
        });
    }
    if !app.addresses.is_empty() {
        let discovery = app.clone();
        tokio::spawn(async move {
            if let Err(error) = lan::announce(discovery).await {
                eprintln!("UDP · {error}");
            }
        });
    }
    let admin = shared
        .route("/", get(dashboard))
        .route("/watch", get(viewer))
        .route("/api/config", get(config))
        .route("/api/sources", get(sources))
        .route("/api/start", post(start))
        .route("/api/stop", post(stop))
        .route("/api/buffer", post(set_buffer))
        .route("/api/peers", get(lan::discover))
        .route("/api/measure", post(lan::measure))
        .route("/api/override", post(lan::edit))
        .route("/proxy/info", get(proxy_info))
        .route("/proxy/media/{kind}", get(proxy_media));
    #[cfg(windows)]
    let admin = admin.route(
        "/proxy/control",
        post(control::proxy).layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
    );
    let admin = if options.diagnostics {
        admin.merge(tests)
    } else {
        admin
    };
    let admin = admin
        .layer(middleware::from_fn_with_state(app.clone(), local_only))
        .layer(middleware::from_fn(page_headers))
        .with_state(app.clone());

    let url = format!("http://127.0.0.1:{local_port}");
    println!("LanScreenRust · {url}");
    for address in &app.addresses {
        println!("LAN · {address}");
    }
    let serving = axum::serve(
        local,
        admin.into_make_service_with_connect_info::<SocketAddr>(),
    );
    #[cfg(windows)]
    if options.launch {
        let server = tokio::spawn(async move { serving.await });
        let result = desktop::run(app.clone(), url);
        if let Some(session) = app.current() {
            session.stop.cancel();
        }
        server.abort();
        return result.map_err(|error| error.to_string().into());
    }
    serving
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            if let Some(session) = app.current() {
                session.stop.cancel();
            }
        })
        .await?;
    Ok(())
}

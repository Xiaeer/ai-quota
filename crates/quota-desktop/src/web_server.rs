use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use axum::body::Bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, uri::Authority, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{Stream, StreamExt};
use include_dir::{include_dir, Dir};
use quota_core::config::WebServerConfig;
use quota_core::{DashboardViewModel, SessionRequestsQuery, WatchHub};
use serde::Serialize;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::WatchStream;

static UI_DIST: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../../ui/dist");

pub use quota_core::model::WebServerStatus;

struct RunningServer {
    port: u16,
    shutdown: watch::Sender<bool>,
    task: JoinHandle<()>,
}

pub struct PreparedListener {
    listener: TcpListener,
    port: u16,
}

#[derive(Default)]
pub struct WebServerManager {
    running: Option<RunningServer>,
}

impl WebServerManager {
    pub fn status(&self, configured_port: u16) -> WebServerStatus {
        match self
            .running
            .as_ref()
            .filter(|server| !server.task.is_finished())
        {
            Some(server) => WebServerStatus {
                running: true,
                port: server.port,
                url: Some(format!("http://127.0.0.1:{}", server.port)),
            },
            None => WebServerStatus {
                running: false,
                port: configured_port,
                url: None,
            },
        }
    }

    pub async fn stop(&mut self) {
        if let Some(mut server) = self.running.take() {
            server.shutdown.send_replace(true);
            if tokio::time::timeout(Duration::from_secs(1), &mut server.task)
                .await
                .is_err()
            {
                server.task.abort();
                let _ = server.task.await;
            }
        }
    }

    /// Reserve the new port before changing the running service or saved settings.
    pub async fn prepare(&self, config: &WebServerConfig) -> Result<Option<PreparedListener>> {
        if !config.enabled
            || self.running.as_ref().is_some_and(|server| {
                !server.task.is_finished() && (config.port == 0 || server.port == config.port)
            })
        {
            return Ok(None);
        }
        let addr = SocketAddr::from(([127, 0, 0, 1], config.port));
        let listener = TcpListener::bind(addr)
            .await
            .with_context(|| format!("无法绑定本地只读端口 {addr}"))?;
        let port = listener.local_addr()?.port();
        Ok(Some(PreparedListener { listener, port }))
    }

    pub async fn apply(
        &mut self,
        hub: &WatchHub,
        enabled: bool,
        prepared: Option<PreparedListener>,
    ) {
        if !enabled {
            self.stop().await;
            return;
        }
        let Some(PreparedListener { listener, port }) = prepared else {
            return;
        };
        self.stop().await;
        let (shutdown, receiver) = watch::channel(false);
        let router = build_readonly_router(
            WebState {
                hub: hub.clone(),
                shutdown: receiver.clone(),
                stream_id: new_stream_id(),
                dashboard_cache: Arc::default(),
            },
            port,
        );
        let task = tokio::spawn(async move {
            let server = axum::serve(listener, router).with_graceful_shutdown(stopped(receiver));
            if let Err(err) = server.await {
                eprintln!("本地只读 WebUI: {err}");
            }
        });
        self.running = Some(RunningServer {
            port,
            shutdown,
            task,
        });
    }
}

#[derive(Clone)]
struct WebState {
    hub: WatchHub,
    shutdown: watch::Receiver<bool>,
    stream_id: Arc<str>,
    dashboard_cache: Arc<Mutex<Option<CachedDashboard>>>,
}

struct CachedDashboard {
    snapshot: Weak<DashboardViewModel>,
    json: Bytes,
}

impl WebState {
    // One lazily encoded frame per running server. Weak identity avoids holding
    // an obsolete dashboard alive or reusing a revision after reconfiguration.
    fn dashboard_json(&self, dashboard: &Arc<DashboardViewModel>) -> serde_json::Result<Bytes> {
        let mut cache = self
            .dashboard_cache
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let snapshot = Arc::downgrade(dashboard);
        if let Some(frame) = cache
            .as_ref()
            .filter(|frame| frame.snapshot.ptr_eq(&snapshot))
        {
            return Ok(frame.json.clone());
        }
        let json = Bytes::from(serde_json::to_vec(&WebSnapshot {
            snapshot: dashboard.as_ref(),
            stream_id: &self.stream_id,
        })?);
        *cache = Some(CachedDashboard {
            snapshot,
            json: json.clone(),
        });
        Ok(json)
    }
}

fn new_stream_id() -> Arc<str> {
    static NEXT_STREAM: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Arc::from(format!(
        "{}-{:x}-{}",
        std::process::id(),
        now.as_nanos(),
        NEXT_STREAM.fetch_add(1, Ordering::Relaxed)
    ))
}

async fn stopped(mut shutdown: watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|stopped| *stopped).await;
}

fn build_readonly_router(state: WebState, port: u16) -> Router {
    Router::new()
        .route("/api/v1/snapshot", get(api_snapshot))
        .route("/api/v1/session-requests", get(api_session_requests))
        .route("/api/v1/pill", get(api_pill))
        .route("/api/v1/window-cache", get(api_window_cache))
        .route("/api/v1/events", get(api_events))
        .route("/", get(serve_index))
        .route("/{*path}", get(serve_static))
        .layer(middleware::from_fn_with_state(port, readonly_get))
        .with_state(state)
}

fn local_authority(authority: &Authority, port: u16) -> bool {
    (authority.host() == "127.0.0.1" || authority.host().eq_ignore_ascii_case("localhost"))
        && authority
            .port()
            .map_or(port == 80, |value| value.as_u16() == port)
        && !authority.as_str().contains('@')
}

async fn readonly_get(State(port): State<u16>, request: Request, next: Next) -> Response {
    if request.method() != Method::GET {
        return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]).into_response();
    }
    let mut hosts = request.headers().get_all(header::HOST).iter();
    let local_host = hosts
        .next()
        .and_then(|host| Authority::try_from(host.as_bytes()).ok())
        .is_some_and(|host| local_authority(&host, port));
    if !local_host
        || hosts.next().is_some()
        || request
            .uri()
            .authority()
            .is_some_and(|host| !local_authority(host, port))
    {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    }
    let api = request.uri().path().starts_with("/api/");
    let mut response = next.run(request).await;
    if api {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WebSnapshot<'a, T> {
    #[serde(flatten)]
    snapshot: &'a T,
    stream_id: &'a str,
}

async fn api_snapshot(State(state): State<WebState>) -> Response {
    match state.hub.published() {
        Some(view) => match state.dashboard_json(&view.dashboard) {
            Ok(json) => ([(header::CONTENT_TYPE, "application/json")], json).into_response(),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        None => (StatusCode::SERVICE_UNAVAILABLE, "本地用量快照正在初始化").into_response(),
    }
}

async fn api_session_requests(
    State(state): State<WebState>,
    Query(query): Query<SessionRequestsQuery>,
) -> Response {
    let result = tokio::task::spawn_blocking(move || state.hub.session_requests(&query))
        .await
        .context("请求明细查询任务失败")
        .and_then(std::convert::identity);
    match result {
        Ok(page) => Json(page).into_response(),
        Err(err) => {
            eprintln!("无法读取请求明细: {err:#}");
            (StatusCode::SERVICE_UNAVAILABLE, "本地请求明细暂不可用").into_response()
        }
    }
}

// Expose only the two displayable delays, never the full desktop configuration.
async fn api_window_cache(State(state): State<WebState>) -> Response {
    match tokio::task::spawn_blocking(move || state.hub.config()).await {
        Ok(Ok(config)) => Json(config.desktop.window_cache).into_response(),
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn api_pill(State(state): State<WebState>) -> Response {
    match state.hub.published() {
        Some(view) => Json(WebSnapshot {
            snapshot: &view.pill,
            stream_id: &state.stream_id,
        })
        .into_response(),
        None => (StatusCode::SERVICE_UNAVAILABLE, "本地用量快照正在初始化").into_response(),
    }
}

async fn api_events(
    State(state): State<WebState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let snapshots = state.hub.subscribe_published();
    let stream = WatchStream::new(snapshots)
        .take_until(stopped(state.shutdown.clone()))
        .filter_map(move |published| {
            let event = published.and_then(|view| {
                let json = state.dashboard_json(&view.dashboard).ok()?;
                let data = std::str::from_utf8(&json).ok()?;
                Some(Ok(Event::default().event("dashboard").data(data)))
            });
            std::future::ready(event)
        });

    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

async fn serve_index() -> Response {
    serve_embedded("index.html")
}

async fn serve_static(Path(path): Path<String>) -> Response {
    if path == "index.html" || path.starts_with("assets/") {
        return serve_embedded(&path);
    }
    StatusCode::NOT_FOUND.into_response()
}

fn serve_embedded(rel: &str) -> Response {
    match UI_DIST.get_file(rel) {
        Some(file) => (
            [(header::CONTENT_TYPE, mime_for_path(rel))],
            file.contents(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn mime_for_path(path: &str) -> &'static str {
    if path.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".js") || path.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if path.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path.ends_with(".svg") {
        "image/svg+xml"
    } else if path.ends_with(".png") {
        "image/png"
    } else if path.ends_with(".ico") {
        "image/x-icon"
    } else if path.ends_with(".json") {
        "application/json; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quota_core::{AppConfig, Ledger, QuotaEngine};

    fn fixture(root: &std::path::Path) -> WatchHub {
        let mut config = AppConfig::default();
        config.antigravity.enabled = false;
        config.antigravity.cli_dir = Some(root.join("agy-cli"));
        config.antigravity.app_dir = Some(root.join("agy-app"));
        config.codex.enabled = false;
        config.codex.codex_home = Some(root.join("codex"));
        let engine = QuotaEngine::new(
            config,
            root.join("config.toml"),
            root.join("pricing.fetched.toml"),
            Ledger::open_in_memory().unwrap(),
        )
        .unwrap();
        WatchHub::start(engine).unwrap()
    }

    #[tokio::test]
    async fn webui_is_get_only_and_revokes_open_event_streams_when_stopped() {
        let temp = tempfile::tempdir().unwrap();
        let hub = fixture(temp.path());
        let config = WebServerConfig {
            enabled: true,
            port: 0,
        };
        let mut server = WebServerManager::default();
        let prepared = server.prepare(&config).await.unwrap();
        server.apply(&hub, true, prepared).await;
        let status = server.status(0);
        let base = status.url.unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let session_route = "/api/v1/session-requests?provider=codex&sessionId=fixture";

        for (route, mime) in [
            ("/", "text/html"),
            ("/api/v1/snapshot", "application/json"),
            ("/api/v1/pill", "application/json"),
            (session_route, "application/json"),
        ] {
            let response = client.get(format!("{base}{route}")).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(response.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with(mime));
            assert!(!response.bytes().await.unwrap().is_empty());
        }
        for route in [
            "/",
            "/api/v1/snapshot",
            "/api/v1/pill",
            "/api/v1/window-cache",
            "/api/v1/events",
            session_route,
        ] {
            for method in [
                Method::POST,
                Method::PUT,
                Method::DELETE,
                Method::PATCH,
                Method::HEAD,
            ] {
                let response = client
                    .request(method, format!("{base}{route}"))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
                assert_eq!(response.headers()[header::ALLOW], "GET");
            }
        }
        for route in [
            "/",
            "/api/v1/snapshot",
            "/api/v1/pill",
            "/api/v1/window-cache",
            "/api/v1/events",
            session_route,
        ] {
            let response = client
                .get(format!("{base}{route}"))
                .header(header::HOST, format!("fixture.test:{}", status.port))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
        }
        assert_eq!(
            client
                .get(format!("{base}{session_route}&before=invalid"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            client
                .get(format!("{base}/"))
                .header(header::HOST, format!("localhost:{}", status.port))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            client
                .get(format!("{base}/"))
                .header(header::HOST, "localhost:1")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::MISDIRECTED_REQUEST
        );
        for route in ["/api/v1/unknown", "/assets/unknown.js"] {
            assert_eq!(
                client
                    .get(format!("{base}{route}"))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NOT_FOUND
            );
        }

        let mut app_config = hub.config().unwrap();
        app_config.desktop.window_cache.panel_seconds = 0;
        app_config.desktop.window_cache.popover_seconds = -1;
        hub.reload_config(app_config).unwrap();
        let delays = client
            .get(format!("{base}/api/v1/window-cache"))
            .send()
            .await
            .unwrap();
        assert_eq!(delays.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&delays.bytes().await.unwrap()).unwrap(),
            serde_json::json!({"panelSeconds": 0, "popoverSeconds": -1})
        );

        let mut events = client
            .get(format!("{base}/api/v1/events"))
            .send()
            .await
            .unwrap();
        assert_eq!(events.headers()[header::CONTENT_TYPE], "text/event-stream");
        async fn read_event(events: &mut reqwest::Response) -> serde_json::Value {
            let mut frame = Vec::new();
            while !frame.ends_with(b"\n\n") {
                frame.extend_from_slice(&events.chunk().await.unwrap().unwrap());
            }
            let frame = std::str::from_utf8(&frame).unwrap();
            assert!(frame.starts_with("event: dashboard\n"));
            serde_json::from_str(
                frame
                    .lines()
                    .find_map(|s| s.strip_prefix("data: "))
                    .unwrap(),
            )
            .unwrap()
        }
        let initial = read_event(&mut events).await;
        let revision = hub.force_refresh().unwrap().revision;
        let updated = read_event(&mut events).await;
        assert_eq!(updated["revision"], revision);
        assert_eq!(updated["streamId"], initial["streamId"]);

        let occupied = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let conflict = WebServerConfig {
            enabled: true,
            port: occupied.local_addr().unwrap().port(),
        };
        assert!(server.prepare(&conflict).await.is_err());
        assert_eq!(server.status(0).port, status.port);
        assert!(server.prepare(&config).await.unwrap().is_none());

        server.stop().await;
        assert!(events.chunk().await.unwrap().is_none());
        let _listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], status.port)))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn slow_sse_consumer_receives_the_latest_snapshot_without_replaying_old_frames() {
        let temp = tempfile::tempdir().unwrap();
        let hub = fixture(temp.path());
        let (shutdown, receiver) = watch::channel(false);
        let response = api_events(State(WebState {
            hub: hub.clone(),
            shutdown: receiver,
            stream_id: new_stream_id(),
            dashboard_cache: Arc::default(),
        }))
        .await
        .into_response();
        let mut frames = response.into_body().into_data_stream();
        let start = frames.next().await.unwrap().unwrap();
        assert!(std::str::from_utf8(&start)
            .unwrap()
            .contains("\"revision\":1"));
        for _ in 0..40 {
            hub.force_refresh().unwrap();
        }
        let latest = frames.next().await.unwrap().unwrap();
        assert!(std::str::from_utf8(&latest)
            .unwrap()
            .contains("\"revision\":41"));
        hub.force_refresh().unwrap();
        let next = frames.next().await.unwrap().unwrap();
        assert!(std::str::from_utf8(&next)
            .unwrap()
            .contains("\"revision\":42"));
        shutdown.send_replace(true);
        assert!(frames.next().await.is_none());
    }
}

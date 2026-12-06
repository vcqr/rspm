use axum::{
    Router,
    extract::Request,
    http::{StatusCode, Uri},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post, put},
};

#[cfg(not(feature = "embed-static"))]
use std::fs;
#[cfg(not(feature = "embed-static"))]
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::watch;
#[cfg(not(feature = "embed-static"))]
use tower_http::services::ServeDir;
use tracing::info;

use crate::manager::ProcessManager;
use crate::web::api;

// Release 模式下嵌入静态文件
#[cfg(feature = "embed-static")]
use rust_embed::RustEmbed;

#[cfg(feature = "embed-static")]
#[derive(RustEmbed)]
#[folder = "static/"]
struct StaticAssets;

/// Web Dashboard server
pub struct WebServer {
    process_manager: Arc<ProcessManager>,
    host: String,
    port: u16,
    shutdown_rx: Option<watch::Receiver<bool>>,
}

impl WebServer {
    pub fn new(process_manager: Arc<ProcessManager>, host: &str, port: u16) -> Self {
        Self {
            process_manager,
            host: host.to_string(),
            port,
            shutdown_rx: None,
        }
    }

    pub fn with_shutdown(mut self, rx: watch::Receiver<bool>) -> Self {
        self.shutdown_rx = Some(rx);
        self
    }

    pub async fn serve(&self) -> anyhow::Result<()> {
        let app = self.create_router();
        let addr = format!("{}:{}", self.host, self.port);

        info!("Starting Web Dashboard on http://{}", addr);

        let listener = tokio::net::TcpListener::bind(&addr).await?;

        if let Some(mut shutdown_rx) = self.shutdown_rx.clone() {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.changed().await;
                    info!("Web server shutdown signal received");
                })
                .await;
        } else {
            let _ = axum::serve(listener, app).await;
        }

        Ok(())
    }

    fn create_router(&self) -> Router {
        let state = Arc::clone(&self.process_manager);
        let api = Router::new()
            .route("/api/processes", get(api::list_processes))
            .route("/api/processes", post(api::start_process))
            .route("/api/processes/stop-all", post(api::stop_all_processes))
            .route("/api/processes/{id}", get(api::get_process))
            .route("/api/processes/{id}/start", post(api::start_process_by_id))
            .route("/api/processes/{id}/stop", post(api::stop_process))
            .route("/api/processes/{id}/restart", post(api::restart_process))
            .route("/api/processes/{id}/delete", post(api::delete_process))
            .route("/api/processes/{id}", put(api::update_process))
            .route("/api/processes/{id}/logs", get(api::get_logs))
            .route("/api/status", get(api::get_status))
            .route("/api/schedules", get(api::list_schedules))
            .route("/api/schedules", post(api::create_schedule))
            .route("/api/schedules/{id}", get(api::get_schedule))
            .route("/api/schedules/{id}/pause", post(api::pause_schedule))
            .route("/api/schedules/{id}/resume", post(api::resume_schedule))
            .route("/api/schedules/{id}/delete", post(api::delete_schedule))
            .route("/api/schedules/{id}", put(api::update_schedule))
            .route(
                "/api/schedules/batch/pause",
                post(api::batch_pause_schedules),
            )
            .route(
                "/api/schedules/batch/resume",
                post(api::batch_resume_schedules),
            )
            .route(
                "/api/schedules/batch/delete",
                post(api::batch_delete_schedules),
            )
            .layer(middleware::from_fn(require_same_origin));

        #[cfg(not(feature = "embed-static"))]
        let app = {
            // Debug 模式：从可执行文件旁边读取 static 目录
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|p| p.to_path_buf()))
                .unwrap_or_else(|| PathBuf::from("."));
            let static_dir = exe_dir.join("static");

            Router::new()
                .route("/", get(index_handler_debug))
                .nest_service("/static", ServeDir::new(&static_dir))
                .merge(api)
        };

        #[cfg(feature = "embed-static")]
        let app = Router::new()
            .route("/", get(index_handler_embedded))
            .route("/static/{*path}", get(serve_embedded_static))
            .merge(api);

        app.with_state(state)
    }
}

async fn require_same_origin(request: Request, next: Next) -> Response {
    use axum::http::header::{HOST, ORIGIN};

    let is_cross_site = request
        .headers()
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("cross-site"));

    let has_valid_origin = match request.headers().get(ORIGIN) {
        Some(origin) => {
            let host = request
                .headers()
                .get(HOST)
                .and_then(|value| value.to_str().ok());
            match (origin.to_str(), host) {
                (Ok(origin), Some(host)) => origin.parse::<Uri>().ok().is_some_and(|uri| {
                    matches!(uri.scheme_str(), Some("http" | "https"))
                        && uri.authority().map(|authority| authority.as_str()) == Some(host)
                }),
                _ => false,
            }
        }
        None => true,
    };

    if is_cross_site || !has_valid_origin {
        return (StatusCode::FORBIDDEN, "Cross-origin request rejected").into_response();
    }

    next.run(request).await
}

// Debug 模式：从文件系统读取 index.html
#[cfg(not(feature = "embed-static"))]
async fn index_handler_debug() -> Html<String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    let html_path = exe_dir.join("static").join("index.html");

    let html_content = fs::read_to_string(&html_path).unwrap_or_else(|_| {
        "<html><body><h1>Error: Could not load index.html</h1></body></html>".to_string()
    });

    Html(html_content)
}

// Release 模式：从嵌入的资源读取 index.html
#[cfg(feature = "embed-static")]
async fn index_handler_embedded() -> impl IntoResponse {
    let result: Result<Html<String>, (StatusCode, &str)> = StaticAssets::get("index.html")
        .map(|file| Html(String::from_utf8_lossy(file.data.as_ref()).to_string()))
        .ok_or((
            StatusCode::NOT_FOUND,
            "<h1>Error: index.html not found</h1>",
        ));
    result
}

// Release 模式：服务嵌入的静态文件
#[cfg(feature = "embed-static")]
async fn serve_embedded_static(
    axum::extract::Path(path): axum::extract::Path<String>,
) -> impl IntoResponse {
    // 防止路径遍历攻击
    let safe_path = path.replace("..", "").replace("//", "/");

    StaticAssets::get(&safe_path)
        .map(|file| {
            let mime = guess_mime_type(&safe_path);
            let header_value: axum::http::HeaderValue = mime.parse().unwrap();
            let data = file.data.as_ref().to_vec();
            (
                [(
                    axum::http::HeaderName::from_static("content-type"),
                    header_value,
                )],
                data,
            )
        })
        .ok_or((StatusCode::NOT_FOUND, "File not found"))
}

#[cfg(feature = "embed-static")]
fn guess_mime_type(path: &str) -> &'static str {
    if path.ends_with(".html") || path.ends_with(".htm") {
        "text/html"
    } else if path.ends_with(".css") {
        "text/css"
    } else if path.ends_with(".js") {
        "application/javascript"
    } else if path.ends_with(".json") {
        "application/json"
    } else if path.ends_with(".svg") {
        "image/svg+xml"
    } else if path.ends_with(".png") {
        "image/png"
    } else if path.ends_with(".jpg") || path.ends_with(".jpeg") {
        "image/jpeg"
    } else if path.ends_with(".gif") {
        "image/gif"
    } else if path.ends_with(".ico") {
        "image/x-icon"
    } else {
        "application/octet-stream"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Method, header},
    };
    use tower::ServiceExt;

    async fn test_app() -> (Router, tempfile::TempDir) {
        let temp_dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(
            ProcessManager::new(
                temp_dir.path().join("state"),
                &temp_dir.path().join("test.db"),
            )
            .await
            .unwrap(),
        );
        (
            WebServer::new(manager, "127.0.0.1", 6681).create_router(),
            temp_dir,
        )
    }

    fn request(method: Method, uri: &str) -> axum::http::request::Builder {
        axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "127.0.0.1:6681")
    }

    #[tokio::test]
    async fn test_same_origin_and_non_browser_api_requests_are_allowed() {
        let (app, _temp_dir) = test_app().await;
        for origin in [None, Some("http://127.0.0.1:6681")] {
            let mut request = request(Method::GET, "/api/status");
            if let Some(origin) = origin {
                request = request.header(header::ORIGIN, origin);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn test_cross_origin_state_change_and_preflight_are_rejected() {
        let (app, _temp_dir) = test_app().await;
        let response = app
            .clone()
            .oneshot(
                request(Method::POST, "/api/processes/stop-all")
                    .header(header::ORIGIN, "http://evil.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(
            !response
                .headers()
                .contains_key("access-control-allow-origin")
        );

        let response = app
            .oneshot(
                request(Method::OPTIONS, "/api/processes")
                    .header(header::ORIGIN, "http://evil.example")
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(
            !response
                .headers()
                .contains_key("access-control-allow-origin")
        );
    }

    #[tokio::test]
    async fn test_cross_site_metadata_and_invalid_origins_are_rejected() {
        let (app, _temp_dir) = test_app().await;
        let response = app
            .clone()
            .oneshot(
                request(Method::GET, "/api/status")
                    .header("sec-fetch-site", "cross-site")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        for origin in ["null", "not-a-uri", "http://127.0.0.1:9999"] {
            let response = app
                .clone()
                .oneshot(
                    request(Method::GET, "/api/status")
                        .header(header::ORIGIN, origin)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
    }
}

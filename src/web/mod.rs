//! Web UI: loopback HTTP server with token auth and SSE job streams.
//!
//! Module ownership map:
//! - `mod`: request dispatch, AppState, host/origin guards.
//! - `http`: method/path parsing, JSON/text responses, WebError envelope.
//! - `auth`: session token minting, exchange codes, bearer checks.
//! - `query`: query-string and export-format parsing for GET routes.
//! - `api`: JSON route handlers, config read/write, job lifecycle.
//! - `jobs`: Preview -> Running -> Done/Cancelled registry and event log.
//! - `server`: tiny_http worker pool, SSE streaming, confirm dispatch.
//! - `assets`: embedded frontend bundle and route table.
//!
//! `refresh_snapshot` (api/snapshot.rs) is the only Web user of
//! `scanner::scan_json_document`: the background thread rebuilds the
//! snapshot through it, and the scan view/export handlers read the
//! snapshot only.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

pub mod api;
pub mod assets;
pub mod auth;
pub mod browser;
pub mod http;
pub mod jobs;
pub mod query;
pub mod server;

/// Targets that are CLI-only special flows and must not be exposed or executed as Web jobs.
const WEB_UNSUPPORTED_JOB_TARGETS: &[&str] = &["all", "caches", "trash"];

/// Returns true when `name` can be executed as a Web job.
///
/// `caches`, `trash`, and `all` are CLI special flows and are rejected in Web
/// target listing and job creation (defense in depth).
pub fn is_web_job_supported_target(name: &str) -> bool {
    !WEB_UNSUPPORTED_JOB_TARGETS.contains(&name)
}

#[derive(Debug, Clone, Default)]
pub struct WebCleanParams {
    pub sub: Option<String>,
    pub selected_items: Option<Vec<String>>,
    pub approved_confirmations: Vec<String>,
    pub apfs_thin: Option<(u64, u32)>,
}

#[allow(clippy::type_complexity)]
pub type WebCleanWithOptionsFn = Arc<
    dyn Fn(
            &str,
            &WebCleanParams,
            bool,
            &dyn crate::progress::ProgressReporter,
        ) -> anyhow::Result<crate::cleaner::CleanResult>
        + Send
        + Sync,
>;

pub struct WebDeps {
    pub home: PathBuf,
    pub config: crate::config::Config,
    pub trash_mode: crate::trash::TrashMode,
    pub frozen: bool,
    pub dev_dir: Option<PathBuf>,
    pub port: u16,
    pub open_browser: bool,
    pub target_count: usize,
    pub list_cleaners: Arc<dyn Fn() -> Vec<Box<dyn crate::cleaner::Cleaner>> + Send + Sync>,
    #[allow(clippy::type_complexity)]
    pub clean_by_name: Arc<
        dyn Fn(
                &str,
                Option<&str>,
                bool,
                &dyn crate::progress::ProgressReporter,
            ) -> anyhow::Result<crate::cleaner::CleanResult>
            + Send
            + Sync,
    >,
    pub clean_with_options: Option<WebCleanWithOptionsFn>,
    pub target_list: Vec<(String, String)>,
    /// Runs the pgrep calls behind `collect_hints`. Injected so Web tests
    /// never spawn real processes.
    pub hint_runner: Arc<dyn crate::command::CommandRunner + Send + Sync>,
    /// Runs `open -R` behind `POST /api/explore/reveal`. Injected so Web
    /// tests never spawn real Finder windows.
    pub explore_runner: Arc<dyn crate::command::CommandRunner + Send + Sync>,
    pub config_path: PathBuf,
}

pub fn invoke_clean(
    deps: &WebDeps,
    target: &str,
    params: &WebCleanParams,
    dry_run: bool,
    reporter: &dyn crate::progress::ProgressReporter,
) -> anyhow::Result<crate::cleaner::CleanResult> {
    if let Some(ref f) = deps.clean_with_options {
        f(target, params, dry_run, reporter)
    } else {
        (deps.clean_by_name)(target, params.sub.as_deref(), dry_run, reporter)
    }
}

pub struct ScanSnapshot {
    pub targets_json: String,
    pub advisories_json: String,
    pub notes_json: String,
    pub hints_apps_json: String,
    pub total_reclaimable_bytes: u64,
    pub computed_at_secs: u64,
    pub stale: bool,
}

pub struct AppState {
    pub deps: WebDeps,
    pub token: auth::SessionToken,
    pub resume_secret: auth::ResumeSecret,
    pub stop: Arc<AtomicBool>,
    pub exchange: Mutex<auth::ExchangeStore>,
    pub snapshot: Mutex<ScanSnapshot>,
    pub jobs: Mutex<jobs::JobRegistry>,
    pub scan_progress: Mutex<jobs::ScanStreamState>,
    pub explore: Mutex<jobs::ExploreStreamState>,
    pub batches: Mutex<jobs::BatchRegistry>,
    pub config_lock: Mutex<()>,
}

fn is_public_asset(method: &http::HttpMethod, path: &str) -> bool {
    matches!(method, http::HttpMethod::Get | http::HttpMethod::Head)
        && assets::ASSET_TABLE.iter().any(|(p, _, _)| *p == path)
}

pub fn handle_request_at(
    req: http::RawRequest,
    state: &AppState,
    now_secs: u64,
) -> http::RawResponse {
    let head_only = matches!(req.method, http::HttpMethod::Head);
    if let Err(err) = http::check_body_len(req.body.len()) {
        return http::error_response(err, head_only);
    }
    if let Err(err) = http::check_host(&req.headers, req.bound_port) {
        return http::error_response(err, head_only);
    }
    if let Err(err) = http::check_origin(&req.method, &req.headers, req.bound_port) {
        return http::error_response(err, head_only);
    }
    let is_exchange =
        matches!(req.method, http::HttpMethod::Post) && req.path == "/api/auth/exchange";
    let is_resume = matches!(req.method, http::HttpMethod::Post) && req.path == "/api/auth/resume";
    if !is_exchange && !is_resume && !is_public_asset(&req.method, &req.path) {
        if let Err(err) = auth::check_bearer(&req.headers, &state.token) {
            return http::error_response(err, head_only);
        }
    }
    if is_resume {
        if let Err(err) = auth::check_resume(&req.headers, &state.resume_secret) {
            return http::error_response(err, head_only);
        }
    }
    if is_public_asset(&req.method, &req.path) {
        let mut resp = match assets::serve_asset(&req.path, state.deps.dev_dir.as_deref()) {
            Ok(resp) => resp,
            Err(err) => http::error_response(err, head_only),
        };
        if head_only {
            resp.body.clear();
        }
        return resp;
    }
    match (&req.method, req.path.as_str()) {
        (http::HttpMethod::Get, "/api/meta") | (http::HttpMethod::Head, "/api/meta") => {
            let value = serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "frozen": state.deps.frozen,
                "language": "ja",
                "target_count": state.deps.target_count,
            });
            let mut resp = http::json(200, &value);
            if head_only {
                resp.body.clear();
            }
            resp
        }
        _ if req.path.starts_with("/api/") => api::handle_api(&req, state, now_secs),
        _ => http::error_response(http::WebError::NotFound, head_only),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn test_deps_in(dir: &tempfile::TempDir) -> WebDeps {
        WebDeps {
            home: dir.path().to_path_buf(),
            config: crate::config::Config::default(),
            trash_mode: crate::trash::TrashMode::Trash,
            frozen: false,
            dev_dir: None,
            port: 0,
            open_browser: false,
            target_count: 42,
            list_cleaners: Arc::new(Vec::new),
            clean_by_name: Arc::new(|_, _, _, _| anyhow::bail!("not implemented in test")),
            clean_with_options: None,
            target_list: vec![("uv".to_string(), "Uv cache".to_string())],
            hint_runner: Arc::new(crate::test_helpers::MockRunner::new()),
            explore_runner: Arc::new(crate::test_helpers::MockRunner::new()),
            config_path: dir.path().join("config.toml"),
        }
    }

    fn test_state_in(dir: &tempfile::TempDir) -> AppState {
        let token = auth::generate_token();
        AppState {
            deps: test_deps_in(dir),
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: true,
            }),
            jobs: Mutex::new(jobs::JobRegistry::default()),
            scan_progress: Mutex::new(jobs::ScanStreamState::default()),
            explore: Mutex::new(jobs::ExploreStreamState::default()),
            batches: Mutex::new(jobs::BatchRegistry::default()),
            config_lock: Mutex::new(()),
            token,
            resume_secret: auth::generate_resume_secret(),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    fn request(
        state: &AppState,
        method: http::HttpMethod,
        path: &str,
        port: u16,
        with_token: bool,
    ) -> http::RawRequest {
        let mut headers = vec![("Host".to_string(), format!("127.0.0.1:{port}"))];
        if with_token {
            headers.push(("X-Sasurahime-Token".to_string(), state.token.test_hex()));
        }
        http::RawRequest {
            method,
            path: path.to_string(),
            query: String::new(),
            headers,
            body: Vec::new(),
            bound_port: port,
        }
    }

    #[test]
    fn meta_returns_version_frozen_language_target_count() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let resp = handle_request_at(
            request(&state, http::HttpMethod::Get, "/api/meta", 8471, true),
            &state,
            0,
        );
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(v["frozen"], false);
        assert_eq!(v["language"], "ja");
        assert_eq!(v["target_count"], 42);
    }

    #[test]
    fn meta_missing_token_is_unauthorized() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let resp = handle_request_at(
            request(&state, http::HttpMethod::Get, "/api/meta", 8471, false),
            &state,
            0,
        );
        assert_eq!(resp.status, 401);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "unauthorized");
    }

    #[test]
    fn meta_wrong_host_is_forbidden() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let mut req = request(&state, http::HttpMethod::Get, "/api/meta", 8471, true);
        req.headers[0].1 = "127.0.0.1:9999".to_string();
        let resp = handle_request_at(req, &state, 0);
        assert_eq!(resp.status, 403);
    }

    #[test]
    fn unknown_path_is_not_found_envelope() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let resp = handle_request_at(
            request(&state, http::HttpMethod::Get, "/nope", 8471, true),
            &state,
            0,
        );
        assert_eq!(resp.status, 404);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "not_found");
    }

    #[test]
    fn oversized_body_is_rejected() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let mut req = request(&state, http::HttpMethod::Get, "/api/meta", 8471, true);
        req.body = vec![0u8; 65537];
        let resp = handle_request_at(req, &state, 0);
        assert_eq!(resp.status, 413);
    }

    #[test]
    fn head_meta_has_empty_body() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let resp = handle_request_at(
            request(&state, http::HttpMethod::Head, "/api/meta", 8471, true),
            &state,
            0,
        );
        assert_eq!(resp.status, 200);
        assert!(resp.body.is_empty());
    }

    #[test]
    fn public_asset_skips_bearer() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let resp = handle_request_at(
            request(&state, http::HttpMethod::Get, "/", 8471, false),
            &state,
            0,
        );
        assert_eq!(resp.status, 200);
    }

    #[test]
    fn head_asset_has_empty_body() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let resp = handle_request_at(
            request(&state, http::HttpMethod::Head, "/app.js", 8471, false),
            &state,
            0,
        );
        assert_eq!(resp.status, 200);
        assert!(resp.body.is_empty());
    }

    #[test]
    fn api_view_requires_bearer() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let resp = handle_request_at(
            request(
                &state,
                http::HttpMethod::Get,
                "/api/views/scan",
                8471,
                false,
            ),
            &state,
            0,
        );
        assert_eq!(resp.status, 401);
    }

    #[test]
    fn exchange_skips_bearer_but_requires_origin() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let mut req = request(
            &state,
            http::HttpMethod::Post,
            "/api/auth/exchange",
            8471,
            false,
        );
        req.headers
            .push(("Origin".to_string(), "http://127.0.0.1:8471".to_string()));
        req.body = b"{\"code\":\"nope\"}".to_vec();
        let resp = handle_request_at(req, &state, 0);
        assert_eq!(resp.status, 401);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "invalid_code");
    }

    #[test]
    fn resume_skips_bearer_and_validates_origin_intent_and_cookie() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let cookie_val = state.resume_secret.test_hex();

        let mut ok_req = request(
            &state,
            http::HttpMethod::Post,
            "/api/auth/resume",
            8471,
            false,
        );
        ok_req
            .headers
            .push(("Origin".to_string(), "http://127.0.0.1:8471".to_string()));
        ok_req
            .headers
            .push(("X-Sasurahime-Intent".to_string(), "resume".to_string()));
        ok_req.headers.push((
            "Cookie".to_string(),
            format!("{}={cookie_val}", auth::RESUME_COOKIE_NAME),
        ));
        let resp = handle_request_at(ok_req, &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["token"], state.token.test_hex());

        // Missing Origin -> 403
        let mut no_origin = request(
            &state,
            http::HttpMethod::Post,
            "/api/auth/resume",
            8471,
            false,
        );
        no_origin
            .headers
            .push(("X-Sasurahime-Intent".to_string(), "resume".to_string()));
        no_origin.headers.push((
            "Cookie".to_string(),
            format!("{}={cookie_val}", auth::RESUME_COOKIE_NAME),
        ));
        assert_eq!(handle_request_at(no_origin, &state, 0).status, 403);

        // Missing intent -> 401
        let mut no_intent = request(
            &state,
            http::HttpMethod::Post,
            "/api/auth/resume",
            8471,
            false,
        );
        no_intent
            .headers
            .push(("Origin".to_string(), "http://127.0.0.1:8471".to_string()));
        no_intent.headers.push((
            "Cookie".to_string(),
            format!("{}={cookie_val}", auth::RESUME_COOKIE_NAME),
        ));
        assert_eq!(handle_request_at(no_intent, &state, 0).status, 401);

        // Resume secret cannot authenticate normal bearer routes
        let mut as_bearer = request(&state, http::HttpMethod::Get, "/api/meta", 8471, false);
        as_bearer
            .headers
            .push(("X-Sasurahime-Token".to_string(), cookie_val));
        assert_eq!(handle_request_at(as_bearer, &state, 0).status, 401);
    }

    #[test]
    fn shutdown_requires_bearer_and_origin_and_sets_stop_including_frozen() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut state = test_state_in(&tmp);
        state.deps.frozen = true;

        // Missing Origin -> 403
        let no_origin = request(
            &state,
            http::HttpMethod::Post,
            "/api/server/shutdown",
            8471,
            true,
        );
        assert_eq!(handle_request_at(no_origin, &state, 0).status, 403);
        assert!(!state.stop.load(Ordering::SeqCst));

        // Missing bearer -> 401
        let mut no_bearer = request(
            &state,
            http::HttpMethod::Post,
            "/api/server/shutdown",
            8471,
            false,
        );
        no_bearer
            .headers
            .push(("Origin".to_string(), "http://127.0.0.1:8471".to_string()));
        assert_eq!(handle_request_at(no_bearer, &state, 0).status, 401);
        assert!(!state.stop.load(Ordering::SeqCst));

        // Valid -> 200 and sets stop even under --frozen
        let mut ok_req = request(
            &state,
            http::HttpMethod::Post,
            "/api/server/shutdown",
            8471,
            true,
        );
        ok_req
            .headers
            .push(("Origin".to_string(), "http://127.0.0.1:8471".to_string()));
        let resp = handle_request_at(ok_req, &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["shutting_down"], true);
        assert!(state.stop.load(Ordering::SeqCst));
    }

    #[test]
    fn web_job_supported_target_rejects_special_flows() {
        for name in ["all", "caches", "trash"] {
            assert!(!is_web_job_supported_target(name), "{name}");
        }
        for name in ["uv", "brew", "xcode", "hints", "logs"] {
            assert!(is_web_job_supported_target(name), "{name}");
        }
    }
}

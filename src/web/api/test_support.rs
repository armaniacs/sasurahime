//! Shared fixtures for the web api submodules' tests.

use std::sync::{Arc, Mutex};

use crate::cleaner::ConfirmationRequirement;
use crate::web::auth;
use crate::web::http::{HttpMethod, RawRequest};
use crate::web::{AppState, ScanSnapshot, WebDeps};

pub(crate) fn test_deps_in(dir: &tempfile::TempDir) -> WebDeps {
    WebDeps {
        home: dir.path().to_path_buf(),
        config: crate::config::Config::default(),
        trash_mode: crate::trash::TrashMode::Trash,
        frozen: false,
        dev_dir: None,
        port: 0,
        open_browser: false,
        target_count: 1,
        list_cleaners: Arc::new(Vec::new),
        clean_by_name: Arc::new(|_, _, _, _| anyhow::bail!("not implemented")),
        clean_with_options: None,
        target_list: vec![("uv".to_string(), "Uv cache".to_string())],
        hint_runner: Arc::new(crate::test_helpers::MockRunner::new()),
        explore_runner: Arc::new(crate::test_helpers::MockRunner::new()),
        config_path: dir.path().join("config.toml"),
    }
}

pub(crate) fn test_state_with_deps(deps: WebDeps) -> AppState {
    let token = auth::generate_token();
    AppState {
        deps,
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
        jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
        scan_progress: Mutex::new(crate::web::jobs::ScanStreamState::default()),
        explore: Mutex::new(crate::web::jobs::ExploreStreamState::default()),
        batches: Mutex::new(crate::web::jobs::BatchRegistry::default()),
        config_lock: Mutex::new(()),
        token,
        resume_secret: auth::generate_resume_secret(),
        stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    }
}

pub(crate) fn test_state_in(dir: &tempfile::TempDir) -> AppState {
    test_state_with_deps(test_deps_in(dir))
}

pub(crate) fn post(path: &str, body: Vec<u8>, port: u16, token: &str) -> RawRequest {
    RawRequest {
        method: HttpMethod::Post,
        path: path.to_string(),
        query: String::new(),
        headers: vec![
            ("Host".to_string(), format!("127.0.0.1:{port}")),
            ("Origin".to_string(), format!("http://127.0.0.1:{port}")),
            ("X-Sasurahime-Token".to_string(), token.to_string()),
        ],
        body,
        bound_port: port,
    }
}

pub(crate) fn get(path: &str, port: u16, token: &str) -> RawRequest {
    RawRequest {
        method: HttpMethod::Get,
        path: path.to_string(),
        query: String::new(),
        headers: vec![
            ("Host".to_string(), format!("127.0.0.1:{port}")),
            ("X-Sasurahime-Token".to_string(), token.to_string()),
        ],
        body: Vec::new(),
        bound_port: port,
    }
}

pub(crate) fn request_with_headers(
    method: HttpMethod,
    path: &str,
    port: u16,
    token: &str,
    extra: &[(&str, &str)],
) -> RawRequest {
    let mut headers = vec![
        ("Host".to_string(), format!("127.0.0.1:{port}")),
        ("X-Sasurahime-Token".to_string(), token.to_string()),
    ];
    for (key, value) in extra {
        headers.push((key.to_string(), value.to_string()));
    }
    RawRequest {
        method,
        path: path.to_string(),
        query: String::new(),
        headers,
        body: Vec::new(),
        bound_port: port,
    }
}

// Cleaner stubs shared by the jobs / runners / explore tests.
pub(crate) struct StubSelectableCleaner {
    pub(crate) items: Vec<crate::cleaner::SelectableItem>,
    pub(crate) confirmations: Vec<ConfirmationRequirement>,
}

impl crate::cleaner::Cleaner for StubSelectableCleaner {
    fn name(&self) -> &'static str {
        "library-caches"
    }
    fn detect(&self) -> crate::cleaner::ScanResult {
        crate::cleaner::ScanResult::new(
            "library-caches",
            crate::cleaner::ScanStatus::Pruneable(1024),
        )
    }
    fn supports_item_selection(&self) -> bool {
        true
    }
    fn selectable_items(&self) -> anyhow::Result<Vec<crate::cleaner::SelectableItem>> {
        Ok(self.items.clone())
    }
    fn web_confirmations(
        &self,
        _selected_items: Option<&[String]>,
        _sub: Option<&str>,
    ) -> Vec<ConfirmationRequirement> {
        self.confirmations.clone()
    }
    fn clean(
        &self,
        _dry_run: bool,
        _reporter: &dyn crate::progress::ProgressReporter,
        _opts: &crate::cleaner::CleanOptions,
    ) -> anyhow::Result<crate::cleaner::CleanResult> {
        Ok(crate::cleaner::CleanResult::empty("library-caches"))
    }
}

pub(crate) struct StubPlainCleaner;

impl crate::cleaner::Cleaner for StubPlainCleaner {
    fn name(&self) -> &'static str {
        "uv"
    }
    fn detect(&self) -> crate::cleaner::ScanResult {
        crate::cleaner::ScanResult::new("uv", crate::cleaner::ScanStatus::Clean)
    }
    fn clean(
        &self,
        _dry_run: bool,
        _reporter: &dyn crate::progress::ProgressReporter,
        _opts: &crate::cleaner::CleanOptions,
    ) -> anyhow::Result<crate::cleaner::CleanResult> {
        Ok(crate::cleaner::CleanResult::empty("uv"))
    }
}

pub(crate) struct RecordingExploreRunner {
    status: i32,
    fail: bool,
    pub(crate) calls: Mutex<Vec<(String, Vec<String>)>>,
}

impl RecordingExploreRunner {
    pub(crate) fn ok() -> Self {
        Self {
            status: 0,
            fail: false,
            calls: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn failing_exit(status: i32) -> Self {
        Self {
            status,
            fail: false,
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl crate::command::CommandRunner for RecordingExploreRunner {
    fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
        self.calls.lock().unwrap().push((
            program.to_string(),
            args.iter().map(|s| s.to_string()).collect(),
        ));
        if self.fail {
            anyhow::bail!("spawn failure");
        }
        use std::os::unix::process::ExitStatusExt as _;
        Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(self.status << 8),
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }

    fn exists(&self, program: &str) -> bool {
        program == "open"
    }
}

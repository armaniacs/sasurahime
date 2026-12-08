//! Snapshot construction (CLI-parity contract) and export rendering.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::reporters::run_with_heartbeat;
use super::{handle_views_scan, lock_or_500};
use crate::web::http::{self, RawResponse};
use crate::web::jobs::DigestCollector;
use crate::web::{AppState, ScanSnapshot, WebDeps};

pub(super) fn snapshot_array(raw: &str) -> Vec<serde_json::Value> {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Array(items)) => items,
        _ => Vec::new(),
    }
}

pub(super) fn snapshot_items(snapshot: &ScanSnapshot) -> Vec<serde_json::Value> {
    snapshot_array(&snapshot.targets_json)
}

pub(super) fn snapshot_size_map(snapshot: &ScanSnapshot) -> std::collections::HashMap<String, u64> {
    let mut map = std::collections::HashMap::new();
    for item in snapshot_items(snapshot) {
        if let Some(name) = item.get("name").and_then(|n| n.as_str()) {
            let size = item.get("size_bytes").and_then(|s| s.as_u64()).unwrap_or(0);
            map.insert(name.to_string(), size);
        }
    }
    map
}

pub fn refresh_snapshot(deps: &WebDeps, now_secs: u64) -> ScanSnapshot {
    let cleaners = (deps.list_cleaners)();
    let (results, available) = crate::scanner::detect_all(&cleaners);
    build_snapshot(deps, &cleaners, &results, &available, now_secs)
}

pub fn refresh_snapshot_with_progress(state: &AppState, now_secs: u64) {
    let cleaners = (state.deps.list_cleaners)();
    let available = crate::scanner::available_cleaners(&cleaners);
    let start = Instant::now();
    let collector = Mutex::new(DigestCollector::new("scan", "scan"));
    if let Ok(mut sp) = state.scan_progress.lock() {
        sp.start_run();
        if let Ok(mut c) = collector.lock() {
            let init = c.record_init("scan", available.len(), Duration::ZERO);
            sp.push_digest(init);
        }
    }
    let results = run_with_heartbeat(
        state,
        &collector,
        start,
        |digest| {
            if let Ok(mut sp) = state.scan_progress.lock() {
                sp.push_digest(digest);
            }
        },
        || {
            crate::scanner::detect_selected_with_progress(
                &cleaners,
                &available,
                |name, completed, total, total_bytes| {
                    let maybe_digest = collector.lock().ok().and_then(|mut c| {
                        c.record_snapshot_tick(name, completed, total, total_bytes, start.elapsed())
                    });
                    if let Some(digest) = maybe_digest {
                        if let Ok(mut sp) = state.scan_progress.lock() {
                            sp.push_digest(digest);
                        }
                    }
                },
            )
        },
    );
    let fresh = build_snapshot(&state.deps, &cleaners, &results, &available, now_secs);
    let total_bytes = fresh.total_reclaimable_bytes;
    let count = available.len();
    if let Ok(mut guard) = state.snapshot.lock() {
        *guard = fresh;
    }
    if let Ok(mut sp) = state.scan_progress.lock() {
        sp.finish_run(total_bytes, count);
    }
}

fn build_snapshot(
    deps: &WebDeps,
    cleaners: &[Box<dyn crate::cleaner::Cleaner>],
    results: &[crate::cleaner::ScanResult],
    available: &[usize],
    now_secs: u64,
) -> ScanSnapshot {
    let mut risks = std::collections::HashMap::new();
    for &i in available {
        risks.insert(cleaners[i].name(), cleaners[i].risk());
    }
    let denied = crate::doctor::denied_paths(&deps.home);
    let mut rows: Vec<crate::cleaner::ScanResult> =
        available.iter().map(|&i| results[i].clone()).collect();
    rows.sort_by(|a, b| {
        let ma = match &a.status {
            crate::cleaner::ScanStatus::Pruneable(v) => Some(*v),
            _ => None,
        };
        let mb = match &b.status {
            crate::cleaner::ScanStatus::Pruneable(v) => Some(*v),
            _ => None,
        };
        match (ma, mb) {
            (Some(x), Some(y)) => y.cmp(&x),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
    });
    // WHY exclude hints from the total: the row stays in targets so Web
    // matches the CLI scan output, but hint bytes are not reclaimable here.
    let total: u64 = rows
        .iter()
        .filter(|r| r.name != "hints")
        .filter_map(|r| match &r.status {
            crate::cleaner::ScanStatus::Pruneable(b) => Some(*b),
            _ => None,
        })
        .sum();
    let doc = crate::scanner::scan_json_document(&rows, total, &risks, &denied);
    let parsed: serde_json::Value = serde_json::from_str(&doc).unwrap_or(serde_json::json!({}));
    let targets_json = parsed
        .get("targets")
        .map(|t| serde_json::to_string(t).unwrap_or_else(|_| "[]".to_string()))
        .unwrap_or_else(|| "[]".to_string());
    let total_bytes = parsed
        .get("total_reclaimable_bytes")
        .and_then(|t| t.as_u64())
        .unwrap_or(total);
    let advisories: Vec<serde_json::Value> = available
        .iter()
        .filter_map(|&i| {
            cleaners[i]
                .advisory()
                .map(|note| serde_json::json!({"target": cleaners[i].name(), "note": note}))
        })
        .collect();
    // CLI の scanner.rs と同一条件・同一文言: hints 行が Pruneable のときだけ
    // 重複注意文を載せる。文言は scanner::HINTS_OVERLAP_NOTE の一括所有。
    let hints_row_shown = rows
        .iter()
        .any(|r| r.name == "hints" && matches!(r.status, crate::cleaner::ScanStatus::Pruneable(_)));
    let mut notes: Vec<String> = if hints_row_shown {
        vec![crate::scanner::HINTS_OVERLAP_NOTE.to_string()]
    } else {
        Vec::new()
    };
    // CLI と同一条件・同一文言: project-artifacts と retention が共に
    // Pruneable のときだけ node_modules 二重計上の注意文を載せる。
    let overlap_pair_shown = ["project-artifacts", "retention"].iter().all(|want| {
        rows.iter().any(|r| {
            r.name == *want && matches!(r.status, crate::cleaner::ScanStatus::Pruneable(_))
        })
    });
    if overlap_pair_shown {
        notes.push(crate::scanner::NODE_MODULES_OVERLAP_NOTE.to_string());
    }
    // CLI の Tip セクションと同一集合 (閾値以上・top5)。detect() 内の集計で
    // 捨てられているのと同じデータを、Web では表示のために保持する。
    let hints_apps: Vec<serde_json::Value> =
        crate::hint::collect_hints(&deps.home, deps.hint_runner.as_ref())
            .iter()
            .map(|h| {
                serde_json::json!({
                    "name": h.entry.display_name,
                    "size_bytes": h.size_bytes,
                    "running": h.running,
                    "commands": h.entry.commands,
                })
            })
            .collect();
    ScanSnapshot {
        targets_json,
        advisories_json: serde_json::to_string(&advisories).unwrap_or_else(|_| "[]".to_string()),
        notes_json: serde_json::to_string(&notes).unwrap_or_else(|_| "[]".to_string()),
        hints_apps_json: serde_json::to_string(&hints_apps).unwrap_or_else(|_| "[]".to_string()),
        total_reclaimable_bytes: total_bytes,
        computed_at_secs: now_secs,
        stale: false,
    }
}

fn csv_needs_formula_escape(cell: &str) -> bool {
    match cell.chars().next() {
        Some('=') | Some('+') | Some('-') | Some('@') => true,
        Some(c) if c.is_whitespace() => true,
        _ => false,
    }
}

fn csv_field(raw: &str) -> String {
    let mut cell = raw.to_string();
    if csv_needs_formula_escape(&cell) {
        cell.insert(0, '\'');
    }
    if cell.contains([',', '"', '\n', '\r']) {
        cell = format!("\"{}\"", cell.replace('"', "\"\""));
    }
    cell
}

fn scan_csv(snapshot: &ScanSnapshot) -> String {
    let mut out = String::from("name,size_bytes,status,risk,estimable\r\n");
    for item in snapshot_items(snapshot) {
        let name = item
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or_default();
        let size = item
            .get("size_bytes")
            .and_then(|s| s.as_u64())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let status = item
            .get("status")
            .and_then(|s| s.as_str())
            .unwrap_or_default();
        let risk = item
            .get("risk")
            .and_then(|r| r.as_str())
            .unwrap_or_default();
        let estimable = item
            .get("estimable")
            .and_then(|e| e.as_bool())
            .unwrap_or(false);
        out.push_str(&csv_field(name));
        out.push(',');
        out.push_str(&csv_field(&size));
        out.push(',');
        out.push_str(&csv_field(status));
        out.push(',');
        out.push_str(&csv_field(risk));
        out.push(',');
        out.push_str(if estimable { "true" } else { "false" });
        out.push_str("\r\n");
    }
    out
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(c),
        }
    }
    out
}

fn snapshot_html(snapshot: &ScanSnapshot) -> String {
    let mut rows = String::new();
    for item in snapshot_items(snapshot) {
        let name = escape_html(item.get("name").and_then(|n| n.as_str()).unwrap_or(""));
        let size = item
            .get("size_bytes")
            .and_then(|s| s.as_u64())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let status = escape_html(item.get("status").and_then(|s| s.as_str()).unwrap_or(""));
        let risk = escape_html(item.get("risk").and_then(|r| r.as_str()).unwrap_or(""));
        rows.push_str(&format!(
            "<tr><td>{name}</td><td>{size}</td><td>{status}</td><td>{risk}</td></tr>"
        ));
    }
    let mut sections = String::new();
    let advisories = snapshot_array(&snapshot.advisories_json);
    if !advisories.is_empty() {
        sections.push_str("<h2>Notes</h2><ul>");
        for a in &advisories {
            let target = escape_html(a.get("target").and_then(|t| t.as_str()).unwrap_or(""));
            let note = escape_html(a.get("note").and_then(|n| n.as_str()).unwrap_or(""));
            sections.push_str(&format!("<li><strong>{target}</strong>: {note}</li>"));
        }
        sections.push_str("</ul>");
    }
    let apps = snapshot_array(&snapshot.hints_apps_json);
    if !apps.is_empty() {
        sections.push_str(
            "<h2>Known app hints</h2><table><thead><tr><th>Name</th><th>Size</th>\
             <th>Running</th><th>Commands</th></tr></thead><tbody>",
        );
        for a in &apps {
            let name = escape_html(a.get("name").and_then(|n| n.as_str()).unwrap_or(""));
            let size = a
                .get("size_bytes")
                .and_then(|s| s.as_u64())
                .map(|s| s.to_string())
                .unwrap_or_default();
            let running = if a.get("running").and_then(|r| r.as_bool()).unwrap_or(false) {
                "yes"
            } else {
                "no"
            };
            let cmds = a
                .get("commands")
                .and_then(|c| c.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| c.as_str())
                        .map(escape_html)
                        .collect::<Vec<_>>()
                        .join("<br>")
                })
                .unwrap_or_default();
            sections.push_str(&format!(
                "<tr><td>{name}</td><td>{size}</td><td>{running}</td><td>{cmds}</td></tr>"
            ));
        }
        sections.push_str("</tbody></table>");
    }
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<title>Snapshot</title><style>table{{border-collapse:collapse}}td,th{{border:1px solid #999;padding:4px 8px}}</style></head>\
<body><h1>Snapshot</h1><p>Total reclaimable: {} bytes</p>\
<table><thead><tr><th>Name</th><th>Size</th><th>Status</th><th>Risk</th></tr></thead>\
<tbody>{rows}</tbody></table>{sections}</body></html>",
        snapshot.total_reclaimable_bytes
    )
}

pub(super) fn handle_export_csv(state: &AppState) -> RawResponse {
    let snapshot = match lock_or_500(state.snapshot.lock()) {
        Ok(g) => g,
        Err(e) => return e,
    };
    http::text(200, scan_csv(&snapshot), "text/csv; charset=utf-8")
}

pub(super) fn handle_export_json(state: &AppState) -> RawResponse {
    handle_views_scan(state)
}

pub(super) fn handle_export_html(state: &AppState) -> RawResponse {
    let snapshot = match lock_or_500(state.snapshot.lock()) {
        Ok(g) => g,
        Err(e) => return e,
    };
    http::html(200, snapshot_html(&snapshot))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::api::handle_api;
    use crate::web::api::test_support::*;
    use std::sync::Arc;

    #[test]
    fn refresh_snapshot_builds_doc() {
        let tmp = tempfile::TempDir::new().unwrap();
        let deps = test_deps_in(&tmp);
        let snap = refresh_snapshot(&deps, 123);
        assert!(!snap.stale);
        assert_eq!(snap.computed_at_secs, 123);
        let v: serde_json::Value = serde_json::from_str(&snap.targets_json).unwrap();
        assert!(v.is_array());
    }

    #[test]
    fn snapshot_has_analysis_fields() {
        let tmp = tempfile::TempDir::new().unwrap();
        let deps = test_deps_in(&tmp);
        let snap = refresh_snapshot(&deps, 1);
        let advisories: serde_json::Value = serde_json::from_str(&snap.advisories_json).unwrap();
        assert!(advisories.is_array());
        let notes: serde_json::Value = serde_json::from_str(&snap.notes_json).unwrap();
        assert!(notes.is_array());
        let apps: serde_json::Value = serde_json::from_str(&snap.hints_apps_json).unwrap();
        assert!(apps.is_array());
    }

    struct AdvisoryStubCleaner;

    impl crate::cleaner::Cleaner for AdvisoryStubCleaner {
        fn name(&self) -> &'static str {
            "advisory-stub"
        }
        fn detect(&self) -> crate::cleaner::ScanResult {
            crate::cleaner::ScanResult::new(
                "advisory-stub",
                crate::cleaner::ScanStatus::Pruneable(123),
            )
        }
        fn clean(
            &self,
            _dry_run: bool,
            _reporter: &dyn crate::progress::ProgressReporter,
            _opts: &crate::cleaner::CleanOptions,
        ) -> anyhow::Result<crate::cleaner::CleanResult> {
            Ok(crate::cleaner::CleanResult::empty("advisory-stub"))
        }
        fn advisory(&self) -> Option<String> {
            Some("test advisory".to_string())
        }
    }

    #[test]
    fn refresh_snapshot_collects_advisories() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.list_cleaners = Arc::new(|| vec![Box::new(AdvisoryStubCleaner)]);
        let snap = refresh_snapshot(&deps, 7);
        let advisories: serde_json::Value = serde_json::from_str(&snap.advisories_json).unwrap();
        assert_eq!(advisories[0]["target"], "advisory-stub");
        assert_eq!(advisories[0]["note"], "test advisory");
        let notes: serde_json::Value = serde_json::from_str(&snap.notes_json).unwrap();
        // hints 行が無いので重複注意文は空。
        assert!(notes.as_array().unwrap().is_empty());
    }

    #[test]
    fn refresh_snapshot_lists_hint_apps_above_threshold() {
        let tmp = tempfile::TempDir::new().unwrap();
        let deps = test_deps_in(&tmp);
        // "Microsoft Edge" エントリ (src/hint/apps.rs の第1エントリ): 閾値 64 MB。
        // dir_size はブロック数で計測するため実バイトを書く (既存 hint テストと同一パターン)。
        let app_dir = tmp.path().join("Library/Caches/Microsoft Edge");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(app_dir.join("cache.bin"), vec![0u8; 70 * 1024 * 1024]).unwrap();
        let snap = refresh_snapshot(&deps, 7);
        let apps: serde_json::Value = serde_json::from_str(&snap.hints_apps_json).unwrap();
        assert_eq!(apps[0]["name"], "Microsoft Edge");
        assert_eq!(apps[0]["running"], false);
        assert!(apps[0]["size_bytes"].as_u64().unwrap() > 64 * 1024 * 1024);
    }

    #[test]
    fn export_csv_has_crlf_and_formula_escape() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        {
            let mut snap = state.snapshot.lock().unwrap();
            snap.targets_json = r#"[{"name":"=evil","size_bytes":10,"status":"pruneable","risk":"Safe","estimable":true}]"#.to_string();
        }
        let token = state.token.hex();
        let resp = handle_api(&get("/api/export/scan.csv", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        assert!(resp.headers.iter().any(|(_, v)| v.contains("text/csv")));
        let body = String::from_utf8(resp.body).unwrap();
        assert!(body.contains("\r\n"));
        assert!(body.contains("'=evil"));
        assert!(body.starts_with("name,size_bytes,status,risk,estimable\r\n"));
    }

    #[test]
    fn export_json_matches_scan() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let a = handle_api(&get("/api/export/scan.json", 8471, &token), &state, 0);
        let b = handle_api(&get("/api/views/scan", 8471, &token), &state, 0);
        assert_eq!(a.status, 200);
        assert_eq!(a.body, b.body);
    }

    #[test]
    fn export_html_has_no_forbidden_strings() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let resp = handle_api(&get("/api/export/snapshot.html", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        let body = String::from_utf8(resp.body).unwrap();
        for needle in ["<script", "X-Sasurahime-Token", "127.0.0.1", "exchange"] {
            assert!(!body.contains(needle), "forbidden {needle}");
        }
        assert!(!body.contains(&token));
    }

    #[test]
    fn snapshot_html_includes_analysis_sections() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        {
            let mut snap = state.snapshot.lock().unwrap();
            snap.advisories_json = "[{\"target\":\"uv\",\"note\":\"n\"}]".to_string();
            snap.hints_apps_json =
                "[{\"name\":\"Microsoft Edge\",\"size_bytes\":681574400,\"running\":false,\"commands\":[\"rm -rf x\"]}]"
                    .to_string();
        }
        let html = snapshot_html(&state.snapshot.lock().unwrap());
        assert!(html.contains("<h2>Notes</h2>"));
        assert!(html.contains("Microsoft Edge"));
        assert!(html.contains("rm -rf x"));
    }
}

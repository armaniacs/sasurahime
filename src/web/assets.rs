//! Embedded frontend bundle: route table, MIME types and dev-dir override.
//!
//! Frontend contract: the browser fetches exactly these paths, no others.
//! GET / -> index page (same body as /index.html)
//! GET /index.html
//! GET /styles.css
//! GET /api.js
//! GET /app.js
//! GET /flow.js
//! GET /views.js (entry: app chrome + boot orchestration; imports the modules below)
//! GET /dom.js
//! GET /watch.js
//! GET /tabs.js
//! GET /appState.js
//! GET /flowState.js
//! GET /activity.js
//! GET /scanView.js
//! GET /scanList.js
//! GET /wizard.js
//! GET /previewText.js
//! GET /runOutcome.js
//! GET /exploreView.js
//! GET /configView.js
//! GET /historyView.js
//! GET /targetsView.js
//! GET /charts.js
//! GET /i18n.js
//! All are public (no bearer), GET and HEAD only.

use crate::web::http::{self, WebError};

const MIME_HTML: &str = "text/html; charset=utf-8";
const MIME_CSS: &str = "text/css; charset=utf-8";
const MIME_JS: &str = "application/javascript; charset=utf-8";

pub static ASSET_TABLE: &[(&str, &str, &str)] = &[
    ("/", MIME_HTML, "index.html"),
    ("/index.html", MIME_HTML, "index.html"),
    ("/styles.css", MIME_CSS, "styles.css"),
    ("/api.js", MIME_JS, "api.js"),
    ("/app.js", MIME_JS, "app.js"),
    ("/flow.js", MIME_JS, "flow.js"),
    ("/views.js", MIME_JS, "views.js"),
    ("/dom.js", MIME_JS, "dom.js"),
    ("/watch.js", MIME_JS, "watch.js"),
    ("/tabs.js", MIME_JS, "tabs.js"),
    ("/appState.js", MIME_JS, "appState.js"),
    ("/flowState.js", MIME_JS, "flowState.js"),
    ("/activity.js", MIME_JS, "activity.js"),
    ("/scanView.js", MIME_JS, "scanView.js"),
    ("/scanList.js", MIME_JS, "scanList.js"),
    ("/wizard.js", MIME_JS, "wizard.js"),
    ("/previewText.js", MIME_JS, "previewText.js"),
    ("/runOutcome.js", MIME_JS, "runOutcome.js"),
    ("/exploreView.js", MIME_JS, "exploreView.js"),
    ("/configView.js", MIME_JS, "configView.js"),
    ("/historyView.js", MIME_JS, "historyView.js"),
    ("/targetsView.js", MIME_JS, "targetsView.js"),
    ("/charts.js", MIME_JS, "charts.js"),
    ("/i18n.js", MIME_JS, "i18n.js"),
];

fn embedded_body(url_path: &str) -> Option<&'static str> {
    match url_path {
        "/" | "/index.html" => Some(include_str!("assets/index.html")),
        "/styles.css" => Some(include_str!("assets/styles.css")),
        "/api.js" => Some(include_str!("assets/api.js")),
        "/app.js" => Some(include_str!("assets/app.js")),
        "/flow.js" => Some(include_str!("assets/flow.js")),
        "/views.js" => Some(include_str!("assets/views.js")),
        "/dom.js" => Some(include_str!("assets/dom.js")),
        "/watch.js" => Some(include_str!("assets/watch.js")),
        "/tabs.js" => Some(include_str!("assets/tabs.js")),
        "/appState.js" => Some(include_str!("assets/appState.js")),
        "/flowState.js" => Some(include_str!("assets/flowState.js")),
        "/activity.js" => Some(include_str!("assets/activity.js")),
        "/scanView.js" => Some(include_str!("assets/scanView.js")),
        "/scanList.js" => Some(include_str!("assets/scanList.js")),
        "/wizard.js" => Some(include_str!("assets/wizard.js")),
        "/previewText.js" => Some(include_str!("assets/previewText.js")),
        "/runOutcome.js" => Some(include_str!("assets/runOutcome.js")),
        "/exploreView.js" => Some(include_str!("assets/exploreView.js")),
        "/configView.js" => Some(include_str!("assets/configView.js")),
        "/historyView.js" => Some(include_str!("assets/historyView.js")),
        "/targetsView.js" => Some(include_str!("assets/targetsView.js")),
        "/charts.js" => Some(include_str!("assets/charts.js")),
        "/i18n.js" => Some(include_str!("assets/i18n.js")),
        _ => None,
    }
}

fn lookup(url_path: &str) -> Option<(&'static str, &'static str)> {
    let (_, mime, _) = ASSET_TABLE.iter().find(|(p, _, _)| *p == url_path)?;
    let body = embedded_body(url_path)?;
    Some((mime, body))
}

pub fn asset_bodies() -> Vec<(&'static str, &'static str)> {
    ASSET_TABLE
        .iter()
        .map(|(p, _, _)| (*p, embedded_body(p).unwrap_or("")))
        .collect()
}

fn mime_for(url_path: &str) -> &'static str {
    match url_path {
        "/" | "/index.html" => MIME_HTML,
        "/styles.css" => MIME_CSS,
        _ => MIME_JS,
    }
}

pub fn serve_asset(
    path: &str,
    dev_dir: Option<&std::path::Path>,
) -> Result<http::RawResponse, WebError> {
    if path.contains('\\') || path.contains('\0') {
        return Err(WebError::NotFound);
    }
    for seg in path.split('/') {
        if seg == ".." {
            return Err(WebError::NotFound);
        }
    }
    let entry = ASSET_TABLE.iter().find(|(p, _, _)| *p == path);
    let (_, _, file) = entry.ok_or(WebError::NotFound)?;
    if let Some(dir) = dev_dir {
        let candidate = dir.join(file);
        // WHY canonicalize: a joined path can still escape via symlinks.
        let base = dir.to_path_buf();
        let canonical_base = base.canonicalize().unwrap_or(base);
        let canonical = candidate.canonicalize().map_err(|_| WebError::NotFound)?;
        if !canonical.starts_with(&canonical_base) {
            return Err(WebError::NotFound);
        }
        let bytes = std::fs::read(&canonical).map_err(|_| WebError::NotFound)?;
        let text = String::from_utf8(bytes).map_err(|_| WebError::NotFound)?;
        return Ok(http::text(200, text, mime_for(path)));
    }
    match lookup(path) {
        Some((mime, body)) => Ok(http::text(200, body.to_string(), mime)),
        None => Err(WebError::NotFound),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The views surface after the module split: the entry plus every module
    /// it imports. Content pins that used to target the single views.js file
    /// now check this concatenated bundle.
    fn views_bundle() -> String {
        [
            embedded_body("/views.js"),
            embedded_body("/dom.js"),
            embedded_body("/watch.js"),
            embedded_body("/tabs.js"),
            embedded_body("/appState.js"),
            embedded_body("/flowState.js"),
            embedded_body("/activity.js"),
            embedded_body("/scanView.js"),
            embedded_body("/scanList.js"),
            embedded_body("/wizard.js"),
            embedded_body("/exploreView.js"),
            embedded_body("/configView.js"),
            embedded_body("/historyView.js"),
            embedded_body("/targetsView.js"),
        ]
        .into_iter()
        .map(|b| b.expect("views module body"))
        .collect::<Vec<_>>()
        .join("\n")
    }

    #[test]
    fn all_allowlisted_paths_resolve() {
        for (path, _, _) in ASSET_TABLE {
            let resp = serve_asset(path, None).unwrap();
            assert_eq!(resp.status, 200, "path {path}");
        }
    }

    #[test]
    fn every_file_on_disk_is_registered_in_the_asset_table() {
        // disk -> table direction (the table -> embedded direction needs no
        // pin: a missing include_str! fails the build, and
        // all_allowlisted_paths_resolve serves every row). A new file
        // dropped into src/web/assets/ would 404 until registered — an
        // orphan on disk must fail here.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/assets");
        let registered: std::collections::HashSet<&str> =
            ASSET_TABLE.iter().map(|(_, _, file)| *file).collect();
        let mut on_disk = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("assets dir must be readable") {
            let entry = entry.expect("asset dir entry");
            if entry.file_type().expect("file type").is_file() {
                on_disk.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        assert!(!on_disk.is_empty(), "the assets dir must not be empty");
        on_disk.sort();
        for file in &on_disk {
            assert!(
                registered.contains(file.as_str()),
                "orphan asset on disk: {file} is not registered in ASSET_TABLE"
            );
        }
    }

    #[test]
    fn mime_types_match_suffix() {
        let html = serve_asset("/", None).unwrap();
        assert!(html.headers.iter().any(|(_, v)| v.contains("text/html")));
        let css = serve_asset("/styles.css", None).unwrap();
        assert!(css.headers.iter().any(|(_, v)| v.contains("text/css")));
        let js = serve_asset("/app.js", None).unwrap();
        assert!(js.headers.iter().any(|(_, v)| v.contains("javascript")));
    }

    #[test]
    fn traversal_rejected() {
        assert!(serve_asset("/../etc/passwd", None).is_err());
        assert!(serve_asset("/..", None).is_err());
        assert!(serve_asset("..", None).is_err());
    }

    #[test]
    fn backslash_rejected() {
        assert!(serve_asset("/\\index.html", None).is_err());
        assert!(serve_asset("\\", None).is_err());
    }

    #[test]
    fn unknown_path_is_not_found() {
        assert!(serve_asset("/nope.js", None).is_err());
        assert!(serve_asset("/api.js.map", None).is_err());
    }

    #[test]
    fn dev_dir_serves_file_override() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("app.js"), "console.log(1);").unwrap();
        let resp = serve_asset("/app.js", Some(tmp.path())).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"console.log(1);");
    }

    #[test]
    fn dev_dir_escape_rejected() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outside = tmp.path().join("outside.txt");
        std::fs::write(&outside, "secret").unwrap();
        assert!(serve_asset("/../../outside.txt", Some(tmp.path())).is_err());
    }

    #[test]
    fn dev_dir_non_utf8_is_not_found() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("app.js"), [0xffu8, 0xfeu8]).unwrap();
        assert!(serve_asset("/app.js", Some(tmp.path())).is_err());
    }

    #[test]
    fn dev_dir_missing_file_is_not_found() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert!(serve_asset("/app.js", Some(tmp.path())).is_err());
    }

    #[test]
    fn assets_contain_no_forbidden_storage_dom_or_external_urls() {
        let forbidden = [
            "localStorage",
            "sessionStorage",
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "eval(",
            "new Function",
            "http://",
            "https://",
        ];
        for (path, body) in asset_bodies() {
            for needle in forbidden {
                assert!(
                    !body.contains(needle),
                    "asset {path} must not contain forbidden substring {needle:?}"
                );
            }
        }
    }

    #[test]
    fn assets_include_wave2_auth_resume_and_shutdown() {
        let api_js = embedded_body("/api.js").expect("/api.js");
        assert!(api_js.contains("/api/auth/resume"));
        assert!(api_js.contains("X-Sasurahime-Intent"));
        assert!(api_js.contains("same-origin"));
        assert!(api_js.contains("/api/server/shutdown"));

        let app_js = embedded_body("/app.js").expect("/app.js");
        assert!(app_js.contains("resume"));

        let all_bodies: String = asset_bodies()
            .into_iter()
            .map(|(_, body)| body)
            .collect::<Vec<_>>()
            .join("\n");
        for marker in ["終了する", "停止を確定する", "サーバーを終了しました"]
        {
            assert!(
                all_bodies.contains(marker),
                "bundle missing shutdown marker {marker:?}"
            );
        }
    }

    #[test]
    fn assets_include_wave2_guided_flow_and_japanese_badges() {
        let all_bodies: String = asset_bodies()
            .into_iter()
            .map(|(_, body)| body)
            .collect::<Vec<_>>()
            .join("\n");
        for marker in [
            "対象を選ぶ",
            "試算を確認",
            "実行・結果",
            "初回スキャンを実行中です",
            "削除可能のみ",
            "すべて",
            "診断タブで確認する",
            "設定・方針試算",
            "スキャン・掃除",
            "履歴・書き出し",
            "この項目だけ試算",
            "対象選択に戻る",
            "削除可能",
            "クリーン",
            "未導入",
            "権限不足",
            "サイズ非計測",
            "取得済み",
            "除外",
            "失敗",
            "完了",
            "実行中",
            "試算済み",
            "取り消し",
            "安全",
            "中程度",
            "要注意",
            "手動確認",
        ] {
            assert!(
                all_bodies.contains(marker),
                "bundle missing Wave 2 UI marker {marker:?}"
            );
        }

        let views_js = views_bundle();
        assert!(
            !views_js.contains("renderJobs("),
            "views.js must remove the duplicate renderJobs form from #panel-scan"
        );
        assert!(
            views_js.contains("renderPolicyPreview(root, data)"),
            "views.js must integrate renderPolicyPreview into #panel-config"
        );
    }

    #[test]
    fn assets_include_wave2_live_activity_and_digest_streaming() {
        let api_js = embedded_body("/api.js").expect("/api.js");
        assert!(api_js.contains("/api/views/scan/events"));
        assert!(api_js.contains("/api/batches/"));
        assert!(api_js.contains("subscribeScanEvents"));
        assert!(api_js.contains("subscribeBatchEvents"));

        let views_js = views_bundle();
        assert!(views_js.contains("/api/views/scan/status"));
        assert!(views_js.contains("/api/batches"));
        assert!(views_js.contains("latest_digest"));
        assert!(views_js.contains("1000"));
        assert!(!views_js.contains("renderJobs("));
        assert!(views_js.contains("renderPolicyPreview(root, data)"));

        let all_bodies: String = asset_bodies()
            .into_iter()
            .map(|(_, body)| body)
            .collect::<Vec<_>>()
            .join("\n");
        for marker in ["activity-bar", "最終更新:", "待機中", "直近"] {
            assert!(
                all_bodies.contains(marker),
                "bundle missing Wave 2 live activity marker {marker:?}"
            );
        }
    }

    #[test]
    fn assets_include_wave2_pbi03_item_selection_confirmations_and_results() {
        let views_js = views_bundle();
        for marker in [
            "/api/targets/",
            "/items",
            "/confirm",
            "/api/jobs/",
            "confirmed_warnings",
            "confirmations_required",
            "skipped_details",
            "error_summary",
            "sudo_commands",
            "apfs-snapshot",
            "thin",
        ] {
            assert!(
                views_js.contains(marker),
                "views.js missing Wave 2 PBI 03 marker {marker:?}"
            );
        }

        let flow_js = embedded_body("/flow.js").expect("/flow.js");
        for marker in [
            "SELECTABLE_ITEM_TARGETS",
            "MULTI_SELECT_REQUIRED_TARGETS",
            "dedupeConfirmations",
            "skippedCategoryLabel",
        ] {
            assert!(
                flow_js.contains(marker),
                "flow.js missing Wave 2 PBI 03 helper {marker:?}"
            );
        }

        let all_bodies: String = asset_bodies()
            .into_iter()
            .map(|(_, body)| body)
            .collect::<Vec<_>>()
            .join("\n");
        for marker in [
            "個別項目を選ぶ",
            "個別項目を閉じる",
            "実行前の必須確認",
            "削除できなかった項目",
            "権限不足",
            "使用中",
            "ゴミ箱移動拒否",
            "管理者権限 (sudo) が必要な手順",
            "コピー",
        ] {
            assert!(
                all_bodies.contains(marker),
                "bundle missing Wave 2 PBI 03 UI marker {marker:?}"
            );
        }
    }

    #[test]
    fn assets_include_wave2_pbi04_explore_overhaul() {
        let api_js = embedded_body("/api.js").expect("/api.js");
        assert!(api_js.contains("/api/explore/events"));
        assert!(api_js.contains("subscribeExploreEvents"));

        let views_js = views_bundle();
        for marker in [
            "subscribeExploreEvents",
            "/api/explore/scan",
            "/api/explore/results",
            "/api/explore/clean",
            "/api/explore/reveal",
            "/api/views/explore-map",
            "explore-live-notice",
            "explore-preview-card",
            "explore-clean-outcome",
            "dry_run",
            "uses_trash",
            "managed_target",
            "skipped_details",
        ] {
            assert!(
                views_js.contains(marker),
                "views.js missing Wave 2 PBI 04 marker {marker:?}"
            );
        }

        let all_bodies: String = asset_bodies()
            .into_iter()
            .map(|(_, body)| body)
            .collect::<Vec<_>>()
            .join("\n");
        for marker in [
            "探索ルート",
            "探索を開始する",
            "管理対象ディレクトリ",
            "管理対象外ディレクトリ",
            "管理対象",
            "未管理",
            "スキャンタブで開く",
            "Finderで開く",
            "試算して削除",
            "確認して削除を実行する",
            "ごみ箱へ移動",
            "完全削除",
            "自動管理パターン対応表",
            "探索日時",
            "探索パターンがありません",
        ] {
            assert!(
                all_bodies.contains(marker),
                "bundle missing Wave 2 PBI 04 UI marker {marker:?}"
            );
        }
    }

    #[test]
    fn wizard_preview_figures_go_through_the_preview_text_module() {
        // The wording itself is pinned by scripts/check-web-preview-text.mjs.
        let wizard_js = embedded_body("/wizard.js").expect("/wizard.js");
        for marker in [
            "previewTotalText(lastCandidates",
            "previewFreedText(c.preview.freed_bytes",
        ] {
            assert!(wizard_js.contains(marker), "wizard.js missing {marker:?}");
        }
    }

    #[test]
    fn assets_include_serving_browser_badge_and_skip_strings() {
        let api_js = embedded_body("/api.js").expect("/api.js");
        assert!(api_js.contains("/api/session"));

        let i18n_js = embedded_body("/i18n.js").expect("/i18n.js");
        assert!(i18n_js.contains("servingBrowserSkip"));
        assert!(i18n_js.contains("servingBadgePrefix"));
        assert!(i18n_js.contains("servingBrowserDenied"));
        assert!(i18n_js.contains(
            r#"servingBrowserDenied: "このページを表示しているブラウザのため削除できません""#
        ));

        let flow_js = embedded_body("/flow.js").expect("/flow.js");
        assert!(flow_js.contains("isServingFamilyAppName"));
        assert!(flow_js.contains("isServingFamilyPath"));
        // The flow.js family maps are manually synced with the Rust tables in
        // src/hint/apps.rs, so pin every table value here: a dropped row would
        // silently stop the serving-browser skip from matching. Contains-only
        // checks: order and formatting stay unpinned.
        for &(family, suffixes) in crate::hint::apps::BROWSER_FAMILY_PATH_SUFFIXES {
            assert!(
                flow_js.contains(family),
                "flow.js missing serving-browser family id {family:?}"
            );
            for suffix in suffixes {
                assert!(
                    flow_js.contains(suffix),
                    "flow.js missing serving-browser path suffix {suffix:?}"
                );
            }
        }
        for &(_, names) in crate::hint::apps::BROWSER_FAMILY_DISPLAY_NAMES {
            for name in names {
                assert!(
                    flow_js.contains(name),
                    "flow.js missing serving-browser display name {name:?}"
                );
            }
        }

        let index_html = embedded_body("/index.html").expect("/index.html");
        assert!(index_html.contains("serving-browser-badge"));

        let views_js = views_bundle();
        assert!(views_js.contains(r#"err.code === "serving_browser""#));
        assert!(views_js.contains("T.servingBrowserDenied"));
        assert!(views_js.contains("if (entry.cb.disabled)"));
        assert!(views_js.contains("disabledIds.has(it.id)"));
    }
}

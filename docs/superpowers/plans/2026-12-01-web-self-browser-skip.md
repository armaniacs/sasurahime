# Web 自己ブラウザスキップ実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Web UI を表示しているブラウザ (Brave/Chrome/Edge/Safari/Firefox) をヘッダから分類し、そのファミリーのキャッシュ削除をサーバ側で 409 `serving_browser` に拒否、UI では行無効化＋バッジで予防表示する。

**Architecture:** 対応表は `src/hint/apps.rs` に単一情報源として置き (パス接尾辞↔ファミリー、display_name↔ファミリー)、検出は新設 `src/web/browser.rs` の純粋関数 `classify_browser(headers)` が行う (`Sec-CH-UA` ブランド照合優先、`User-Agent` フォールバック)。強制はジョブ組み立て 3 ハンドラ (jobs / jobs/preview / batches) でリクエスト自身のヘッダから判定し 409 を返す (ステートレス)。CLI/TUI・`hint/cleaner.rs` は無変更。

**Tech Stack:** Rust (tiny_http + 既存 `RawRequest` 値型)、バニラ ES Modules (`src/web/assets/`、ビルドなし)、テストは cargo (単体/E2E/静的資産検査)。

**仕様書:** `docs/superpowers/specs/2026-12-01-web-self-browser-skip-design.md`

**開始前の共通確認:**

```bash
cargo test          # グリーンから始める (基準: 全パス)
git status          # 変更なしで開始すること
```

---

### Task 1: ブラウザファミリー対応表 (`src/hint/apps.rs`)

**Files:**
- Modify: `src/hint/apps.rs` (末尾にテーブルと関数、テストを追加)
- Modify: `src/hint/mod.rs` (`mod apps;` が非公開なら `pub(crate) mod apps;` に変更 — 先頭行付近を確認)

- [ ] **Step 1: `mod apps;` の公開状態を確認**

```bash
grep -n "mod apps" src/hint/mod.rs
```

`mod apps;` (非公開) と出たら `pub(crate) mod apps;` に編集。`pub mod apps;` / `pub(crate) mod apps;` なら何もしない。

- [ ] **Step 2: 失敗するテストを書く**

`src/hint/apps.rs` の末尾に追加:

```rust
#[cfg(test)]
mod family_tests {
    use super::*;

    #[test]
    fn browser_family_maps_known_display_names() {
        assert_eq!(browser_family_for_hint_name("Brave Browser"), Some("brave"));
        assert_eq!(browser_family_for_hint_name("Google Chrome"), Some("chrome"));
        assert_eq!(browser_family_for_hint_name("Microsoft Edge"), Some("edge"));
        assert_eq!(browser_family_for_hint_name("Homebrew"), None);
        assert_eq!(browser_family_for_hint_name(""), None);
    }

    #[test]
    fn browser_family_maps_cache_path_suffixes() {
        assert_eq!(browser_family_for_path("~/Library/Caches/BraveSoftware"), Some("brave"));
        assert_eq!(
            browser_family_for_path("Google/Chrome/Default/Cache_Data"),
            Some("chrome")
        );
        assert_eq!(browser_family_for_path("Microsoft Edge"), Some("edge"));
        assert_eq!(browser_family_for_path("Caches/com.apple.Safari"), None);
        assert_eq!(browser_family_for_path("Google Chrome Canary"), None);
    }
}
```

- [ ] **Step 3: テストが失敗することを確認**

```bash
cargo test --lib browser_family
```

Expected: コンパイルエラー (`browser_family_for_hint_name` / `browser_family_for_path` が未定義)。

- [ ] **Step 4: 対応表と純粋関数を実装**

`src/hint/apps.rs` の `MANAGED_BY_HINTS_TAG` (275 行付近) の後に追加:

```rust
/// Browser families whose cache paths sasurahime knows how to clean.
///
/// Single source of truth for "which cache paths / app display names belong
/// to which browser" (see the web serving-browser skip). Cleaning these
/// entries may quit or disrupt the running browser, so the Web UI refuses
/// them for the browser that is currently serving the page.
/// Add a new browser by adding rows here — nowhere else.
pub(crate) const BROWSER_FAMILY_PATH_SUFFIXES: &[(&str, &[&str])] = &[
    ("brave", &["BraveSoftware"]),
    ("chrome", &["Google/Chrome"]),
    ("edge", &["Microsoft Edge"]),
];

/// Browser family per hint display name (must stay in sync with the
/// path table above).
pub(crate) const BROWSER_FAMILY_DISPLAY_NAMES: &[(&str, &[&str])] = &[
    ("brave", &["Brave Browser"]),
    ("chrome", &["Google Chrome"]),
    ("edge", &["Microsoft Edge"]),
];

/// Returns the browser family a cache path belongs to, if any.
pub(crate) fn browser_family_for_path(path: &str) -> Option<&'static str> {
    BROWSER_FAMILY_PATH_SUFFIXES
        .iter()
        .find(|(_, suffixes)| suffixes.iter().any(|suffix| path.contains(suffix)))
        .map(|(family, _)| *family)
}

/// Returns the browser family a hint display name belongs to, if any.
pub(crate) fn browser_family_for_hint_name(name: &str) -> Option<&'static str> {
    BROWSER_FAMILY_DISPLAY_NAMES
        .iter()
        .find(|(_, names)| names.iter().any(|candidate| *candidate == name))
        .map(|(family, _)| *family)
}
```

注: `"Google Chrome Canary"` が None になるのは display_name 完全一致のみを見るため (パス表は `contains` だが名前表は一致)。仕様どおり。

- [ ] **Step 5: テストが通ることを確認**

```bash
cargo test --lib browser_family
```

Expected: PASS (2 tests)。

- [ ] **Step 6: コミット**

```bash
git add src/hint/apps.rs src/hint/mod.rs
git commit -m "feat(hints): add browser family tables for the serving-browser skip"
```

---

### Task 2: 検出純粋関数 `classify_browser` (`src/web/browser.rs` 新設)

**Files:**
- Create: `src/web/browser.rs`
- Modify: `src/web/mod.rs` (モジュール登録)

- [ ] **Step 1: 失敗するテストを書く**

`src/web/browser.rs` を新規作成し、まずテストのみを書く:

```rust
//! Serving-browser classification from request headers.
//!
//! `Sec-CH-UA` brand matching comes first because Brave sends a
//! User-Agent identical to Chrome's; the "Brave" brand in Sec-CH-UA is the
//! only Brave/Chrome differentiator. UA fallback covers Edge (`Edg/`),
//! Firefox, Chrome, and Safari. Anything unrecognized is `Unknown`, which
//! disables every serving-browser rule (fail-open, pre-feature behavior).
//! Spec: docs/superpowers/specs/2026-12-01-web-self-browser-skip-design.md

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    const CHROME_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

    #[test]
    fn brave_is_detected_via_sec_ch_ua() {
        let headers = h(&[
            ("User-Agent", CHROME_UA),
            ("Sec-CH-UA", "\"Chromium\";v=\"131\", \"Brave\";v=\"1.83\""),
        ]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Brave);
    }

    #[test]
    fn chrome_is_detected_via_sec_ch_ua() {
        let headers = h(&[
            ("User-Agent", CHROME_UA),
            (
                "Sec-CH-UA",
                "\"Chromium\";v=\"131\", \"Google Chrome\";v=\"131\"",
            ),
        ]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Chrome);
    }

    #[test]
    fn edge_is_detected_via_user_agent_token() {
        let headers = h(&[(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
        )]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Edge);
    }

    #[test]
    fn safari_is_detected_via_user_agent() {
        let headers = h(&[(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Safari/605.1.15",
        )]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Safari);
    }

    #[test]
    fn firefox_is_detected_via_user_agent() {
        let headers = h(&[(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:134.0) Gecko/20100101 Firefox/134.0",
        )]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Firefox);
    }

    #[test]
    fn plain_chromium_is_unknown() {
        let headers = h(&[
            (
                "User-Agent",
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chromium/131.0.0.0 Safari/537.36",
            ),
            ("Sec-CH-UA", "\"Chromium\";v=\"131\""),
        ]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Unknown);
    }

    #[test]
    fn curl_and_missing_headers_are_unknown() {
        assert_eq!(classify_browser(&h(&[("User-Agent", "curl/8.4.0")])), BrowserFamily::Unknown);
        assert_eq!(classify_browser(&[]), BrowserFamily::Unknown);
    }

    #[test]
    fn sec_ch_ua_parsing_tolerates_quoting_and_case() {
        let headers = h(&[
            ("user-agent", CHROME_UA),
            ("sec-ch-ua", " \"Brave\" ;v=\"1.83\", \"Chromium\";v=\"131\" "),
        ]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Brave);
    }

    #[test]
    fn family_strings_are_stable() {
        assert_eq!(BrowserFamily::Brave.as_str(), "brave");
        assert_eq!(BrowserFamily::Chrome.as_str(), "chrome");
        assert_eq!(BrowserFamily::Edge.as_str(), "edge");
        assert_eq!(BrowserFamily::Safari.as_str(), "safari");
        assert_eq!(BrowserFamily::Firefox.as_str(), "firefox");
        assert_eq!(BrowserFamily::Unknown.as_str(), "unknown");
    }
}
```

- [ ] **Step 2: テストが失敗することを確認**

```bash
cargo test --lib web::browser
```

Expected: コンパイルエラー (`BrowserFamily` / `classify_browser` 未定義)。

- [ ] **Step 3: 実装を書く**

同じファイルに、テストモジュールの**前**に追加:

```rust
/// The browser family serving the current Web UI session. `Unknown`
/// disables every serving-browser rule (fail-open, pre-feature behavior).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserFamily {
    Brave,
    Chrome,
    Edge,
    Safari,
    Firefox,
    Unknown,
}

impl BrowserFamily {
    /// Lowercase stable id used in JSON payloads (`GET /api/session`).
    pub fn as_str(self) -> &'static str {
        match self {
            BrowserFamily::Brave => "brave",
            BrowserFamily::Chrome => "chrome",
            BrowserFamily::Edge => "edge",
            BrowserFamily::Safari => "safari",
            BrowserFamily::Firefox => "firefox",
            BrowserFamily::Unknown => "unknown",
        }
    }
}

fn header_values<'a>(
    headers: &'a [(String, String)],
    name: &str,
) -> impl Iterator<Item = &'a str> {
    headers
        .iter()
        .filter(move |(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Splits a Sec-CH-UA value into raw brand tokens. The GREASE brand
/// `"Not A;Brand"` splits on its inner `;` too, but such tokens never match
/// the real brands below, so the noise is harmless.
fn sec_ch_ua_brands(value: &str) -> Vec<&str> {
    value
        .split(',')
        .filter_map(|brand| brand.split(';').next())
        .map(|brand| brand.trim().trim_matches('"'))
        .filter(|brand| !brand.is_empty())
        .collect()
}

/// Classifies the browser family from request headers. Chrome's UA token
/// is checked before Safari's because Chrome also advertises `Safari/`.
pub fn classify_browser(headers: &[(String, String)]) -> BrowserFamily {
    for value in header_values(headers, "Sec-CH-UA") {
        let brands = sec_ch_ua_brands(value);
        if brands.iter().any(|brand| *brand == "Brave") {
            return BrowserFamily::Brave;
        }
        if brands.iter().any(|brand| *brand == "Microsoft Edge") {
            return BrowserFamily::Edge;
        }
        if brands.iter().any(|brand| *brand == "Google Chrome") {
            return BrowserFamily::Chrome;
        }
    }
    for ua in header_values(headers, "User-Agent") {
        if ua.contains("Edg/") {
            return BrowserFamily::Edge;
        }
        if ua.contains("Firefox/") {
            return BrowserFamily::Firefox;
        }
        if ua.contains("Chrome/") {
            return BrowserFamily::Chrome;
        }
        if ua.contains("Chromium/") {
            return BrowserFamily::Unknown;
        }
        if ua.contains("Safari/") {
            return BrowserFamily::Safari;
        }
    }
    BrowserFamily::Unknown
}
```

- [ ] **Step 4: モジュールを登録**

`src/web/mod.rs` — `pub mod assets;` 等のモジュール宣言の並びに追加:

```rust
pub mod browser;
```

- [ ] **Step 5: テストが通ることを確認**

```bash
cargo test --lib web::browser
```

Expected: PASS (9 tests)。

- [ ] **Step 6: コミット**

```bash
git add src/web/browser.rs src/web/mod.rs
git commit -m "feat(web): classify the serving browser from Sec-CH-UA and User-Agent"
```

---

### Task 3: `GET /api/session` エンドポイント

**Files:**
- Modify: `src/web/api.rs` (ハンドラ + ディスパッチ + 単体テスト)

- [ ] **Step 1: 失敗する単体テストを書く**

`src/web/api.rs` の tests モジュール内 (`fn format_event_replaces_newlines` の前あたり) に追加。`RawRequest` は直接構築する (ヘッダを差し込むため):

```rust
    fn request_with_headers(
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

    #[test]
    fn session_reports_serving_browser_from_headers() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();

        let req = request_with_headers(
            HttpMethod::Get,
            "/api/session",
            8471,
            &token,
            &[("Sec-CH-UA", "\"Chromium\";v=\"131\", \"Brave\";v=\"1.83\"")],
        );
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 200);
        let value: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(value["serving_browser"], "brave");

        let req = request_with_headers(HttpMethod::Get, "/api/session", 8471, &token, &[]);
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 200);
        let value: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(value["serving_browser"], "unknown");
    }
```

注: `RawResponse` のステータスフィールド名が `status` でない場合 (既存テストを `grep -n "resp.status" src/web/api.rs` で確認)、隣接テストの実アクセス方法に合わせる。`handle_api` が tests モジュールから可視であることは既存テスト (`/api/views/scan/status` の 4033 行付近) が証拠。

- [ ] **Step 2: テストが失敗することを確認**

```bash
cargo test --lib session_reports_serving_browser
```

Expected: FAIL (404 — ルート未登録) またはコンパイルエラー。

- [ ] **Step 3: ハンドラとディスパッチを実装**

`src/web/api.rs` — `handle_views_scan` の近く (ディスパッチテーブルの直前あたり) に追加:

```rust
fn handle_session(req: &RawRequest) -> RawResponse {
    let family = crate::web::browser::classify_browser(&req.headers);
    http::json(200, &serde_json::json!({ "serving_browser": family.as_str() }))
}
```

ディスパッチ (`handle_api` 内の match、`2919` 行付近) に追加:

```rust
        (HttpMethod::Get, "/api/session") => handle_session(req),
```

- [ ] **Step 4: テストが通ることを確認**

```bash
cargo test --lib session_reports_serving_browser
```

Expected: PASS。

- [ ] **Step 5: コミット**

```bash
git add src/web/api.rs
git commit -m "feat(web): expose the serving browser family on GET /api/session"
```

---

### Task 4: ジョブ組み立ての 409 ガード (`serving_browser`)

**Files:**
- Modify: `src/web/api.rs` (ガード 3 関数 + 3 ハンドラへの挿入 + 単体テスト)

- [ ] **Step 1: 失敗する単体テストを書く**

tests モジュールに追加:

```rust
    #[test]
    fn jobs_reject_the_serving_browsers_caches() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let brave = [("Sec-CH-UA", "\"Brave\";v=\"1.83\"")];

        // 形状①: sub ジョブ
        let req = request_with_headers(
            HttpMethod::Post,
            "/api/jobs",
            8471,
            &token,
            &brave,
        );
        let mut req = req;
        req.body = br#"{"target":"hints","sub":"Brave Browser","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 409);
        assert!(String::from_utf8_lossy(&resp.body).contains("serving_browser"));

        // 形状③: 裸ターゲット (UI は送らないが API は受理する)
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &brave);
        let mut req = req;
        req.body = br#"{"target":"hints","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 409);

        // 接続中でないファミリーは通る
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &brave);
        let mut req = req;
        req.body = br#"{"target":"hints","sub":"Google Chrome","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_ne!(resp.status, 409);

        // Unknown ヘッダでは何も拒否されない (fail-open)
        let req = post(
            "/api/jobs",
            br#"{"target":"hints","sub":"Brave Browser","dry_run":true}"#.to_vec(),
            8471,
            &token,
        );
        let resp = handle_api(&req, &state, 0);
        assert_ne!(resp.status, 409);
    }
```

注: 既存 `post()` ヘルパーは Sec-CH-UA を持たない (= Unknown) ので fail-open 側の検証に使う。`resp.status` が 409 以外 (例: 別バリデーションエラー) になっても `assert_ne!(409)` は成立する。

- [ ] **Step 2: テストが失敗することを確認**

```bash
cargo test --lib jobs_reject_the_serving_browsers_caches
```

Expected: FAIL (409 が返らずジョブが成立する)。

- [ ] **Step 3: ガード関数を実装**

`src/web/api.rs` — `validate_target_and_sub` (1997 行) の直前に追加:

```rust
/// Targets whose whole-clean run sweeps browser-family cache entries.
const BROWSER_FAMILY_CARRIER_TARGETS: &[&str] = &["hints", "library-caches", "app-support"];

fn serving_family_hits(
    family: crate::web::browser::BrowserFamily,
    target: &str,
    sub: Option<&str>,
    items: Option<&[String]>,
) -> bool {
    use crate::hint::apps::{browser_family_for_hint_name, browser_family_for_path};
    let family = family.as_str();
    if family == "unknown" {
        return false;
    }
    if let Some(sub) = sub {
        return browser_family_for_hint_name(sub) == Some(family);
    }
    if let Some(items) = items {
        return items
            .iter()
            .any(|id| browser_family_for_path(id) == Some(family));
    }
    // Bare whole-cleaner job: refuse the known carriers outright. The Web UI
    // never sends this shape; this is the API backstop (conservative by
    // design — a whole-clean of these targets would touch the serving
    // browser's caches).
    BROWSER_FAMILY_CARRIER_TARGETS.contains(&target)
}

fn ensure_not_serving_browser(
    req: &RawRequest,
    target: &str,
    sub: Option<&str>,
    items: Option<&[String]>,
) -> Result<(), RawResponse> {
    let family = crate::web::browser::classify_browser(&req.headers);
    if serving_family_hits(family, target, sub, items) {
        return Err(conflict("serving_browser"));
    }
    Ok(())
}
```

- [ ] **Step 4: 3 ハンドラに挿入**

1. `handle_jobs_create` (1830 行) — `validate_selected_items` の if ブロックの直後、`match req_bool(&value, "dry_run")` の直前に追加:

```rust
    if let Err(resp) = ensure_not_serving_browser(req, &target, sub.as_deref(), items.as_deref()) {
        return resp;
    }
```

2. `handle_jobs_preview` (2016 行) — 同じ位置 (validate_selected_items の if ブロック直後) に同一コードを追加。

3. `handle_batches_create` (2218 行) — アイテムループ内、`validate_selected_items` の if ブロックの直後に追加:

```rust
        if let Err(resp) =
            ensure_not_serving_browser(req, &item.target, item.sub.as_deref(), item.items.as_deref())
        {
            return resp;
        }
```

- [ ] **Step 5: テストが通ることを確認**

```bash
cargo test --lib jobs_reject_the_serving_browsers_caches
cargo test --lib   # 既存ジョブ系テストが壊れていないこと (ヘッダなし=Unknown で fail-open)
```

Expected: PASS。

- [ ] **Step 6: コミット**

```bash
git add src/web/api.rs
git commit -m "feat(web): refuse jobs touching the serving browser's caches (409 serving_browser)"
```

---

### Task 5: フロントエンド (セッション取得・バッジ・行無効化)

**Files:**
- Modify: `src/web/assets/api.js` (`fetchSession` 追加)
- Modify: `src/web/assets/flow.js` (状態と純粋ヘルパー)
- Modify: `src/web/assets/i18n.js` (T に 4 キー)
- Modify: `src/web/assets/index.html` (topbar にバッジ span)
- Modify: `src/web/assets/app.js` (boot で取得)
- Modify: `src/web/assets/views.js` (バッジ描画、hints アプリ行と item 行の無効化)
- Test: `src/web/assets.rs` (静的資産検査の追記)

JS テスト基盤は無しの方針を維持 (既存 spec 同様)。振る舞いは静的資産検査 + E2E + 手動検証。

- [ ] **Step 1: `i18n.js` に文言を追加**

`T` オブジェクト内 (`shutdownDoneTitle` の近くなど表示文字列の集まりに):

```js
  servingBadgePrefix: "接続中: ",
  servingBrowserBadge: "接続中のブラウザ",
  servingBrowserSkip: "このページを表示しているブラウザのため削除できません",
  servingFamily: {
    brave: "Brave",
    chrome: "Chrome",
    edge: "Edge",
    safari: "Safari",
    firefox: "Firefox",
    unknown: "",
  },
```

- [ ] **Step 2: `flow.js` に状態と純粋ヘルパーを追加**

ファイル冒頭の既存 import の直後に追加し、末尾に export:

```js
// ---------- serving browser (self-cache skip) ----------
let servingBrowserFamily = "unknown";

const FAMILY_BY_APP_NAME = {
  "Brave Browser": "brave",
  "Google Chrome": "chrome",
  "Microsoft Edge": "edge",
};

const FAMILY_BY_PATH_SUFFIX = [
  ["brave", "BraveSoftware"],
  ["chrome", "Google/Chrome"],
  ["edge", "Microsoft Edge"],
];

export function setServingBrowser(family) {
  servingBrowserFamily = typeof family === "string" ? family : "unknown";
}

export function getServingBrowser() {
  return servingBrowserFamily;
}

export function isServingFamilyAppName(name) {
  return Boolean(name) && FAMILY_BY_APP_NAME[name] === servingBrowserFamily;
}

export function isServingFamilyPath(id) {
  return FAMILY_BY_PATH_SUFFIX.some(
    ([family, suffix]) => family === servingBrowserFamily && String(id).includes(suffix)
  );
}
```

注: views.js / app.js の既存 import 文の形に合わせて `import { setServingBrowser, getServingBrowser, isServingFamilyAppName, isServingFamilyPath } from "./flow.js";` を追加する (views.js と app.js の両方。既存の相対 import 記法は `"./api.js"` 形式)。

- [ ] **Step 3: `api.js` に session 取得を追加**

既存の `req` を使う:

```js
export async function fetchSession() {
  return req("GET", "/api/session");
}
```

- [ ] **Step 4: `index.html` の topbar にバッジを追加**

`<span id="stale-badge" ...>` の直前に挿入:

```html
<span id="serving-browser-badge" class="badge badge-hidden"></span>
```

- [ ] **Step 5: `app.js` の boot で取得**

`tryResume` と `doExchange` の両方の `showApp();` の直後に 1 行ずつ追加するため、まずヘルパーを app.js に追加:

```js
async function refreshServingBrowser() {
  try {
    const session = await fetchSession();
    setServingBrowser(session && session.serving_browser);
  } catch (_e) {
    setServingBrowser("unknown");
  }
  renderServingBadge();
}
```

次に両関数を変更 (2 箇所とも同じ形):

```js
async function tryResume() {
  try {
    await resume();
    showApp();
    await refreshServingBrowser();
    await loadMeta();
    await loadAll();
  } catch (_e) {
    setToken(null);
    showGate(T.gateMissing);
  }
}

async function doExchange(code) {
  try {
    await exchange(code);
    showApp();
    await refreshServingBrowser();
    await loadMeta();
    await loadAll();
  } catch (_e) {
    setToken(null);
    showGate(T.gateInvalid);
  }
}
```

app.js 冒頭の import に `fetchSession` (api.js から) と `setServingBrowser` (flow.js から) を追加し、views.js の import ブロックに `renderServingBadge` を追加する。

- [ ] **Step 6: `views.js` にバッジ描画を追加**

views.js は既存の flow.js import ブロック (`import { ... } from "./flow.js";`) に `getServingBrowser` を 1 行追加する。関数は views.js の他の export 関数と同じインライン `export function` 形式で、`showShutdownDone` (194 行付近) などのヘッダ描画系の近くに追加:

```js
export function renderServingBadge() {
  const badge = document.getElementById("serving-browser-badge");
  if (!badge) {
    return;
  }
  const family = getServingBrowser();
  if (family === "unknown" || !T.servingFamily[family]) {
    badge.classList.add("badge-hidden");
    badge.textContent = "";
    return;
  }
  badge.classList.remove("badge-hidden");
  badge.textContent = T.servingBadgePrefix + T.servingFamily[family];
}
```

`renderServingBadge` は app.js から呼ばれるため、app.js の views.js import ブロック (`import { ... } from "./views.js";`) に 1 行追加する。

- [ ] **Step 7: hints アプリ行を無効化**

`src/web/assets/views.js` の `renderHintAppsCard` (2803 行) — 現在の行生成は次のとおり (2817〜2822 行):

```js
    const rows = apps.map((a) => {
      const cbTd = tdCheckbox(
        selectionState.apps.has(a.name),
        frozenMode,
        frozenMode ? T.frozen : T.appSelectable,
        (checked) => onAppChecked(a.name, checked)
      );
```

これを次に置き換える (disabled に OR、title を selfBrowser 優先に):

```js
    const rows = apps.map((a) => {
      const selfBrowser = isServingFamilyAppName(a.name);
      const cbTd = tdCheckbox(
        selectionState.apps.has(a.name),
        frozenMode || selfBrowser,
        selfBrowser ? T.servingBrowserSkip : frozenMode ? T.frozen : T.appSelectable,
        (checked) => onAppChecked(a.name, checked)
      );
```

さらに同じ map の `return` 文 (2830〜2836 行) を次に置き換え、アプリ名セルにバッジを添える:

```js
      const nameTd = tdText(a.name);
      if (selfBrowser) {
        nameTd.appendChild(el("span", T.servingBrowserBadge, "badge"));
      }
      return [cbTd, nameTd, tdText(formatBytes(a.size_bytes), "num"), runningTd, commandCell(a)];
```

views.js の flow.js import ブロックに `isServingFamilyAppName` を追加する。

- [ ] **Step 8: item 行 (ターゲット別ドロワー) を無効化**

`renderTargetItemsDrawer` (1275 行) の item 行生成 — 現在のコード (1352〜1358 行):

```js
  const subRows = items.map((item) => {
    const cbTd = document.createElement("td");
    const cb = document.createElement("input");
    cb.setAttribute("type", "checkbox");
    cb.checked = selectedSet.has(item.id);
    cb.disabled = frozenMode || previewBusy || batchRunning;
    if (frozenMode) {
      cb.setAttribute("title", T.frozen);
    }
```

これを次に置き換える:

```js
  const subRows = items.map((item) => {
    const selfBrowser = isServingFamilyPath(item.id);
    const cbTd = document.createElement("td");
    const cb = document.createElement("input");
    cb.setAttribute("type", "checkbox");
    cb.checked = selectedSet.has(item.id);
    cb.disabled = frozenMode || previewBusy || batchRunning || selfBrowser;
    if (selfBrowser) {
      cb.setAttribute("title", T.servingBrowserSkip);
    } else if (frozenMode) {
      cb.setAttribute("title", T.frozen);
    }
```

さらにラベルセル (1369〜1373 行):

```js
    const labelTd = document.createElement("td");
    labelTd.appendChild(el("span", item.label || item.id));
```

を次に置き換え、バッジを添える:

```js
    const labelTd = document.createElement("td");
    labelTd.appendChild(el("span", item.label || item.id));
    if (selfBrowser) {
      labelTd.appendChild(el("span", T.servingBrowserBadge, "badge"));
    }
```

views.js の flow.js import ブロックに `isServingFamilyPath` を追加する。

- [ ] **Step 9: 静的資産検査を追加**

`src/web/assets.rs` の tests モジュールに新テストを追加 (`embedded_body` は既存テストと同じヘルパー):

```rust
    #[test]
    fn assets_include_serving_browser_badge_and_skip_strings() {
        let api_js = embedded_body("/api.js").expect("/api.js");
        assert!(api_js.contains("/api/session"));

        let i18n_js = embedded_body("/i18n.js").expect("/i18n.js");
        assert!(i18n_js.contains("servingBrowserSkip"));
        assert!(i18n_js.contains("servingBadgePrefix"));

        let flow_js = embedded_body("/flow.js").expect("/flow.js");
        assert!(flow_js.contains("isServingFamilyAppName"));
        assert!(flow_js.contains("isServingFamilyPath"));

        let index_html = embedded_body("/index.html").expect("/index.html");
        assert!(index_html.contains("serving-browser-badge"));
    }
```

- [ ] **Step 10: 検証**

```bash
cargo test --lib assets
cargo clippy --tests -- -D warnings
```

Expected: PASS / 警告 0。

- [ ] **Step 11: コミット**

```bash
git add src/web/assets.rs src/web/assets/
git commit -m "feat(web): badge the serving browser and disable its cache rows"
```

---

### Task 6: E2E テスト (`tests/web.rs`)

**Files:**
- Modify: `tests/web.rs` (ヘッダ付きリクエストヘルパー + 2 テスト)

- [ ] **Step 1: ヘッダ付きリクエストヘルパーを追加**

`request` (30 行) の下に追加:

```rust
fn request_h(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    extra: &[(&str, &str)],
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let host = format!("127.0.0.1:{port}");
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    head.push_str(&format!("Origin: http://127.0.0.1:{port}\r\n"));
    if let Some(token) = token {
        head.push_str(&format!("X-Sasurahime-Token: {token}\r\n"));
    }
    for (key, value) in extra {
        head.push_str(&format!("{key}: {value}\r\n"));
    }
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body);
    parse_response(&send_raw(port, &bytes))
}
```

- [ ] **Step 2: E2E テストを追加**

既存テストの流儀に合わせ `let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());` を各テスト冒頭に置く:

```rust
#[test]
fn session_reports_serving_browser_over_tcp() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    let server = spawn(&[], tmp);
    let token = exchange(&server);

    let (status, _, body) = request_h(
        server.port,
        "GET",
        "/api/session",
        Some(&token),
        &[("Sec-CH-UA", "\"Chromium\";v=\"131\", \"Brave\";v=\"1.83\"")],
        &[],
    );
    assert_eq!(status, 200);
    assert_eq!(json_body(&body)["serving_browser"], "brave");

    let (status, _, body) = get(server.port, "/api/session", Some(&token));
    assert_eq!(status, 200);
    assert_eq!(json_body(&body)["serving_browser"], "unknown");
}

#[test]
fn batches_reject_the_serving_browsers_app_over_tcp() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    let server = spawn(&[], tmp);
    let token = exchange(&server);
    let brave = [("Sec-CH-UA", "\"Brave\";v=\"1.83\"")];

    // Brave が接続中: Brave+Chrome のバッチは全体が 409
    let payload = r#"{"items":[{"target":"hints","sub":"Brave Browser"},{"target":"hints","sub":"Google Chrome"}]}"#;
    let (status, _, body) = request_h(
        server.port,
        "POST",
        "/api/batches",
        Some(&token),
        &brave,
        payload.as_bytes(),
    );
    assert_eq!(status, 409);
    assert!(String::from_utf8_lossy(&body).contains("serving_browser"));

    // Chrome だけなら成立
    let payload = r#"{"items":[{"target":"hints","sub":"Google Chrome"}]}"#;
    let (status, _, body) = request_h(
        server.port,
        "POST",
        "/api/batches",
        Some(&token),
        &brave,
        payload.as_bytes(),
    );
    assert_eq!(status, 202);
    assert!(json_body(&body)["batch_id"].is_string());
}
```

- [ ] **Step 3: E2E が通ることを確認**

```bash
cargo test --test web session_reports_serving_browser_over_tcp
cargo test --test web batches_reject_the_serving_browsers_app_over_tcp
```

Expected: PASS ×2。

- [ ] **Step 4: コミット**

```bash
git add tests/web.rs
git commit -m "test(web): cover serving-browser detection and batch rejection over TCP"
```

---

### Task 7: ドキュメントと最終ゲート

**Files:**
- Modify: `CHANGELOG.md` ([0.5.0] Added に 1 エントリ)
- Modify: `docs/WEB-UI.md` と `docs/ja/WEB-UI.md` (挙動の説明を 1 段落)

- [ ] **Step 1: CHANGELOG に追記**

[0.5.0] `### Added` の Explore エントリの後に追加 (既存スタイルどおり約 72 文字折り返し):

```markdown
- **Web UI: the browser showing the page keeps itself safe.** The page
  classifies the serving browser (Brave, Chrome, Edge, Safari, Firefox)
  and refuses to clean that browser's own caches, so confirming a clean
  can no longer quit the browser out from under the page. Serving-browser
  rows show a badge and cannot be selected; direct API use gets a 409
  `serving_browser`.
```

- [ ] **Step 2: Web UI ドキュメントに追記**

`docs/WEB-UI.md` と `docs/ja/WEB-UI.md` のスキャン画面の説明の近くに 1 段落追加 (en/ja それぞれ):

> **Cleaning from the page is self-safe:** the page knows which browser is
> displaying it (Brave, Chrome, Edge, Safari, Firefox) and never cleans
> that browser's own caches — those rows are shown with a badge and cannot
> be selected. To clean the browser you are using, open the page from a
> different browser, or use the CLI.

(日本語版)

> **表示中のブラウザ自身は掃除しません:** ページは表示しているブラウザ
> (Brave・Chrome・Edge・Safari・Firefox) を判定し、そのブラウザのキャッ
> シュは削除しません。該当行にはバッジが付き、選択できません。使用中の
> ブラウザを掃除したい場合は、別のブラウザからページを開くか CLI を
> 使ってください。

- [ ] **Step 3: 最終ゲート**

```bash
cargo fmt --check && cargo clippy --tests -- -D warnings && cargo test
```

Expected: すべて通過 (警告 0)。

- [ ] **Step 4: コミット**

```bash
git add CHANGELOG.md docs/WEB-UI.md docs/ja/WEB-UI.md
git commit -m "docs: describe the serving-browser self-cache skip"
```

---

## セルフレビュー記録 (計画作成者)

- 仕様カバレッジ: 検出 (Task 2) / 対応表 (Task 1) / session エンドポイント (Task 3) / 3 形状の 409 (Task 4) / UI バッジ・無効化 (Task 5) / E2E (Task 6) / ドキュメント (Task 7) — 仕様の全節に対応。Safari/Firefox は検出のみ (対象エントリなし) でテストもその分岐を固定する。
- 型整合: `BrowserFamily::as_str` の "brave" 等の文字列が Task 1 の対応表・Task 4 のガード・Task 5 の JS マップと一致。
- 既知の判断: 形状③の裸ターゲットは carriers (hints/library-caches/app-support) ならファミリー有無にかかわらず 409 (保守的)。UI はこの形状を送らないため実害なし。
- 実コード照合済み: Task 5 の全 before/after は `views.js` 2817-2836 / 1352-1373 行の実コード、`tdCheckbox(checked, disabled, title, onChange, inputId)` シグネチャ (1561 行)、views.js のインライン `export function` 形式、`.badge` / `.badge-hidden` クラス (styles.css 85/95 行)、`embedded_body` ヘルパー (assets.rs 33 行) と一致。Task 3/4 の `state.token.hex()` (api.rs 3091 行) と `sub_is_valid` が hints で `is_known_hint_name` の静的判定 (テストの tempdir に非依存)、Task 6 の `send_raw` / `parse_response` (tests/web.rs 94/105 行) を確認。`conflict()` / `http::json` / `req_bool("dry_run")` (1866 行) も実在。
- JS の名前衝突回避: flow.js のモジュール変数は `servingBrowserFamily`、getter は `getServingBrowser()` (変数名 `servingBrowser` と関数名の衝突を回避)。

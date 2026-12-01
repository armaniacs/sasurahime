# WebUI 選択削除とアプリ分析 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Web スキャン画面に (1) hints のアプリ別内訳・手動コマンド・Notes の分析表示を追加し、(2) チェックボックスで選択したターゲット/アプリから削除ジョブ候補を作り、一括 confirm で削除できるようにする。

**Architecture:** スナップショット (`ScanSnapshot`) に `advisories` / `notes` / `hints_apps` を refresh 時に注入して単一の鮮度源にする。ジョブ API は `POST /api/jobs` に任意の `sub` を追加し、削除シームの既存静的解決パス (`clean_by_name(name, Some(sub))`) を通す。フロントは vanilla JS のまま、選択 state をモジュール変数で持ち再描画をまたいで復元する。

**Tech Stack:** Rust (tiny_http サーバ、serde_json、既存 `Cleaner` トレイト)、`crate::test_helpers::MockRunner`、vanilla ES modules (`views.js` / `i18n.js` / `styles.css`)。

**スペック:** `docs/superpowers/specs/2026-11-30-webui-selection-and-analysis-design.md` (dig 反映済み)。PBI-1 = Task 1〜5 (分析表示)、PBI-2 = Task 6〜10 (選択削除)。

**検証コマンド:** `cargo test`、`cargo clippy --tests -- -D warnings`、`cargo fmt --check`

---

### Task 0: ブランチ作成

**Files:** なし (git 操作のみ)

- [ ] **Step 1: main から作業ブランチを切る**

```bash
git checkout main
git checkout -b feat/webui-selection-analysis
```

Expected: `Switched to a new branch 'feat/webui-selection-analysis'`

---

### Task 1: 重複注意文の共有定数と ScanSnapshot 拡張

**Files:**
- Modify: `src/scanner.rs` (`run_scan` の注意文出力部分。`grep -n "Known app hints" src/scanner.rs`)
- Modify: `src/web/mod.rs:65-70` (`ScanSnapshot` 構造体)
- Modify: `src/web/mod.rs:40-63` (`WebDeps` に `hint_runner` を追加)
- Modify: `src/main.rs:1868-1877` (`run_web_flow` の初期スナップショット)
- Modify: `src/web/api.rs` テストモジュール (`test_deps_in`、`views_history_empty_when_missing` のスナップショットリテラル)
- Test: `src/web/api.rs` (mod tests 内)

- [ ] **Step 1: 失敗するテストを書く**

`src/web/api.rs` の `mod tests` 内 (`refresh_snapshot_builds_doc` の後) に追加:

```rust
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
```

- [ ] **Step 2: テストが失敗することを確認**

Run: `cargo test --lib snapshot_has_analysis_fields`
Expected: コンパイルエラー (`no field 'advisories_json' on struct ScanSnapshot`)

- [ ] **Step 3: scanner.rs に注意文の共有定数を切り出す**

`src/scanner.rs` の `run_scan` 内にある注意文 (「Known app hints (shown above) overlap …」) を探し、定数化して両所から参照する:

```rust
/// The one hints-overlap note: the CLI scan table and the Web snapshot print
/// the same sentence, so the text lives here and drifts nowhere.
pub const HINTS_OVERLAP_NOTE: &str = "Known app hints (shown above) overlap the app-support / library-caches rows and are excluded from the total; log dirs below the 100 MB log threshold are counted only in the hints row.";
```

`run_scan` 内の `println!` を置き換え:

```rust
    if hints_row_shown {
        println!("\n{HINTS_OVERLAP_NOTE}");
    }
```

- [ ] **Step 4: ScanSnapshot に 3 フィールドを追加**

`src/web/mod.rs` の `ScanSnapshot`:

```rust
pub struct ScanSnapshot {
    pub targets_json: String,
    pub advisories_json: String,
    pub notes_json: String,
    pub hints_apps_json: String,
    pub total_reclaimable_bytes: u64,
    pub computed_at_secs: u64,
    pub stale: bool,
}
```

`WebDeps` に 1 フィールド追加 (collect_hints の pgrep をテストで注入するため):

```rust
    /// Runs the pgrep calls behind `collect_hints`. Injected so Web tests
    /// never spawn real processes.
    pub hint_runner: Arc<dyn crate::command::CommandRunner + Send + Sync>,
```

- [ ] **Step 5: 構築箇所を更新 (コンパイルを通す)**

`src/main.rs` の `run_web_flow` — スナップショット初期値:

```rust
        snapshot: Mutex::new(sasurahime::web::ScanSnapshot {
            targets_json: "[]".to_string(),
            advisories_json: "[]".to_string(),
            notes_json: "[]".to_string(),
            hints_apps_json: "[]".to_string(),
            total_reclaimable_bytes: 0,
            computed_at_secs: 0,
            stale: true,
        }),
```

`deps` 構築に追加 (`config_path,` の直前など):

```rust
        hint_runner: Arc::new(sasurahime::command::SystemCommandRunner),
```

`src/web/api.rs` の `test_deps_in` に追加:

```rust
            hint_runner: Arc::new(crate::test_helpers::MockRunner::new()),
```

`views_history_empty_when_missing` のインライン `ScanSnapshot` リテラルに 3 行追加:

```rust
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
```

- [ ] **Step 6: テストが通ることを確認**

Run: `cargo test --lib snapshot_has_analysis_fields && cargo test --lib`
Expected: PASS (全 lib テストも通ること)

- [ ] **Step 7: コミット**

```bash
git add src/scanner.rs src/web/mod.rs src/main.rs src/web/api.rs
git commit -m "feat(web): carry analysis sections on the scan snapshot"
```

---

### Task 2: refresh_snapshot の analysis 注入

**Files:**
- Modify: `src/web/api.rs:189` (`refresh_snapshot` の末尾)
- Test: `src/web/api.rs` (mod tests 内)

- [ ] **Step 1: 失敗するテストを書く (advisories と notes)**

`src/web/api.rs` の `mod tests` 内に追加。テスト用のスタブクリーナーとテスト:

```rust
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
```

- [ ] **Step 2: テストが失敗することを確認**

Run: `cargo test --lib refresh_snapshot_collects_advisories 2>&1 | tail -5`
Expected: FAIL (`advisories[0]` が存在しない / null)

- [ ] **Step 3: refresh_snapshot に注入を実装**

`src/web/api.rs` の `refresh_snapshot` 末尾 (`ScanSnapshot { … }` の構築) を置き換え:

```rust
    let advisories: Vec<serde_json::Value> = available
        .iter()
        .filter_map(|&i| {
            cleaners[i].advisory().map(|note| {
                serde_json::json!({"target": cleaners[i].name(), "note": note})
            })
        })
        .collect();
    // CLI の scanner.rs と同一条件・同一文言: hints 行が Pruneable のときだけ
    // 重複注意文を載せる。文言は scanner::HINTS_OVERLAP_NOTE の一括所有。
    let hints_row_shown = rows
        .iter()
        .any(|r| r.name == "hints" && matches!(r.status, crate::cleaner::ScanStatus::Pruneable(_)));
    let notes: Vec<String> = if hints_row_shown {
        vec![crate::scanner::HINTS_OVERLAP_NOTE.to_string()]
    } else {
        Vec::new()
    };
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
```

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib refresh_snapshot && cargo test --lib`
Expected: PASS (既存 `refresh_snapshot_builds_doc` も含めて全 lib テスト通る)

- [ ] **Step 5: コミット**

```bash
git add src/web/api.rs
git commit -m "feat(web): enrich the snapshot refresh with advisories, notes and hint apps"
```

---

### Task 3: handle_views_scan が analysis セクションを返す

**Files:**
- Modify: `src/web/api.rs:367` (`handle_views_scan`) と `snapshot_items` の一般化
- Test: `src/web/api.rs` (mod tests 内)

- [ ] **Step 1: 失敗するテストを書く**

```rust
    #[test]
    fn views_scan_returns_analysis_sections() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        {
            let mut snap = state.snapshot.lock().unwrap();
            snap.targets_json = "[{\"name\":\"uv\",\"size_bytes\":10,\"status\":\"pruneable\",\"risk\":\"Safe\",\"estimable\":true}]".to_string();
            snap.advisories_json =
                "[{\"target\":\"uv\",\"note\":\"n\"}]".to_string();
            snap.notes_json = "[\"overlap note\"]".to_string();
            snap.hints_apps_json =
                "[{\"name\":\"Microsoft Edge\",\"size_bytes\":681574400,\"running\":false,\"commands\":[]}]".to_string();
        }
        let token = state.token.hex();
        let resp = handle_api(&get("/api/views/scan", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["advisories"][0]["target"], "uv");
        assert_eq!(v["notes"][0], "overlap note");
        assert_eq!(v["hints_apps"][0]["name"], "Microsoft Edge");
    }
```

- [ ] **Step 2: テストが失敗することを確認**

Run: `cargo test --lib views_scan_returns_analysis_sections 2>&1 | tail -5`
Expected: FAIL (`v["advisories"]` が null)

- [ ] **Step 3: snapshot_items を一般化し、レスポンスに 3 セクションを追加**

`snapshot_items` を書き換え (既存呼び出し元 `snapshot_size_map` 等はそのまま):

```rust
fn snapshot_array(raw: &str) -> Vec<serde_json::Value> {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Array(items)) => items,
        _ => Vec::new(),
    }
}

fn snapshot_items(snapshot: &ScanSnapshot) -> Vec<serde_json::Value> {
    snapshot_array(&snapshot.targets_json)
}
```

`handle_views_scan` の JSON 構築を置き換え:

```rust
    http::json(
        200,
        &serde_json::json!({
            "targets": items,
            "total_reclaimable_bytes": snapshot.total_reclaimable_bytes,
            "computed_at_secs": snapshot.computed_at_secs,
            "stale": snapshot.stale,
            "advisories": snapshot_array(&snapshot.advisories_json),
            "notes": snapshot_array(&snapshot.notes_json),
            "hints_apps": snapshot_array(&snapshot.hints_apps_json),
        }),
    )
```

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib views_scan && cargo test --lib`
Expected: PASS。`handle_export_json` は `handle_views_scan` への委譲なので JSON エクスポートにも自動的に載る

- [ ] **Step 5: コミット**

```bash
git add src/web/api.rs
git commit -m "feat(web): serve analysis sections from the scan view and json export"
```

---

### Task 4: スナップショット HTML エクスポートに analysis セクション

**Files:**
- Modify: `src/web/api.rs:315` (`snapshot_html`)
- Test: `src/web/api.rs` (mod tests 内)

- [ ] **Step 1: 失敗するテストを書く**

```rust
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
```

- [ ] **Step 2: テストが失敗することを確認**

Run: `cargo test --lib snapshot_html_includes_analysis_sections 2>&1 | tail -5`
Expected: FAIL (contains 断言が不一致)

- [ ] **Step 3: snapshot_html を拡張**

`snapshot_html` の `rows` 構築の後、`format!(…)` の前に追加:

```rust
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
```

`format!` の本文の `</table>` の後に `{sections}` を挿入:

```rust
<tbody>{rows}</tbody></table>{sections}</body></html>",
        snapshot.total_reclaimable_bytes
    )
```

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib snapshot_html && cargo test --lib`
Expected: PASS (既存 assets/エクスポート系テストも通る)

- [ ] **Step 5: コミット**

```bash
git add src/web/api.rs
git commit -m "feat(web): include notes and hint apps in the snapshot html export"
```

---

### Task 5: フロント — Notes カードと hints 内訳表示 (PBI-1 完了)

**Files:**
- Modify: `src/web/assets/i18n.js` (T オブジェクトに追加)
- Modify: `src/web/assets/views.js` (`renderScan` と新規ヘルパー)
- Modify: `src/web/assets/styles.css` (`.badge-warn` を追加)

- [ ] **Step 1: i18n キーを追加**

`src/web/assets/i18n.js` の `T = {` の中 (例: `requestFailed` の前) に追加:

```js
  notesTitle: "ノート",
  hintAppsTitle: "Known app hints の内訳",
  hintsOverlapNote:
    "この内訳は app-support / library-caches 行と重複するため、合計には含まれません。閾値以上のアプリが表示されます。",
  runningBadge: "実行中",
  runningWarn:
    "実行中のアプリは削除時に osascript で終了されてからキャッシュが削除されます。",
  copy: "コピー",
  copied: "コピーしました",
  copyFailed: "コピーできませんでした。コマンドを手動で選択してください。",
```

- [ ] **Step 2: renderScan に Notes カードと hints 展開を追加**

`src/web/assets/views.js` の `renderScan` 内、`renderExports(root);` の直前に 1 行追加:

```js
    renderAnalysis(root, data);
```

ファイル末尾付近 (`// ---------- exports ----------` の前) に新規セクションを追加:

```js
// ---------- analysis (notes + hint apps) ----------

let expandedHints = false;
let lastScanData = null;

function renderAnalysis(root, data) {
  lastScanData = data;
  const advisories = Array.isArray(data.advisories) ? data.advisories : [];
  const notes = Array.isArray(data.notes) ? data.notes : [];
  if (advisories.length > 0 || notes.length > 0) {
    const card = el("div", null, "card");
    card.appendChild(el("h3", T.notesTitle));
    const ul = document.createElement("ul");
    for (const a of advisories) {
      ul.appendChild(el("li", (a.target || "") + ": " + (a.note || ""), "muted"));
    }
    for (const n of notes) {
      ul.appendChild(el("li", n, "muted"));
    }
    card.appendChild(ul);
    root.appendChild(card);
  }
  renderHintAppsCard(root, data);
}

function renderHintAppsCard(root, data) {
  const apps = Array.isArray(data.hints_apps) ? data.hints_apps : [];
  if (apps.length === 0) {
    return;
  }
  const card = el("div", null, "card");
  const head = el("div", null, "row");
  const toggle = el("button", expandedHints ? "▾ " + T.hintAppsTitle : "▸ " + T.hintAppsTitle);
  toggle.setAttribute("type", "button");
  toggle.addEventListener("click", () => {
    expandedHints = !expandedHints;
    renderScan();
  });
  head.appendChild(toggle);
  card.appendChild(head);
  card.appendChild(el("p", T.hintsOverlapNote, "muted"));
  if (expandedHints) {
    const rows = apps.map((a) => {
      const runningTd = document.createElement("td");
      if (a.running) {
        runningTd.appendChild(el("span", T.runningBadge, "badge badge-warn"));
        runningTd.appendChild(el("span", " " + T.runningWarn, "muted"));
      }
      return [
        tdText(a.name),
        tdText(formatBytes(a.size_bytes), "num"),
        runningTd,
        commandCell(a),
      ];
    });
    card.appendChild(buildTable([T.name, T.size, T.status, "$"], rows));
  }
  root.appendChild(card);
}

function commandCell(app) {
  const td = document.createElement("td");
  const commands = Array.isArray(app.commands) ? app.commands : [];
  for (const cmd of commands) {
    const row = el("div", null, "row");
    const code = el("code", cmd);
    row.appendChild(code);
    const btn = el("button", T.copy);
    btn.setAttribute("type", "button");
    btn.addEventListener("click", async () => {
      const ok = await copyText(cmd);
      btn.textContent = ok ? T.copied : T.copyFailed;
      if (ok) {
        window.setTimeout(() => {
          btn.textContent = T.copy;
        }, 2000);
      } else {
        selectNodeText(code);
      }
    });
    row.appendChild(btn);
    td.appendChild(row);
  }
  return td;
}

// Clipboard write with a text-selection fallback for denied permission.
async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch (_e) {
    return false;
  }
}

function selectNodeText(node) {
  const range = document.createRange();
  range.selectNodeContents(node);
  const sel = window.getSelection();
  sel.removeAllRanges();
  sel.addRange(range);
}
```

- [ ] **Step 3: styles.css に badge-warn を追加**

`src/web/assets/styles.css` の `.badge-ok` の定義の後に追加:

```css
.badge-warn {
  color: #d97706;
  border-color: #d97706;
}
```

- [ ] **Step 4: Rust 側テストと手動確認**

Run: `cargo test && cargo clippy --tests -- -D warnings && cargo fmt --check`
Expected: PASS / 警告ゼロ / 差分なし

手動確認: `cargo run -- web` でブラウザを開き、
1. スキャン → ノートカード (colima / vm-swap の advisory) が出る
2. hints の内訳カードのトグルでアプリ別テーブル (Brave / Edge など) が開閉する
3. 実行中アプリに「実行中」バッジと警告が出る
4. コピーボタンで手動コマンドがクリップボードに入る

- [ ] **Step 5: コミット**

```bash
git add src/web/assets/i18n.js src/web/assets/views.js src/web/assets/styles.css
git commit -m "feat(web): render notes and the hint app breakdown on the scan view"
```

---

### Task 6: jobs.rs に sub を載せる

**Files:**
- Modify: `src/web/jobs.rs:44-58` (`Job` / `JobView` 構造体と `view()`)
- Modify: `src/web/jobs.rs:120` (`submit` シグネチャ)
- Modify: `src/web/api.rs:547` (`handle_jobs_create` の `jobs.submit(&target)` 呼び出し)
- Modify: `src/web/api.rs:613` (`run_job` が `None` 固定で clean_by_name を呼ぶ箇所)
- Test: `src/web/api.rs` (mod tests 内)

- [ ] **Step 1: 失敗するテストを書く**

`src/web/api.rs` の `mod tests` 内に追加:

```rust
    #[test]
    fn run_job_passes_sub_to_the_clean_seam() {
        let tmp = tempfile::TempDir::new().unwrap();
        let captured: Arc<std::sync::Mutex<Vec<(String, Option<String>)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let cap = captured.clone();
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(move |name, sub, _dry, _rep| {
            cap.lock().unwrap().push((name.to_string(), sub.map(|s| s.to_string())));
            Ok(crate::cleaner::CleanResult::empty(name))
        });
        let token = auth::generate_token();
        let state = AppState {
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
            config_lock: Mutex::new(()),
            token,
        };
        {
            let mut jobs = state.jobs.lock().unwrap();
            let id = jobs.submit("hints", Some("Microsoft Edge")).unwrap();
            jobs.set_preview(id, 5, 0);
            jobs.confirm(id).unwrap();
        }
        run_job(&state, 0);
        let calls = captured.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "hints");
        assert_eq!(calls[0].1.as_deref(), Some("Microsoft Edge"));
    }
```

- [ ] **Step 2: テストが失敗することを確認**

Run: `cargo test --lib run_job_passes_sub 2>&1 | tail -5`
Expected: コンパイルエラー (`submit` が引数 1 つのまま)

- [ ] **Step 3: jobs.rs を変更**

`Job` と `JobView` にフィールド追加、`view()` を更新:

```rust
pub struct Job {
    pub id: u64,
    pub target: String,
    pub sub: Option<String>,
    pub state: JobState,
    pub events: VecDeque<String>,
    pub total_events: u64,
}
```

```rust
pub struct JobView {
    pub id: u64,
    pub target: String,
    pub sub: Option<String>,
    pub state: String,
    pub freed_bytes: u64,
    pub skipped: usize,
    pub events_tail: Vec<String>,
    pub event_count: u64,
}
```

`view()` の戻り値構築に `sub: self.sub.clone(),` を追加。

`submit` のシグネチャと push:

```rust
    pub fn submit(&mut self, target: &str, sub: Option<&str>) -> Result<u64, WebError> {
        if self.running.contains(target) {
            return Err(WebError::Conflict {
                code: "already_running",
            });
        }
        self.evict_if_full()?;
        let id = self.next_id;
        self.next_id += 1;
        self.jobs.push_back(Job {
            id,
            target: target.to_string(),
            sub: sub.map(|s| s.to_string()),
            state: JobState::Preview {
                dry_freed: 0,
                dry_skipped: 0,
            },
            events: VecDeque::new(),
            total_events: 0,
        });
        Ok(id)
    }
```

- [ ] **Step 4: 呼び出し箇所を更新**

`src/web/api.rs` `handle_jobs_create` 内: `jobs.submit(&target)` → `jobs.submit(&target, sub)` (Task 7 で `sub` 変数を導入するまでの暫定は `jobs.submit(&target, None)`)。

`run_job` の先頭と clean 呼び出し:

```rust
    let (target, sub) = match state.jobs.lock() {
        Ok(mut jobs) => {
            let (target, sub) = match jobs.get(id) {
                Some(view) => (view.target, view.sub),
                None => return,
            };
            jobs.push_event(id, format_event("started", "running"));
            (target, sub)
        }
        Err(_) => return,
    };
    let reporter = crate::progress::DeepSuppressReporter;
    let outcome = (state.deps.clean_by_name)(&target, sub.as_deref(), false, &reporter);
```

jobs.rs 内に `submit(target)` を呼ぶ既存テストがあれば `submit(target, None)` に更新 (grep: `grep -n "\.submit(" src/web/jobs.rs src/web/api.rs`)。

- [ ] **Step 5: テストが通ることを確認**

Run: `cargo test --lib run_job_passes_sub && cargo test`
Expected: PASS (全テスト)

- [ ] **Step 6: コミット**

```bash
git add src/web/jobs.rs src/web/api.rs
git commit -m "feat(web): carry the sub-target through the job registry"
```

---

### Task 7: handle_jobs_create の sub 検証 (PBI-2 バックエンド完了)

**Files:**
- Modify: `src/web/api.rs` (`handle_jobs_create:522` と新規ヘルパー `sub_is_valid`)
- Test: `src/web/api.rs` (mod tests 内)

- [ ] **Step 1: 失敗するテストを書く**

```rust
    #[test]
    fn jobs_create_with_valid_sub_previews() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![("hints".to_string(), "Known app hints".to_string())];
        deps.clean_by_name = Arc::new(|name, _sub, _dry, _rep| {
            Ok(crate::cleaner::CleanResult::empty(name))
        });
        let token = auth::generate_token();
        let state = AppState {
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
            config_lock: Mutex::new(()),
            token,
        };
        let token = state.token.hex();
        let body = br#"{"target":"hints","sub":"Microsoft Edge","dry_run":true}"#.to_vec();
        let resp = handle_api(
            &post("/api/jobs", body, 8471, &token),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert!(v["job_id"].as_u64().is_some());
        assert_eq!(v["preview"]["freed_bytes"], 0);
    }

    #[test]
    fn jobs_create_rejects_unknown_sub() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![("hints".to_string(), "Known app hints".to_string())];
        let token = auth::generate_token();
        let state = AppState {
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
            config_lock: Mutex::new(()),
            token,
        };
        let token = state.token.hex();
        let body = br#"{"target":"hints","sub":"Not A Real App","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &token), &state, 0);
        assert_eq!(resp.status, 400);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "unsupported_sub");
    }

    #[test]
    fn jobs_create_rejects_sub_on_plain_target() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let body = br#"{"target":"uv","sub":"Microsoft Edge","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &token), &state, 0);
        assert_eq!(resp.status, 400);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "unsupported_sub");
    }

    #[test]
    fn jobs_create_rejects_sub_on_unsupported_target() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let body = br#"{"target":"all","sub":"Microsoft Edge","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &token), &state, 0);
        assert_eq!(resp.status, 400);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "unsupported_target");
    }
```

注意: `jobs_create_with_valid_sub_previews` と `jobs_create_rejects_unknown_sub` は `test_deps_in` の `target_list` (uv のみ) を `hints` に差し替えている。これは `target_list` チェック (404) が sub 検証 (400) より先に走るためで、差し替えがないと 400 ではなく 404 になってテストが意味を失う。

- [ ] **Step 2: テストが失敗することを確認**

Run: `cargo test --lib jobs_create_with 2>&1 | tail -8`
Expected: `jobs_create_with_valid_sub_previews` は FAIL (preview がエラー応答で 500/bail 経由または unsupported_sub)、reject 系 2 つは FAIL (400 の code が違う)

- [ ] **Step 3: 検証ヘルパーと body パースを実装**

`handle_jobs_create` 内、`dry_run` チェックの後に sub のパース、`target_list` チェックの後に検証を追加:

```rust
    let sub: Option<&str> = match value.get("sub") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s.as_str()),
        Some(_) => return bad_request("invalid_body", "invalid body"),
    };
```

既存の `if !state.deps.target_list.iter().any(…)` チェックの直後に:

```rust
    if let Some(s) = sub {
        if !sub_is_valid(&target, s, &state.deps) {
            return bad_request("unsupported_sub", "unsupported sub-target");
        }
    }
```

`jobs.submit(&target)` を `jobs.submit(&target, sub)` に変更。

`sub_is_valid` ヘルパー (`handle_jobs_create` の前あたりに追加):

```rust
/// The one sub-target validation. The source of valid names is the target's
/// own resolution seam — NOT `sub_targets()`, which is top5-truncated for
/// hints and would reject names the clean seam resolves statically (dig 項目 9).
fn sub_is_valid(target: &str, sub: &str, deps: &WebDeps) -> bool {
    if target == "hints" {
        return crate::hint::is_known_hint_name(sub);
    }
    let cleaners = (deps.list_cleaners)();
    cleaners
        .iter()
        .find(|c| c.name() == target)
        .map(|c| c.sub_targets().iter().any(|(name, _)| *name == sub))
        .unwrap_or(false)
}
```

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib jobs_ && cargo test && cargo clippy --tests -- -D warnings && cargo fmt --check`
Expected: 全 PASS / 警告ゼロ / 差分なし

- [ ] **Step 5: コミット**

```bash
git add src/web/api.rs
git commit -m "feat(web): accept a validated sub-target on job creation"
```

---

### Task 8: フロント — チェックボックス列と選択バー

**Files:**
- Modify: `src/web/assets/i18n.js` (キー追加)
- Modify: `src/web/assets/views.js` (`renderScan` の行構築と新規セクション)

- [ ] **Step 1: i18n キーを追加**

```js
  selectHeader: "選択",
  selectAll: "すべて選択",
  clearAll: "選択を解除",
  selectedCount: "選択中",
  previewSelected: "プレビューを作成",
  notSelectable: "この行は削除ジョブを作成できません (状態: ",
```

- [ ] **Step 2: 選択 state とヘルパーを追加**

`views.js` の `// ---------- analysis` セクションの前に追加:

```js
// ---------- selection (checkboxes + bar) ----------
// Selection lives in module state: renderScan's clearNode would otherwise
// drop it on every refresh (dig 項目 17).

let selectionState = { targets: new Set(), apps: new Set() };
let frozenMode = false;

// app.js / gate 側から frozen を伝える入口。frozen ではサーバが 409 を返す
// 既存ガードと合わせて UI も無効化する (二重ガード)。
export function setFrozen(frozen) {
  frozenMode = frozen;
}

// Task 9 で本実装に差し替えるスタブ: Task 8 の時点では参照のみを解決する。
let lastCandidates = [];

function renderCandidatesCard(_root) {}

function tdCheckbox(checked, disabled, title, onChange) {
  const td = document.createElement("td");
  const cb = document.createElement("input");
  cb.setAttribute("type", "checkbox");
  cb.checked = checked;
  cb.disabled = disabled;
  if (title) {
    cb.setAttribute("title", title);
  }
  cb.addEventListener("change", () => onChange(cb.checked));
  td.appendChild(cb);
  return td;
}

function targetSelectable(t) {
  return t.status === "pruneable";
}

function onTargetChecked(name, checked) {
  if (checked) {
    // 排他ルール: アプリ選択があれば解除してからターゲットを選ぶ。
    selectionState.apps.clear();
    selectionState.targets.add(name);
  } else {
    selectionState.targets.delete(name);
  }
  renderScan();
}

function selectionSize() {
  const data = lastScanData || {};
  const targets = Array.isArray(data.targets) ? data.targets : [];
  const apps = Array.isArray(data.hints_apps) ? data.hints_apps : [];
  let total = 0;
  for (const name of selectionState.targets) {
    const t = targets.find((x) => x.name === name);
    total += t && typeof t.size_bytes === "number" ? t.size_bytes : 0;
  }
  for (const name of selectionState.apps) {
    const a = apps.find((x) => x.name === name);
    total += a && typeof a.size_bytes === "number" ? a.size_bytes : 0;
  }
  return total;
}

function renderSelectionBar(root) {
  const count = selectionState.targets.size + selectionState.apps.size;
  const bar = el("div", null, "card");
  bar.appendChild(
    el("p", T.selectedCount + ": " + count + " / " + formatBytes(selectionSize()))
  );
  if (count > 0) {
    const row = el("div", null, "row");
    const previewBtn = el("button", T.previewSelected, "primary");
    previewBtn.setAttribute("type", "button");
    previewBtn.addEventListener("click", async () => {
      previewBtn.disabled = true;
      lastCandidates = await createSelectionPreviews(root);
      renderScan();
    });
    row.appendChild(previewBtn);
    bar.appendChild(row);
  }
  const allRow = el("div", null, "row");
  const allBtn = el("button", T.selectAll);
  allBtn.setAttribute("type", "button");
  allBtn.addEventListener("click", () => {
    const data = lastScanData || {};
    const targets = Array.isArray(data.targets) ? data.targets : [];
    selectionState = { targets: new Set(), apps: new Set() };
    for (const t of targets) {
      if (targetSelectable(t)) {
        selectionState.targets.add(t.name);
      }
    }
    renderScan();
  });
  const clearBtn = el("button", T.clearAll);
  clearBtn.setAttribute("type", "button");
  clearBtn.addEventListener("click", () => {
    selectionState = { targets: new Set(), apps: new Set() };
    renderScan();
  });
  allRow.appendChild(allBtn);
  allRow.appendChild(clearBtn);
  bar.appendChild(allRow);
  root.insertBefore(bar, root.firstChild);
}
```

- [ ] **Step 3: renderScan にチェックボックス列を組み込む**

`renderScan` の `rows` 構築 (既存の `const rows = targets.map((t) => {…})`) を置き換え:

```js
      const rows = targets.map((t) => {
        const badge = el("span", statusLabel(t.status), statusClass(t.status));
        const sc = document.createElement("td");
        sc.appendChild(badge);
        const selectable = targetSelectable(t) && !frozenMode;
        const cbTd = tdCheckbox(
          selectionState.targets.has(t.name),
          !selectable,
          selectable ? null : T.notSelectable + statusLabel(t.status) + ")",
          (checked) => onTargetChecked(t.name, checked)
        );
        return [
          cbTd,
          tdText(t.name),
          tdText(formatBytes(t.size_bytes), "num"),
          sc,
          tdText(t.risk),
        ];
      });
      root.appendChild(
        buildTable([T.selectHeader, T.name, T.size, T.status, T.risk], rows)
      );
```

同じ関数内、`renderExports(root);` の直前に選択バーと候補カードを差し込む:

```js
    renderSelectionBar(root);
    renderCandidatesCard(root);
```

- [ ] **Step 4: frozen の受け渡しを app.js に接続**

Step 2 の `setFrozen` を `app.js` から呼ぶ。`app.js` は frozen を検知した場所 (サーバの `frozen_mode` 409 や gate 時の frozen 通知) で 1 行追加する:

```js
import { setFrozen } from "./views.js";
// frozen を検知した既存の分岐 (i18n の T.frozen を表示している箇所) で:
setFrozen(true);
```

- [ ] **Step 5: 確認とコミット**

Run: `cargo test && cargo clippy --tests -- -D warnings && cargo fmt --check`
Expected: PASS (assets は include_str! なので Rust テストに乗る)

手動確認: `cargo run -- web` で
1. Pruneable 行のみチェックでき、他の行は disabled + tooltip
2. 選択すると選択バーに件数と合計が出る
3. 「すべて選択」で Pruneable 行だけが付く
4. 再スキャン後も選択が残る

```bash
git add src/web/assets/i18n.js src/web/assets/views.js src/web/assets/app.js
git commit -m "feat(web): select scan rows with checkboxes and a selection bar"
```

---

### Task 9: フロント — 候補カードと一括 confirm

**Files:**
- Modify: `src/web/assets/i18n.js` (キー追加)
- Modify: `src/web/assets/views.js` (新規セクション)

- [ ] **Step 1: i18n キーを追加**

```js
  candidatesTitle: "削除ジョブ候補",
  previewAt: "プレビュー取得",
  totalPreview: "プレビュー合計 (試算値)",
  batchConfirm: "まとめて確認して削除",
  batchDone: "完了",
  batchFailed: "失敗",
  batchNotRun: "未実行",
```

- [ ] **Step 2: 候補カードと一括 confirm を実装**

`views.js` の selection セクションの後に追加:

```js
// ---------- candidates (preview -> batch confirm) ----------

let lastCandidates = [];

function watchJobUntilDone(jobId, onFrame) {
  return new Promise((resolve) => {
    let ctrl;
    try {
      ctrl = subscribeEvents(
        jobId,
        (kind, data) => {
          onFrame(String(kind) + ": " + String(data).slice(0, 500));
          if (kind === "done" || kind === "error") {
            try {
              ctrl.abort();
            } catch (_e) {
              // Ignore abort failures.
            }
            resolve(kind);
          }
        },
        () => {
          onFrame(T.requestFailed);
          resolve("error");
        }
      );
    } catch (_e) {
      resolve("error");
    }
  });
}

async function createSelectionPreviews(root) {
  const created = [];
  // プレビュー失敗は候補ごとに独立: 1 つ失敗しても残りを作り続ける (設計 §5)。
  const errors = [];
  for (const name of selectionState.targets) {
    try {
      const r = await req("POST", "/api/jobs", { target: name, dry_run: true });
      created.push({ jobId: r.job_id, target: name, sub: null, label: name, preview: r.preview || {} });
    } catch (e) {
      errors.push({ label: name, error: errorText(e) });
    }
  }
  for (const app of selectionState.apps) {
    try {
      const r = await req("POST", "/api/jobs", { target: "hints", sub: app, dry_run: true });
      created.push({ jobId: r.job_id, target: "hints", sub: app, label: app, preview: r.preview || {} });
    } catch (e) {
      errors.push({ label: app, error: errorText(e) });
    }
  }
  for (const err of errors) {
    root.appendChild(el("p", err.label + " — " + err.error, "error"));
  }
  return created;
}

function batchSummaryLines(candidates) {
  const lines = [];
  const data = lastScanData || {};
  const apps = Array.isArray(data.hints_apps) ? data.hints_apps : [];
  const runningApps = apps.filter(
    (a) => a.running && candidates.some((c) => c.sub === a.name)
  );
  if (runningApps.length > 0) {
    const names = runningApps.map((a) => a.name).join(", ");
    lines.push(T.runningWarn + " (" + names + ")");
  }
  const advisories = Array.isArray(data.advisories) ? data.advisories : [];
  const targets = new Set(candidates.map((c) => c.target));
  const rel = advisories.find((a) => targets.has(a.target));
  if (rel) {
    lines.push(rel.target + ": " + rel.note);
  }
  return lines;
}

function renderCandidatesCard(root) {
  if (lastCandidates.length === 0) {
    return;
  }
  const card = el("div", null, "card");
  card.appendChild(el("h3", T.candidatesTitle));
  card.appendChild(el("p", T.previewAt + ": " + new Date().toLocaleString(), "muted"));
  const total = lastCandidates.reduce(
    (sum, c) => sum + (typeof c.preview.freed_bytes === "number" ? c.preview.freed_bytes : 0),
    0
  );
  card.appendChild(el("p", T.totalPreview + ": " + formatBytes(total), "muted"));
  for (const line of batchSummaryLines(lastCandidates)) {
    card.appendChild(el("p", line, "muted"));
  }
  const ul = document.createElement("ul");
  for (const c of lastCandidates) {
    const freed = typeof c.preview.freed_bytes === "number" ? formatBytes(c.preview.freed_bytes) : "-";
    const label = c.sub ? c.target + " / " + c.label : c.target;
    ul.appendChild(el("li", label + " — " + T.freed + ": " + freed));
  }
  card.appendChild(ul);
  const confirmBtn = el("button", T.batchConfirm, "primary");
  confirmBtn.setAttribute("type", "button");
  const statusBox = el("div", null);
  confirmBtn.addEventListener("click", async () => {
    confirmBtn.disabled = true;
    const result = await runBatchConfirm(lastCandidates, statusBox);
    const rest = lastCandidates.filter(
      (c) => !result.ran.includes(c) && c !== result.stoppedAt
    );
    for (const c of rest) {
      statusBox.appendChild(el("p", c.label + " — " + T.batchNotRun, "muted"));
    }
    lastCandidates = [];
    try {
      await req("POST", "/api/views/scan/refresh");
    } catch (_e) {
      // refresh は最善努力。失敗しても候補の結果表示は済んでいる。
    }
    renderScan();
  });
  card.appendChild(confirmBtn);
  card.appendChild(statusBox);
  root.appendChild(card);
}

async function runBatchConfirm(candidates, statusBox) {
  const ran = [];
  for (const cand of candidates) {
    const line = el("p", cand.label + " ...");
    statusBox.appendChild(line);
    try {
      await req("POST", "/api/jobs/" + encodeURIComponent(cand.jobId) + "/confirm");
      const kind = await watchJobUntilDone(cand.jobId, (frame) => {
        line.textContent = cand.label + " " + frame;
      });
      if (kind !== "done") {
        line.textContent = cand.label + " — " + T.batchFailed;
        return { stoppedAt: cand, ran };
      }
      line.textContent = cand.label + " — " + T.batchDone;
      ran.push(cand);
    } catch (e) {
      line.textContent = cand.label + " — " + T.batchFailed + " (" + errorText(e) + ")";
      return { stoppedAt: cand, ran };
    }
  }
  return { stoppedAt: null, ran };
}
```

注意: Task 8 のスタブ (`let lastCandidates = [];` と `function renderCandidatesCard(_root) {}`) は、この Task のコードを追加する際に**削除**する (同一モジュールスコープでの `let` 再宣言は SyntaxError になる)。`lastCandidates` はこの Task の宣言だけを残す。

Task 9 でスタブの `renderCandidatesCard` を削除し、本実装に置き換える。

- [ ] **Step 3: 確認とコミット**

Run: `cargo test && cargo clippy --tests -- -D warnings && cargo fmt --check`
Expected: PASS

手動確認: `cargo run -- web` で
1. 対象を選択 → プレビュー作成 → 候補カードに各ジョブの freed_bytes とプレビュー取得時刻が出る
2. 「まとめて確認して削除」→ 順次実行され、各行に進捗と完了が出る
3. 完了後スキャンが更新される

```bash
git add src/web/assets/i18n.js src/web/assets/views.js
git commit -m "feat(web): batch confirm the selected deletion job candidates"
```

---

### Task 10: フロント — hints アプリの選択と排他・実行中警告

**Files:**
- Modify: `src/web/assets/views.js` (`renderHintAppsCard` と selection セクション)

- [ ] **Step 1: i18n キーを追加**

```js
  appSelectable: "このアプリのキャッシュを削除候補にします",
```

- [ ] **Step 2: onAppChecked を追加**

selection セクションに追加:

```js
function onAppChecked(name, checked) {
  if (checked) {
    // 排他ルール: hints 行 (トップ5一括) の選択を解除してからアプリを選ぶ。
    selectionState.targets.delete("hints");
    selectionState.apps.add(name);
  } else {
    selectionState.apps.delete(name);
  }
  renderScan();
}
```

- [ ] **Step 3: renderHintAppsCard のテーブルにチェックボックスを組み込む**

Task 5 で書いた `renderHintAppsCard` の `rows` 構築を置き換え:

```js
    const rows = apps.map((a) => {
      const cbTd = tdCheckbox(
        selectionState.apps.has(a.name),
        frozenMode,
        frozenMode ? T.frozen : T.appSelectable,
        (checked) => onAppChecked(a.name, checked)
      );
      const runningTd = document.createElement("td");
      if (a.running) {
        runningTd.appendChild(el("span", T.runningBadge, "badge badge-warn"));
      }
      return [
        cbTd,
        tdText(a.name),
        tdText(formatBytes(a.size_bytes), "num"),
        runningTd,
        commandCell(a),
      ];
    });
    card.appendChild(
      buildTable([T.selectHeader, T.name, T.size, T.status, "$"], rows)
    );
```

(実行中警告文は候補カードの要約に表示されるため、行内ではバッジのみに簡素化した)

- [ ] **Step 4: 確認とコミット**

Run: `cargo test && cargo clippy --tests -- -D warnings && cargo fmt --check`
Expected: PASS

手動確認: `cargo run -- web` で
1. hints 内訳を開き Edge にチェック → hints 行のチェックが外れている
2. hints 行をチェック → アプリのチェックが全解除されている
3. 実行中アプリ (例: Brave を起動中に) を選んでプレビュー → 候補カードに osascript 警告が出る
4. 一括 confirm で Edge のキャッシュだけが消え、Brave は影響しない

```bash
git add src/web/assets/views.js
git commit -m "feat(web): select hint apps exclusively and warn on running apps"
```

---

### Task 11: ドキュメント更新

**Files:**
- Modify: `docs/_includes/web-ui-en.md` と `docs/_includes/web-ui-ja.md` (既存 Web UI 手順の「スキャン」節の後に追記)
- Modify: `CHANGELOG.md` (`[0.5.0]` セクションの `### Added` に追記 — v0.5.0 はまだタグ・リリース未作成のため)

- [ ] **Step 1: ja 版に追記**

`docs/_includes/web-ui-ja.md` のスキャン手順の後に:

```markdown
### 削除候補の選択とアプリ別の内訳

- スキャン結果の各行にチェックボックスがあり、削除ジョブの候補として選択できます (pruneable 状態の行のみ)。
- 「hints」の行は展開でき、Edge や Brave などアプリ別のサイズ・実行中の状態・手動コマンドを確認できます。アプリ単位でチェックして、そのアプリのキャッシュだけを削除できます。
- 実行中のアプリを選ぶと、削除時に osascript でアプリを終了してからキャッシュを消す旨が候補の確認画面に表示されます。
- 選択した候補は dry-run プレビューを経て「まとめて確認して削除」で順次実行されます。途中で失敗した場合はそこで止まり、残りは未実行として表示されます。
- 表の下の「ノート」には colima や vm-swap など、sasurahime が自動では削除しない領域の分析 (advisory) が表示されます。
```

- [ ] **Step 2: en 版に追記**

`docs/_includes/web-ui-en.md` の該当節の後に:

```markdown
### Selecting cleanup candidates and the per-app breakdown

- Every scan row has a checkbox so it can become a deletion job candidate (pruneable rows only).
- The "hints" row expands into a per-app breakdown (Edge, Brave, ...) with sizes, running state, and manual commands. Check individual apps to clean only their caches.
- Selecting a running app shows a warning on the candidate screen: cleaning quits the app via osascript before deleting its cache.
- Selected candidates run a dry-run preview first, then a single "confirm and delete" runs them sequentially. A failure stops the batch; the remaining candidates are shown as not run.
- The "Notes" card below the table shows advisories for areas sasurahime does not clean automatically (colima, vm-swap, ...).
```

- [ ] **Step 3: CHANGELOG に追記**

`CHANGELOG.md` の `[0.5.0]` の `### Added` セクション末尾に:

```markdown
- **Web UI: selection-based deletion and per-app analysis.** Scan rows gain
  checkboxes (pruneable rows only) that turn selections into deletion job
  candidates with a dry-run preview and one sequential batch confirm. The
  hints row expands into a per-app breakdown (sizes, running state, manual
  commands with copy) so a single app cache can be cleaned via a validated
  sub-target job; running apps warn that cleaning quits them via osascript.
  A Notes card surfaces the CLI advisories (colima, vm-swap, mtime-only) in
  the browser.
```

- [ ] **Step 4: コミット**

```bash
git add docs/_includes/web-ui-en.md docs/_includes/web-ui-ja.md CHANGELOG.md
git commit -m "docs: document web selection deletion and per-app analysis"
```

---

### Task 12: 最終検証

**Files:** なし (検証のみ)

- [ ] **Step 1: 全自動検証**

```bash
cargo test
cargo clippy --tests -- -D warnings
cargo fmt --check
```

Expected: 全 PASS / 警告ゼロ / 差分なし

- [ ] **Step 2: E2E 手動スイープ**

```bash
cargo run -- web
```

1. スキャン → 内訳・ノート・チェックボックスが表示される
2. 単一ターゲット (browsers など Safe なもの) を選択 → プレビュー → 一括 confirm → 履歴に反映
3. frozen モード (`cargo run -- web --frozen`) でチェックボックスが無効になる
4. 認証: 別オリジンからのアクセスが拒否される (既存ガードの回帰確認)

- [ ] **Step 3: 最終コミット (必要なら)**

```bash
git status --short
git add -A && git commit -m "chore: final sweep for webui selection analysis"  # 変更がある場合のみ
```

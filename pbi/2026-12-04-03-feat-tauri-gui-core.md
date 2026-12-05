# PBI: Tauri GUI コア（scan → dry-run → clean を native ウィンドウで）

出所: `/rust-tauri-gui` スキル Phase 1–3（2026-12-04 ユーザー承認済み: macOS 専用・web UI
フルパリティの最初の縦スライス）。
種別: feat。規模: 8 SP。依存: PBI 2026-12-04-02（registry 縫い目）。

## ユーザーストーリー

macOS の開発者として、ターミナルを開かずに sasurahime の scan → 選択 → dry-run → clean を
1 つの native ウィンドウでやりたい。なぜなら、web UI（`sasurahime web`）はサーバ起動と
ブラウザタブ管理が要り、CLI は表計算的な画面を武器にできない。デスクトップ常駐の GUI が
「とりあえず開いて状況を見る」動線になるから。

## ビジネス価値

- web UI と同じ安全フロー（dry-run 必須・Trash 既定・確認ゲート）を native ウィンドウで
  提供し、web の起動コマンドを知らない層に機能を届ける
- 測定: `make app` で `dist/sasurahime.app` が組み上がり、ダブルクリックで scan →
  dry-run → clean が完走する（検証は `scripts/e2e-gui.sh` で自動化）

## 背景（2026-12-04 実装前調査・採用決定事項）

- **macOS 専用**（ユーザー裁定）。Windows/Linux は `#[cfg]` ガードと
  `windows_subsystem` 属性で「後から広げられる形」だけ用意し、CI/リリースは macOS のみ
- アーキテクチャ: `gui/src-tauri/src/main.rs` は薄い IPC 変換層に限る。
  scan は PBI-02 で pub 化した scan 文書構築縫い目、clean は `registry::clean_by_name_with_thin`
  （`run_clean_target` 経由で spinner/`CleanCancelled`/history guard を共有）。
  **GUI 独自の削除経路は作らない**
- フロントエンドは zero-build（`gui/dist/{index.html,styles.css,app.js}`、ES Modules、
  `withGlobalTauri: true`）。Vite/npm は持ち込まない
- 進行中処理は全部 `tauri::async_runtime::spawn_blocking`。UI スレッドを塞がない
- UI 言語は日本語（web UI と同じ語彙: 「更新あり」「終了する」等のトーンを踏襲）
- crate 名 `sasurahime-gui`、identifier `net.armaniacs.sasurahime`
  （repo owner 由来。tauri identifier は初回ビルド後の変更が難しいので最初に確定）
- 中断（キャンセル）: web と同水準にする。web は Preview→Cancelled の **実行前キャンセル**
  のみ（`jobs.rs` `cancel_running_is_invalid_state`）で実行中割り込みは持たない。
  GUI も同水準とし、実行中割り込みはスコープ外

## スコープ

- **workspace 化**: root `Cargo.toml` に `[workspace] members = [".", "gui/src-tauri"]`
  + `resolver = "2"`。root `exclude` に `"gui"` を追加（`cargo package` 混入防止）。
  gui crate は `publish = false`
- **`gui/src-tauri/`**: `Cargo.toml`（tauri 2 / tauri-plugin-dialog / sasurahime path dep /
  serde・serde_json・anyhow）・`build.rs`・`tauri.conf.json`（`frontendDist: "../dist"`、
  `withGlobalTauri: true`、CSP はスキル既定、window 1180×780 / min 900×640、タイトル
  「さすらひめ」、`dragDropEnabled: true`、bundle icons、macOS `minimumSystemVersion 11.0`）・
  `capabilities/default.json`（`core:default` + `dialog:default`）・`src/main.rs`
- **IPC コマンド**（第 1 弾。DTO は GUI 側で定義し core 型から写像）:
  - `get_app_version` → `env!("CARGO_PKG_VERSION")`
  - `list_targets` → `registry::ALL_TARGETS` + `all_cleaners` の `risk()`/`is_available()`
  - `run_scan` → spawn_blocking で `all_cleaners` → detect（進捗を `sasurahime://progress`
    で emit）→ PBI-02 の scan 文書縫い目で JSON を返す（web の scan ビューと同 shape）
  - `preview_target(name, sub?, selected_items?, apfs_thin?)` → `clean_by_name_with_thin`
    dry_run=true（削除は絶対に起きない）
  - `clean_target(..., approved_confirmations)` → 同縫い目 dry_run=false。
    trash_mode は web フローと同じ「config を呼び出し毎に読み直す」規約（GUI の設定変更が
    次回 run から効く）
  - `reveal_in_finder(path)` → `open -R`（macOS cfg ガード、Windows 分岐はスキル既定の形で
    準備のみ）
- **`ProgressReporter` 実装**: Tauri event emit 版（`progress_init/tick/finish` を
  `sasurahime://progress` イベントへ）。`show_spinner() => false`
- **アイコン**: `scripts/generate-icon.py`（stdlib `zlib`+`struct` のみ。iconutil/Pillow 不使用）
  → `gui/src-tauri/icons/{icon.png,icon.icns,icon.ico}` を生成して commit
  （`tauri::generate_context!` が compile 時に icon を要求するため）
- **macOS .app 組み立て**: `scripts/build-macos-app.sh` — tauri CLI 不使用。
  `cargo build --release -p sasurahime-gui` → `dist/sasurahime.app`（Info.plist:
  `CFBundlePackageType=APPL`・`NSHighResolutionCapable`・`LSMinimumSystemVersion=11.0`・
  `CFBundleIdentifier=net.armaniacs.sasurahime`、実行バイナリ名は `sasurahime`）
- **E2E スクリプト**: `scripts/e2e-gui.sh` — dist 3 ファイル存在 + `node --check` +
  `cargo test -p sasurahime-gui` + .app 組み立て + `plutil -lint` + Mach-O/icns 検証
- **フロントエンド（scan フローのみ）**: タブ骨組み（スキャン/設定/履歴/探索 — 後 2 枚は
  後続 PBI で中身を実装、本 PBI では「準備中」表示）・スキャン一覧（サイズ/リスク/ステータス、
  合計回収可能バイト）・target 詳細（dry-run プレビュー → 結果確認 → 実行の 2 段構え）・
  進捗表示（progress イベント）・結果サマリ（freed/skipped）・バージョンバッジ。
  CSS は先頭に `[hidden] { display: none !important; }`、light/dark 両対応 token、
  数値は `font-variant-numeric: tabular-nums`、外部文字列は必ず `textContent`
- **backend 単体テスト**: `gui/src-tauri/src/main.rs` 内に DTO→core 写像（trash_mode 解決・
  sub/selected_items/apfs_thin の透過・エラーメッセージ化）のテスト。`.expect()` 使用
- **ドキュメント最小更新**: root `AGENTS.md` の「Where to look」表に `gui/` の行追加

## BDD受け入れシナリオ

```gherkin
Scenario: scan から dry-run まで GUI で完結する
  Given dist/sasurahime.app が組み上がっている
  When アプリを起動してスキャンを実行する
  Then target 一覧にサイズ・リスク・ステータス・合計が表示される
  And 削除は一切起きない (scan は読み取り専用)

Scenario: dry-run プレビューの後にだけ clean が走る
  Given GUI で target を 1 つ選んでいる
  When 「プレビュー」を押す
  Then dry-run 結果（対象・freed 見込み・skip 一覧）が表示され、削除は起きない
  And 実行ボタンはプレビュー完了後のみ有効化される

Scenario: clean の進捗がライブで流れる
  Given dry-run プレビューを確認済みの target がある
  When 実行を確定する
  Then sasurahime://progress イベントが進捗として表示される
  And 完了時に freed バイトと skip 一覧のサマリが出る
  And 履歴には run_clean_target 経由の 1 エントリが記録される

Scenario: UI スレッドを塞がない
  Given 重い scan が走っている
  When ユーザーがウィンドウを操作する
  Then UI は固まらない (scan は spawn_blocking 上で動く)
```

## 受け入れ基準

- [ ] `cargo build -p sasurahime-gui` が npm 等なしで通る（zero-build 不変条件）
- [ ] `./scripts/e2e-gui.sh` が macOS ローカルで全緑（plutil / Mach-O / icns / node --check 含む）
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` / `cargo fmt --all -- --check` パス
- [ ] `cargo test --workspace` 全緑（root 1646+α に gui の単体テストが加わる）
- [ ] `preview_target` が dry-run 以外の削除経路を持たない（コードレビューで確認）
- [ ] trash_mode 解決が web フローと同一規約（呼び出し毎 config 再読み込み）であることの
      単体テスト
- [ ] `make app`（PBI-06 で Makefile に載る前はスクリプト直叩き）で .app が作れる
- [ ] README 以外の既存ドキュメント（docs/SUPPORTED.md 等）に矛盾が生じていない

## テスト戦略（t_wadaスタイル）

- 単体（多数）: gui/src-tauri/src/main.rs — DTO 写像・trash_mode 解決・エラー変換・
  `list_targets` の name/desc/risk 組み立て（モック cleaners 不要、実ファクトリで軽量）
- 統合（中程度）: `preview_target` が dry_run=true で `clean_by_name_with_thin` を叩くことの
  ピン（戻り値の CleanResult から deleted 系フィールドが 0 であること等）。
  既存 lib テストの MockRunner 流儀に合わせる
- E2E（最小限）: `scripts/e2e-gui.sh`（静的検証 + バンドル整合）。WebView 内 UI の自動操作
  （tauri-driver/WebDriver）はスコープ外とし、手動スモーク手順を PBI 経過記録に残す

## スコープ外

- 設定ビュー・履歴ビューの中身（PBI 2026-12-04-04）／探索ビュー（同 -05）／
  Makefile・CI・release・README（同 -06）
- 実行中 clean の強制中断（web と同水準 = 実行前キャンセルまで。将来 PBI）
- バッチ（`caches` など CLI 特殊フロー）の GUI 実行 — web と同じく
  `is_web_job_supported_target` の特殊扱いに合わせ、本 PBI では個別 target のみ
- 自動アップデート・コード署名（ON HOLD PBI 2026-12-04-07）

## 実装者向け注記

### 現状コードの確認

```bash
grep -n "pub fn clean_by_name_with_thin\|pub fn all_cleaners" src/registry.rs   # PBI-02 後
grep -rn "tauri" src/ gui/ 2>/dev/null   # 前提: gui/ が無いこと
rustc --version   # 1.99+ 必須（tauri 2 の依存が要求）
```

### 実装手順

1. PBI-02 が統合済みであること（`src/registry.rs` が lib にある）を確認
2. workspace 化（root Cargo.toml）→ `cargo check` で現行テストが変わらず通ることを先に確認
3. `scripts/generate-icon.py` を書いて実行（icons を先に作る —
   `tauri::generate_context!` は compile 時に icon を要求）
4. `gui/src-tauri/` の 5 点セット（Cargo.toml / build.rs / tauri.conf.json / capabilities /
   main.rs）を `/rust-tauri-gui` スキル参照（references/workspace-and-ipc.md）に沿って作成。
   main.rs 2 行目に `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`
5. IPC コマンドを縫い目（`sasurahime::registry::*`・scan 文書縫い目・`config::Config`）へ実装。
   全重い処理を `tauri::async_runtime::spawn_blocking` へ。進捗は `AppHandle::emit`
6. `gui/dist/` 3 点を作成（references/frontend-and-ui.md 準拠）。
   `invoke`/`listen` は `window.__TAURI__.core` / `.event` から取る
7. backend 単体テスト → `scripts/build-macos-app.sh` → `scripts/e2e-gui.sh`
8. 全ゲート（下記 DoD）→ 手動スモーク（scan → dry-run → 実 clean を trash で 1 target）

### 落とし穴

- **icon が無いと gui crate が compile できない**（`tauri::generate_context!`）。
  手順 3 を飛ばさない
- **`[workspace]` 化後、root での `cargo test` は root package しか回らない**
  （ Makefile の `test` ターゲット修正は PBI-06）。検証は必ず `cargo test --workspace`
- `cargo package`（`make publish`）が gui/ を tarball に混入させようとする →
  root `exclude` に `"gui"` を追加して防ぐ
- tauri 依存が CI の pin（1.99.1）で compile できるか — GUI を触る PR は必ず CI の
  macOS job（PBI-06 で workspace 化される）を通す。ローカルでは `cargo +1.99.1 check`
  が出来なければ CI に委ねて良いが、version 不適合時は tauri の minor を下げる
- `emit` は spawn_blocking スレッドから `AppHandle`（Clone+Send）で行う。
  `Window` を move するとスレッド境界で怒られる
- webview での文字列描画は必ず `textContent`（パスに `"` 等が入っても爆発しない）。
  `innerHTML` は禁止
- Cargo.lock が数百行増える（wry/objc2 系）。意図通り。ロックは workspace で 1 つ

## Definition of Done

- [ ] 全 BDD シナリオが自動テストまたは e2e-gui.sh として実装されパスする
- [ ] 受け入れ基準の全項目が消化されている
- [ ] タスクレビュー（spec 適合 + 品質）を通過している
- [ ] 統合コミットが PBI 単位で作成されている（`feat(gui): ...`）

## 経過記録

- 2026-12-04: 起票。`/rust-tauri-gui` スキル・スコープ会話（macOS 専用 / web UI フルパリティ /
  タグ起動リリース / PBI-first）を経て縦スライス 2 本目として確定。web UI のジョブ機構
  （AppState/JobRegistry）は HTTP/SSE 前提のため GUI は直接縫い目（registry + scan 文書 +
  config/history/explorer モジュール）を使う設計と明記

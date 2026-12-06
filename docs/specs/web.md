# sasurahime Web UI 仕様 (`sasurahime web`)

> **⚠️ 非推奨 (Deprecated):** `sasurahime web` は将来のリリースで削除予定です。代替として Tauri GUI アプリまたは CLI(`sasurahime scan` / `sasurahime clean`)を使用してください。本書は設計時点の履歴記録であり、現在の実装と一致しない場合があります。

対象: `sasurahime` (macOS 専用 Rust 製キャッシュ掃除 CLI) の本地実行 Web UI。
本書は設計時の単一情報源であり、実装 PBI は本書を参照した。
参考資料: `/Users/yaar/.agents/skills/rust-local-webui/references/` 配下の 4 文書
(backend-architecture, security-checklist, frontend-packaging, testing-gates)。

## 1. 設計目標と非目標

### 目標と目的三層

本地 GUI の目的は三層からなる。TUI でできることに可視化と方針決めを足す。

1. TUI 同等: 走査・掃除・履歴・診断・探索・無人適用の操作を頁で閉じる。
2. 可視化による現状把握: 容量帯の棒図、危険度別の積上、履歴の時系列、
   被管理外の区分、診断と未測定の結びつけにより、表だけでは掴めない
   偏りと周期を一目で掴む。
3. 方針決めの支援: 無人方針と対象別篩と除外の影響を保存前に試算で示し、
   納得してから保存・適用する。適用前には必ず `dry_run` 見通しを挟む。

- 本地単一利用者向けの視覚的 UI を提供する。対象利用は、掃除結果の閲覧、
  履歴と傾向の把握、対象選択と掃除実行の操作である。
- 単一配布物の維持。`cargo install`、Homebrew、GitHub Releases が
  Node.js なしで動く。利用者の計算機から資料は外へ出ない。
- CLI と Web の表示内容を一致させる。同一の型つき資料を共有する。

### UX 三原則（第 2 波刷新・必須要件）

初期実装（Slice 1–3）で残った「画面内の動線重複」「端末依存の操作・出力」「長時間処理中の無更新」を解消するため、Web UI は以下を必須要件とする。

1. **迷わない単一導線**:
   - 主導線（`スキャン・掃除`）は **①対象を選ぶ → ②試算を確認 → ③実行と結果** の 3 ステップウィザードとして 1 本化する（表下の重複した単発削除フォームは廃止・統合する）。
   - 初回起動直後の `stale == true` 時も空結果を見せず、自動進捗購読と処理案内を表示して完了後に結果へ自動遷移する。
   - タブ責務を明確化する（`スキャン・掃除` / `探索` / `設定・方針試算` / `診断` / `履歴・書き出し`）。方針試算は設定画面と同居させ、試算→保存を 1 画面で完結させる。
2. **端末非依存（Terminal-Free）**:
   - リロード（Cmd+R）や再訪時に端末の起動コード再入力へ戻らないよう、同一ブラウザセッション内の自動復帰（`HttpOnly; SameSite=Strict` セッション Cookie + `POST /api/auth/resume`）を備える。
   - 対話型クリーナー（`multi_select` 系 7 対象）および確認必須クリーナー（`colima` / `xcode` / `apfs-snapshot` / `app-support`）は Web 上でアイテム選択・警告承諾・実行を完結させ、非 TTY による 0 B スキップをなくす。
   - ジョブ失敗原因、`skipped` の個別パス・理由、`apfs-snapshot` 等の `sudo` 案内は端末 `stderr` のみに閉じず、安全な要約・対処コマンド（コピーボタン付き）として Web 上に表示する。
   - 管理外ディレクトリ探索（`sasurahime explore` 相当）および Web サーバー自身の終了もブラウザから完結できる。
3. **2 秒以内ダイジェスト更新保証**:
   - スキャン（初回・再スキャン）・試算プレビュー（バッチ・重ターゲット）・削除実行・探索スキャンのすべての非同期処理は、**処理開始から完了まで 2 秒以上無更新にしない**（実運用ハートビート間隔 1.0〜1.2 秒、SSE 配信確認 200〜250ms）。
   - 生ログの垂れ流しではなく、`ProgressDigest`（フェーズ、現在対象、進捗数、累計容量、経過秒数、1 行要約、直近項目ダイジェスト）へ集約して出力する。

### 非目標

- CLI の置換ではない。`scan` / `clean` / `targets` / `explore` / `stats` /
  `doctor` / `auto` の契約は変更しない。Web は対等な利用者 (peer consumer)
  であり、CLI 出力の解析には依存しない。
- 遠隔公開しない。認証や多利用者管理は設けない。
- 自動起動や常駐化は行わない。利用者が `sasurahime web` を起動した範囲で動く。

## 2. 構成と層配置

```text
src/web/
  mod.rs      集中配送 (`handle_request_at` / `route_request`)
  http.rs     搬送非依存の値型 (`RawRequest` / `RawResponse` / `WebError`)
  auth.rs     `SessionToken` / `ExchangeStore` / セッション復帰署名 / 時刻比較
  query.rs    問合せ解析 (CLI と同一の語彙)
  api.rs      型つき API 処理 (資料組立・探索・対話項目取得・終了制御)
  assets.rs   埋込資産表と静的配信
  jobs.rs     背景仕事管理 (`ProgressDigest`・スロットリング・ハートビート・確認承諾)
  server.rs   `tiny_http` 限定層 (受付 / 作業者集団 / SSE 書出 / スキャン進捗配信)
```

### 単一情報源 (Single Source of Truth)

- 走査表示は `scanner::scan_json_document` の行型を共有する。
  Web 用の `ScanJsonEntry` 相当は CLI の `--json` と同一の関数由来とし、
  項目 (`name`, `size_bytes`, `status`, `risk`, `estimable`) と
  記録外条件 (`measured_bytes`、`counts_toward_total` の hints 除外) を
  複写しない。将来の状態追加は `measured_bytes` の一関数で受ける。
- 履歴表示は `history::HistoryEntry` (`timestamp`, `cleaner`,
  `freed_bytes`, `skipped_count`, `moved_to_trash`) をそのまま返す。
- 危険度表示は `Risk::label` をそのまま返す。写しを作らない。
- 資源探索の対応表と走査本体は `explorer::MANAGED_PATTERNS` および `explorer` の走査関数をそのまま返す。
- 要否判定 (`is_available`) と保護径案内 (`doctor::denied_paths`) は
  CLI と同一関数を用いる。
- 削除対象の安全検査・Trash 移動は `safety.rs` / `trash.rs` を再利用し、Web 独自の削除経路を作らない。

### HTTP 隔離

- `tiny_http` は `src/web/server.rs` のみに閉じる。経路、認証、CSRF と
  DNS 再結合防御、問合せ解析、型つき API、仕事管理、静的配信は
  値型 (`RawRequest` / `RawResponse`) 上で動き、接点試験なしで単体試験する。
- 誤りは `WebError` 列挙で運ぶ。`anyhow::Error` の文面一致に依存しない。
  応答は一包み `{ "error": { "code": "...", "message": "..." } }` とする。
- `WebError::Internal` は OS 径や内部診断を HTTP 本体へ出さない。
  詳細は `stderr` のみへ記録し、利用者には `internal server error` を返す。
- ジョブ単位のエラー／スキップ理由も、`SkipCause` 分類や安全な理由要約を構造化して返し、生のホーム外内部診断や秘密情報は漏洩させない。

### 保管と同時実行

- 本計画庫は DB を持たない。保管は JSON 文書
  (`scan-cache.json`、履歴 JSON) のみである。
  参照資料の SQLite 前提 (`!Sync` 接続、読取専用開扉、`busy_timeout`) は
  当てはまらない。代わりに次を守る。
- 走査 API は緩和優先で返す。`scan_cache` の値を先に返し、
  裏で `detect_all` を走らせて差し替える。古い値には古さ印をつける。
  `rayon` 並列走査は `Cleaner: Send + Sync` の既存契約で安全である。
  (深掘り決定 2026-11-28: 実測分岐を省き最初から緩和優先とする)
- 走査緩和 (`scan_cache`) は読取専用であり、削除径は参照しない。
  Web 走査は緩和の読取のみを用い、書込は既存の CLI 側 flush に任せる。
  並行書込の競合は起こさない。
- 履歴追記は既存 `history::append_history` のみを用いる。複数仕事の
  同時追記は追記関数の原子性を保つ範囲とし、独自の追記径を作らない。
- 変更仕事は対象ごとの実行中防御 (`Mutex<HashSet<Target>>`) で直列化し、
  重複起動は `409 Conflict` (`already_running`) で断る。

### 並行の方針

- 受付糸は `recv_timeout(200ms)` で停止旗を点検し、有界路
  (`sync_channel(16)`) へ渡す。要求は受付糸で直接処理しない。
- 作業者は 4 糸で共有受口 (`Arc<Mutex<Receiver>>`) から取る。
- SSE は作業者糸を占有しない。専用 SSE 糸へ `into_writer` で引継ぎ、
  表頭と事象ごとに `flush` する。SSE 同時上限は 4 とする。
- SSE ポーリング間隔は 200〜250ms とし、ジョブ／スキャン／探索の進捗更新またはハートビート（1.0〜1.2 秒）を遅延なく書出して `flush` する。

## 3. 命令契約

```text
sasurahime web [--port <PORT>] [--no-open] [--frozen] [--dev-dir <DIR>]
```

- `--port`: 既定 `0` (OS 割当の空き港)。固定港の既定は置かない。
  `--host` や `0.0.0.0` の選択肢は設けない。
- `--no-open`: 閲覧器を自動で開かない。CI や E2E が用いる。
- `--frozen`: 読取専用方式。変更系端点は `409 Conflict`
  (`frozen_mode`) で断る。読取専用 `POST` (認証交換・セッション復帰・方針試算) およびサーバープロセス終了 (`POST /api/server/shutdown`) は動く。
- `--dev-dir <DIR>` (開発用): `SASURAHIME_WEB_DEV_DIR` 相当の
  資産上書き径。仕様書の資産表に載る名のみを読み、
  正規化後に基底外と非文書を `404` で断る。
- 起動案内は `stderr` の一行に
  `http://127.0.0.1:<port>/#exchange=<code>` 形式で出す。
  `ctrlc` 処理器の設置より後に案内を出す (E2E の割込競合を避ける)。
- 終了: `SIGINT` または認証済み `POST /api/server/shutdown` で全糸 (受付、作業者、SSE、スキャン監視、ジョブハートビート) を結合して終了する。
  終了状態は `0` とする。

## 4. 最小箱と糸の方針

- 追加箱は 3 個のみ。`tiny_http = "0.12"` (HTTP/1.1 受付)、
  `getrandom = "0.4"` (OS 乱数、既に `Cargo.lock` に 0.4.3 あり)、
  `ctrlc = { version = "3", features = ["termination"] }` (信号)。
  非同期実行基 (`tokio` / `axum` / `hyper`) は入れない。
- 時刻比較のためだけの箱 (`subtle` 等) は入れない。等価比較は
  自前の固定時間 XOR で行う。`deny.toml` が将来できた場合の
  BSD-3-Clause 除外との衝突も避ける。
- 作業者集団は 4 糸、SSE 同時上限は 4 とする。

## 5. 安全模型 (7 層、Slice 1 で全部入れる)

1. 環線結合のみ (`127.0.0.1:<port>`)。`--host` や `0.0.0.0` は設けない。
2. 型つき `SessionToken` と固定時間 XOR 比較。`Debug` は `[REDACTED]`。
3. 一度きり引継符号 (`#exchange=<hex>`、使い切り、有効期限 180 秒) と、リロード復帰用の `HttpOnly; SameSite=Strict; Path=/api/auth/resume` クッキー（トークン本体とは別鍵のセッション復帰シークレットを格納し、通常 API には使用不可）。
4. 主催者と来歴の防御 (正確な港との照合、重複表頭の拒否)。`POST /api/auth/resume` は `Origin` に加えてカスタムヘッダ `X-Sasurahime-Intent: resume` を必須とする。
5. 本体上限 64 KiB と厳格な離線 CSP 表頭。
6. 静的径の越境防御と DOM 清浄 (危険収納の禁止)。
7. 表面硬化: 凍結方式、式安全 CSV、符号なし一枚 HTML、既存削除安全の再利用。明示的確認必須対象（`colima` / `xcode` / `apfs-snapshot` / `app-support`）は Web 上で承諾チェックを通さない限り実行を拒否する。

## 6. 前面構成と包装

- 素の ES 模組のみ。束ね器 (Node.js/npm) を使わない。
- 資産は `include_str!` の許可表 (`ASSET_TABLE`) で埋め込む。未知径は 404 とする。
- 開発用に `SASURAHIME_WEB_DEV_DIR` 上書きを認める (許可表の名のみ、
  正規化後に基底外と非文書を 404 で断る)。
- 証票 (`SessionToken`) は `api.js` の閉じた変数にのみ置く。`localStorage`・`sessionStorage`・DOM 属性・URL 問合せには一切載せない。
- 符号切れ時は頁に再発行導線 (端末側の再起動案内) と手動貼付欄を残しつつ、同一セッション内リロードは `POST /api/auth/resume` で自動復帰する。
- 図は行内 SVG (`createElementNS`) で描く。危険収納 (`innerHTML` 等) を使わない。
- 常設 UI 要素として、トップバー直下に「ライブアクティビティバー（最新ダイジェスト・経過秒数・最終更新秒）」、スキャンタブに「3 ステップウィザードバー（選択 → 試算 → 実行）」と追従選択ドックを配置する。
- `Cargo.toml` の `exclude` に `src/` は含まれないため、
  資産追加で包装漏れは起きない。門に `cargo package --list` を置く。

## 7. API 表面一覧 (層別)

### 第 1 波（Slice 1–3: 実装済み基盤）

- 認証: `POST /api/auth/exchange` (符号の消費と証票の発行)。
- 基準: `GET /api/meta` (版・方式・言語・対象数)。
- 読取表示: `GET /api/views/scan`、`GET /api/views/targets`、
  `GET /api/views/history`、`GET /api/views/doctor`、
  `GET /api/views/explore-map`、`GET /api/views/config`。
- 取出: `GET /api/export/scan.csv`、`GET /api/export/scan.json`、
  `GET /api/export/snapshot.html`。
- 方針試算 (読取専用 `POST`、凍結方式でも動く):
  `POST /api/policy/preview`。`UnattendedPolicy::select` の再利用で組立てる。
- 変更: `POST /api/jobs` (生成、202、既存同期プレビュー互換)、`GET /api/jobs/:id` (状態)、
  `GET /api/jobs/:id/events` (SSE)、`POST /api/jobs/:id/cancel` (取消)、
  `POST /api/jobs/:id/confirm` (確定)、`PUT /api/config` (要点編集)。

### 第 2 波（UX 刷新・端末非依存・2 秒以内ダイジェスト）

- 認証復帰・終了:
  - `POST /api/auth/resume` (リロード時のセッション復帰、`HttpOnly` 復帰クッキー + `Origin` + `X-Sasurahime-Intent: resume` 検証で `token` を再配布)。
  - `POST /api/server/shutdown` (認証済みシャットダウン要求。停止旗を立て正常終了する)。
- スキャン進捗・非同期バッチ試算:
  - `GET /api/views/scan/status` (スキャン中の最新 `ProgressDigest` を即座に返す)。
  - `GET /api/views/scan/events` (スキャン完了・1.0〜1.2 秒間隔 `digest` ハートビートを配信する SSE)。
  - `POST /api/jobs/preview` / `POST /api/batches` (重い対象や複数選択の dry-run を非同期ジョブ化し、`GET /api/jobs/:id/events` で試算中も 2 秒以内に `digest` を配信。既存 `POST /api/jobs` の同期互換は維持する)。
- 対話型クリーナー・確認承諾・詳細結果:
  - `GET /api/targets/:name/items` (選択型クリーナー `library-caches`, `library-logs`, `app-support`, `orphan-containers`, `ios-backup`, `ollama`, `apfs-snapshot`, `xcode`, `hints` の個別選択アイテム一覧を返す)。
  - `POST /api/jobs` の `items: Option<Vec<String>>` 拡張、プレビュー応答への `confirmations_required` 付与、`POST /api/jobs/:id/confirm` の `confirmed_warnings: Option<Vec<String>>` 承諾検査。
  - `GET /api/jobs/:id` 応答への `skipped_details`（パス・理由分類）、`error_summary`、`sudo_commands` 付与。
- 管理外探索・安全掃除:
  - `POST /api/explore/scan` (ホーム・ライブラリ配下の非同期探索開始、202)。
  - `GET /api/explore/events` (探索中の `ProgressDigest` を 1.2 秒以内で配信する SSE)。
  - `GET /api/explore/results` (管理対象/対象外区分付きサイズ順一覧)。
  - `POST /api/explore/clean` (`dry_run` プレビュー→確定による `safety.rs` / `trash.rs` 経由のゴミ箱移動)。
  - `POST /api/explore/reveal` (`open -R` による Finder 表示、`--frozen` 時は方針に従い制御)。

## 8. 垂直層の表

### 第 1 波（実装済み・アーカイブ済み）

| 層 | 範囲 |
|---|---|
| 1 (基盤) | 受付・7 層防御・`meta`・走査表示・殻・`--port`/`--no-open`/`--frozen`・門 |
| 2 (深層) | 対象・履歴・診断・探索・設定の読取表示、時系列図、取出 |
| 3 (運用) | 掃除仕事 (202・SSE・確定・取消)、無人方針の試算つき設定 GUI、凍結方式 |

### 第 2 波（UX 刷新・本設計の実装対象 PBI 群）

| 層 | PBI | 範囲 |
|---|---|---|
| 2-1 (迷わない導線 & リロード復帰) | `2026-12-01-01` | 3 ステップ導線統合・初回スキャン自動追跡・日本語ラベル統一・設定&試算統合・診断誘導・`POST /api/auth/resume`・`POST /api/server/shutdown` |
| 2-2 (2秒以内ダイジェスト進捗) | `2026-12-01-02` | `ProgressDigest`・`WebProgressReporter`・1.2秒ハートビート・スキャンSSE・非同期試算SSE・ライブアクティビティバー＆自動フォールバック |
| 2-3 (対話型/確認型Web完全対応) | `2026-12-01-03` | 選択型7ターゲット項目取得&選択実行・確認プロンプト承諾フロー・`skipped_details`/エラー要約/`sudo_hint` 画面表示 |
| 2-4 (探索&クリーンWeb完結) | `2026-12-01-04` | `explore` 非同期スキャン&ダイジェストSSE・管理対象/対象外判定・`safety.rs`/`trash.rs` 経由プレビュー&削除・Finder 表示 |

## 9. 検証方策

- 第 1 層: 接点不要の単体試験 (値型と注入時刻で防御・契約・資料同値・`ProgressDigest` 集約・確認必須拒否ガードを守る)。
- 第 2 層: TCP 統合試験 (実接点で表頭・同時読取・SSE 逐次と 2 秒以内ハートビート到達・リロード復帰クッキー検証・停止を守る)。
- 第 3 層: CLI の E2E (`--no-open --port 0` 起動→交換→復帰→スキャン/ジョブ/探索→`POST /api/server/shutdown` または `SIGINT` 終了)。
- 第 4 層: 静的資産検査 (`innerHTML` / 外部 URL / `localStorage` / `sessionStorage` 禁止・`ASSET_TABLE` 全件解決)。
- 門: `cargo fmt --check`、clippy 警告 0 (`--tests -- -D warnings`)、`cargo test`、`cargo package --list` の資産載り。

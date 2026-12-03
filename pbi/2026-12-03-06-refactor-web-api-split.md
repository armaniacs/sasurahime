# PBI: web/api.rs の責務分割（C2）

出所: `pbi/2026-12-03-00-backlog-holistic-round12.md` の C2。round 12 台帳送り項（手書き TOML ラインエディタの誤照合防御テスト併設）を本 PBI が吸収する。

## ユーザーストーリー

web モジュールを変更する開発者として、ルーティング・実行エンジン・設定ストア・エクスポートが別モジュールになっていてほしい。なぜなら、12 責務が 1 ファイルに同居すると、変更の影響範囲の見通し・レビュー・マージ競合のコストが単調増加するから。

## ビジネス価値

- web 変更のほぼ全件が通る 5855 行の `src/web/api.rs` を構造整理し、変更の影響範囲の見通しを立てられるようにする
- 責務ごとのモジュール境界により、レビュー単位が小さくなり、同一ファイルへの並行変更によるマージ競合が減る
- 測定: api.rs がルーター + 検証ヘルパーに縮小し、各サブモジュールが 1500 行未満に収まること

## 優先度と依存

- 種別: refactor。規模: L（3 SP）
- 優先度: round 12 実行順 6 位（Batch 3・直列）。RICE 1.6（Reach 6 / Impact 1 / Confidence 0.8 / Effort 3 SP）
- Confidence 0.8 の根拠: 分割境界に設計判断が残る
- 依存: PBI 2026-12-03-01（完了後処理統合）と 2026-12-03-05（履歴記録）の完了後に直列着手する。小さい fix を先に着地してから移設する（同一ファイルのため）。ファイル重複のため他 PBI と並列にしない

## 背景（2026-12-03 実測の責務マップ）

`src/web/api.rs` は 5855 行で以下が同居している。行番号は PBI 01/05 着手前の実測値であり、移設時は行番号ではなくシンボル名で再特定すること。

| 責務 | 行範囲 | 内容 |
|---|---|---|
| ルーティング | 3030-3109 | `handle_api` |
| リクエスト検証ヘルパー群 | 31-131 | err/bad_request/json_body/req_str/req_bool/opt_* 系 |
| heartbeat 機構 | 214-284 | HeartbeatSignal/ScopedHeartbeatGuard/spawn_scoped_heartbeat |
| ProgressReporter 実装 | 286-374 | WebProgressReporter/BatchProgressReporter（インライン第 3 実装は 1160-1198 ExploreCleanReporter） |
| snapshot 構築 + CLI parity 契約 | 375-519 | refresh_snapshot/build_snapshot（WHY コメント付き） |
| エクスポート生成 | 521-663 | csv_needs_formula_escape/csv_field/scan_csv/escape_html/snapshot_html |
| view ハンドラ | 672-812 | |
| explore ハンドラ群 | 813-1336 | |
| config/policy | 1337-1424 | |
| jobs 検証・サニタイズ | 1425-1829 | validate_selected_items/resolve_confirmations/sanitize_*/classify_error_summary |
| jobs create/confirm/preview | 1830-2277 | |
| batch エンジン | 2278-2578 | `run_batch` |
| job ランナー | 2581-2645 | `run_job` |
| 手書き TOML ラインエディタ | 2695-2806 | toml_string/key_line_matches/find_key/find_section_header/first_section_idx/ensure_top_level/ensure_section_key/upsert_line/exclude_spans_lines |
| config 編集ハンドラ | 2808-3000 | `handle_config_put`（検証ステップ + atomic rename 付き） |
| テスト mod | 3112-5855 の大半 | |

外部契約: `src/web/mod.rs` の handle_request_at（137-192）と AppState（118-130）は変更不要の見込み。

## スコープ

- 責務ごとのサブモジュール分割（例・具体名は実装判断で可）:
  - `web/snapshot.rs`: snapshot + export
  - `web/explore.rs`: explore ハンドラ群
  - `web/runners.rs`: run_job/run_preview_job/run_batch/run_explore_scan + PBI 01 の統合済み完了後処理
  - `web/config_store.rs`: TOML エディタ + handle_config_put
  - `web/reporters.rs`: ProgressReporter 実装群
  - `handle_api` はルーター専任（api.rs 残置または web/routes.rs）
- 台帳送り項の吸収（必須スコープ）: config_store 切り出し時に「TOML ラインエディタの誤照合防御テスト」を併設する。`exclude` 以外のマルチライン値（例: 複数行配列の他キー・複数行文字列）が `find_key`（:2723-2734）/`upsert_line` でどう扱われるかの現行挙動を golden テストで pin し、期待する安全挙動（誤照合しない/検証ステップで拒否される）を明文化する。現行挙動に実害（valid だが意味が違う編集の混入）が見つかったら、その最小修正も本 PBI に含める
- byte-identical: HTTP 応答・イベント列・ファイル書き込み挙動は不変。pub(crate)/pub 可視性は最小限に調整
- 分割後は workspace 全テストを実行する（move-only でも相互参照が多いファイルのため）

## BDD受け入れシナリオ

```gherkin
Scenario: 分割後も全 API エンドポイントの応答が byte 等価である
  Given src/web/api.rs が責務ごとのサブモジュールに分割されている
  When 既存の tests/web.rs と api.rs 内の tests mod を無修正で実行する
  Then すべてのテストが green になる
  And 全 API エンドポイントの HTTP 応答・イベント列・ファイル書き込みは分割前と byte 等価である

Scenario: TOML ラインエディタが他キーのマルチライン値を誤照合しない
  Given config に exclude 以外のマルチライン値（複数行配列の他キー・複数行文字列）が存在する
  When find_key と upsert_line が編集対象キーの行を検索・更新する
  Then 誤った行は書き換えられない
  And その挙動は新設の golden 防御テストで pin されている

Scenario: TOML 編集の検証ステップが分割後も同一順序で動く
  Given web からの config 編集要求がある
  When handle_config_put が編集を適用する
  Then .sasurahime-web-validate.toml による検証と atomic rename が分割前と同一順序で実行される
```

## 受け入れ基準

- [ ] api.rs がルーター+検証ヘルパーに縮小し、責務ごとのサブモジュールへ移設済み（各サブモジュール 1500 行未満を目安）
- [ ] TOML エディタは web/config_store.rs に 1 所有者化され、マルチライン値の golden 防御テストが付く
- [ ] 全テスト無修正 green（テスト本文の use 文調整は可）
- [ ] WHY コメント（CLI parity 契約・replay 契約等）が移設先に保持される
- [ ] `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test` / `cargo build` 全緑
- [ ] 移設マップ（旧行範囲 → 新ファイル）を PBI 完了時に 1 表で記録

## テスト戦略（t_wadaスタイル）

- move-only の段階分割: 1 責務ずつ移設し、都度 `cargo test` を実行する。最後に workspace 全テスト + `cargo build`
- TOML ラインエディタの golden テストは移設前に現行コードに対して green にする（characterization test として現行挙動を pin してから動かす）

### 統合テスト
- 既存 tests/web.rs + api.rs 内 tests mod が無修正で green であること（HTTP 応答・イベント列の byte 等価の担保）
- 検証ステップ（.sasurahime-web-validate.toml + atomic rename）の順序が不変であること

### 単体テスト
- config_store のラインエディタに対する golden テスト（マルチライン値・セクション境界・`exclude` スパン）
- リクエスト検証ヘルパー群・classify_error_summary 等の既存テストの移設同行

## 実装アプローチ

- move-only の段階分割。本 PBI の 1 サイクルは「golden テスト先行 → 移設 → 都度 green」とする
- Outside-In 相当: 既存 tests/web.rs（E2E 相当）を不変の契約として扱い、その内側の移設を進める

## 見積もり

3 SP（規模 L。分割境界の設計判断が残るため Confidence 0.8）

## 技術的考慮事項

- 依存関係: PBI 2026-12-03-01、2026-12-03-05 の完了後（同一ファイルのため直列）
- テスタビリティ: byte-identical 契約により、既存テストをそのまま回帰検証に使える
- 非機能要件: 新規依存を足さない（toml_edit 導入は本 PBI の範囲外。ラインエディタは現行維持で golden で pin）

## 実装者向け注記

### 現状コードの確認（着手前に必ず実行）

```bash
cargo test
wc -l src/web/api.rs   # 責務マップの行数と差分がないか確認（PBI 01/05 着工後は行番号がずれる）
grep -n "fn handle_api\|fn run_batch\|fn run_job\|fn find_key\|fn upsert_line\|fn handle_config_put" src/web/api.rs
grep -n "mod tests" src/web/api.rs
ls .plan/archived/ | grep -i "web-api-split"   # 重複 PBI の確認
```

### 実装手順

1. 移設対象シンボルの現行位置を再特定する（責務マップの行番号は目安にしない）
2. `web/config_store.rs` 向けの golden テストを現行コードに対して書き、green を確認する（現行挙動の pin）
3. 1 責務ずつサブモジュールへ移設する。推奨順: reporters → snapshot(+export) → explore → runners → config_store。移設のたびに `cargo test`
4. `handle_api` をルーター専任にする（api.rs 残置または web/routes.rs）。検証ヘルパー群は api.rs 残置または共有モジュールへ
5. pub(crate)/pub 可視性を最小限に調整する
6. golden テストで現行挙動の実害（valid だが意味が違う編集の混入）が確認された場合のみ最小修正を入れ、その旨を本 PBI に記録する
7. workspace 全テスト + `cargo build` + `cargo clippy --tests -- -D warnings` + `cargo fmt --check`
8. 移設マップ（旧行範囲 → 新ファイル）を本 PBI 末尾の表に 1 表で記録する

### 落とし穴

- 行番号は PBI 01/05 の変更でずれる。必ずシンボル名で再特定すること
- テスト mod（3112-5855 の大半）は移設対象コードと混在している。テストは移設先のサブモジュールに同行させ、テスト本文は use 文調整のみで済ませる
- WHY コメント（CLI parity 契約・replay 契約）を移設時に削除しない。移設先で保持されることを受け入れ基準で確認する
- `src/web/mod.rs` の handle_request_at / AppState は外部契約。ここに変更が必要になった時点で分割の切り方を見直す
- toml_edit 導入などの大改修には踏み込まない。ラインエディタは現行維持で golden で pin し、実害が出た場合の大改修は台帳送りに記録する
- move-only でも相互参照が多いため、途中のステップで緑でも最後に workspace 全テストを実行してから完了とする

## Definition of Done

- [ ] 分割完了
- [ ] TOML 防御テスト併設
- [ ] 全テスト緑
- [ ] clippy・fmt・build ゼロ警告
- [ ] 移設マップ記録
- [ ] コードレビュー完了
- [ ] リファクタリング完了

## 制約

- git 操作禁止
- 挙動不変（byte-identical）
- 新規依存を足さない（toml_edit 導入は本 PBI の範囲外。ラインエディタは現行維持で golden で pin）

## 移設マップ（完了時に記録）

行番号は分割前の `src/web/api.rs`（e8dbc5f 時点・6214 行）基準。

| 旧行範囲（api.rs） | シンボル | 新ファイル |
|---|---|---|
| 3-14 | `CONFIG_FIELDS` | `src/web/api/config_store.rs` |
| 34-133 | 検証ヘルパー群（err/bad_request/not_found/conflict/json_body/req_str/req_bool/opt_*） | `src/web/api.rs`（残置） |
| 135-167 | `job_id_from` / `batch_id_from` / `target_items_name_from` | `src/web/api.rs`（残置） |
| 169-193 | `config_version` | `src/web/api/config_store.rs` |
| 195-215 | `snapshot_array` / `snapshot_items` / `snapshot_size_map` | `src/web/api/snapshot.rs` |
| 217-399 | `HeartbeatSignal` / `ScopedHeartbeatGuard` / `spawn_scoped_heartbeat` / `run_with_heartbeat` / `WebProgressReporter` / `BatchProgressReporter` | `src/web/api/reporters.rs` |
| 401-690 | `refresh_snapshot` / `refresh_snapshot_with_progress` / `build_snapshot` / csv・html 生成（`scan_csv` / `snapshot_html` 等） | `src/web/api/snapshot.rs` |
| 692-698 | `skip_reason_name` | `src/web/api.rs`（残置） |
| 700-839 | view ハンドラ（`handle_exchange` / `handle_resume` / `handle_server_shutdown` / `handle_views_scan` / `handle_views_targets` 等） | `src/web/api.rs`（残置） |
| 841-1373 | explore エンジン+ハンドラ（`current_unix_secs` / `run_explore_scan` / `handle_explore_*` / `ExploreCleanReporter` / 各 guard） | `src/web/api/explore.rs` |
| 1375-1403 | `fresh_config` / `handle_views_config` | `src/web/api/config_store.rs` |
| 1405-1458 | `handle_policy_preview` | `src/web/api.rs`（残置） |
| 1460-1614 | jobs 検証（`sub_is_valid` / `validate_target_and_sub` / `validate_selected_items` / `parse_items_field` / `handle_targets_items` 等） | `src/web/api/jobs.rs` |
| 1616-1657 | `resolve_confirmations` | `src/web/api/jobs.rs` |
| 1659-1866 | サニタイズ+分類（`sanitize_skipped_path` / `sanitize_reason_text` / `build_skipped_details` / `extract_apfs_sudo_commands` / `classify_error_summary`） | `src/web/api/jobs.rs` |
| 1868-2067 | 統合済み完了後処理（`CleanOkArtifacts` / `clean_outcome_artifacts` / `finish_clean_outcome` / `run_job`） | `src/web/api/runners.rs` |
| 2069-2423 | `handle_jobs_create` / `handle_jobs_confirm` / `handle_jobs_preview` | `src/web/api/jobs.rs` |
| 2425-2470 | `run_preview_job` | `src/web/api/runners.rs` |
| 2472-2514 | `parse_batch_items` | `src/web/api/jobs.rs` |
| 2516-2596 | `handle_batches_create` / `handle_batches_get` / `handle_batches_events` | `src/web/api/jobs.rs` |
| 2598-2794 | `run_batch` | `src/web/api/runners.rs` |
| 2796-2842 | `handle_jobs_cancel` / `handle_jobs_get` / `handle_jobs_events` | `src/web/api/jobs.rs` |
| 2844-3149 | 手書き TOML ラインエディタ（`toml_string` 〜 `exclude_spans_lines`）+ `handle_config_put` | `src/web/api/config_store.rs` |
| 3151-3169 | `handle_export_csv` / `handle_export_json` / `handle_export_html` | `src/web/api/snapshot.rs` |
| 3171-3258 | ルーター `handle_session` / `handle_api` | `src/web/api.rs`（残置） |
| 3266-3366 | テスト共有フィクスチャ（`test_deps_in` / `test_state_in` / `post` / `get` 等） | `src/web/api/test_support.rs` |
| 3393-3638 / 4003-4224 / 4497-4510 / 4826-4930 / 5077-5605 | jobs 系テスト（`bare_target_deps_in` 含む） | `src/web/api/jobs.rs` |
| 4225-4380 / 4472-4496 / 4993-5076 / 5606-5712 | runners 系テスト | `src/web/api/runners.rs` |
| 4381-4471 / 5713-6213 | explore 系テスト | `src/web/api/explore.rs` |
| 3764-3842 / 3894-3953 | snapshot・export 系テスト | `src/web/api/snapshot.rs` |
| 3882-3893 / 4511-4652 | config 系テスト | `src/web/api/config_store.rs` |
| 4769-4794 / 4931-4992 | reporter 系テスト | `src/web/api/reporters.rs` |
| 3368-3392 / 3639-3763 / 3843-3881 / 3954-4002 / 4653-4768 / 4795-4825 | session / format_event / views / policy / exchange / resume / shutdown 系テスト | `src/web/api.rs`（残置） |

新設: `config_put_multiline_array_for_another_key_is_not_mismatched` / `config_put_multiline_string_content_is_not_matched` / `config_put_rejects_multiline_exclude_span_but_skips_comments`（`src/web/api/config_store.rs`、台帳送り項の golden 防御テスト）。

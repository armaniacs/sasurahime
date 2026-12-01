# PBI: 2 秒以内リアルタイム処理ダイジェスト出力（スキャン・試算・掃除・SSE）

- 種別: `feat`
- 作成日: 2026-12-01
- 仕様書: [`docs/specs/web.md`](../docs/specs/web.md) (1, 2, 6, 7, 8 章)
- 前提: PBI `2026-12-01-01-feat-web-guided-flow-and-session-resume.md` が完了していること

## ユーザーストーリー

ローカルの macOS 開発者として、Web UI 上で初回スキャン・再スキャン・複数対象の試算プレビュー・削除ジョブを実行している間、どんな処理でも **2 秒以上画面の情報が更新されないまま止まっているように見えない** ように、今何を処理しているかのダイジェストをリアルタイムで見たい。なぜなら、重いキャッシュの走査や外部コマンド（`brew` / `xcode` / 大量ログ削除）で数秒〜数十秒無反応になると、フリーズしたのか処理中なのか判断できず不安になるからである。

## ビジネス価値

- **待機不安のゼロ化**: すべての非同期処理で最大 1.5 秒以内（2 秒未満）に必ず進捗ダイジェストが更新され、「処理が生きていること」と「今どのフェーズの何を処理しているか」を即座に把握できる。
- **情報過多の防止**: 大量ファイルの `progress_tick` をそのまま流して `MAX_EVENTS=32` を溢れさせるのではなく、人間が一目で読める 1 行要約＋直近項目ダイジェストへスロットリング集約して出力する。
- **CLI と同等以上の透明性**: ターミナルのスピナー（`SharedSpinner` / `with_parallel_scan`）が見ていた情報を、Web 上でも構造化ダイジェストとして可視化する。

## 既実装確認結果（フェーズ 0）

- `src/web/api.rs` (`664` 行, `730` 行): `handle_jobs_create` と `run_job` の両方が `crate::progress::DeepSuppressReporter` を渡しているため、`trash.rs` や各クリーナーからの `progress_init` / `progress_tick` がすべて破棄されている。`run_job` は開始時に `"started"`、終了時に `"done"` を 1 回ずつ出すだけで、実行中は無更新になる。
- `src/web/api.rs` (`193`–`280` 行) & `src/web/server.rs` (`227`–`249` 行): `refresh_snapshot` は `scanner::detect_all(&cleaners)` を呼ぶが完了するまで一切進捗を公開せず、`views.js` は `2000ms` ごとに `GET /api/views/scan` をポーリングして同じ `stale: true` を受け取り続ける。
- `src/web/jobs.rs` (`11` 行): `MAX_EVENTS = 32` の生文字列 `VecDeque<String>`。連続 tick の間引きや定期ハートビート機能がない。
- `src/web/server.rs` (`88`–`115` 行): `stream_events` のポーリング間隔は `500ms` で、`view.event_count > sent` のときだけ書出して `flush()` する。外部コマンドで無 tick 状態が続くと一切フレームが飛ばない。
- `tests/web.rs` (`351`, `752`, `956`, `1102` 行): 既存の `POST /api/jobs` は同期的に `preview` を返してテストされているため、後方互換性を維持しつつ非同期進捗付き試算（`POST /api/jobs/preview` / バッチ試算）を追加する必要がある。

## BDD 受け入れシナリオ

```gherkin
Feature: 2秒以上無更新にならないリアルタイム処理ダイジェスト

  Scenario: スキャン実行中に2秒未満の間隔で進捗ダイジェストが届く
    Given スキャンに 3 秒以上かかるクリーナーが登録されている
    When クライアントが GET /api/views/scan/events (SSE) を購読して再スキャンを開始する
    Then 2 秒を超える無通信区間なしに event: digest が届く
    And 各ダイジェストには 完了数/総数・現在確認中の対象名・検出済み容量・経過秒数・1行要約が含まれる
    And 完了時に event: done が届き SSE が閉じる

  Scenario: 削除ジョブ中に外部コマンドが長時間ブロックしても2秒以内にダイジェスト更新が届く
    Given 外部コマンド実行または大量削除に 3 秒以上かかるジョブを確定する
    When クライアントが GET /api/jobs/:id/events (SSE) を購読する
    Then progress_tick 由来のファイル要約と、1.0〜1.2秒ごとの経過更新ダイジェストが 2 秒以上の空白なく届く
    And 大量の tick が発生しても最新 32 フレーム以内に要約集約されイベント欠損で止まらない

  Scenario: 複数対象の試算プレビューでも進捗ダイジェストが表示される
    Given ユーザーが 3 つのターゲットを選択して試算を開始する
    When クライアントが非同期バッチ試算（または重ターゲット試算）を実行する
    Then 試算完了前でも「[2/3] 試算中: <target> (経過 Xs)」のようなダイジェストが 2 秒以内に画面更新される

  Scenario: 画面上のライブアクティビティバーが最終更新からの経過を保ち、SSE切断時はフォールバックする
    Given 処理中のジョブまたはスキャンが存在する
    When SSE ストリームが一時中断または接続失敗する
    Then フロントエンドは 1.0 秒間隔のポーリング (GET /api/jobs/:id または /api/views/scan/status) へ自動フォールバックし、画面更新を 2 秒以上止めない
```

## 受け入れ基準

### 機能・UX
- [ ] ヘッダ直下に常設の「ライブアクティビティバー」を表示し、待機時は最終スキャン要約、処理時は現在のフェーズ・1 行ダイジェスト・進捗数/割合・経過秒数・直近処理項目（最大 5 件）・「最終更新: N 秒前」を表示する
- [ ] 初回スキャンおよび `[再スキャン]` 中、対象クリーナー数に対する進捗（例: `18/51 完了・検出済み 4.2 GiB・確認中: xcode`）が 2 秒未満ごとに更新される
- [ ] 削除ジョブの実行中、`progress_tick` に基づくファイル／ディレクトリ名要約（例: `DerivedData/App を移動中 (3/12, 1.4 GiB)`）と、外部コマンド待機中も 1.0〜1.2 秒ごとの経過時間更新が 2 秒未満ごとに画面へ届く
- [ ] バッチ選択や重い対象の試算（`dry_run`）でも、非同期試算 API 経由で試算中の進捗ダイジェストが 2 秒未満ごとに表示される
- [ ] SSE 接続が途切れた場合は自動で 1.0 秒間隔ポーリングへ切り替わり、画面更新が 2 秒以上停止しない

### Rust 設計・並行性・エラー処理
- [ ] `ProgressDigest` 型（`phase`, `current_target`, `completed`, `total`, `bytes_so_far`, `elapsed_secs`, `summary`, `recent_items`, `seq`）を単一の進捗表現として定義する
- [ ] `DeepSuppressReporter` の代わりに `WebProgressReporter`（`ProgressReporter` トレイト実装）を新設し、既存の CLI/TUI 側レポータに影響を与えずに Web ジョブから進捗を収集する
- [ ] `WebProgressReporter` は高頻度 `progress_tick` をスロットリング（例: 同一ターゲット・同一秒内の更新を最新値へ集約し、節目・一定件数・時間経過でダイジェスト発行）し、`MAX_EVENTS=32` 溢れによる無意味な連投を防ぐ
- [ ] ジョブ実行およびスキャン実行中に 1.0〜1.2 秒ごとのハートビート機構を持ち、無音区間を物理的に 1.5 秒以下に抑える
- [ ] `server.rs` の SSE ループ間隔を 200〜250ms に短縮し、送信ごとに必ず `writer.flush()` する。サーバー停止フラグ（`stop`）が立ったら 1 秒以内に全 SSE スレッドが終了する
- [ ] 既存の `POST /api/jobs` の同期レスポンス契約（`202` + `{ job_id, preview }`）を維持し、既存テストを破壊しない

### セキュリティ・プライバシー
- [ ] `GET /api/views/scan/events` と新規進捗系エンドポイントはすべて `Host`・`X-Sasurahime-Token` 認証を通過すること（SSE 上限 `MAX_SSE_STREAMS` の扱いも統一）
- [ ] ダイジェストの `summary` / `recent_items` にはファイルパス全体ではなく安全な表示名（例: `file_name` やターゲットラベル）を優先し、機微情報や認証トークンを含めない
- [ ] 静的資産検査（`innerHTML`・外部 URL・禁止ストレージ不使用）がパスする

### アーキテクチャ・配布・ゲート
- [ ] スキャン進捗対応の際も `scanner::detect_all` の既存契約（`is_available` 1 回パス・パニック隔離）を共有し、計測ロジックを二重実装しない
- [ ] `cargo fmt --check`、`cargo clippy --tests -- -D warnings`、`cargo test` がパスする

## テスト戦略（t_wada スタイル）

### E2E テスト（`tests/web.rs`）
- 意図的に遅延するスキャン／ジョブ（または大量ダミーログ）を使い、`GET /api/views/scan/events` および `GET /api/jobs/:id/events` から完了前に少なくとも 1 件以上の `event: digest` が届き、フレーム間隔が 2 秒未満であることを検証
- 非同期バッチ試算エンドポイントで試算中の進捗取得と完了後の確定ができることを検証

### 統合テスト
- TCP ストリーム上で `GET /api/jobs/:id/events` を読み取り、ジョブが `clean` 内で待機している間（tick が無い間）でも 1.5 秒以内にハートビート `digest` フレームが `flush` されて到着することを検証
- スキャン SSE（`GET /api/views/scan/events`）と通常 API リクエストがワーカープールを枯渇させずに並行動作することを検証

### 単体テスト（ソケット不要）
- `WebProgressReporter`: `progress_init` / `progress_tick`（大量連続呼び出し 1,000 回）でスロットリング集約され、最新 `ProgressDigest` と `recent_items`（上限 5 件）が正しく構築されることを検証
- `jobs.rs`: `ProgressDigest` の `seq` 単調増加、`latest_digest` の更新、32 イベント上限保持
- `api.rs`: `GET /api/views/scan/status` の認証検証・ペイロード構造、`POST /api/jobs/preview` / バッチ試算のパラメータ検証と `--frozen` 時の 409 拒否

## 実装アプローチ

- **Outside-In**: まず TCP/E2E テストで「待機中ジョブから 2 秒以内に `event: digest` が到着する」「スキャン SSE が `digest` → `done` を流す」失敗テストを書く。次に `jobs.rs` / `WebProgressReporter` / `api.rs` の単体テストを回し、最後に `server.rs` の SSE ハートビート送信とフロントエンドのライブアクティビティバー／フォールバックを実装する。
- **Red-Green-Refactor**: `scanner::detect_all` に進捗フック付きヘルパー `detect_all_with_progress` を抽出し、`detect_all` 自体は空クロージャで委譲させることで単一情報源を維持する。

## スコープ境界

- **含む**: `ProgressDigest` 型、`WebProgressReporter`、スキャン進捗 SSE/ステータス API、ジョブ実行中の 1.0〜1.2 秒ハートビート、非同期試算（バッチ/単体）進捗配信、`server.rs` SSE 低遅延化、フロントエンドのライブアクティビティバー＆自動ポーリングフォールバック。
- **含まない（後続 PBI に委譲）**:
  - 対話型クリーナーの項目別チェック選択・確認ダイアログ承諾（`2026-12-01-03`）
  - `explore` 機能の Web 実装と探索 SSE（`2026-12-01-04`）

## 見積もり

8 SP

## 技術的考慮事項

- **依存関係**: PBI `2026-12-01-01`（ライブアクティビティバーとステップ UI の受け皿）
- **テスタビリティ**: 時間依存のハートビート・スロットリング判定は `Instant` または経過時間注入可能な純粋メソッドとして `jobs.rs` に切り出し、テストで sleep を乱用せず決定的にテストできるようにする。
- **SSE スロット上限**: `MAX_SSE_STREAMS = 4` の制約下、スキャン監視 SSE とジョブ監視 SSE が競合して 429 `too_many_streams` にならないよう、フロントエンドは不要になった SSE（`AbortController`）を即座に `abort()` し、同時に開く SSE は最大 1〜2 本に制限する（429 時は自動で 1.0 秒ポーリングへフォールバック）。

## 実装者向け注記

### 現状コードの確認
```bash
# DeepSuppressReporter と ProgressReporter の実装箇所
grep -rn "DeepSuppressReporter\|ProgressReporter" src/web/ src/progress.rs
# detect_all の実装と並列スキャン箇所
grep -rn "fn detect_all\|with_parallel_scan" src/scanner.rs src/progress.rs
# SSE 実装と MAX_SSE_STREAMS
grep -rn "stream_events\|MAX_SSE_STREAMS\|MAX_EVENTS" src/web/
```

### 実装手順（Outside-In 縦スライス順）
1. `tests/web.rs` に SSE ハートビート間隔検証テスト（3 秒以上かかるテスト用ジョブ／スキャンで `event: digest` が 2 秒以内に到達することを確認）を追加する。
2. `src/web/jobs.rs` に `ProgressDigest` 構造体と `DigestCollector`（スロットリング・`recent_items` 上限・`seq` 採番）を実装し、ソケット不要ユニットテストを追加する。
3. `src/web/api.rs` に `WebProgressReporter`（`ProgressReporter` トレイト実装）を実装し、`run_job`（および非同期プレビュー）でハートビートスレッドとともに使用する。外部コマンド中も 1.0〜1.2 秒間隔で `elapsed_secs` 付き `digest` を生成する。
4. `src/scanner.rs` に `detect_all_with_progress` を抽出し、`src/web/api.rs` の `refresh_snapshot` と `GET /api/views/scan/status`・`GET /api/views/scan/events` を接続する。
5. `src/web/server.rs` の SSE ループ間隔を 200ms にし、`stream_events` がスキャン SSE とジョブ SSE の両方を扱えるよう整理（または共通ヘルパー化）し、必ず `flush()` する。
6. `src/web/assets/`（`api.js`, `views.js`, `styles.css`, `i18n.js`）にライブアクティビティバー、非同期バッチ試算呼び出し、SSE 切断/429 時の 1.0 秒ポーリングフォールバック、「最終更新: N 秒前」表示を実装する。
7. 静的資産検査・`cargo test`・`cargo clippy --tests -- -D warnings`・`cargo fmt --check` を実行してグリーンを確認する。

### 落とし穴
- `tests/web.rs` の既存テスト（`jobs_lifecycle_with_duplicate_conflict`, `jobs_create_supported_target_still_works` 等）は `POST /api/jobs` の同期応答に `preview.freed_bytes` を期待している。非同期試算は別エンドポイント（`POST /api/jobs/preview` / `POST /api/batches`）または明示的フラグ（`async: true`）で提供し、既存契約を壊さないこと。
- スキャン用の SSE 接続が `MAX_SSE_STREAMS (4)` を消費し続けると、リロード直後や複数操作で 429 になる恐れがある。スキャン完了時 (`event: done`) にサーバー側・クライアント側双方で速やかにストリームをクローズし、`SseSlot` を解放すること。
- `WebProgressReporter` が `Mutex<JobRegistry>` を高頻度にロックしてサーバーの他リクエストをブロックしないよう、ロック保持時間は極小にし、1 秒以内の過剰な tick はロック外でスロットリングしてから `push_digest` すること。

## Definition of Done

- [ ] 全 BDD シナリオが自動テスト（E2E / 統合 / 単体 / 静的資産検査）として実装されパスする
- [ ] `cargo fmt --check` と `cargo clippy --tests -- -D warnings` が警告ゼロで通る
- [ ] `cargo test` が通る
- [ ] PBI 完了後は `.plan/archived/` へ移し一覧を更新する

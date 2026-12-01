# PBI: 対話型クリーナー・確認プロンプト・スキップ/sudo 案内の Web 完全対応

- 種別: `feat`
- 作成日: 2026-12-01
- 仕様書: [`docs/specs/web.md`](../docs/specs/web.md) (1, 2, 5, 7, 8 章)
- 前提: PBI `2026-12-01-01` および `2026-12-01-02` が完了していること

## ユーザーストーリー

ローカルの macOS 開発者として、`library-caches`・`library-logs`・`app-support`・`orphan-containers`・`ios-backup`・`ollama`・`apfs-snapshot`・`colima`・`xcode` のような「対象アイテムの選択」や「実行前の警告確認」や「権限エラー/sudo 対処」を伴うターゲットも、端末に切り替えて CLI を打ち直すことなく Web UI 上だけで完結して掃除・結果確認したい。なぜなら、現状は Web からこれらを実行しても非 TTY 判定で 0 B スキップされたり、失敗理由や `sudo` コマンドが端末の `stderr` にしか出ず、結局ターミナルを見ないと進めないからである。

## ビジネス価値

- **Web 単独完結（Terminal-Free）の実現**: 全クリーナーのうち対話プロンプトに依存していた 9 ターゲットを Web 上で実質操作可能にし、「Web では 0 B で終わるので CLI を打ち直す」という体験を根絶する。
- **安全な確認フローの維持**: `colima` の全削除確認や `xcode` 起動中警告、`apfs-snapshot` の緊急度 4 確認を「Web UI 上での明示的チェック承諾」に置き換えることで、CLI の非 TTY 安全ガードを緩めることなく操作性を両立する。
- **トラブルシュートの画面完結**: スキップされたパスごとの理由、ジョブ失敗時の安全な原因説明、および APFS スナップショット削除失敗時の `sudo` コマンドを Web UI 上に直接表示し、コピーボタンで即対処できるようにする。

## 既実装確認結果（フェーズ 0）

- `src/web/server.rs` (`215` 行) と `src/prompt.rs` (`38`–`60` 行): Web サーバー起動時に `set_prompts_disabled(true)` を設定しているため、全クリーナーで `is_interactive()` が `false` になる。
- 非 TTY でスキップ／拒否／中断となる実在サイト一覧:
  - `multi_select_or_skip` / `CleanPrompt::multi_select` 依存（7 ターゲット）:
    - `src/cleaners/library_caches.rs` (`310` 行)
    - `src/cleaners/library_logs.rs` (`321` 行)
    - `src/cleaners/app_support.rs` (`433` 行 + `343` 行 Finder open 選択 + `449` 行 `confirm_quits` 確認)
    - `src/cleaners/orphan_containers.rs` (`335` 行)
    - `src/cleaners/ios_backup.rs` (`145` 行)
    - `src/cleaners/ollama.rs` (`155` 行)
    - `src/cleaners/apfs_snapshot.rs` (`376` 行 + `408` 行 urgency 4 確認 + `316` 行 `eprint!("{}", sudo_hint(&dates))`)
  - `confirm` / `is_interactive` 依存:
    - `src/cleaners/generic.rs` (`527` 行 `colima`: `confirm_on_tty` + フォールバック全削除の非 TTY 拒否)
    - `src/cleaners/xcode.rs` (`186`–`191` 行: Xcode 起動中かつ `!is_interactive()` で即 `Aborted.` 空終了)
- `src/web/api.rs` (`664`–`750` 行):
  - `CleanResult.skipped` は件数 (`skipped.len()`) のみ返し、`SkippedEntry.path` / `SkipCause` を捨てている。
  - クリーナー失敗時は `eprintln!("[web] job {id} clean failed: {e:#}")` を `stderr` に出すだけで、Web には `"clean failed"` しか返していない。
- `src/web/mod.rs` (`613` 行 `sub_is_valid`): 現状は `hints` と `c.sub_targets()`（現在は `xcode` のみ実装）のみ検証しており、個別アイテム選択を受け取る口がない。

## BDD 受け入れシナリオ

```gherkin
Feature: 対話型クリーナー・確認プロンプト・詳細結果の Web 完結

  Scenario: 選択型クリーナーの個別アイテムを Web UI 上で選んで削除できる
    Given ホーム配下に library-caches (または ollama / ios-backup) の掃除対象アイテムが存在する
    When ユーザーが対象行を展開し、GET /api/targets/library-caches/items で取得したアイテムにチェックを入れる
    And POST /api/jobs に { target: "library-caches", items: [...], dry_run: true } を送る
    Then 非 TTY を理由に 0 B スキップされず、選択アイテム分の試算結果が返る
    And 「確認して削除を実行する」で選択アイテムのみがゴミ箱移動/削除される

  Scenario: 確認必須クリーナーは Web 上の警告チェックなしでは確定できず、承諾後のみ実行できる
    Given colima (または Xcode 起動中の xcode / urgency 4 の apfs-snapshot) の試算ジョブが作成された
    Then プレビュー応答に confirmations_required (警告IDと日本語説明) が含まれる
    When confirmed_warnings を空のまま POST /api/jobs/:id/confirm を送る
    Then 400 confirmation_required が返り削除は実行されない
    When ユーザーが Web UI の確認チェックボックスを ON にして confirmed_warnings 付きで confirm する
    Then 202 が返り、ジョブが実行される

  Scenario: スキップ詳細・エラー要約・sudo コマンド案内が端末ではなく Web 画面に出る
    Given 一部ファイルが権限不足等でスキップされた、または apfs-snapshot で管理者権限が必要になった
    When ジョブが完了する
    Then GET /api/jobs/:id の結果に skipped_details (表示パスと理由分類) および sudo_commands が含まれる
    And Web UI の結果カードにスキップ詳細と sudo コマンド + コピーボタンが表示され、端末 stderr を見ずに確認できる
```

## 受け入れ基準

### 機能・UX
- [x] `library-caches`, `library-logs`, `app-support`, `orphan-containers`, `ios-backup`, `ollama`, `apfs-snapshot`, `xcode`, `hints` について、対象行の展開 (`▸ 個別項目を選ぶ`) からサブアイテム一覧・サイズ・補足状態（起動中など）を見てチェック選択できる
- [x] 選択型クリーナーを Web から実行した際、`non-TTY skipping` で空振りせず選択項目に対して `dry_run` 試算と削除が動く
- [x] 確認が必要な対象（`colima`、`xcode` 起動中、`apfs-snapshot` 緊急度 4、`app-support` 起動中アプリ終了）はステップ②「試算を確認」カード内に明確な警告メッセージと必須チェックボックスが表示され、チェックするまで確定ボタンが押せない（API 側でも拒否される）
- [x] ジョブ完了結果カードに「解放容量」だけでなく、スキップされた項目の内訳（項目名・理由：`権限不足` / `使用中` / `ゴミ箱移動拒否` / `その他理由`）が表示される
- [x] ジョブ失敗時、端末の `stderr` を見なくても Web 上に安全な原因カテゴリと対処案内が表示される
- [x] `apfs-snapshot` 等で `sudo` が必要なケースでは、実行すべきコマンド一覧とワンクリックコピーボタンが Web 結果カード内に表示される

### Rust 設計・並行性・エラー処理
- [x] `Cleaner` トレイトまたは Web 連携用シーム（例: `CleanOptions` への非対話選択アイテム・事前承諾フラグの追加、または対象別アイテム列挙メソッド）を既存 CLI/TUI と単一情報源で設計し、ロジックを Web 側に複製しない
- [x] CLI の `--yes` / 非 TTY 安全契約（`colima` の PBI-69 無確認削除拒否、選択型クリーナーの無選択自動削除禁止）は一切変更・緩和しない。Web からのみ「Web UI 上で明示的に `items` と `confirmed_warnings` を指定した場合」に許可される
- [x] `CleanResult` / `JobView` に構造化された `skipped_details`・`error_summary`・`sudo_commands` を持たせる

### セキュリティ・プライバシー
- [x] `POST /api/jobs` の `items` は対象クリーナーが列挙した許可済みアイテム識別子／パスとの照合（allowlist 検証）を行い、任意パスの指定・パストラバーサルを `400 invalid_item` で拒否する
- [x] `error_summary` は内部スタックトレースや無関係な環境変数を露出せず、`sudo_commands` も既知フォーマット（`sudo tmutil deletelocalsnapshots <timestamp>` 検証済み形式）に限定する
- [x] 凍結モード (`--frozen`) では `GET /api/targets/:name/items`（読み取り）は許可し、`POST /api/jobs` 等変更系は引き続き `409 frozen_mode` で拒否する

### アーキテクチャ・配布・ゲート
- [x] `cargo fmt --check`、`cargo clippy --tests -- -D warnings`、`cargo test` がパスする

## テスト戦略（t_wada スタイル）

### E2E テスト（`tests/web.rs`）
- 仮 HOME に `library-caches` / `ollama` 等のダミーキャッシュを配置し、`GET /api/targets/<name>/items` → `POST /api/jobs { items, dry_run: true }` → `confirm` で非 TTY スキップにならず実バイト解放されることを検証
- `confirmations_required` が返るケースで `confirmed_warnings` なしの `confirm` が `400` で拒否され、承諾付き `confirm` のみ `202` で通ることを検証
- 権限エラー模擬や失敗ジョブで `skipped_details` / `error_summary` が API から返ることを検証

### 統合テスト
- `CleanOptions`（または専用実行パラメータ）経由で CLI `--yes` 経路が従来どおり選択型クリーナーや `colima` フォールバックを拒否し続けること（回帰防止ピンテスト）

### 単体テスト（ソケット不要）
- 許可リスト検証: `items` に不正なパス（`../etc` や未列挙アイテム）を渡したときに `400` で拒否されるテスト
- `SkipCause` → `SkippedDetail` 変換と `sudo_hint` 抽出の純粋関数テスト
- `--frozen` 時の `GET /api/targets/:name/items` 許可・`POST /api/jobs` 拒否テスト

## 実装アプローチ

- **Outside-In**: まず `tests/web.rs` に選択型アイテム取得→選択削除 E2E と、未承諾 `confirm` 拒否 E2E を追加（Red）。次に `Cleaner` / `CleanOptions` の項目列挙＆事前選択シームと許可リスト検証ユニットテスト（Red → Green）、最後に `api.rs` とフロントエンド（項目展開チェックボックス・確認承諾 UI・結果詳細カード）を実装する（Green → Refactor）。

## スコープ境界

- **含む**: 選択型 7 ターゲット + `xcode` / `hints` の項目列挙と個別選択削除、確認必須クリーナーの Web 上承諾フロー、`skipped_details` / `error_summary` / `sudo_commands` の API ＆ UI 表示。
- **含まない**:
  - Web UI から自動的に `sudo` パスワードを入力・昇格実行する機能（セキュリティ上、macOS ローカルツールから特権昇格を代行せず、検証済みコマンドの提示＋コピーとする）
  - 管理外ディレクトリの探索＆掃除（`2026-12-01-04`）

## 見積もり

13 SP

## 技術的考慮事項

- **依存関係**: PBI `2026-12-01-01`（ステップ②確認カード・結果カード）、PBI `2026-12-01-02`（ジョブ実行進捗ダイジェスト）
- **テスタビリティ**: `apfs-snapshot` や `xcode` 起動確認、`colima` 確認は実プロセスに依存しないよう `CommandRunner` モックおよびテスト用クリーナー／オプションフラグで単体・統合テスト可能にする。
- **既存回帰ピンへの配慮**: `src/cleaners/generic.rs`・`src/cleaners/app_support.rs`・`src/cleaners/orphan_containers.rs` 等には、確認プロンプトや `multi_select` の存在をソースピンで検証するテストがある。既存の `PromptPort` 契約は温存し、`CleanOptions` 側の事前選択（Web 指定時のみ有効）で分岐させると既存ソースピンと衝突しない。

## 実装者向け注記

### 現状コードの確認
```bash
# 対話プロンプト呼び出し箇所とソースピンテスト
grep -rn "multi_select_or_skip\|confirm_on_tty\|is_interactive\|sudo_hint" src/cleaners/ src/prompt.rs
# JobResult / CleanResult / SkippedEntry の定義と Web 側利用
grep -rn "SkippedEntry\|SkipCause\|CleanResult\|run_job" src/cleaner.rs src/web/
```

### 実装手順（Outside-In 縦スライス順）
1. `tests/web.rs` に選択型ターゲットの項目取得＆選択クリーン E2E、確認未承諾時 400 拒否テストを追加する。
2. `src/cleaner.rs` と各対象クリーナー（`library_caches`, `library_logs`, `app_support`, `orphan_containers`, `ios_backup`, `ollama`, `apfs_snapshot`, `xcode`, `generic`）に「事前選択アイテム列挙」および「Web 事前承諾付き実行シーム（CLI `--yes` では常に無効）」を追加し、既存の非 TTY 回帰ピンテストが全緑のまま通ることを確認する。
3. `src/web/api.rs` に `GET /api/targets/:name/items`、`POST /api/jobs` の `items` 許可リスト検証＆`confirmations_required` 抽出、`POST /api/jobs/:id/confirm` の `confirmed_warnings` 検証を実装する。
4. `src/web/jobs.rs` と `src/web/api.rs` の `run_job` を拡張し、`skipped_details`、`error_summary`、`sudo_commands` を `JobView` に載せる。
5. `src/web/assets/`（`views.js`, `i18n.js`, `styles.css`）で、ターゲット行の個別項目展開チェックボックス、ステップ②の必須確認チェックボックス、ステップ③のスキップ詳細／エラー説明／`sudo` コマンドコピー UI を実装する。
6. `cargo test`・`cargo clippy --tests -- -D warnings`・`cargo fmt --check` を通す。

### 落とし穴
- `generic.rs` や `apfs_snapshot.rs` などの既存ソースピンテスト（`#[test] fn ...` 内で `include_str!` して `confirm_on_tty` や `multi_select` 文字列を検査しているテスト）を壊さないよう、既存の対話パスは削らず、`opts` 経由で Web 事前指定がある場合の分岐を明示的に追加すること。
- `app-support` の `clean()` は選択項目に対して実行中アプリの終了 (`osascript`) を行う場合がある。プレビュー段階で該当アプリが稼働中かを `confirmations_required` に含め、ユーザーが Web 上で終了を承諾してから実行すること。
- `apfs-snapshot` の `sudo_hint` は現在 `eprint!` で直接 `stderr` に書かれている。純粋関数でスナップショット日時リストを戻り値または `SkippedEntry` として返せる形にし、Web と CLI が同じヒントを共有するようにすること。

## Definition of Done

- [x] 全 BDD シナリオが自動テスト（E2E / 統合 / 単体）として実装されパスする
- [x] CLI `--yes` 等の既存安全テスト・ソースピンテストがすべてパスする
- [x] `cargo fmt --check` と `cargo clippy --tests -- -D warnings` が警告ゼロで通る
- [x] `cargo test` が通る
- [x] PBI 完了後は `.plan/archived/` へ移し一覧を更新する

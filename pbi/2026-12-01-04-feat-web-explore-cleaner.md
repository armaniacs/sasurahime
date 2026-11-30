# PBI: 管理外ディレクトリ探索（explore）と安全削除の Web UI 完結

- 種別: `feat`
- 作成日: 2026-12-01
- 仕様書: [`docs/specs/web.md`](../docs/specs/web.md) (1, 2, 5, 7, 8 章)
- 前提: PBI `2026-12-01-01` および `2026-12-01-02` が完了していること

## ユーザーストーリー

ローカルの macOS 開発者として、通常のクリーナー一覧に載らない巨大な管理外ディレクトリ（例: 謎のキャッシュや古いワークスペース）も、端末で `sasurahime explore` を叩くことなく Web UI の「探索」タブからスキャン・識別（管理対象か管理対象外か）・Finder 表示・安全なゴミ箱移動まで完結したい。また、探索スキャン中も 2 秒以上画面が止まらず、どこを調査中かのダイジェストが見えてほしい。

## ビジネス価値

- **`sasurahime explore` の完全 Web 化**: これまで静的な対応表（`MANAGED_PATTERNS`）の閲覧しかできなかった「探索」タブを実用化し、CLI と同等のディスク肥大化調査・掃除をブラウザ上で完結させる。
- **管理対象との迷わない接続**: 探索で見つかったディレクトリが既存クリーナーの管理対象（例: `~/.gradle` や `~/Library/Developer/Xcode/DerivedData`）である場合は、誤って丸ごと消さずに該当ターゲットの掃除導線へ案内する。
- **一貫した安全性と進捗体験**: `safety.rs` / `trash.rs` を再利用した安全削除と 2 秒以内の進捗ダイジェスト出力を探索機能にも適用する。

## 既実装確認結果（フェーズ 0）

- `src/explorer.rs` (630 行):
  - `MANAGED_PATTERNS` テーブルに加え、ホーム配下等の第 1 階層ディレクトリを走査して `ExploreEntry { path, size, managed_by }` を生成するロジックが実装済み。
  - 削除・Finder 表示 (`open`) は `dialoguer::{Confirm, MultiSelect}` に直結しているため、CLI 専用になっている。
- `src/web/api.rs` (`516`–`524` 行): `GET /api/views/explore-map` が `MANAGED_PATTERNS` の静的リストを返すのみで、実際のディレクトリ走査・削除エンドポイントが存在しない。
- `src/web/assets/views.js` (`1151`–`1169` 行): `renderExplore()` は `path_pattern` と `clean_target` の表を描画するのみ。
- `src/safety.rs`: `is_safe_delete_target` / `symlink_scope` 等の削除安全ガードがすでに単体テスト済みで存在する。

## BDD 受け入れシナリオ

```gherkin
Feature: 管理外ディレクトリの探索と安全削除の Web 完結

  Scenario: 探索スキャンを実行し、2秒以内のダイジェスト更新後にサイズ順結果が表示される
    Given ユーザーの仮 HOME 配下に管理対象ディレクトリと管理対象外の大容量ディレクトリが存在する
    When ユーザーが「探索」タブで「ホーム配下を探索する」を押す
    Then POST /api/explore/scan が 202 を返し、GET /api/explore/events から 2 秒未満の間隔で探索ダイジェスト (調査中ディレクトリ名・経過秒数) が届く
    And 完了後、GET /api/explore/results にサイズ降順の一覧が表示され、管理対象には「対応ターゲット」、管理対象外には「未管理」バッジが付く

  Scenario: 管理対象外ディレクトリをプレビュー後に安全にゴミ箱へ移動できる
    Given 探索結果に管理対象外のディレクトリが存在する
    When ユーザーがそのディレクトリを選択して「試算して削除」を押す
    Then dry_run プレビューが対象パスと解放予定容量を表示する
    When ユーザーが確認して確定を押す
    Then safety.rs と trash.rs を経由してゴミ箱へ移動され、探索結果と履歴に反映される

  Scenario: 保護されたパスや凍結モードでは安全に拒否される
    Given --frozen モードで起動している、または許可範囲外のシステムパスが指定された
    When POST /api/explore/clean を送信する
    Then --frozen 時は 409 frozen_mode、不正パス時は 400 unsafe_path (または not_found) が返りファイルは変更されない
```

## 受け入れ基準

### 機能・UX
- [ ] 「探索」タブ上部に探索対象ルート選択（例: `ホーム (~)` / `~/Library` / `~/Library/Caches` 等、許可済みプリセット）と `[探索を開始する]` ボタンを配置する
- [ ] 探索スキャン中、2 秒以上更新が止まらないよう `GET /api/explore/events`（＋フォールバック `GET /api/explore/results` ステータス）で「探索中: `<dir>` (N 件目・発見合計 X GiB・経過 Ts)」のダイジェストを表示する
- [ ] 探索結果テーブルで、`MANAGED_PATTERNS` に一致する行には対応ターゲット名バッジと `[スキャンタブで開く]` 導線を出し、管理対象外の行には `[Finderで開く]` とチェック選択（プレビュー → 確認してゴミ箱へ移動）を提供する
- [ ] 既存の静的 `MANAGED_PATTERNS` 対応表は折りたたみ／補助セクションとして残し、初心者にも「何が自動管理されているか」が分かるようにする

### Rust 設計・並行性・エラー処理
- [ ] `src/explorer.rs` の探索走査関数（`ExploreEntry` 生成）を進捗コールバック対応で抽出し、CLI `explore` と Web `/api/explore/*` で同一ロジックを共有する（二重実装禁止）
- [ ] 重複探索の同時起動は `409 already_running` で拒否し、探索中の別タブ読み取りはワーカープールをブロックしない
- [ ] 削除実行時は `history::append_history` 等既存記録契約との整合性を保つ

### セキュリティ・プライバシー
- [ ] `POST /api/explore/scan` / `clean` / `reveal` の対象パスは、直近の探索結果に列挙された、かつ `safety::is_safe_delete_target` を満たすホーム配下パスのみに限定する（任意パス指定や `..` トラバーサル・`~/` 自身や `/System` 等保護対象は `400` で厳格に拒否）
- [ ] `--frozen` モードでは探索スキャン（読み取り）は許可し、削除（`POST /api/explore/clean`）は `409 frozen_mode` で拒否する
- [ ] `POST /api/explore/reveal`（Finder 表示）も探索済みホーム配下パスの許可リスト検証を通した上で、`CommandRunner` 経由で `open -R` を呼ぶ（テスト時はモック可能にする）

### アーキテクチャ・配布・ゲート
- [ ] `cargo fmt --check`、`cargo clippy --tests -- -D warnings`、`cargo test` がパスする

## テスト戦略（t_wada スタイル）

### E2E テスト（`tests/web.rs`）
- 仮 HOME に大きいディレクトリと管理対象ディレクトリを作成し、`POST /api/explore/scan` → `GET /api/explore/events`（`digest` と `done` 受信）→ `GET /api/explore/results`（サイズ順＆`managed_by` 判定）→ `POST /api/explore/clean`（`dry_run: true` → `confirm`）の一連フローを検証
- `--frozen` 時に `POST /api/explore/scan` は通り `POST /api/explore/clean` は `409` になることを検証

### 統合テスト
- 探索中の SSE ストリームで 1.5 秒以内のダイジェスト更新とサーバー停止時の 1 秒以内終了を検証
- `POST /api/explore/reveal` が注入された `CommandRunner` モックに `open -R <path>` を渡すことを検証（実 Finder を起動しない）

### 単体テスト（ソケット不要）
- 探索クリーン許可リスト検証: 未探索パス・ホーム外パス・`/`・`$HOME` 本体の拒否テスト
- `explorer.rs`: 進捗付き走査ヘルパーの `ExploreEntry` 正確性テスト

## 実装アプローチ

- **Outside-In**: まず `tests/web.rs` に探索スキャン→結果取得→安全削除 E2E テストを追加（Red）。次に `explorer.rs` の純粋走査ロジック抽出と `api.rs` のパス安全検証ユニットテスト（Red → Green）、最後に SSE 配信と「探索」タブ UI を実装する（Green → Refactor）。

## スコープ境界

- **含む**: プリセット配下の非同期探索スキャン、探索ダイジェスト SSE（2 秒以内更新）、管理対象/対象外区分表示、管理対象外ディレクトリのプレビュー→ゴミ箱移動、Finder 表示、`--frozen` ガード。
- **含まない**: 任意テキスト入力によるホーム外ファイルシステム走査（安全境界のためホーム配下の探索済み結果のみを扱う）。

## 見積もり

8 SP

## 技術的考慮事項

- **依存関係**: PBI `2026-12-01-01`（導線基盤）、PBI `2026-12-01-02`（`ProgressDigest` と SSE 配信基盤）
- **テスタビリティ**: `WebDeps`（または新規フィールド `explore_runner` / 既存 `hint_runner` の拡張）で `open -R` 用の `CommandRunner` を注入できるようにし、テスト中に macOS Finder が開かないようにする。
- **削除モード整合**: `main.rs` の `WebDeps::clean_by_name` と同様に、`explore/clean` も `fresh_config` の `trash_mode` を参照してゴミ箱移動／完全削除のモードを一致させる。

## 実装者向け注記

### 現状コードの確認
```bash
# explorer.rs の走査・削除・open 実装
grep -rn "ExploreEntry\|MANAGED_PATTERNS\|open" src/explorer.rs
# Web 側の explore-map エンドポイントと UI
grep -rn "explore-map\|renderExplore" src/web/
# safety.rs の安全ガード関数
grep -rn "pub fn " src/safety.rs
```

### 実装手順（Outside-In 縦スライス順）
1. `tests/web.rs` に探索スキャン→結果→安全削除および不正パス拒否・`--frozen` 拒否の E2E テストを追加する。
2. `src/explorer.rs` から UI/dialoguer 非依存のディレクトリ走査関数（進捗コールバック付きで `ExploreEntry` を返す）を抽出し、既存 CLI `explore` と共有する。
3. `src/web/api.rs` / `src/web/jobs.rs` / `src/web/server.rs` に探索状態管理とエンドポイント（`POST /api/explore/scan`, `GET /api/explore/events`, `GET /api/explore/results`, `POST /api/explore/clean`, `POST /api/explore/reveal`）を実装する。`ProgressDigest` 基盤（PBI 02）をそのまま流用して 1.2 秒以内のダイジェスト更新を行う。
4. `POST /api/explore/clean` で `safety::is_safe_delete_target` と直近探索結果の許可リストを二重検証し、`trash.rs` 経由で `dry_run` 試算と確定削除を行う。
5. `src/web/assets/`（`views.js`, `i18n.js`, `styles.css`）の「探索」タブに、プリセット選択・探索開始ボタン・ダイジェスト進捗表示・結果テーブル（管理対象バッジ＋誘導／管理対象外プレビュー削除・Finder 表示）を実装する。
6. `cargo test`・`cargo clippy --tests -- -D warnings`・`cargo fmt --check` を通す。

### 落とし穴
- `explorer::MANAGED_PATTERNS` の全要素が `"~/"` 接頭辞を持つことは既存テストでピン留めされているため、パターン定義自体は変更しないこと。
- 探索削除時に `trash_mode = true` でゴミ箱移動するテストを macOS サンドボックス内で走らせる場合、TCC 拒否に注意する（`tests/web.rs` の `setup_home()` が `trash_mode = false` を書いている既存パターンに倣う）。
- `POST /api/explore/clean` でも PBI 02 のルールに従い、削除実行中に 2 秒以上無更新にならないよう `WebProgressReporter` + ハートビートを使うこと。

## Definition of Done

- [ ] 全 BDD シナリオが自動テスト（E2E / 統合 / 単体）として実装されパスする
- [ ] `cargo fmt --check` と `cargo clippy --tests -- -D warnings` が警告ゼロで通る
- [ ] `cargo test` が通る
- [ ] PBI 完了後は `.plan/archived/` へ移し一覧を更新する

# PBI: views.js の関心別分割と監視ライフサイクル統合（C6）

round 12 バックログ（`pbi/2026-12-03-00-backlog-holistic-round12.md`）の候補 C6。

## 概要・位置づけ

- 種別: refactor
- 規模: M〜L（3 SP）
- 優先度: round 12 実行順 4 位（Batch 1 並列・担当ファイル `src/web/assets/*` + `src/web/server.rs` + `src/web/assets.rs`）
- RICE: 1.1（Reach 4 / Impact 1 / Confidence 0.8 / Effort 3 SP）
  - 根拠: 監視仕様変更（poll 間隔・再接続）が 5〜9 箇所に飛び火する状態の解消
  - Confidence 0.8 の理由: 分割境界と統合 abstraction の設計判断が残る
- 依存: なし（担当ファイルが他 PBI と排他のため、Batch 1 の並列実行可）

## ユーザーストーリー

Web UI を直す開発者として、SSE/ポーリング監視のライフサイクル（タイマー・settle・SSE 失敗時の poll フォールバック）が 1 ファクトリになっていてほしい。なぜなら、監視は 5 系統あり、手書きライフサイクルの並走は片方だけ直って別が壊れる事故を生むから。

## ビジネス価値

- 監視仕様の変更点（poll 間隔・再接続・settle 条件）の修正が 1 箇所で完結し、5〜9 箇所への飛び火修正がなくなる
- 4240 行の単一 JS ファイルが関心別に分割され、Web UI 変更時の影響範囲とレビュー差分が小さくなる
- サーバ側の同型 SSE ループ統合により、Job/Batch・Scan/Explore で片側だけ挙動が変わる事故を防ぐ
- 測定: 5 系統の個別 timer/settle 変数の消滅、`tests/web.rs` 無修正 green、分割後ファイルの行数

## 背景（着手時点の実測）

- `src/web/assets/views.js` は 4240 行・モジュール変数約 60 個（`:46-108` に状態塊）で、gate/tabs/activity/scan/wizard(3-step)/explore/config/history が同居している
- 監視 5 系統が個別の状態とライフサイクルを持つ:
  - scan: `views.js:46-49`（`scanPollTimer` / `scanEventCtrl` / `latestScanDigest` / `scanWatchToken`）+ `ensureScanWatch:671` + `stopScanWatch:612`
  - preview: `views.js:51-55` + `stopPreviewWatch:1787`
  - job: `views.js:57-59` + `watchJobUntilDone:2165-2290` + `stopJobWatch:2793`
  - explore: `views.js:62-75` + `ensureExploreWatch:3357` + `stopExploreWatch:3152` + `stopExploreCleanPoll:3168`
  - activity ticker: `views.js:77-88` + `293-469`
- `watchJobUntilDone`（`views.js:2165-2290`）が代表パターン: Promise + `settled` フラグ + `finish` + `activeJobSettle` + `schedulePoll`（1000ms `setTimeout`）+ `checkJobStatus` + `fallbackToPoll`（`eventCtrl` abort）+ `subscribeEvents`
- サーバ側も同型 poll ループが 4 つ: `src/web/server.rs` の `stream_events` で、Job（`:130-159`）と Batch（`:161-183`）はほぼ同一、Scan（`:185-253`）と Explore（`:255-330`）も同型（`SSE_POLL_INTERVAL` sleep + stop flag + terminal 判定 + tail flush）。差分は registry（`state.jobs` / `state.batches` 等）と terminal 判定条件のみ
- SSE の WHY コメント（`server.rs:131-134`、snapshot body ではなくログを index 0 から event-count cursor で replay する契約）は統合時に移設先へ保持すること
- 制約（プロジェクトの設計意図・必ず守る）: **ビルドレス** — バンドラなしの vanilla ES modules（`import` 文で分割可能）。資産は `src/web/assets.rs` の `ASSET_TABLE`（`:21`）に埋め込み表として登録されており（SSOT）、**新規 JS ファイルは必ず `ASSET_TABLE` へ登録**
- JS にはテストランナーが存在しない（Rust 側 `tests/web.rs` がエンドポイントを pin）。フロントの検証は慎重な byte-identical 移設 + `node --check`（node があれば）+ Rust web テスト green + 手動確認項目の明示で行う

## スコープ（この PBI）

- `views.js` を関心別 ES module に分割（例: `gate.js`、`activity.js`、`scanView.js`、`wizard.js`、`exploreView.js`、`configView.js`、`watch.js`（共通ライフサイクル）— 具体ファイル名は実装判断。**新規ファイルは必ず `ASSET_TABLE` へ登録**）
- 監視 5 系統（scan / preview / job / explore / activity ticker）を 1 ファクトリ（timer / settle / fallback-poll / abort の 1 所有者）に統合
- サーバ側 `stream_events` の Job/Batch ループ統合と Scan/Explore ループ統合（registry 差分と terminal 判定差分を abstraction で吸収。WHY コメントは移設先に保持）
- 挙動不変: DOM 構造・イベント列・i18n キー・API 呼び出しは byte 等価

## スコープ外

- 挙動変更・UI デザイン変更・i18n キーの追加/削除
- バンドラの導入、npm 等の新依存の追加
- JS テストランナーの新規導入（本 PBI では Rust web テスト pin + 静的検証 + 手動確認で担保する）

## BDD受け入れシナリオ

```gherkin
Scenario: ジョブ監視は統合ファクトリ経由でも従来同一に動く
  Given 監視ライフサイクルが 1 ファクトリに統合されている
  And tests/web.rs のエンドポイント pin テストが全て green である
  When ジョブ監視の 3 経路（SSE 正常系 / SSE 切断後の poll フォールバック / 完了時の settle）を確認する
  Then 各経路は統合ファクトリ経由で従来と同一のイベント列・タイミングで動く
  And コード構造上、timer / settle / fallback-poll / abort の所有者が 1 つになっている

Scenario: scan 監視の停止と再開で二重タイマーが発生しない
  Given scan 監視が動作している
  When stopScanWatch を呼んでから ensureScanWatch を呼ぶ（往復させる）
  Then ファクトリが管理する timer / ctrl は 1 つだけ存在する
  And 既存の scanPollTimer / scanEventCtrl / scanWatchToken に相当する個別変数は残っていない

Scenario: 新しい ES module ファイルがブラウザから取得できる
  Given views.js の分割で新しい JS ファイルが作成されている
  When 新規ファイルが src/web/assets.rs の ASSET_TABLE に登録され、ブラウザから当該パスを取得する
  Then サーバが正しい MIME で当該ファイルを配信する
  And server の asset 配信テストが green である
```

## 受け入れ基準

- [x] `views.js` が関心別に分割され、単一ファイルの行数が概ね 1/3 以下になる（目安・機能維持が主目的）
- [x] 監視ライフサイクルが 1 ファクトリに統合され、5 系統の個別 timer/settle 変数が消える
- [x] `stream_events` の同型ループが統合され（Job/Batch・Scan/Explore）、WHY コメント（`server.rs:131-134` の replay 契約）が移設先に保持される
- [x] 新規 asset は `ASSET_TABLE`（SSOT）に登録済み
- [x] `tests/web.rs` が無修正で green
- [x] `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test` 全緑
- [ ] 手動確認項目（ブラウザでの各タブ・監視表示）を本 PBI の「ユーザー作業」セクションで明記し、実施結果を記録する（明記は完了。実施はユーザー作業として round 12 クローズ時点で未実施）

## テスト戦略（t_wadaスタイル）

JS にテストランナーが存在しないため、本 PBI は「既存 pin テストを Green 維持する固定点」として使うリファクタリング主導で進める。

### E2E/パリティ pin テスト（Rust）
- `tests/web.rs`（エンドポイント pin）を parity pin として、着手前に全 green を確認
- 以後のすべての段階（JS 分割・ファクトリ統合・server ループ統合）で無修正 green を維持する

### 統合テスト
- 新規 ES module ファイルの `ASSET_TABLE` 登録と asset 配信の確認（server の asset 配信テスト）
- watch ファクトリは 1 系統（job）から段階適用し、系統を移すたびに `tests/web.rs` green を確認

### 単体/静的検証
- JS 分割は `import` 解決の確認 + `node --check`（node があれば）
- byte-identical 移設の目視 diff（移設 diff とロジック変更の diff を混ぜない）
- 個別 timer/settle 変数の残骸がないか grep で確認

### 手動確認
- 「ユーザー作業」セクションの項目をブラウザで実施し、結果を記録

## 実装アプローチ

- **Outside-In**: まず `tests/web.rs` の全 green（parity pin）を固定してから内部構造のリファクタリングに入る
- **Red-Green-Refactor**: JS にテストランナーがないため、Red は作らず pin テスト Green 維持を契約に Refactor を回す
- 段階順:
  1. `tests/web.rs` 全 green を確認（pin 固定）
  2. `views.js` を関心別 ES module へ byte-identical 移設で分割（新規ファイルは `ASSET_TABLE` 登録 → asset 配信テスト確認）
  3. watch ファクトリを 1 系統（job）に段階適用 → 各段で `tests/web.rs` green + `node --check` → 残り 4 系統へ展開
  4. `server.rs` `stream_events` の Job/Batch 統合 → Scan/Explore 統合（WHY コメント保持）
  5. 旧 timer/settle 変数の削除と残骸確認、最終の全テスト・lint・fmt

## 見積もり

3 SP（M〜L。要チームでの見積もり。分割境界の設計判断で +1 の可能性）

## 技術的考慮事項

- 依存関係: なし（Batch 1 の他 PBI と担当ファイル排他: `src/web/assets/*` + `src/web/server.rs` + `src/web/assets.rs`）
- テスタビリティ: JS テストランナーなし。Rust 側 `tests/web.rs` がエンドポイント pin として parity を担保する
- 非機能要件: 挙動不変（DOM 構造・イベント列・i18n キー・API 呼び出しは byte 等価）。ビルドレス維持（バンドラ・新依存を足さない）

## 実装者向け注記

### 現状コードの確認（着手前に必ず実行）

```bash
cargo test
wc -l src/web/assets/views.js                        # 4240 行のはず
grep -n "scanPollTimer\|scanEventCtrl\|latestScanDigest\|scanWatchToken" src/web/assets/views.js
grep -n "ensureScanWatch\|stopScanWatch\|stopPreviewWatch\|watchJobUntilDone\|stopJobWatch\|ensureExploreWatch\|stopExploreWatch\|stopExploreCleanPoll" src/web/assets/views.js
sed -n '117,330p' src/web/server.rs                  # stream_events の 4 ループと WHY コメント
grep -n "ASSET_TABLE" src/web/assets.rs
ls .plan/archived/ | grep -iE "web|views|watch"      # 重複実装の確認
```

### 実装手順

1. `tests/web.rs` を含む `cargo test` 全 green を確認する（pin 固定。ここで落ちていたら着手しない）
2. `views.js` を関心別（gate / activity / scan / wizard / explore / config / history / watch 等）へ byte-identical 移設で分割する。新規 JS ファイルは作成直後に `ASSET_TABLE` へ登録し、asset 配信テストで取得できることを確認する
3. watch ファクトリ（仮称 `watch.js`）に timer / settle / fallback-poll / abort の 1 所有者を実装し、まず job 系（`watchJobUntilDone`）へ適用。各段で `tests/web.rs` green + `node --check` を確認してから残り 4 系統（preview / scan / explore / activity ticker）へ展開する
4. `server.rs` `stream_events` の Job/Batch ループを統合し、次に Scan/Explore ループを統合する。registry 差分と terminal 判定差分は abstraction で吸収し、WHY コメント（`:131-134`）を移設先に保持する
5. 旧 timer/settle 変数（`scanPollTimer` 等 5 系統分）を削除し、grep で残骸がないことを確認する
6. `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test` を通す
7. 「ユーザー作業」の手動確認を実施し、結果を記録する

### 落とし穴

- 新規 JS ファイルの `ASSET_TABLE` 登録忘れ → 404 になり画面が静かに壊れる。分割の都度 asset 配信テストで確認する
- scan 系の stop→ensure 往復で二重タイマーが残る（`scanPollTimer` / `scanEventCtrl` / `scanWatchToken` の所有権をファクトリへ完全に移すこと）
- `fallbackToPoll` 時の `eventCtrl` abort を忘れると SSE と poll の二重購読になる
- `server.rs` 統合時に WHY コメント（replay 契約）を消さない。Job/Batch で terminal 判定が違う（done/cancelled/preview 対 ready/error）点も潰さない
- byte-identical 移設の diff にロジック変更が混入するとレビュー不能になる。移設とロジック変更の diff は分けて出す
- 「ついでに」i18n キーやイベント列を整理しない（挙動不変の境界を越える）

## ユーザー作業（手動確認項目）

実装完了後にブラウザで確認し、結果をこの PBI に記録する。

- [ ] gate 表示と各タブ（activity / scan / wizard(3-step) / explore / config / history）を開き、表示と操作が従来どおり
- [ ] scan 実行中に監視表示が更新され続け、stop→再開の往復でも二重タイマー・二重更新が発生しない
- [ ] ジョブ実行中に SSE を切断（ネットワーク断を模擬）しても poll フォールバックで進行表示が継続し、完了時に settle する
- [ ] preview / explore / activity ticker の監視が従来どおり動き、停止時に裏で poll が残らない
- [ ] 画面の DOM 構造・見た目・i18n 表示が従来と同一

## 制約

- git 操作禁止（本 PBI の作成・実装ではファイルの作成・編集のみで行い、git 操作を行わない）
- ビルドレス維持（バンドラ・新依存を足さない）
- 挙動不変（DOM 構造・イベント列・i18n キー・API 呼び出しは byte 等価）

## Definition of Done

- [x] `views.js` の関心別分割完了（単一ファイル概ね 1/3 以下）
- [x] 監視ライフサイクルの 1 ファクトリ統合完了（5 系統の個別 timer/settle 変数が消滅）
- [x] `server.rs` ループ統合完了（Job/Batch・Scan/Explore、WHY コメント保持）
- [x] 新規 asset の `ASSET_TABLE` 登録完了
- [x] `tests/web.rs` 無修正で green、`cargo test` / `cargo clippy --tests -- -D warnings` / `cargo fmt --check` 全緑
- [x] コードレビュー完了
- [ ] 手動確認項目の明示と実施記録（明示は完了・実施はユーザー作業として未実施。上記「ユーザー作業」参照）
- [x] リファクタリング完了

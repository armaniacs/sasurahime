# PBI: 接続中ブラウザの 409 経路を UI で完成させる (メッセージ・select-all・終了時バッジ)

## ユーザーストーリー
Web UI ユーザーとして、接続中ブラウザに起因する削除拒否を分かりやすいメッセージで知りたい。なぜなら誤解なく次の一手 (行を外す / 別ブラウザで開く) を選べるから。

## ビジネス価値
- 機能の約束 (仕様 3 節「UI は『このページを表示しているブラウザのため削除できません』と表示する」) が、409 に到達する唯一の UI 経路 (ドロワーの「すべて選択」) でも守られる。
- 実行不能なバッチ (409 になる要求) を UI が送らないので、ユーザーの手戻りが消える。
- 測定: 409 到達時に汎用エラーではなく専用文言が出ること、select-all 後の送信 payload に接続中ファミリーの id が含まれないことで確認。

## 背景と現状 (コードレビュー発見 1, 2, 7)
- サーバ側の 409 `serving_browser` は実装済み (feat/web-self-browser-skip, 405ee88..4dd438e)。
- 通常操作では対象行のチェックボックスが disabled のため 409 に到達しない。ただしドロワーの「すべて選択」は disabled 行の id もチェックして送る (views.js の itemCheckboxes 全件ループ、frozen 行と同じ既存パターン)。
- そのため 409 が UI から到達可能だが、views.js のエラーコード分岐 (unauthorized / frozen 等、views.js:488 付近) に `serving_browser` がなく汎用エラー文になる。
- 併せて、サーバー終了後の画面で「接続中: Brave」バッジが残留する (showShutdownDone がバッジを触らない)。

## BDD受け入れシナリオ

```gherkin
Scenario: select-all で接続中ブラウザの行が選ばれても送信されない
  Given Brave でページを表示し、library-caches のドロワーに Brave の行 (disabled 付き) がある
  When 「すべて選択」を押して候補のプレビューへ進む
  Then 送信する items に Brave の id は含まれない
  And バッチ作成は 409 にならず成立する

Scenario: 接続中ブラウザに起因する 409 は専用文言で説明される
  Given 古い画面状態や直接操作により送信 payload に接続中ブラウザの対象が含まれる
  When バッチ作成が 409 serving_browser で拒否される
  Then UI は「このページを表示しているブラウザのため削除できません」を表示する
  And エラーでゲート画面や全画面の再読み込みに飛ばされない

Scenario: 終了画面にバッジを残さない
  Given ヘッダに「接続中: Brave」バッジが表示されている
  When サーバーを終了して終了完了画面を出す
  Then バッジは非表示になる
```

## 受け入れ基準
- [ ] views.js のエラーコード分岐に `serving_browser` が追加され、i18n の専用文言 (新キー、例: servingBrowserDenied) を表示する
- [ ] select-all は disabled のチェックボックス (接続中ファミリー行) の id を selectionState に加えない
- [ ] showShutdownDone 実行後に serving-browser-badge が badge-hidden になる
- [ ] i18n.js に新キーが存在し、assets.rs の静的資産検査に追加する
- [ ] `cargo fmt --check` / `cargo clippy --tests -- -D warnings` / `cargo test` 全グリーン
- [ ] 手動検証: Brave で select-all を使い 409 が出ないこと、文言が出る経路 (開発者ツールで 409 を再現) を確認

## テスト戦略 (t_wadaスタイル)

### E2Eテスト
- 既存の TCP E2E (batches_reject_the_serving_browsers_app_over_tcp) が 409 契約を pin 済み。追加はしない (UI 挙動はこのレイヤーで観測できない)

### 統合テスト
- assets.rs 静的検査: i18n の新キー、views.js の `serving_browser` 分岐、select-all の disabled 除外ロジックの存在

### 単体テスト
- JS テスト基盤なしの方針を維持 (リポジトリ規約)。振る舞いは静的検査 + 手動検証で担保

## 実装アプローチ
- **Outside-In**: 静的資産検査 (赤) を先に足し、JS 実装で緑にする
- **Red-Green-Refactor**: 各編集後に `cargo test --lib assets`
- 手動検証を最後の受け入れステップに置く

## 見積もり
2 SP

## 技術的考慮事項
- 依存関係: feat/web-self-browser-skip (405ee88..4dd438e) のマージ後に行う
- テスタビリティ: サーバ側は既存テストで pin済み。本 PBI はフロント資産検査と手動検証
- 非機能要件: JS 追加はビルドなし ES Modules の範囲、表示文字列は i18n.js のみ

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -rn "serving_browser" src/web/assets/
grep -n "itemCheckboxes" src/web/assets/views.js
grep -n "serving-browser-badge" src/web/assets/
```
2026-12-01 時点で未実装を確認済み (assets に serving_browser は app.js:79 の fetch のみ)。エラーコード分岐の既存例は views.js:488 付近 (`err.code === "frozen" || err.code === "frozen_mode"`)。

### 実装手順
1. i18n.js に `servingBrowserDenied: "このページを表示しているブラウザのため削除できません"` を追加 (servingBrowserSkip と同じ文言でよいか検討してから決める)
2. views.js のエラーコード分岐に `serving_browser` を追加し、専用文言を表示する (バッチ作成と preview 両方のエラー経路を確認)
3. select-all のループで `cb.disabled` の項目をスキップし、selectionState にも加えない
4. showShutdownDone で serving-browser-badge に badge-hidden を付け textContent を空にする
5. assets.rs の静的資産検査に新キーと分岐の存在アサートを追加
6. `cargo test` / `cargo fmt --check` / `cargo clippy --tests -- -D warnings`
7. 手動検証 (Brave 実機)

### 落とし穴
- `req()` が投げる Error の code プロパティがサーバの 409 ボディの `error` 値 ("serving_browser") をそのまま運んでいることを devtools で確認してから分岐を書く (E2E が 409 ボディを pin 済みだが、JS 側の取り出し形は未 pin)
- select-all 除外は「チェックを付けない」だけでなく「payload に含めない」まで確認する (チェック状態と selectionState が別管理の箇所がある)
- 終了後バッジ除去は renderServingBadge の再利用でよい (family が unknown でない場合も強制非表示にする分岐を追加するか、showShutdownDone 内で直接 DOM 操作するかは既存コードに合わせる)

## Definition of Done
- [ ] 全 BDD シナリオが検証済み (静的検査 + 手動検証)
- [ ] 既存テスト全グリーン (fmt / clippy / cargo test)
- [ ] コードレビュー完了
- [ ] リファクタリング完了 (グリーン後)
- [ ] ドキュメント更新済み (WEB-UI en/ja の該当記述があれば整合)

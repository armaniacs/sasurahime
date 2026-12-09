# PBI: 探索画面の未管理テーブルに全選択チェックボックスを追加

## ユーザーストーリー
macアプリで探索掃除する開発者として、未管理テーブルのヘッダーにあるチェックボックス1つで全行を選択／解除したい、なぜなら8 GiB級を含む大量の行を1件ずつ選ぶのは辛いから

## ビジネス価値
- 探索→選択→試算→削除のジャーニーにおける選択操作の手数を1クリックに削減する
- 測定方法: 未管理10行の状態でヘッダー1クリック後に `選択中: 10 件` となること（手動スモークで確認）

## BDD受け入れシナリオ

```gherkin
Scenario: ヘッダーで全行を選択する
  Given 未管理テーブルに複数行が表示されている
  When ヘッダーのチェックボックスをONにする
  Then 全行のチェックがONになり選択件数と合計サイズ表示が更新される
  And 試算ボタンで全選択分のプレビューが実行できる

Scenario: 部分選択では中間状態になる
  Given 一部の行だけが選択されている
  When テーブルのヘッダーを見る
  Then ヘッダーのチェックボックスが中間状態（indeterminate）で表示される
  And ヘッダーを操作すると全解除される
```

```gherkin
Scenario: 走査実行中は操作できない
  Given 探索スキャンが実行中である
  When ヘッダーのチェックボックスを見ると
  Then 無効化されており操作できない（行チェックボックスと同一条件）
```

## 受け入れ基準（自動検証済みのみ✅・2026-12-09実装分）
- [x] 未管理テーブルのヘッダー「選択」セルにチェックボックスがあること
- [ ] ONで全行選択、OFFで全解除、中間選択時はindeterminate表示であること（要実機スモーク）
- [x] 管理対象テーブルには手を付けていないこと（選択列なしのまま、diff確認済み）
- [x] 選択変更時に既存フロー（プレビュー破棄＋`updateExploreControls` 再計算）が走ること（コードレビューで確認）
- [x] 走査実行中（busy時）は行チェックボックスと同一条件で無効化されること（コードレビューで確認）
- [x] `node --check` と `e2e-gui.sh` が green であること

## 実装メモ（2026-12-09 self-review）
- 差分38行のみ。行トグルと同一フロー（preview=null→hide→updateExploreControls）を踏襲
- `updateExploreControls` が唯一の同期点のため、再描画ずれなし
- 未検証：三状態の実機動作（indeterminate表示・ON/OFF切り替え）→ ユーザースモーク待ち

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- 手動スモーク（e2e-gui.sh は WebView 内 UI 自動化の対象外と明記されているため）: 未管理10行で ON→全選択→試算→OFF→全解除→部分選択で indeterminate を確認し、結果をPBI記録に残す

### 統合テスト
- 既存 `e2e-gui.sh` のゲートを全通させる（frontend files OK + 各 pin test）

### 単体テスト
- 既存パターン（`scripts/check-*.mjs` を素の node で実行）に倣い、ヘッダー三状態の判定ロジックを純粋関数として切り出せる場合は `scripts/check-gui-explore-select-all.mjs` を新設する。切り出せない場合は無理に作らず、手動スモーク＋ `node --check` で代替し、その判断をPBIに記録する

## 実装アプローチ
- **Outside-In**: 手動スモークの手順書（上記E2E相当）を先に書き、現状ではヘッダーにチェックボックスが無いこと＝失敗を確認してから実装
- **Red-Green-Refactor**: pin テストを作る場合は先に失敗させてから実装
- **リファクタリング**: グリーンになるたびに品質改善

## 見積もり
2ストーリーポイント （要チームでの見積もり）

## 技術的考慮事項
- 依存関係: なし（GUIフロントエンド内の変更のみ）
- テスタビリティ: WebView 内自動化なし。`node --check` ＋ pin スクリプト ＋手動スモーク
- 非機能要件: 既存の選択 Set（`exploreState.selected`）をそのまま使い、新しい状態管理を増やさない

## 実装者向け注記

### 現状コードの確認
（着手前に必ず実行すること）
```bash
# ヘッダー（静的HTML）
sed -n 229,237p gui/dist/index.html        # <th>選択</th> と tbody#explore-unmanaged-tbody
# 行レンダリングと選択状態
grep -n "buildExploreUnmanagedRow\|updateExploreControls\|exploreState.selected" gui/dist/app.js
# 既存の全選択パターン（別画面・流用可否の判断材料）
sed -n 1225,1240p gui/dist/app.js         # プレビュー画面の preview-items-select-all ボタン
```

確認済みであること: 探索テーブルの全選択は未実装（行単位トグルのみ）。類似機能はプレビュー画面（app.js:1229）とweb版スキャン一覧（src/web/assets/scanList.js:356 `selectAllItems`）にあるが、探索テーブル用は新規である。

### 実装手順
1. 手動スモーク手順を書き、ヘッダーにチェックボックスが無いこと（＝失敗）を確認する
2. ヘッダー「選択」セルにチェックボックスを追加する（JS生成・静的HTMLのどちらでもよい。`renderExploreResults` の再描画で状態が消えないこと）
3. ON/OFF/indeterminate の三状態を `exploreState.selected` と行数から算出する（行トグル時・再描画時に毎回同期する）
4. 変更ハンドラは行トグルと同一の後処理（プレビュー破棄＋`updateExploreControls`）を呼ぶ。busy 時は `exploreBusy()` と同一条件で disabled にする
5. `node --check gui/dist/app.js` と `./scripts/e2e-gui.sh` を通す。pin スクリプトを新設した場合は e2e-gui.sh から呼ばれるよう配線するか、呼ばれない理由を記録する
6. 手動スモーク（受け入れ基準の全項目）を実施し、結果をこのPBIに追記する

### 落とし穴
- `renderExploreResults` は tbody を作り直す。再描画のたびにヘッダーの状態同期を忘れると表示と Set がずれる
- `exploreState.selected` に存在しないパスが残る掃除ロジック（render 時の validPaths 剪定）がある。全選択は「表示中の未管理行」が対象で、剪定済みパスを復活させないこと
- 管理対象テーブル（`buildExploreManagedRow`）には選択列がない。セレクタ指定を間違えると管理対象に影響するので、ID指定は `explore-unmanaged-*` 系に限定する
- 困ったらなぜなぜ分析を掘ってから進めること（表面的な対症療法で終わらせない）

## Definition of Done
- [ ] 全BDDシナリオが自動テストとして実装されパスする（WebView自動化対象外のため手動スモーク＋記録で代替する場合は、その旨と証跡をここに残す）
- [ ] テストカバレッジが基準を満たす（E2E/統合/単体すべて）
- [ ] コードレビュー完了（独立レビュー待ち）
- [x] リファクタリング完了（グリーン後。追加ロジックは既存パターンの踏襲のみ）
- [x] ドキュメント更新済み（不要。利用者向け文書の変更なし）

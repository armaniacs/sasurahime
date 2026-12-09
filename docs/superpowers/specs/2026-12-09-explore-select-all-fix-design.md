# 探索全選択ヘッダーの行同期不具合 修正 — Design (2026-12-09)

PBI-10（探索画面の全選択チェックボックス）の実機報告を受けた不具合修正。
報告：ヘッダーをONにしても行チェックボックスがONにならない（ヘッダーのみON表示）。

## 原因

ヘッダーON側ハンドラ（`gui/dist/app.js` の `explore-select-all` change内）は
`exploreState.selected` への追加・プレビュー破棄までは行うが、行の再描画をしない。
行チェックボックスは描画時点の状態で固定されるため、見た目だけ古いまま残る。
OFF側は `clearExploreSelection()` 経由で `renderExploreResults()`（再描画あり）を
通るため正常だった。

## 修正

ON側の末尾 `updateExploreControls()` を `renderExploreResults()` に変える1点のみ。
`renderExploreResults()` は末尾で `updateExploreControls()` を呼ぶため、ヘッダー同期・
件数表示・ボタン活性は従来どおり更新され、行チェックボックスも正しい状態で
再構築される。OFF側（`clearExploreSelection()`）は変更なし。

## 検証

- `node --check gui/dist/app.js`
- `./scripts/e2e-gui.sh`（既存ゲート全通）
- 実機スモーク：ON→全行ON→OFF→全行OFF→部分選択→indeterminate表示。PBI-10 の
  未チェック項目（実機確認）と合わせて記録し、PBI-10 を更新する

## 対象外（明確化）

- 管理対象テーブルへの選択列追加はしない（PBI-10の範囲外）
- 行トグル・プレビュー破棄・busy無効化の既存フローは変えない

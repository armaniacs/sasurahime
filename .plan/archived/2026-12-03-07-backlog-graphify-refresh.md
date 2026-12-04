# PBI: graphify-out の再生成（C7）

- 種別: backlog（investigate 型の雑務・最小構成 PBI）
- 規模: 0.5 SP
- 優先度: round 12 実行順 7 位（Batch 4・統合側がサブエージェントなしで直接実行）
- RICE: 2.0（Reach 2 / Impact 0.5 / Confidence 1.0 / Effort 0.5 SP）。根拠: 全体把握ツールの混乱削減
- 出所: round 10 積み残し「graphify-out が 2026-10-30 生成で陳腐化 — 次ラウンドで全体把握に使うなら再生成を推奨」+ round 12 ユーザー指示（今回含める）

## ユーザーストーリー

コードベースの全体把握にナレッジグラフを使う開発者として、graphify-out が現行コードを反映していてほしい。なぜなら、2026-10-30 時点（コミット `f3366a4f`）のグラフには web モジュール（2026-11-28 以降追加、約 2 万行）がまるごと含まれず、参照すると誤った全体像を得るから。

## 背景（実測済み）

- `graphify-out/graph.json` は 2026-10-30 18:50 生成、ビルド元コミット `f3366a4f`（`graphify-out/GRAPH_REPORT.md` 冒頭に記載）
- 現行 HEAD には web モジュール（src/web/ 9 ファイル + assets、約 2.0 万行）と src/cleaners/ai_agents.rs が存在しない時点のグラフ
- `GRAPH_REPORT.md` の指示: 「Run `git rev-parse HEAD` and compare to check if the graph is stale. Run `graphify update .` after code changes (no API cost)」
- graphify-out/ は .gitignore 対象（リポジトリ直下 .gitignore の "AI tool output dirs" セクション）→ コミット対象外・git mv 不要

## スコープ

- `graphify update .` を実行（または初回再生成コマンド）し、GRAPH_REPORT.md のビルド元コミットが現行に追いつくことを確認
- graphify CLI が環境にない場合は、その旨を本 PBI の経過記録に残して台帳送り（トリガー: graphify を使う機会）にする。無理なインストールはしない

## BDD受け入れシナリオ

investigate 型: Then は「裁定が記録される」。

```gherkin
Scenario: グラフの鮮度確認
  Given 現行 HEAD のコミットハッシュがある
  When graphify-out の生成物を更新する
  Then 更新後の GRAPH_REPORT.md のビルド元コミットが現行 HEAD と一致することが記録される

Scenario: CLI 不在時の裁定
  Given graphify CLI が環境に存在しない
  When 本 PBI を処理する
  Then 台帳送り（トリガー: graphify を使う機会）としての裁定が記録される
```

## 受け入れ基準

- [x] `graphify update .`（または相当コマンド）実行の実施記録（日時・コマンド・結果）が本 PBI に残る
- [x] GRAPH_REPORT.md のビルド元コミットが現行 HEAD と一致（または CLI 不在の裁定記録）
- [x] コミットは不要（gitignored 出力）である旨を確認済み

## テスト戦略

自動テスト不要（ツール実行の記録が成果物）。検証は GRAPH_REPORT.md のコミットハッシュ照合。

## 実行手順

1. `git rev-parse HEAD` で現行コミットハッシュを取得し、`graphify-out/GRAPH_REPORT.md` 冒頭のビルド元コミットと比較して陳腐化を確認
2. graphify CLI の存在を確認し、あれば `graphify update .` を実行（なければ「CLI 不在時の裁定」シナリオに従い経過記録に残して台帳送り）
3. 更新後の GRAPH_REPORT.md 冒頭のビルド元コミットが現行 HEAD と一致することを照合
4. 本 PBI の経過記録に日時・コマンド・結果を残す

## Definition of Done

- [x] 実行記録（日時・コマンド・結果）が本 PBI に残っている
- [x] コミットハッシュ照合 or 裁定記録（CLI 不在時は台帳送り裁定）
- [x] リファクタリング完了（該当なし・「対象外」記載）

## 制約

- git 操作禁止（gitignore 対象のためコミット自体が発生しない）
- ソースコード・docs には一切触れない

## 経過記録

- 2026-12-03: PBI 作成（round 12 台帳 C7 として切り出し）
- 2026-12-03（統合側が直接実行・Batch 4）:
  - 事前確認: HEAD `a2b74cc`、graphify CLI 実在（`/Users/yaar/.local/bin/graphify`・v0.9.112）、
    旧グラフのビルド元 `f3366a4f`（2026-10-30）で陳腐化を確認（web モジュール等が不在の時点）
  - 実行コマンド: `graphify update .`（LLM 不要・no API cost）
  - 結果: 7741 nodes / 15717 edges / 441 communities（旧: 2880 nodes / 6988 edges / 134 communities）。
    `graphify-out/GRAPH_REPORT.md` のビルド元コミットは `a2b74cce` となり現行 HEAD と一致
  - コミット不要の確認: graphify-out/ は .gitignore 対象のため成果物はコミット対象外（本 PBI ファイルの
    経過記録自体は Phase F のアーカイブコミットに含める）
  - 注意: skill 更新の警告（graphify 0.9.74 → 0.9.112）は本 PBI のスコープ外として触らない

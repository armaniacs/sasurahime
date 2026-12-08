# PBI: 世代保持クリーン（graphify-out最新1世代＋動画キャッシュ）

## ユーザーストーリー
成果物リポジトリの管理者として、最新1世代とルート成果物だけ残して過去日付フォルダを消し、`.gitignore`対象の再生成キャッシュもまとめて掃除したい、なぜなら実戦で yasumaro 1.8G→163M・JushoAI 411M→38M（計2.6G）＋動画キャッシュ3.0Gを回収しつつ `output/`・`remotion/src`・原稿・最新世代を保護したから

## ビジネス価値
- 回収効果: 実戦 5.6GB。日付スナップショット運用の一般パターン化
- 安全性: 最新N世代保持＋ルート保護の定型化。再生成可能部分のみ削除

## BDD受け入れシナリオ
```gherkin
Scenario: 過去世代のみ削除する
  Given graphify-out配下に YYYY-MM-DD複数＋ルート成果物（graph.json/html/REPORT/cache等）があるとき
  When cleanする
  Then 最新1日付＋ルート＋cacheのみ残し、それより古い日付フォルダのみ削除される

Scenario: 動画プロジェクトの再生成部分のみ削除する
  Given .browsers/.npm-cache/.work/node_modules/tmp-profile* と output/remotion/src/public/原稿が混在するとき
  When cleanする
  Then .gitignore確認のうえ再生成部分のみ削除され、完成動画・ソース・静止画・原稿は残る
```

## 受け入れ基準
- [x] 保持規則：最新1日付フォルダ＋ルートファイル＋`cache/`（＋`.graphify_*`）残し、過去日付のみ削除。`find ... -name '2026-*' ! -name '<LATEST>'` 相当をコード化
- [x] 動画キャッシュ：`.browsers`/`node_modules`/`.npm-cache`/`.work`/`tmp-profile*` のみ対象。`output/`・`remotion/src`・`public/`・原稿はallowlist保護
- [x] `.gitignore` 対象確認を検出条件に含める（対象外は候補化しない）
- [x] `reports/mutation`・`coverage`等の `.gitignore` レポートも確認のうえ削除可能に（既定は候補表示＋明示選択）

## テスト戦略（t_wadaスタイル）
### E2Eテスト
- tempdirに fake graphify-out（日付×3＋ルート）＋fake動画PJを作り `clean` で最新残存・過去削除・原稿残存をassert
### 統合テスト
- 最新判定（日付パース＋mtime併用時の優先順位）、`.gitignore`照合、reports系の候補化分岐
### 単体テスト
- 日付名パース境界（`2026-*`以外は対象外）、LATEST決定の同点処理、allowlist漏れの負テスト

## 見積もり
5 （要チームでの見積もり）

## 技術的考慮事項
- 依存関係: `project_artifacts.rs` の拡張か新規 `retention` 系クリーナー化かを実装時に裁定。新規化する場合は `registry.rs` 登録＋`Risk::Manual`＋`ManualOnly`包摂を確認
- テスタビリティ: 日付は注入可能に（実時刻依存のflake防止）。`make test-nextest` での再試行対象にしない
- 非機能要件: ルート最新ファイルの列挙は `read_dir` のみに限定（内容を読まない＝Privacy遵守）

## 実装者向け注記
### 現状コードの確認
```bash
grep -rn "graphify\|mutation\|coverage\|RECENCY\|ARTIFACT_RULES" src/ | head -30
grep -rn "ManualOnly\|Risk::Manual" src/registry.rs | head -20
```
未実装確認済み：世代保持・動画キャッシュ・reports系いずれも未実装。
### 実装手順
1. E2E（世代保持＋原稿保護）を赤で書く
2. 統合（最新判定＋gitignore）を緑化
3. 単体（パース境界）→リファクタ
### 落とし穴
- 最新の定義揺れ（名前順 vs mtime）。仕様を固定しテストでpinすること
- ルート保護漏れ。allowlistを負テストで固定すること
- 実時刻依存flake。日付生成を注入化すること

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする
- [x] 最新世代残存の回帰テストあり
- [x] clippy 0、fmt clean
- [ ] ドキュメント更新済み

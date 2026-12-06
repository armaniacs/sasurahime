# PBI: 大型Manualターゲット群（aerials壁紙＋Claude VM＋Code WebStorage＋モデル）

## ユーザーストーリー
容量逼迫ユーザーとして、壁紙動画・VM・ブラウザ系肥大・モデル等の大型Manualデータを一覧（パス・サイズ・最終更新・Pros/Cons・部分案）で比較し、1件ずつ安全に判断したい、なぜなら実戦で合計約20GB（vm_bundles 10G＋aerials 4.7G＋shiotsuchi 4.5G＋WebStorage 2.4G）を対話仕分けで回収しつつ、サブブラウザ4種は用途確認のうえ保持判断したから

## ビジネス価値
- 回収効果: 実戦最大級（約20GB）。壁紙・VM・モデルは汎用性高
- 安全性: 実行後アクション必須（壁紙再ダウンロード）・最終更新判断・Pros/Cons対話の雛形化

## BDD受け入れシナリオ
```gherkin
Scenario: 番号付き一覧から1件ずつ判断する
  Given 大型候補11件（パス・サイズ・最終更新・Pros/Cons・部分案）があるとき
  When scan/対話実行する
  Then 全件一覧が番号付きで表示され、番号まとめ指定か1件ずつ確認かを選択でき、全判断後に承認分のみ一括実行される

Scenario: 壁紙削除後は再ダウンロードを防ぐ
  Given aerials/videos を削除するとき
  When cleanが完了する
  Then 壁紙を静止画/単色に変えないと自動再ダウンロードされる旨のリマインドが必ず表示される
```

## 受け入れ基準
- [ ] 新規/拡張target：`aerials/videos`（壁紙・再ダウンロード罠付き）、`Claude vm_bundles`（ai-agents拡張または新規）、`Code WebStorage`（app-support/library-caches拡張または新規）、`~/.lmstudio`全量（04部分削除と排他にならない設計）、`model.onnx_data`系（huggingface/ollama拡張または新規のいずれかに裁定）
- [ ] いずれも `Risk::Manual`。`--yes`/`auto`では実行されない。`scan`に最終更新日・Pros/Cons相当の注記が出る
- [ ] サブブラウザのような用途保持判断（クロスブラウザ検証用途）は安易削除しない。用途注記をadvisoryに含む
- [ ] Tier2実行直前に `df`＋`pgrep`再取得（ベースライン更新）。別プロセス増加（実戦35G→7.4G変動）の取扱いを注記

## テスト戦略（t_wadaスタイル）
### E2Eテスト
- tempdirに各大型候補のfake treeを作り `scan`一覧（番号・サイズ・mtime・注記）→選択→承認分のみ削除→壁紙リマインド表示をassert。保持選択（サブブラウザ相当）は削除されないことをassert
### 統合テスト
- `selectable_items`＋`selected_items`＋`web_confirmations` の選択/承認結合。`approved_confirmations`空の非TTY拒否
### 単体テスト
- 最終更新表示、Pros/Cons文言pin、壁紙パスのallowlist（videosのみ、親・設定は保護）、onnx/modelパスの範囲限定

## 見積もり
8 （要チームでの見積もり。4〜5 target＋対話UXを含むため上限）

## 技術的考慮事項
- 依存関係: `app_support`（allowlist＋running）、`library_caches`（閾値＋対話）、`ai_agents`（Claude系）、`ollama`/`huggingface`（モデル系）のいずれ拡張か新規かを実装時に裁定。共通は対話UX（番号指定/1件ずつ）のみとし、本体判定は各targetに残す
- テスタビリティ: 実 `~/Library/Application Support` に触れない。constructor注入＋tempdir。`df`/`pgrep`はmock
- 非機能要件: 壁紙・VM・モデルは再取得コスト大（数GB再DL）。Pros/Consに再取得コストを必ず含める。機密に見えるファイル名は表示mask方針（C6）に従う

## 実装者向け注記
### 現状コードの確認
```bash
grep -rn "aerials\|vm_bundles\|WebStorage\|lmstudio\|onnx\|ollama\|huggingface" src/ | head -40
grep -rn "Risk::Manual\|ManualOnly\|interactive_gated" src/registry.rs src/cleaner.rs | head -30
```
未実装確認済み：いずれも未実装。`ollama`・`huggingface`はあるが対象パスが異なる。`vm-swap`はreport-onlyの先例。
### 実装手順
1. E2E（一覧→1件ずつ→承認分一括＋壁紙リマインド）を赤で書く
2. 統合（選択/承認結合）を緑化
3. 単体（allowlist/文言）→リファクタ
### 落とし穴
- 壁紙削除後の自動再ダウンロード（実戦注意）。リマインドを `post_clean_note` の必須化にすること
- 丸消し誘導（B5）。文言免責にせず `web_confirmations` に格上げすること
- 別プロセス容量変動（35G→7.4G）。Tier2直前再測定を忘れないこと

## Definition of Done
- [ ] 全BDDシナリオが自動テストとして実装されパスする
- [ ] 壁紙リマインドの回帰テストあり
- [ ] clippy 0、fmt clean
- [ ] ドキュメント更新済み

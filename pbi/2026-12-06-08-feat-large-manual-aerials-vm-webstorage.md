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
- [x] 新規/拡張target：`aerials/videos`（壁紙・再ダウンロード罠付き、新規 `aerials`）、`Claude vm_bundles`（新規 `claude-vm` に裁定：`ai-agents` は Moderate のため Manual 要件を満たせない、shape も未一致で二重計上なし）、`Code WebStorage`（新規 `code-webstorage` に裁定：app-support 行に WebStorage subpath なし・マタイム付き番号 UX が行形状に載らない）、`~/.lmstudio`全量（新規 target を作らず 04 設計を維持：partial＋承認付き full wipe の排他を `lmstudio_full_wipe_stays_exclusive_to_partial` でピン）、`model.onnx_data`系（新規 `onnx-models` に裁定：`.cache/onnx/models/` に範囲限定し huggingface/library-caches と非重複）
- [x] いずれも `Risk::Manual`。`--yes`/`auto`では実行されない（`every_target_is_manual_and_quits_nothing`）。`scan`に最終更新日・Pros/Cons相当の注記が出る（`scan_lists_all_large_manual_targets_with_notes`、`advisory_carries_pros_cons_mtime_and_tier2`）
- [x] サブブラウザのような用途保持判断（クロスブラウザ検証用途）は安易削除しない。用途注記をadvisoryに含む（code-webstorage の Cons に用途保持注記、`keep_choice_deletes_nothing` で保持選択の無削除をピン）
- [x] Tier2実行直前に `df`＋`pgrep`再取得（ベースライン更新）。別プロセス増加（実戦35G→7.4G変動）の取扱いを注記（`tier2_note`/`tier2_done_line`＋`dry_run_shows_numbered_list_and_deletes_nothing` の E2E、`clean_approved` の前後再測定表示）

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
- [x] 全BDDシナリオが自動テストとして実装されパスする（`tests/large_manual.rs` 13件：番号付き一覧 E2E＋承認分のみ削除＋保持選択無削除＋lmstudio 排他、`src/cleaners/large_manual.rs` 単体 17件）
- [x] 壁紙リマインドの回帰テストあり（`aerials_reminder_pins_the_redownload_trap`＋scan advisory E2E＋承認削除後の表示分岐 `reminder_for`）
- [x] clippy 0、fmt clean（`cargo clippy --workspace --all-targets -- -D warnings` / `cargo fmt --check` 通過）
- [ ] ドキュメント更新済み（本 worktree では `docs/`・`README.md`・`CHANGELOG.md` が編集禁止のため未実施。`docs/HOWTO-ADD-target.md` の追記は main 側の別作業として残す）

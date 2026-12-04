# PBI: Tauri GUI の項目選択・確認承認 UI（web パリティ完成）

出所: PBI 2026-12-04-03 のタスクレビューで判明した parity 残差（実行前確認は backend 拒否
のみ、項目別承認 UI は後回し）。種別: feat。規模: 3 SP。依存: PBI 2026-12-04-03（GUI コア）。

## ユーザーストーリー

GUI を使う macOS 開発者として、web UI と同じく「プレビュー結果から消す項目を選び、
確認要求にはチェックを入れて実行」したい。なぜなら、PBI-03 の現状では確認ゲート付き
target（colima / apfs-snapshot / 対話系）は GUI から「確認が必要です」で拒否されるだけで
実行できず、web からの降格になるから。

## ビジネス価値

- web スキャンフロー（preview → 項目選択・確認承認 → run）が GUI で完結し、
  確認ゲート付き target の GUI 実行が可能になる（web フルパリティの最後の欠落を埋める）
- 測定: GUI で colima target をプレビュー → 確認チェック → 実行が通る。また
  library-caches 等の選択可能 target で項目を絞って実行できる

## 背景（実装前調査）

- 縫い目は全て既存: `clean_by_name_with_thin` が `CleanOptions.selected_items` と
  `approved_confirmations` を透過（PBI-02 で library 化済み）。GUI 側 DTO も
  `selected_items` / `approved_confirmations` を引数に取る（PBI-03 実装済み）
- プレビュー DTO は PBI-03 修正波で `confirmations`（ConfirmationDto）を返すようになった。
  残るは **選択可能項目（SelectableItem）のプレビュー経由の提示** とフロント UI
- web の参照実装: `web/api/jobs.rs`（preview → items/confirmations → run）と
  web フロントの flow.js/scanView.js の確認チェックボックス
- backend ゲート（PBI-03 修正波）: 未承認の必須確認があると日本語拒否。
  本 PBI では UI が approved_confirmations を埋めることでゲートが通るようになる
  （ゲート自体は触らない — 安全装置として維持）

## スコープ

- preview DTO に `selectable_items`（id/title/path/size 等、core `SelectableItem` 写像）を追加
- フロントエンド:
  - プレビュー結果に確認チェックボックス（`preview-confirms` 拡張）— 全承認で実行可能表示
  - 選択可能項目のチェックリスト（全選択/全解除、選択数表示）— 未選択時は
    web と同じ意味論（空選択 = 項目なし実行は拒否系の既存縫い目挙動に従う）
  - 実行時に `selected_items` + `approved_confirmations` を clean コマンドへ渡す
  - 「実行できません」注記は承認 UI 実装に伴い撤去（実行ボタン無効化ロジックを
    「未承認の必須確認あり」条件に接続）
- backend 単体テスト: selectable_items 写像・approved/selected の透過 pin（既存テスト拡張）
- PBI-03 修正波の Minor-9（注記 vs 有効ボタン）を本 PBI で解消

## BDD受け入れシナリオ

```gherkin
Scenario: 確認ゲート付き target を GUI から承認して実行する
  Given GUI で確認ゲート付き target (例: colima) をプレビューした
  When 確認要求にチェックを入れ実行する
  Then backend ゲートを通過して clean が走る
  And 未承認のまま実行ボタンは押せない (ゲートは維持)

Scenario: 選択可能項目を絞って実行する
  Given 選択可能項目を持つ target をプレビューした
  When 一部の項目だけチェックして実行する
  Then 選択された項目のみが対象になる (selected_items が縫い目に透過される)

Scenario: 何も選択せずに実行しようとする
  Given 選択可能項目のチェックを 1 つも入れていない
  When 実行を試みる
  Then web と同じ拒否挙動になる (空選択の既存縫い目意味論)
```

## 受け入れ基準

- [ ] 確認ゲート付き target が GUI から承認の上で実行できる（backend ゲートは無変更）
- [ ] 選択可能項目のチェックリストが動き、`selected_items` が縫い目まで透過される
- [ ] `cargo test --workspace` 全緑 / clippy / fmt / `./scripts/e2e-gui.sh` パス
- [ ] web の語彙・挙動と矛盾しない（未選択時の拒否、確認文面）

## テスト戦略（t_wadaスタイル）

- 単体: DTO 写像（selectable_items）、approved/selected 透過、ゲート通過判定の境界
  （全部承認 / 一部承認 / 空）
- 統合: 既存 `execute_clean` 統合 pin の拡張（temp home + tree-sitter + 選択項目）
- E2E: e2e-gui.sh（既存）

## スコープ外

- 探索ビューの項目操作（PBI 2026-12-04-05）
- backend ゲートの緩和・変更（安全装置として維持）

## 実装者向け注記

### 現状コードの確認

```bash
grep -n "ConfirmationDto\|confirmations" gui/src-tauri/src/main.rs
grep -n "pub struct SelectableItem" src/cleaner.rs
grep -n "fn selectable_items\|fn web_confirmations" src/ src/cleaners/ -r | head
```

### 実装手順

1. web の preview→items→run フローを読み、GUI の preview DTO へ selectable_items を追加
2. フロント: チェックリスト + 確認チェック + 実行ボタン条件
3. 単体テスト → e2e → 手動スモーク（colima は実 destructive なので dry_run 相当の
   確認のみ。実行試験は tree-sitter 等の Safe target で）

### 落とし穴

- `SelectableItem` の id と確認 id の名前空間が違う（確認は `colima_full_delete` 種）。
  混同しない
- 空選択の意味論: web は「空 selected_items で対象 0」の結果になりうる（エラーでない）。
  web の実挙動を確認してから UI の拒否を決めること（勝手に変えない）

## Definition of Done

- [ ] 全 BDD シナリオが自動テストとして実装されパスする
- [ ] 受け入れ基準の全項目が消化されている
- [ ] タスクレビュー（spec 適合 + 品質）を通過している
- [ ] 統合コミットが PBI 単位で作成されている（`feat(gui): item selection and confirmation approval UI`）

## 経過記録

- 2026-12-04: 起票。PBI-03 レビューで「backend 拒否のみで UI から承認できない」ことが判明、
  web フルパリティ（ユーザー裁定スコープ）の欠落として縦スライス化

# PBI: scan表・--json・Web行への理由露出

## 優先度・順位・RICE・根拠・依存

- 種別: refactor / 規模: S
- 順位: 3位 / RICE: 1.5 (R3/I1/C1.0/E2)
- 根拠: C1のseam確定後は機械的露出のみ
- 依存: 2026-12-09-08 のseam必須（seamなしに着手しないこと）

## ユーザーストーリー
エージェント利用者として、`unavailable` の理由が表とJSONで見たい、なぜなら対処をその場で判断できるから

## 背景

- C1（`2026-12-09-08`）で `ScanResult` に理由保持が入る前提
- 露出先: CLI scan表（verbose時の注記が自然）、`scan --json` 行（`reason` キーは理由ありの場合のみ＝欠落時は従来バイト同一）、Web行（`SkippedDetail` 相当の行detailではなくscan行への表示。`build_skipped_details` はclean-phase用であり混同しないこと）
- golden割れ防止: fixtureは `new()` 構築＝理由空のため、既存goldenは無変更で通るはず。割れたら露出条件（verboseのみ等）を見直す

## BDD受け入れシナリオ

```gherkin
Scenario: 理由あり行がJSONに載る
  Given 理由付きUnavailableの行がある
  When scan --jsonを実行する
  Then 該当行にreasonキーが含まれ、理由なし行にはキーがない

Scenario: 従来出力は変わらない
  Given 理由なしの通常スキャン
  When scan表と--jsonを実行する
  Then 既存goldenとバイト同一である
```

## 受け入れ基準

- [x] 理由あり行だけに理由が表示されること（表・JSON・Web行）
- [x] 理由なし行の出力がバイト同一であること（既存golden全green、アサーション不変）
- [x] clean-phaseの `build_skipped_details` 経路に影響がないこと
- [x] フルテストスイートがグリーンであること
- [x] clippyがクリーンであること

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- 理由付きfixtureでの `scan --json` 出力にreasonキーが載ること

### 統合テスト
- 表・Web行の露出テスト（既存の行表示テストに理由ありケースを1件追加）

### 単体テスト
- 露出条件分岐（あり→表示、なし→非表示）の両側

## 見積もり
2ストーリーポイント

## 技術的考慮事項
- 依存関係: 2026-12-09-08
- JSONの行スキーマ変更は additive のみ（キー追加、既存キー不変）

## 実装者向け注記

### 現状コードの確認
```bash
grep -n "fn scan_json_document" -A 40 src/scanner.rs | head -50
```

### 実装手順
1. C1のseamを確認する（field名・builder名）
2. 表・JSON・Web行に露出条件付きで足す
3. goldenが割れたら露出条件を見直す（出力を変えるのではなく条件を狭める）

### 落とし穴
- `scan --json` のgoldenは厳密比較の可能性が高い。理由なし行のバイト同一を先に固定してから理由ありを足す

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする
- [x] テストカバレッジが基準を満たす
- [x] コードレビュー完了
- [x] リファクタリング完了（グリーン後）
- [x] ドキュメント更新済み（AGENT-CONTRACTのUnavailable節にreason追記を検討）

# PBI-2026-12-09-01: special 分岐のワイルドアーム除去による網羅性回復

## 優先度・順位・RICE・根拠・依存

- 種別: fix
- 順位: Rank 1
- RICE: 4.0 (R2/I2/C1.0/E1)
- 根拠: 新しい特別対象の追加時に実行時パニックへ直結するため、最優先で是正する
- 依存: No dependencies

## ユーザーストーリー

保守担当者として、特別なクリーン対象を追加したときにコンパイル時点で漏れに気づきたい、なぜなら実行時まで問題が見過ごされると利用者環境で異常終了を招くからだ。

## 背景

- src/main.rs run_clean_flow spans lines 644-961. When target.is_special(), a match lists special-variant arms ending with `_ => unreachable!()` around line 934, then an else branch delegates standard variants via macro-generated dispatch_clean (src/registry.rs:161-175) at src/main.rs:937-945.
- Registry macro table: src/registry.rs:63 define_cleaners!. is_special() is macro-generated.
- Consequence: adding a new special CleanTarget variant compiles cleanly and panics at runtime.

現状では特別な対象の一覧に抜けがあっても警告なく通過し、実行時に到達不能扱いとして処理が中断される。将来の対象追加時の見落としを防ぐため、特別な対象の分岐は列挙漏れを検出できる形にする必要がある。

## BDD シナリオ

```gherkin
Scenario: 新しい特別な対象を追加したときに不足がすぐ分かる
  Given 新しい特別なクリーン対象が用意されている
  When 保守担当者が対象一覧への対応を追加せずに確認する
  Then 実行前に不足箇所が指摘され、利用者に影響が出る前に対応できる
```

```gherkin
Scenario: 既存の特別な対象の掃除はこれまで通り使える
  Given 利用者が既存の特別な対象の掃除を選んでいる
  When 掃除を実行する
  Then これまで通り正常に完了し、通常の対象の動作にも影響がない
```

## 受け入れ基準

- [x] exhaustive match — no wildcard arm on the special match であり、cargo clippy clean であること
- [x] 特別な対象のすべての種類が個別に扱われ、見落としが残らないこと
- [x] 通常の対象の処理の振る舞いが変更されないこと
- [x] 新しい特別な対象を追加した場合は、実行前に対応漏れが検出されること
- [x] 既存の CI ゲートが成功すること

## テスト戦略

- unit: registry/macro test asserting every special variant has an arm
- build check: cargo clippy を含む既定の静的確認が警告なく通ること
- 既存の関連テストを実行し、通常対象と特別対象の両方に退行がないことを確認する

## 見積もり

- Estimate 1pt

## DoD

- 上記の受け入れ条件をすべて満たすこと
- 変更前後で通常対象と特別対象の既存テストが成功すること
- cargo clippy が警告なく完了すること
- レビューで特別な対象の網羅性が確認できること

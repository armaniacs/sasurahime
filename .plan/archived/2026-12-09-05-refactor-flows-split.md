# flows 分割リファクタリング: run_* を src/flows/ へ抽出

## 優先度・順位・RICE・根拠・依存

- 優先度: 中
- 順位: Rank 5
- RICE: 0.8 (R5/I1/C0.8/E5)
- 根拠: 可読性・保守性のための分割であり、利用者への直接効果は小さい (I1)。コストは中程度 (C0.8/E5) のためスコアは低いが、C1+C2 後の同ファイル整理として実施する価値がある。
- 依存: C1+C2 の後に実施すること (same file, serial)。C1+C2 と同一ファイルのため直列実施。

## ユーザーストーリー

保守担当者として、main.rs の巨大な run_* フロー群を src/flows/ モジュールに分割したい。main() は振り分けだけにし、各フローは同一引数で呼び出せるようにすることで、今後の機能追加や不具合調査をしやすくしたい。

## 背景

- src/main.rs is 2044 lines with 13 run_* flow functions (run_scan/clean/targets/tui/explore/all/auto/hint/doctor/caches/stats/web) plus config-warning helpers at src/main.rs:163-254 (filter_support, ineffective_per_cleaner_settings, colliding_custom_names)。main() at src/main.rs:1097 dispatches。
- run_* functions already take explicit arguments (0.4.8 refactor: "main() dispatches through explicit-argument run_* functions")、so extraction is mechanical。
- Runs after C1+C2 (same file, serial)。

現状は 2044 行の単一ファイルに 13 個のフロー関数と設定警告ヘルパーが同居しており、見通しが悪い。0.4.8 のリファクタリングで各 run_* は明示引数化済みのため、モジュールへの抽出は機械的に行える。

## BDD シナリオ (Gherkin)

```gherkin
Scenario: 分割後も全フローが同一引数で呼び出せる
  Given 分割前の main ブランチの run_* 関数シグネチャ一覧
  When src/flows/ (または src/flow_*) へ抽出が完了したとき
  Then 全フローが同一引数で呼び出し可能であり、main() からの呼び出し側の変更はモジュールパスのみである
```

```gherkin
Scenario: 分割後も振る舞いが変わらない
  Given 分割前のフルテストスイートの結果
  When 分割後にフルテストスイートを実行したとき
  Then 全テストがグリーンであり、振る舞いの差分がない
```

## 受け入れ基準

- [x] src/flows/ (or src/flow_*) modules own the run_* functions が成立すること (13 個の run_* がモジュール側に存在する)。
- [x] main.rs keeps dispatch only が成立すること (main() は振り分けのみを行い、フロー本体を持たない)。
- [x] all flows callable with identical args が成立すること (分割前後で全フローの引数シグネチャが同一である)。
- [x] full test suite green が成立すること (分割後にフルテストスイートがグリーンである)。
- [x] clippy clean が成立すること (clippy に警告が出ない)。
- [x] config-warning helpers (filter_support, ineffective_per_cleaner_settings, colliding_custom_names) の配置が整理され、呼び出し元が壊れないこと。

## テスト戦略

- move-only diff review: 抽出は移動のみとし、ロジック変更を含めない。diff レビューで移動のみであることを確認する。
- full suite as parity since behavior unchanged: 振る舞い不変のため、フルテストスイートを等価性確認として実行し、グリーンをもってパリティ成立とする。

## 見積もり

- Estimate 5pt
- Type: refactor

## DoD

- 上記受け入れ条件の全項目を満たすこと。
- フルテストスイートがグリーンであること。
- clippy がクリーンであること。
- 移動のみの diff であることがレビューで確認されていること。

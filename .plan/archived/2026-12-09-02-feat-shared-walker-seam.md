# PBI: 共通 Walker シームの新設（探索条件の統一）

## 優先度・順位・RICE・根拠・依存

- 種別: feat（新規シーム）
- 順位: Rank 2
- RICE: 2.13（R4 / I2 / C0.8 / E3）
- 根拠: サイズ計測の共通処理は既に存在するが、探索（traversal）側は各クリーナーが独自実装を持ち、depth / symlink / 権限エラー時の扱いが微妙に異なる。再発防止と将来の統一の土台として、共通 Walker シームを先に作る価値が高い。影響は内部構造に限定される。
- 依存: なし

## ユーザーストーリー

開発者として、ディレクトリ探索の条件（シンボリックリンク・権限エラー・深さ）を一か所で定義したい。なぜなら各クリーナーの独自実装の差異が不具合の温床になるからだ。

## 背景

- Shared size seam: src/format.rs:23 pub fn dir_size (walkdir, no symlink follow, physical-block measurement, pinned by tests at src/format.rs:117-165).
- Hand-rolled WalkDir traversals: src/cleaners/mise.rs:156-174 (with is_excluded_dir filter), src/cleaners/project_artifacts.rs:284/316/388, src/cleaners/retention_generations.rs:426, src/cleaners/sccache.rs:78, src/cleaners/varfolders_clone.rs:151.
- Past symlink-following bug fixed in 0.4.4; per-cleaner traversal options (depth/symlink/permission-error handling) differ subtly.
- 現状は計測（dir_size）の共通化は済んでいるが、探索条件の共通化は未着手である。本 PBI では既存クリーナーの置き換えまでは行わず、共通 Walker という新しいシームの新設に限定する。

## BDD シナリオ（Gherkin）

```gherkin
Scenario: シンボリックリンク先の容量を誤って数えない
  Given 容量を調べたいフォルダがある
  And その中に別の場所を指すシンボリックリンクがある
  When 共通 Walker でフォルダを探索する
  Then リンク先の中身はたどらず、リンク自体も容量集計の対象外として扱う
```

```gherkin
Scenario: 読み取れないフォルダがあっても処理全体を止めない
  Given 一部のサブフォルダに読み取り権限がない
  When 共通 Walker でフォルダを探索する
  Then 権限のないフォルダは飛ばして、読める範囲の探索を最後まで続ける
```

```gherkin
Scenario: 探索の深さを指定した範囲に抑える
  Given 深い階層のフォルダ構成がある
  And 探索の深さの上限が指定されている
  When 共通 Walker でフォルダを探索する
  Then 指定した深さを超える階層には立ち入らない
```

## 受け入れ基準

- [x] 新しい共通 Walker が追加され、シンボリックリンクをたどらないことが固定仕様として定義されること。
- [x] 新しい共通 Walker が権限エラー時のスキップ契約を持つこと（権限エラーで全体を中断しない）。
- [x] 新しい共通 Walker が max_depth オプションを持ち、指定深さを超えて探索しないこと。
- [x] format::dir_size の振る舞いがバイト単位で同一であり、既存テストがすべて通ること。
- [x] clippy がクリーンであること（警告なし）。
- [x] 新シームに対する単体テストが追加されていること。

## テスト戦略

- 単体テスト（新規シーム対象）:
  - シンボリックリンクがたどられないこと（リンク先のファイルが列挙・集計に含まれない）。
  - 権限のないディレクトリがスキップされ、探索全体がエラー終了しないこと。
  - max_depth が守られ、上限より深い階層が列挙されないこと。
- パリティテスト:
  - 同一フィクスチャに対して新 Walker 経由の結果と dir_size の結果を比較し、一致することを確認する。
- 既存テスト:
  - src/format.rs:117-165 の既存テストを含め、関連テストがすべて成功すること。
- clippy による静的検査を実施する。

## 見積もり

- 3pt

## DoD

- 上記受け入れ条件をすべて満たすこと。
- 単体テスト・パリティテストが追加され、成功していること。
- `cargo clippy` が警告なしで通ること。
- 既存クリーナーの振る舞いに変更がないこと（本 PBI はシーム新設のみで置き換えはしない）。
- レビューで設計意図（no-symlink-follow 固定、権限エラースキップ、max_depth）が確認できること。

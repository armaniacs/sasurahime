# PBI 2026-12-09-03: walkdir 移行リファクタリング

## 優先度・順位・RICE

- 優先度: 中
- 順位: Rank 3
- RICE: 1.0（R3 / I1 / C1.0 / E3）
- 根拠: 5 箇所の重複走査コードを共通化する内部品質改善であり、直接のユーザー価値（I1）は低い。到達可能性（R3）は全クリーナーに波及するが、効果は保守性向上に留まる。確信度は中（C1.0相当の補正）。工数（E3）は 5 サイト分の parity テスト作成と移行を含むため 3pt。
- 依存: PBI 2026-12-09-02（shared walker seam）に依存。本 PBI は 02 がマージされるまで blocked。02 の seam が存在しない状態では着手しないこと。

## ユーザーストーリー

開発者として、5 箇所に分散した walkdir 走査コードを共通 walker に統一したい。なぜなら重複した走査ロジックはバグ修正の波及漏れを招くからだ。

## 背景

現状、以下の 5 サイトに個別の walkdir 走査実装が分散している（検証済み事実のみ記載）。

- `src/cleaners/mise.rs:156-174`
- `src/cleaners/project_artifacts.rs:284/316/388`
- `src/cleaners/retention_generations.rs:426`
- `src/cleaners/sccache.rs:78`
- `src/cleaners/varfolders_clone.rs:151`

前提条件として、C5（PBI 2026-12-09-02 の shared walker seam）が先に存在しなければならない。本 PBI は移行作業本体であり、振る舞いはバイト単位で同一（byte-identical）に保つ必要がある。Outside-In の手順として、リファクタリング前に現行出力を parity/golden テストで固定する。

## BDD シナリオ（Gherkin）

```gherkin
Scenario: 移行前後でスキャン結果が一致する
  Given 各対象サイトの現行走査コードがある
  And サイトごとの parity/golden テストが先に作成されパスしている
  When 共通 walker へ移行する
  Then スキャンサイズと候補集合が移行前とバイト単位で一致する
```

```gherkin
Scenario: 02 の seam なしでは移行しない
  Given PBI 2026-12-09-02 が未マージである
  When 本 PBI の移行作業を開始しようとする
  Then 作業を開始せず blocked として待機する
```

```gherkin
Scenario: 移行後に全クリーナーテストが通る
  Given 5 サイトの移行が完了している
  When クリーナーの全テストスイートを実行する
  Then すべてパスし clippy も clean である
```

## 受け入れ基準

- [x] サイトごとの parity テストを移行前に作成し、移行前後いずれもパスすること。
- [x] 5 サイトすべてのスキャン出力（スキャンサイズ、候補集合）がバイト単位で同一であること。
- [x] 振る舞い変更がないこと（ユーザー可視の動作・出力に差分なし）。
- [x] `cargo clippy` が clean であること（警告ゼロ）。
- [x] 移行対象は上記 5 サイトに限定し、対象外コードに変更を加えないこと。
- [x] PBI 2026-12-09-02 の seam を利用し、02 マージ前には移行を完了扱いにしないこと。

## テスト戦略

1. サイトごとに parity/golden テストを作成し、現行出力を固定する（移行前にパスを確認）。
2. 1 サイトずつ共通 walker へ移行し、都度 parity テストで一致を検証する。
3. 5 サイト完了後にクリーナーの全テストスイートを実行する。
4. `cargo clippy` および関連する fmt/test ゲートで clean を確認する。

## 見積もり

- 3pt
- 種別: refactor

## DoD

- 上記受け入れ基準のすべてを満たすこと。
- parity/golden テストがリポジトリに残り、移行前後でパスしていること。
- 5 サイトの移行差分がレビュー可能な状態であること。
- clippy clean を含む CI ゲートが通ること。
- 02 への依存が解消済み（02 マージ済み）であること。

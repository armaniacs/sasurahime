# PBI: Web ジョブの履歴記録と explore 迂回の解消（C3）

## 種別・規模・優先度

- 種別: fix（既存の記録欠落の解消）。規模: S（1 SP）
- 優先度: round 12 RICE 1 位（8.0 = Reach 5 / Impact 2 / Confidence 0.8 → 実装着手で解消済み / Effort 1 SP）
- 実行バッチ: Batch 2（直列）。PBI 2026-12-03-01（完了後処理 1 所有者化）の完了後に着手する（同一関数群に依存するため）
- **挙動変更を伴う**: Web から実行した real clean が `sasurahime stats` に計上されるようになる。round 12 のフェーズB/C で候補 C3 としてこの挙動変更を明示の上、ユーザー承認済み

> **訂正（2026-12-03・統合側）**: 実装着手時の再特定により、Web ジョブの real clean は
> BASE 時点で既に本番シーム（`src/batch.rs` の `report_single_target` →
> `write_history_entry_if_needed`）経由で履歴記録されていたことが判明した
> （既存 E2E `tests/web.rs` の `history_records_completed_job` が pin 済み。
> preview ジョブを confirm して実行に移すフローの記録を、フェーズA の監査が
> run_job の関数本体のみを追って取りこぼしていた）。よって「run_job に記録を
> 追加する」スコープは実施すると二重記録になるため中止し、本 PBI の実残内容は
> 「explore clean の手組み履歴（`append_history` 直呼び）を単一所有者へ寄せる +
> 記録契約の pin 強化」として実装した。挙動変更（stats 計上の増加）は発生しなかった。

## ユーザーストーリー

複数の経路（CLI と Web UI）からキャッシュ掃除を実行する利用者として、
`sasurahime stats` に Web から実行した削除も記録されていてほしい。
なぜなら、監査証跡が経路によって欠けると「いつ何を消したか」の記録として信頼できないから。

## ビジネス価値

- 監査証跡（stats / 履歴一覧）の実害が解消される: どの経路で実行しても削除履歴が欠けない
- 履歴記録の契約（dry_run/bytes の判定は所有者だけが行う）が CLI と Web で 1 箇所に集約され、経路ごとの手組み実装が消える
- 測定: Web ジョブ real clean 実行後に `sasurahime stats` と `/api/views/history` の両方で当該分が集計されること（BDD シナリオ 1）

## 背景（round 12 時点の実測）

- CLI の記録は 1 所有者: `src/batch.rs:550-559` の `crate::history::write_history_entry(label, bytes_freed, skipped_count, uses_trash)`。契約 doc により「呼び出し側は dry_run/bytes を再チェックしない」。実装コミット経緯は round 9〜11 の構造化
- Web ジョブ系 real clean（`src/web/api.rs` の `run_job`:2581-2645、`invoke_clean(..., false /* dry_run */, ...)` は :2607）は履歴記録ゼロで完了する（`finish_with_details` は状態更新のみ・`src/web/jobs.rs` の finish_with_details 参照）
- Web explore clean は低レベル API を直接呼び所有者を迂回: `src/web/api.rs:1227-1237` で `HistoryEntry` を手組み（`current_timestamp_rfc3339()`）+ `append_history` 直呼び
- dry-run 系（`run_preview_job` :2208 と `run_batch` 項目ループ :2473 は dry_run=true）は CLI parity 上も記録しない（batch.rs:550 の契約参照）— この挙動は維持する
- 履歴の読み手: `sasurahime stats`（src/main.rs:1959-1969）、Web の `/api/views/history`（api.rs:769-798）

Confidence 0.8 の設計判断（「Web ジョブが履歴に記録されない現状」が意図的仕様か欠落か）は、
ユーザー承認によって解消済み。欠落とみなして修正する方針が確定しており、
挙動変更（Web 分が stats に計上される）も承認されている。この経緯を記録に残す。

## スコープ(この PBI)

- `run_job` の成功完了（dry_run=false の real clean）で `crate::history::write_history_entry` 経由で記録する。失敗・キャンセル・preview は記録しない
- explore clean の手組み `HistoryEntry` 構築をやめ、同一所有者 `write_history_entry` に寄せる（記録内容: cleaner="explore"、freed_bytes、skipped_count、uses_trash — 現行と同一内容。timestamp の書式も `write_history_entry` 内部実装に一本化）
- 履歴書き込み失敗時の扱いは現行 explore と同様に「ログへの記録のみ・クリーン自体は成功扱い」（write_history_entry の契約に従う）

## スコープ外 / 維持する挙動（pin）

- dry-run 系（`run_preview_job` :2208、`run_batch` 項目ループ :2473、いずれも dry_run=true）は記録しない（CLI parity・batch.rs:550 の契約を維持）
- 失敗・キャンセルされたジョブは記録しない
- explore の記録内容は byte 等価（timestamp 書式を含む履歴エントリの JSON 形状は既存 pin に従う）
- git 操作は本 PBI の作業内では行わない（ブランチ・コミット運用は pbi/AGENTS.md の規則に従い、実装 PR で適用）

## BDD受け入れシナリオ

```gherkin
Scenario: Web UI でジョブ real clean が成功すると履歴に 1 行記録される
  Given history.json に CLI クリーンのエントリが記録されている
  When Web UI でジョブとして real clean（dry_run=false）を実行して成功する
  Then history.json に CLI クリーンと同一形状のエントリが 1 行追記される
  And sasurahime stats の集計にその分が現れる
  And /api/views/history の一覧にも現れる

Scenario: preview と失敗・キャンセルされたジョブは履歴に書かれない
  Given Web サーバが起動している
  When preview ジョブ（dry-run）とバッチ preview を実行し、別のジョブを失敗・キャンセルさせる
  Then history.json は 1 行も増えない（0 行）

Scenario: explore clean は所有者経由の記録に変わる
  Given explore clean の対象キャッシュがある
  When explore clean を実行して成功する
  Then 履歴エントリの内容（cleaner 名・freed_bytes・skipped_count・uses_trash）は現行と同一である
  And timestamp の書式は write_history_entry の内部実装と同一である
```

## 受け入れ基準

- [x] run_job 成功時（dry_run=false）に write_history_entry 経由で記録される
- [x] preview/dry-run/失敗/キャンセルは記録されない（pin テスト）
- [x] explore clean が write_history_entry に寄せられ、api.rs から append_history 直呼びと HistoryEntry 手組みが消える
- [x] 新規テスト: web ジョブ成功 → 履歴 1 行（形状 pin）、preview → 0 行、explore → 内容 pin
- [x] 既存テスト（tests/web.rs・src/web/api.rs tests・src/batch.rs tests）が green
- [x] `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test` / `cargo build` 全緑
- [x] docs/WEB-UI.md に履歴記録の挙動を 1 段落追記（ユーザー可視の変化のため）

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- `tests/web.rs` にジョブ実行 → 履歴 assert（シナリオ 1: real clean 成功で履歴 1 行、CLI と同一形状の pin）

### 統合テスト
- preview（dry-run）0 行 pin（シナリオ 2: preview・バッチ preview・失敗・キャンセルで履歴が増えない）

### 単体テスト
- explore 内容 pin（シナリオ 3: cleaner 名・freed_bytes・skipped_count・uses_trash・timestamp 書式が現行と byte 等価）

### Outside-In の進め方
- E2E（Red）→ 統合 → 単体の順にテストを書いて失敗を確認し、実装して Green。TDD（Red → 実装 → Green）

## 実装アプローチ

- **Outside-In**: E2E テストから開始し、失敗を確認してから実装する
- **Red-Green-Refactor**: 各レイヤーで Red → 実装 → Green を回し、Green のたびに手組み箇所を所有者へ寄せるリファクタリングを行う
- 履歴記録は `crate::history::write_history_entry`（単一所有者）へ集約し、`src/web/api.rs` 側の `HistoryEntry` 手組み・`append_history` 直呼びを削除する

## 見積もり

1 SP（round 12 RICE 評価の Effort 1 SP。要チームでの再見積もり）

## 技術的考慮事項

- 依存関係: **PBI 2026-12-03-01（完了後処理 1 所有者化）に依存**。Batch 2（直列）でその後に着手する（同一関数群に依存）
- テスタビリティ: HOME を tempdir に差し替えて history.json を観測する既存パターン（src/batch.rs tests、tests/web.rs）を流用する
- 非機能要件: 履歴書き込みの失敗はクリーン実行の成否に影響させない（所有者契約どおり）
- 挙動変更: Web real clean が stats に計上される（ユーザー承認済み・docs 追記で利用者に明示）

## 実装者向け注記

### 現状コードの確認（round 12 時点で実測済み。着手時に再確認すること）

```bash
cargo test
grep -n "write_history_entry" src/batch.rs src/history.rs src/web/api.rs
grep -n "append_history\|HistoryEntry\|current_timestamp_rfc3339" src/web/api.rs
grep -n "finish_with_details" src/web/jobs.rs
```

- 所有者: `src/batch.rs:550-559`（契約 doc 付き）。ラッパー `write_history_entry_if_needed` が CLI で唯一の判定箇所
- 対象: `src/web/api.rs` の `run_job`:2581-2645（real clean は :2607）、explore 直呼びは :1227-1237
- 依存 PBI 2026-12-03-01 の実装結果によって所有者周りの形状が変わっている可能性があるため、着手時に上記 grep で現状を取り直してから着手する

### 実装手順（Outside-In の縦スライス順）

1. E2E（Red）: `tests/web.rs` に「ジョブ real clean 成功 → history.json に 1 行（CLI と同一形状 pin）→ stats と `/api/views/history` で集計」を書く
2. 統合（Red 確認）: preview・バッチ preview・失敗・キャンセルで 0 行の pin テストを書く
3. 実装: `run_job` の成功完了（dry_run=false）で `crate::history::write_history_entry` 経由で記録する。失敗・キャンセル・preview は通さない
4. explore の寄せ: `api.rs:1227-1237` の手組み `HistoryEntry` 構築と `append_history` 直呼びを削除し、同一所有者へ寄せる（内容は現行と同一・timestamp 書式は所有者内部実装に一本化）
5. 単体: explore 内容 pin テスト（cleaner 名・freed_bytes・skipped_count・uses_trash・timestamp 書式）
6. docs/WEB-UI.md に履歴記録の挙動を 1 段落追記
7. `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test` / `cargo build` を通して完了

### 落とし穴

- **0 バイトの real run は CLI でも記録されない**（src/batch.rs:545-560 の契約 doc。zero-byte runs は記録しない既存ポリシー）。Web 側も同一所有者に寄せるため同一挙動になる。「履歴 1 行」の E2E assert は freed bytes が 0 より大きいフィクスチャで行うこと
- **dry_run/bytes の判定を Web 側で再実装しない**: 契約上、呼び出し側は再チェックしない。判定を複製すると所有者化の意味がなくなる
- **履歴書き込み失敗をクリーン失敗にしない**: `src/history.rs:259` の契約（"Failures are logged"）どおり、ログ記録のみでクリーン自体は成功扱い。テストでもこの挙動を壊さない
- **Web の `run_batch` 項目ループ（:2473）と CLI の `run_batch`（batch.rs:170・:532 で所有者を呼ぶ）を混同しない**: Web のバッチ preview は dry_run=true なので記録しない
- **timestamp を explore 側で持たない**: `current_timestamp_rfc3339()` による手組みを外し、所有者の内部実装に一本化する。byte 等価 pin で守る
- **依存 PBI の影響**: PBI 2026-12-03-01 が完了後処理の所有者を整理する。本 PBI の実装がその所有者表（gate 行家族）に触れる変更になった場合は、pbi/AGENTS.md の規則に従い同一 PR で表を更新する

## Definition of Done

- [x] 全 BDD シナリオが自動テストとして実装されパスする
- [x] 全テスト緑（既存 tests/web.rs・src/web/api.rs tests・src/batch.rs tests を含む）
- [x] `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo build` ゼロ警告
- [x] docs 更新済み（docs/WEB-UI.md に履歴記録の挙動を追記）
- [x] コードレビュー完了

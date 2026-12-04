# PBI: cleaner registry の library 側への縫い目抽出（GUI 前提整備）

出所: `/rust-tauri-gui` スキル Phase 1（2026-12-04 ユーザー承認済みスコープ: Tauri GUI macOS 専用・web UI フルパリティ）。
種別: refactor。規模: 3 SP。依存: なし（PBI 2026-12-04-03 の先行必須）。

## ユーザーストーリー

Tauri GUI（次の PBI）を実装する開発者として、クリーナー登録表（target 表・ファクトリ・
`clean_by_name` 縫い目）が library 側にあってほしい。なぜなら、GUI crate は `sasurahime`
library に依存できるが binary には依存できず、現状の登録表が `src/main.rs`（binary）に
あると GUI が同じ表を複製することになり、CLI/Web/GUI の 3 拠点でクリーナー追加の手順が
分岐してしまうから。

## ビジネス価値

- クリーナー追加（docs/HOWTO-ADD-target.md のフロー）が 1 拠点編集に戻る。複製が許されると
  「GUI だけ対象が古い」「GUI だけ削除安全性が違う」という最悪の不整合が起きうる
- 測定: `grep -rn "define_cleaners!" src/` が library の 1 ファイルのみを指す。
  GUI PBI の diff にクリーナー名のリテラルが 1 つも現れないこと

## 背景（2026-12-04 実装前調査）

- binary 側にのみ存在する共有縫い目（行数はシンボルで再特定すること）:
  - `define_cleaners!` マクロ（main.rs:59〜）: `CleanTarget`（clap enum）・`ALL_TARGETS`・
    `standard_cleaners`・`caches_group_cleaners`・`dispatch_clean` を 1 表から生成
  - `all_cleaners`（main.rs:757）／`clean_by_name`（:1109）／`clean_by_name_with_thin`（:1122）
  - これらが依存する `run_clean_target`・`run_xcode_clean`・`run_hints_clean`
- `run_web_flow`（main.rs:1839）が上記 binary 関数へのクロージャで `WebDeps` を組んでいる
- scan JSON: `scanner.rs:135` `scan_json_document` と `ScanJsonEntry`（:123）が `pub(crate)`。
  web は `refresh_snapshot` 経由でこの文書を使う。GUI も同一文書を使うべきだが現状届かない
- 識別境界（PBI 59）: runtime 文字列と `Cleaner` の一致は `clean_by_name_with_thin` の
  registry 解決 1 箇所に集中している。移動でこの契約を壊さないこと
- GUI/tauri/desktop は `src/`・`pbi/` に未実装（2026-12-04 grep 済み）

## スコープ

- 新設 `src/registry.rs`（lib）へ **移動** するもの:
  - `define_cleaners!` マクロ定義 + 呼び出し（表データ一式）。clap 依存は lib でも可
    （`clap` は package の `[dependencies]` で lib/bin 共通）
  - `CleanTarget` enum（生成物）・`ALL_TARGETS`・`SUPPORTED_TARGETS`/`SPECIAL_TARGETS`
    （`#[cfg(test)]` ピン含む）・`standard_cleaners`・`caches_group_cleaners`・`dispatch_clean`
  - `all_cleaners`・`clean_by_name`・`clean_by_name_with_thin`・`run_clean_target`・
    `run_xcode_clean`・`run_hints_clean`（`pub`）
- main.rs は `use sasurahime::registry::{...}` に差し替えるだけ。CLI の挙動・フラグ・文言は
  **一切変更しない**
- scanner.rs: `scan_json_document`／`ScanJsonEntry` を `pub` に引き上げ、`run_scan_json` が
  行っている risk/denied の組み立てを「文書を返すだけの pub 関数」として分離
  （`run_scan_json` はそれを print する薄い残骸になる）
- `run_web_flow` のクロージャは `registry::*` 呼び出しに向け替え（動作同一）
- クリーナーの実体（`src/cleaners/*`）・`Cleaner` trait・安全系（trash/safety）は無変更

## BDD受け入れシナリオ

```gherkin
Scenario: GUI が CLI と同じ登録表を参照できる
  Given registry 縫い目が library の pub API になっている
  When 新規テストから sasurahime::registry::all_cleaners と ALL_TARGETS を参照する
  Then CLI の clean 可能 target 名と完全一致する (legacy target ピンが移動先で通る)

Scenario: scan JSON 文書が印刷なしで取得できる
  Given scan 縫い目が pub 関数として分離されている
  When 同一の cleaners/home で文書構築関数を呼ぶ
  Then run_scan_json の stdout 出力と同一の JSON 文書が返る (印刷副作用なし)

Scenario: 既存フローの無変更
  Given 移動後のコードベースがある
  When cargo test 全体と web フロー系テストを実行する
  Then 1646 件相当が全緑で、テストの期待値・CLI 出力文言は 1 つも変わらない
```

## 受け入れ基準

- [ ] `src/registry.rs` が新設され、上記スコープの関数が `pub` で library から参照可能
- [ ] main.rs から該当定義が消え、`use` 差し替えのみで CLI/Web フローが動く
      （`git diff src/main.rs` に新規ロジックが無い）
- [ ] `sasurahime::scanner` に scan 文書の pub 構築関数ができ、`run_scan_json` がそれを使う
- [ ] `cargo test` 全緑（テスト数の純減なし — 移動したテストは消さず移す）
- [ ] `cargo clippy --tests -- -D warnings` / `cargo fmt --check` パス
- [ ] `sasurahime web` が手動スモーク（起動 → scan ビュー表示）で現行同様に動く

## テスト戦略（t_wadaスタイル）

- 既存 1646 テストが「移動後も全緑」であることが主な安全網（リグレション = 挙動変化の検出）
- 追加テスト:
  - 単体（registry.rs 内）: 移動してきた `all_cleaners_*` ピン系テストを同じ主張のまま移動
  - 単体（scanner.rs 内）: 「文書構築関数と `run_scan_json` の出力一致」のピン 1 本
    （同一入力で文字列比較。stderr/stdout には出さない）
- E2E 追加はしない（本 PBI は縫い目移動のみ。GUI の E2E は次 PBI の `e2e-gui.sh`）

## スコープ外

- `Cleaner` trait・クリーナー実体・`CleanOptions` の shape 変更
- web API の route/レスポンス shape 変更（`is_web_job_supported_target` の特殊扱いも維持）
- GUI crate の新設（次 PBI）。Cargo workspace 化も次 PBI（本 PBI は単一 crate のまま）
- `dispatch_clean` の External（プラグイン）経路の設計見直し

## 実装者向け注記

### 現状コードの確認

```bash
grep -n "define_cleaners!" src/main.rs
grep -n "fn all_cleaners\|fn clean_by_name\|fn run_clean_target\|fn run_xcode_clean\|fn run_hints_clean" src/main.rs
grep -n "scan_json_document\|ScanJsonEntry" src/scanner.rs src/web/api/snapshot.rs
```

### 実装手順

1. `cargo test` 全緑を確認（baseline: 1646 passed / 46 suites、2026-12-04 実測）
2. `src/registry.rs` を新設し、`define_cleaners!` 定義 + 呼び出しを main.rs から移動
   （移動はカット&ペースト。表の中身・順序・doc comment は 1 文字も変えない）
3. `run_clean_target` → `run_hints_clean` → `run_xcode_clean` → `clean_by_name_with_thin` →
   `clean_by_name` → `all_cleaners` の依存順に移動。lib 側で見えなくなる参照が無いか
   `cargo check` を刻む
4. main.rs は `use sasurahime::registry::{...}` 差し替え。`#[cfg(test)]` の registry ピン
   （main.rs:2400 付近）も registry.rs 側へ移動
5. scanner.rs の文書構築分離 → `run_scan_json` を薄く。web `refresh_snapshot` は無変更で
   通ることを確認
6. `cargo test` / clippy / fmt → 手動スモーク（`sasurahime scan`, `sasurahime web`）

### 落とし穴

- マクロは main.rs の item 順序に依存しうる（`mod caches` の marker 解決等）。
  移動先でも同一順序で定義されるようブロックごと運ぶこと
- `run_clean_target` は spinner・`CleanCancelled`・history guard を触る。`progress`/`history`/
  `batch` は lib のので通るが、binary 側 test-only import（main.rs:8 `freed_message`）の
  行家族所有者表（`src/batch.rs`）をぶつけないこと。gate 行を触ったらその表を同じ PR で更新
- `scan_json_document` の `risks`/`denied` 組み立ては `run_scan_json` 内にある。
  分離時に `denied`（利用不可 target）の算出を取りこぼすと web の合計金額がズレる。
  「文書構築 = run_scan_json が print するものと完全一致」のピンテストで担保
- clap の derive が lib 側に来るため `cargo tree -i clap` で GUI 依存に clap が乗るが
  **許容**（GUI は lib に依存する時点で clap を既に引き取る。追加コスト 0）

## Definition of Done

- [ ] 受け入れ基準の全項目が消化されている
- [ ] タスクレビュー（spec 適合 + 品質）を通過している
- [ ] 統合コミットが PBI 単位で作成されている（`refactor(registry): ...`）

## 経過記録

- 2026-12-04: 起票。Tauri GUI 導入（feat/tauri-gui ブランチ）の Phase 1 として、
  `/rust-tauri-gui` スキルの Zero-Logic-Duplication 不変条件を満たすために縫い目を先に切る。
  baseline: cargo test 1646 passed / 46 suites

# PBI: tests/common/mod.rs 設立と fixture 重複の統合（C5・台帳送りトリガー発火項）

## メタ情報

| 項目 | 値 |
|---|---|
| 種別 | refactor |
| 規模 | M（2 SP） |
| 優先度 | round 12 実行順 3 位（Batch 1 並列: 01∥02∥03∥04） |
| RICE | 4.0（Reach 8 / Impact 1 / Confidence 1.0 / Effort 2 SP） |
| 担当ファイル | `tests/*` + `src/safety.rs` + `src/test_helpers.rs`（クラスタ 2 の裁定により test_helpers 本体は不変。排他確保は維持。後述） |
| 出所 | round 9 台帳送り「tests/ 42 ファイルの fixture 重複全数監査」 |

出所詳細: round 9 からの台帳送り項目「tests/ 42 ファイルの fixture 重複全数監査」。トリガーは「explore 系タスク時に併走」で round 12 で発火し、全数監査実施済み。本 PBI の file:line はその監査結果の実測値である。RICE の根拠は「ほぼ全 PBI が tests/ に触れる」こと（Reach 8）。

## ユーザーストーリー

テストを書く・変える開発者として、疑似 HOME の組み立てや疑似実行ファイルの設置が共通ヘルパーになっていてほしい。なぜなら、E2E spawn ビルダーが 39 コピーに増えており、PATH pin やサンドボックスの変更が数十箇所の同期編集になるから。

## 背景（全数監査の実測値）

共有基盤が `tests/common` として存在しない。src 側の `src/test_helpers.rs`（232 行）は `src/lib.rs:35-36` で `#[cfg(test)]` 宣言されているため tests/ から到達不可（src 側 23 ファイルでの利用は良好）。その結果、tests/ に 8 クラスタの重複が蓄積している。

| # | クラスタ | 実測（file:line は全数監査の実測値） |
|---|---|---|
| 1 | E2E spawn ビルダー `fn sasurahime(home)` | 39 コピー・3 変種。変種 A: `Command::cargo_bin` + env 2 行 ×24。変種 B: chained env ×6（tests/app_support.rs:6、config_warnings.rs:6、library_caches.rs:5、library_logs.rs:5、orphan_containers.rs:6、scan_coverage.rs:9）。変種 C: `env!("CARGO_BIN_EXE_sasurahime")` ×7（tests/ai_agents.rs:50、auto_policy.rs:5、clean_all.rs:5、custom_target.rs:21、dry_run.rs:24、hints.rs:27、project_artifacts.rs:5）。特殊: plugin.rs:6（2 引数 PATH 注入）、coverage.rs:4（home なし）。非採用のインライン: apfs_snapshot.rs:9,20、web.rs:48-59（server 形状で別物）。39 箇所が独立に PATH=/usr/bin:/bin を pin |
| 2 | mtime 加齢 | 正本は `src/test_helpers.rs:135` の set_mtime。コピー: tests/app_support.rs:18、log.rs:13、ai_agents.rs:66。`touch -t` サブプロセス系: clean_all.rs:13、progress.rs:24（set_old_mtime）、auto_policy.rs:19、dry_run.rs:74（make_old_act_cache）。インライン再実装: web.rs:231-238、1708-1715、1941-1951、config.rs:203-207、308-312、history.rs:334-337。ラッパー: test_helpers.rs:147 write_aged_file、ai_agents.rs:77 aged、log.rs:26 write_aged |
| 3 | 偽実行ファイル installer | install_fake_tool generic.rs:13 ≡ npm.rs:12（記録付き）。interactive.rs:15 は記録なしに分岐済み（既発ドリフト）。install_plugin config_warnings.rs:102 ≡ plugin.rs:14。install_fake_uv trash.rs:12 ≡ uv.rs:13。install_script scan_coverage.rs:16。recorded_calls generic.rs:28 ≡ npm.rs:27。`Permissions::from_mode(0o755)` インライン 38 サイト/21 ファイル（plugin.rs 13、scan.rs 5、ollama.rs 4、web.rs 1820/2031/2212、history.rs 3、brew.rs 3 など） |
| 4 | config writer | write_config ai_agents.rs:110 ≡ custom_target.rs:28 ≡ config_warnings.rs:12。write_policy dry_run.rs:68 ≡ auto_policy.rs:13（同型の別名）。write_history history.rs:24。web.rs:31 setup_home + web.rs:236 config_path。config.rs:208-212、314-318 インライン |
| 5 | HOME debris | make_hint_debris auto_policy.rs:376 ≡ clean_all.rs:258。定数 2_097_152 の三重表記（auto_policy.rs:368 HINTS_DEBRIS_BYTES、clean_all.rs:250 HINTS_DEBRIS_BYTES、hints.rs:46 DEBRIS_BYTES）。make_diagnostic_reports dry_run.rs:328 vs hints.rs:50（分岐済み。hints.rs 側は _with_bytes/:70、_log_dir_debris/:85 へ汎化派生）。create_large_log library_logs.rs:12 ≡ progress.rs:18（+create_small_log library_logs.rs:19） |
| 6 | combined_output | ai_agents.rs:58 ≡ custom_target.rs:34 ≡ dry_run.rs:40 ≡ hints.rs:35 + インライン 38 サイト（auto_policy.rs ×9、clean_all.rs ×8、apfs_snapshot.rs ×6、project_artifacts.rs ×5、progress.rs ×2、history.rs ×2、他 ×1） |
| 7 | PBI-102 seam モック | TestRunner ai_agents.rs:180-194 ≡ select_port.rs:42-56。QuietReporter ai_agents.rs:197-204 ≡ select_port.rs:59-68。permanent_opts ai_agents.rs:239-243 ≡ select_port.rs:88-93。tests/AGENTS.md:23 の「各テストが own する」規約の対象は static を持つポートモックであり、これら 3 種は static なしで共有安全 |
| 8 | 環境変数ガード重複 | `src/safety.rs:290-309` の UnsetEnvGuard は `src/test_helpers.rs:169-173` の `EnvGuard::unset` と同一意味の重複。safety.rs 側の正当化コメント「test_helpers::EnvGuard can only set a value」は陳腐化済み（unset は既に実装されている）。利用は safety.rs:322 の 1 箇所のみ |

## ビジネス価値

- PATH pin（/usr/bin:/bin）とサンドボックス設定の変更点が 39 から 1 になり、変更漏れが構造的に起こらなくなる
- 新規テストの作成コストが下がる。round 12 以降のほぼ全 PBI が tests/ に触れるため、共通基盤の早期設立が以降すべての実装の足場になる（RICE Reach 8 の根拠）
- installer の既発ドリフト（interactive.rs の記録なし分岐）をパラメータで吸収し、今後のドリフトを 1 箇所で検知・修正できる
- 測定方法: 移設後のコピー数（spawn 1、installer 1、config writer 1〜2、debris 1 家族、combined_output 1、seam mocks 1）と、`cargo test` の同数 green

## スコープ

### やること

- `tests/common/mod.rs` を新設し、クラスタ 1/3/4/5/6/7 を統合する。mod.rs 形が必須（`tests/common.rs` というファイル形式にすると cargo の自動検出で独立テストバイナリになる）
- クラスタ 2 は下記「クラスタ 2 の裁定」に従い set_mtime を tests/common に 1 コピーする
- クラスタ 8: UnsetEnvGuard を削除し `crate::test_helpers::EnvGuard::unset` に切替、陳腐化コメントを除去する
- interactive.rs の installer ドリフト（記録なし分岐）はパラメータ（記録 on/off）で吸収する。挙動変化は持ち込まない

### 触らないこと（明記）

- tests/AGENTS.md 規約による per-test PromptPort 系 static モック（「各テストが own する」対象）
- src/ 内の挙動特化 CommandRunner モック（trait seam の設計意図）
- tests/history.rs:362 の assert_rfc3339（既に lib に委譲済み）
- クラスタ 1 の非採用インライン: apfs_snapshot.rs:9,20、web.rs:48-59（server 形状で別物）
- `src/test_helpers.rs` 本体（クラスタ 2 の裁定により不変）

## クラスタ 2 の裁定（選択と根拠）

裁定: **set_mtime を tests/common に 1 コピーする。src/test_helpers.rs の tests/ 到達化（`#[cfg(test)]` 外し）はしない。**

根拠:

1. tests/（統合テストバイナリ）は lib を cfg(test) なしでリンクするため、`src/lib.rs:35-36` の `#[cfg(test)]` 宣言を外して無条件 `pub mod`（doc(hidden) 併用）にするしか到達化の方法がない。これは MockRunner・EnvGuard・VerboseGuard がリリースビルドの公開 API 表面に載ることを意味する（doc(hidden) は rustdoc から隠すだけで、API としては公開のまま）
2. tests/ 側が test_helpers から実際に必要としているのは set_mtime だけである（実測: src/test_helpers.rs:131-144。std の `fs::set_times` を使う約 10 行のリーフ関数で、crate 内部型に非依存）。1 コピーのコストは小さく、src 側 23 ファイルの利用形態は一切変わらない
3. リリースビルドと依存グラフへの影響がゼロ。Batch 1 で 3 PBI と並列するため、影響範囲を tests/ + src/safety.rs に閉じられる方が安全
4. クラスタ 8 の `EnvGuard::unset` 切替は crate 内参照（safety.rs から test_helpers）なので、`#[cfg(test)]` 宣言のままで成立する

## BDD 受け入れシナリオ

```gherkin
Scenario: 既存テストは無修正のままで共通ビルダーに載せ替わる
  Given テストファイルが tests/common を参照していない
  When テストファイルに mod common; の 1 行を追加し、ローカルに定義されていたヘルパー呼び出しを common:: 参照へ差し替える
  Then テストロジックは一切変更されない
  And cargo test で既存テストがすべて green のまま同数維持される

Scenario: PATH pin の変更が 1 箇所の修正で全 E2E に反映される
  Given E2E spawn ビルダー sasurahime() が tests/common に 1 件だけ存在する
  And かつて 39 のコピーが独立に PATH=/usr/bin:/bin を pin していた状態は解消されている
  When 開発者が tests/common の PATH pin を 1 箇所だけ変更する
  Then すべての E2E テストが新しい pin で実行される
  And tests/ 配下に pin の重複定義が残らないことを構造確認または pin テストで検証できる

Scenario: UnsetEnvGuard 削除後も HOME 未設定系テストが green である
  Given src/safety.rs の UnsetEnvGuard が crate::test_helpers::EnvGuard::unset に置き換えられている
  And HOME を未設定にするテストが存在する
  When UnsetEnvGuard の定義と陳腐化コメントを削除して cargo test を実行する
  Then HOME 未設定系テストを含む全テストが green である
  And 環境変数はテスト終了後に EnvGuard の Drop 経由で元へ復元される
```

## 受け入れ基準

- [ ] `tests/common/mod.rs` が設立され、クラスタ 1/3/4/5/6/7 が統合されている（コピー数: spawn 39→1、installer 8→1、config writer 8→1〜2、debris 8→1 家族、combined_output 4→1、seam mocks 2→1）
- [ ] 全移設は byte-identical（テスト本文は `common::` 参照への差し替えのみ。テストロジックの書き換えをしない）
- [ ] クラスタ 2 は本 PBI の裁定（set_mtime を tests/common に 1 コピー）どおりに実施している
- [ ] UnsetEnvGuard が削除され、陳腐化コメントも除去されている
- [ ] `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test` 全緑（テスト数の総数が減らないこと）

## テスト戦略

移設は実装ではないため、「統合後に全テストが同数 green」を主検証とする。新規テストの大量追加はしない。

### 主検証（回帰ゲート）

- 各段階の完了ごとに `cargo test` を実行し、テスト総数が減っていないことと全 green を確認する
- 最終ゲート: `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test`

### BDD シナリオの検証方法

- シナリオ 1 と 3 は既存テスト群の green によって検証される（新規テスト不要）
- シナリオ 2 は pin テストまたは構造確認（tests/ 配下に spawn ビルダーと PATH pin の定義が common のみであることを確認する軽量チェック）のどちらかで検証する。追加する場合は既存テストの書き換えを伴わない最小のものに限る

### 段階

1. `tests/common/mod.rs` 設立（クラスタ 7 など依存の少ないものから載せる）
2. 1 クラスタずつ移設し、都度 `cargo test`（推奨順は 7 → 3 → 4 → 5 → 6 → 1 → 2。不変条件は「1 クラスタごとに全緑を確認してから次へ」）
3. UnsetEnvGuard 削除（クラスタ 8）

## 実装アプローチ

- Outside-In の新規 Red → Green サイクルは発生しない。原則は byte-identical な移設である
- 共通ヘルパーは既存の注入方式（`home: &Path` 注入など）をそのまま踏襲し、新しい抽象化を導入しない
- 同一（監査表で ≡ 付き）のヘルパーは 1 実装に統合し、ドリフト済みのもの（interactive.rs installer、hints.rs の派生家族）はパラメータ化で吸収する

## 見積もり

2 SP（規模 M。round 12 RICE 評価の Effort 2 SP）

## 技術的考慮事項

- 依存関係: round 12 の他 PBI への前提依存なし。Batch 1 で 01（src/web/api.rs）、02（src/cleaners/）、04（src/web/{server,assets}.rs）と並列し、担当ファイルが互いに重ならない（ファイル排他）
- ファイル排他: 本 PBI は tests/ 全体 + src/safety.rs を占有する。src/test_helpers.rs はクラスタ 2 の裁定により不変だが、並列安全性のため排他確保は維持する
- テスタビリティ: 共通ビルダー化により、後続の Batch 2/3（PBI 05・06）と今後の全 PBI が共通 fixture を使える
- 非機能要件: リリースバイナリへの影響なし（変更は tests/ と src/safety.rs のみ。src/test_helpers.rs は `#[cfg(test)]` のまま不変）

## 実装者向け注記

### 現状コードの確認（着手前に必ず実行）

```bash
cargo test                                  # 着手前にグリーン確認
ls tests/ | wc -l                           # 42 ファイル
ls tests/common 2>/dev/null                 # 存在しないこと
grep -rn "fn sasurahime" tests/ | wc -l     # 39（クラスタ 1）
grep -rn "2_097_152" tests/                 # 3 箇所（クラスタ 5）
grep -rn "UnsetEnvGuard" src/               # safety.rs のみ
```

全数監査は round 12 で実施済みであり、背景表の file:line が実測値。着手時は上記コマンドでズレがないかを確認するだけで再監査は不要。

### 実装手順

1. `tests/common/mod.rs` を新設する（ディレクトリ + mod.rs 形）
2. クラスタ 7（seam mocks）を tests/common へ移設。tests/ai_agents.rs と select_port.rs に `mod common;` を追加し `cargo test`
3. クラスタ 3（installer。interactive.rs は記録 on/off のパラメータで吸収）→ `cargo test`
4. クラスタ 4（config writer）→ `cargo test`
5. クラスタ 5（HOME debris 家族。定数 2_097_152 は 1 定義に）→ `cargo test`
6. クラスタ 6（combined_output。インライン 38 サイトは置き換え可能なものから）→ `cargo test`
7. クラスタ 1（E2E spawn ビルダー 39 件。特殊変種はパラメータ化）→ `cargo test`
8. クラスタ 2（set_mtime を tests/common に 1 コピーし、mtime 家族を統合）→ `cargo test`
9. クラスタ 8（UnsetEnvGuard 削除 + 陳腐化コメント除去 + `crate::test_helpers::EnvGuard::unset` 切替）→ `cargo test`
10. 最終ゲート: `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test`

### 落とし穴

- **`tests/common.rs`（ファイル形式）にしない**: cargo の自動検出で独立テストバイナリになり、空のテストターゲットが増える。必ず `tests/common/mod.rs`（ディレクトリ + mod.rs）
- **特殊変種を無理に 1 形に押し込めない**: plugin.rs:6（2 引数 PATH 注入）と coverage.rs:4（home なし）はパラメータで表現する。非採用のインライン（apfs_snapshot.rs:9,20、web.rs:48-59）は統合対象外
- **interactive.rs のドリフトは挙動として残す**: 記録なし分岐を「直す」のではなく、installer を記録 on/off パラメータ化して吸収する。挙動変化を持ち込むと byte-identical 原則に反する
- **hints.rs の派生家族を壊さない**: make_diagnostic_reports（dry_run.rs:328）と hints.rs:50 は分岐済みで、hints.rs 側は _with_bytes/:70、_log_dir_debris/:85 へ汎化派生している。家族として 1 所有者に寄せ、派生シグニチャを維持する
- **touch -t 系と set_mtime 系の粒度差**: `touch -t` 系（clean_all.rs:13、progress.rs:24、auto_policy.rs:19、dry_run.rs:74）は秒粒度、set_mtime はそれより細かい。統合で観測可能な振る舞い（テストが assert する mtime の精度）を変えないこと。確信が持てなければそのままの実装で移設し、統合は後続に回す
- **per-test static モックを移さない**: tests/AGENTS.md 規約の「各テストが own する」対象は static を持つポートモック。クラスタ 7 の 3 種（static なし）だけを共有する
- **EnvGuard 切替は cfg(test) 文脈で**: `crate::test_helpers::EnvGuard::unset` は src/lib.rs:35-36 の `#[cfg(test)]` 宣言が前提。safety.rs:322 の利用箇所が test 文脈であることを確認すること。test_helpers を安易に無条件 pub 化してリリースビルドを壊さない（本 PBI では test_helpers は触らない）
- **テスト本文の書き換えをしない**: 差し替えは `common::` 参照のみ。「ついで」のロジック改善や assert の強化を持ち込まない。テスト総数が減らないことと対の条件である

## Definition of Done

- [ ] 全クラスタ統合完了（受け入れ基準のコピー数目標を達成）
- [ ] テスト総数が維持されている（`cargo test` 同数 green）
- [ ] `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test` 全緑
- [ ] コードレビュー完了
- [ ] リファクタリング完了（green 後の追加整理を含む）
- [ ] ドキュメント更新不要を確認（ユーザー向け挙動の変化なし）

## 制約

- git 操作禁止: コミット・ブランチ等の git 操作は行わない。変更はワーキングツリーに留め、git は統合セッションが管理する
- byte-identical: 移設されるヘルパーと呼び出し側の差し替えは意味変更なし。許可されたパラメータ化（interactive.rs 記録 on/off、特殊 spawn 変種、hints.rs 派生家族）を除き実装を変えない
- tests/AGENTS.md の規約遵守: per-test static モック規約など、tests/ 配下の既存規約に従う

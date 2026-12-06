# PBI: agent_guards pinの追跡化（PBI命名規約＋docs/_site除外）

## ユーザーストーリー
実装エージェントとして、PBI命名規約と`docs/_site/`除外を`tests/agent_guards.rs`の実行可能pinとして追跡化してほしい、なぜならAGENTS.mdの文章が削除・縮小されても不変条件が壊れたら`cargo test`で即失敗して検出できるから

## ビジネス価値
- agent-context-audit Phase 2のenforcementをコードで固定する（文章削除に強い）
- 測定: 規約違反ファイル追加時・`.gitignore`から`docs/_site/`削除時に該当テストが赤になること

## BDD受け入れシナリオ

```gherkin
Scenario: PBI命名規約違反を検出する
  Given pbi/直下に規約外の名前（例: `memo-foo.md`）があるとき
  When cargo test pbi_filenames_follow_convention を実行する
  Then テストが失敗し、期待される命名形式がメッセージに表示される

Scenario: _site除外の回帰を検出する
  Given .gitignoreから docs/_site/ 行が消えたとき、または docs/_site/.gitkeep が追跡されたとき
  When cargo test site_build_output_stays_untracked を実行する
  Then テストが失敗し、生成物は追跡しない旨がメッセージに表示される
```

## 受け入れ基準
- [ ] `tests/agent_guards.rs`が追跡対象（`git ls-files`に載る）で`cargo test agent_guards`が緑
- [ ] 規約外PBI名を一時的追加→赤になる回帰確認ができる（negative-verified）
- [ ] `.gitignore`から`docs/_site/`を一時的除去→赤になる回帰確認ができる
- [ ] 本番挙動変更なし（`src/`差分なし）。`cargo clippy --tests -- -D warnings` 0、`cargo fmt --check` clean

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- `cargo test agent_guards -- --nocapture`が緑（＝ユーザーシナリオの最小E2E）

### 統合テスト
- 規約外ファイル名（大文字・type不正・slug空・日付不正）を`is_valid_pbi_name`相当で弾く分岐網羅
- `AGENTS.md`/`PBI-process.md`/`README.md`のexemptが守られること

### 単体テスト
- `is_valid_pbi_name`境界値: `YYYY-MM-DD-NN-type-slug.md`の各要素（桁数・数字・type集合・slug文字種）
- `_site`側: 前後空白行があっても`docs/_site/`行を認識すること

## 実装アプローチ
- **Outside-In**: 失敗テスト（規約外ファイルで赤）→追跡化→緑→リファクタ
- **Red-Green-Refactor**: 既存80行をほぼそのまま追跡化し、不足分だけ境界テスト追加
- **リファクタリング**: `tests/arch_seams.rs`との責務重複を作らない（seam系はarch_seams、規約系はagent_guards）

## 見積もり
1 （要チームでの見積もり。testsのみ80行＋境界pin追加）

## 技術的考慮事項
- 依存関係: なし（`src/`不変）。`tests/arch_seams.rs`とは住み分け（本PBIは規約・生成物除外のみ）
- テスタビリティ: 実ファイル追加なしで赤を確認できる（tempdir＋`is_valid_pbi_name`直叩き）
- 非機能要件: macOS専用制約なし。CIの`make check`/`cargo test --workspace`で自動実行されること

## 実装者向け注記

### 現状コードの確認
```bash
grep -rn "pbi_filenames_follow_convention\|site_build_output_stays_untracked" tests/ src/ pbi/
grep -rn "pbi_filenames\|site_build_output" tests/arch_seams.rs tests/agent_guards.rs
git ls-files "tests/*.rs" | sort
```

既実装確認済み（2026-12-07）: `tests/agent_guards.rs`は未追跡80行、`tests/arch_seams.rs`と重複なし（grep交差0）、`pbi/`内に言及なし。`cargo-sweep-native` plan側はPBI化・実装・マージ済み（PR #20）のため本PBI対象外。

### 実装手順
1. E2E（赤）: 規約外ダミー名・gitignore改変で2テストが赤になることを確認
2. 追跡化（緑）: `git add tests/agent_guards.rs`＋不足する境界pinがあれば追加し`cargo test agent_guards`緑化
3. 全gate: `cargo test --workspace`＋`cargo clippy --tests -- -D warnings`＋`cargo fmt --check`

### 落とし穴
- `arch_seams.rs`の責務（macos_only/deletion_seam/command_runner_seam）に寄せないこと。混ぜるとpinの失敗メッセージが曖昧になる
- PBIファイル名自体が本pinの検査対象になる。新規PBI名は`pbi/YYYY-MM-DD-NN-<type>-<slug>.md`＋type集合`{fix,feat,refactor,investigate,backlog}`を守ること
- `docs/_site/`実物（約900KB）をテストで生成・読込しないこと。存在検査は`.gitkeep`有無＋`.gitignore`行のみに限定する

## Definition of Done
- [ ] 全BDDシナリオが自動テストとして実装されパスする
- [ ] negative-verified（違反注入→赤→復旧で緑）の記録がある
- [ ] `cargo clippy --tests -- -D warnings` 0、`cargo fmt --check` 通る
- [ ] ドキュメント更新不要（testsのみのため）。必要なら`tests/AGENTS.md`に1行追記

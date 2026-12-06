# PBI-process.md ― sasurahime における PBI への取り組みパターン

対象: このプロジェクトを担当するすべての開発者・AIエージェント

---

## 1. PBI ファイルの命名規則

```
pbi/YYYY-MM-DD-NN-<type>-<slug>.md
```

- `<type>` は `fix` / `feat` / `refactor` / `investigate` / `backlog` のいずれか。
- **この規則は `tests/pbi_conventions.rs` が強制する。** 違反ファイル名は CI で失敗し、期待フォーマットがエラーメッセージに示される。

---

## 2. PBI ファイルの構造

新規 PBI は **スキル `pbi:create-bdd` で生成する**。手動で書かない。生成される構成(ユーザーストーリー、BDD シナリオ、テスト戦略、Definition of Done 等)はスキル側の定義に従う。

「実装者向け注記」には `grep` コマンドをそのまま実行できる形で既実装確認手順を含める。

---

## 3. PBI のライフサイクル

```
バックログ → 展開決定 → 実装(TDD) → レビュー(任意) → 完了 → アーカイブ
```

- **バックログ段階**: `backlog-` プレフィックスで `pbi/` に配置。ビジネス価値と受け入れ基準が明確なら実装詳細は薄くてよい。
- **展開決定時**: 連番を確定し、`fix-` / `feat-` 等へリネーム。必要に応じて `.plan/YYYY-MM-DD-<slug>-design.md` に設計ドキュメント。
- **レビュー(任意)**: `/checking-team` または `/code-review`。結果は `.plan/YYYY-MM-DD-review-<slug>.md` に保存。
- **完了・アーカイブ**:

```bash
git mv pbi/2026-05-25-01-fix-example.md .plan/archived/
# .plan/00-INDEX.md の「アーカイブ一覧」に1行追記する
```

---

## 4. 既存コードとの照合(着手前の必須確認)

過去のパターン上「既に実装済み」の可能性が常にある。**着手前に現状コードを必ず確認する**(キーワード grep、`ls src/cleaners/`、`cargo run -- targets`)。

---

## 5. TDD の進め方

テスト階層(E2E → Integration → Unit)、モック規約、共通フィクスチャの置き場所は **`tests/AGENTS.md` を正典とする** — このファイルでは繰り返さない。

- テスト共通ヘルパー: Unit 用は `src/test_helpers.rs`、E2E / Integration 用は `tests/common/mod.rs`。
- 実バイナリの before/after 比較など手動検証でも fake `HOME`(tempdir)を既定にする。実 `HOME` での実行が必要な場合は trash モードを `--permanent` で pin する(実機の `~/.Trash` に触れない)。

---

## 6. ブランチ・コミット戦略

### ブランチ名

```
<type>/<slug>
例: fix/mtime-two-stage-scan
```

### コミットメッセージ(Conventional Commits)

```
feat(core): add mtime fast-path to incremental scan
docs(pbi): archive multi-vault-support PBI
```

※ 自動化なし(hook 基盤なし): 形式の遵守はレビュアーの JUDGMENT に委ねる。

---

## 7. 安全規則・禁止事項

安全規則(mise クロスチェック、`uchg` 対策、`NotFound` 規約、macOS 専用、削除シーム、`CommandRunner` 経由)は **root `AGENTS.md` と pin/テスト群を正とする**:

- `tests/arch_seams.rs` — 削除シーム(`src/trash.rs` / `src/safety.rs` 外の直接削除)、`Command::new` 直接 spawn(`src/command.rs` 外)、非 macOS `cfg` を拒否する。
- 動作レベルの安全規則は各オーナーモジュールの unit/E2E テスト(`src/cleaners/mise.rs`、`src/trash.rs`、`src/command.rs` など)が pin する。

`detect()` / `clean(dry_run=true)` で削除しない、は trait 契約(`src/cleaner.rs` の doc)+ 統合テストで守る。

---

## 8. コマンド

ビルド・テスト・lint は **Makefile と root `AGENTS.md` を正とする**(`make test` / `make ci` / `make test-nextest`)。アプリの動作確認は `cargo run -- --help`、`cargo run -- targets` から。

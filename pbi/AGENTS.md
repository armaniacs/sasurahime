# AGENTS.md — pbi/ クイックリファレンス

`pbi/` はプロダクトバックログ。詳細は `PBI-process.md` の該当節(§番号)を見ること。

- **命名**: `pbi/YYYY-MM-DD-NN-<type>-<slug>.md`、type は `fix` / `feat` / `refactor` / `investigate` / `backlog`。**`tests/pbi_conventions.rs` が強制する**。違反したファイル名は CI で落ちる (§1)。
- **作成**: スキル `pbi:create-bdd` を使う。手動で書かない (§2)。
- **着手前**: `make ci` がグリーンであること + 既実装(重複実装)とアーカイブ済み PBI の確認 (§3, §4)。
- **TDD**: E2E → Integration → Unit。正典は `../tests/AGENTS.md` (§5)。
- **ブランチ/コミット**: `<type>/<slug>`、Conventional Commits。自動検査はないためレビュアーが確認する (§6)。
- **完了**: `git mv pbi/<file> .plan/archived/` + `.plan/00-INDEX.md` に1行追記 (§3)。
- **gate を触る PBI** は `src/batch.rs` の行家族所有者表(status/cancel/note/freed/skip/exit)の該当行を同じ PR で更新する。

詳細: `PBI-process.md`

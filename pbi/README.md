# sasurahime ― プロダクトバックログ

macOS 開発環境の不要ファイルを安全に削除する Rust 製 CLI ツール。

## 現在の状態

- **未着手のバックログ**: `2026-12-04-07-backlog-gui-signing-notarization.md`
  (⚠️ ON HOLD — オーナーの明示的な指示があるまで着手しない)
- **完了済み PBI**: すべて `.plan/archived/`(ローカル履歴)へ退避済み。来歴は `git log --oneline` と `.plan/00-INDEX.md`(ローカル)を参照。

## 設計方針(不変)

- **安全性優先**: 全クリーナーに `--dry-run`。削除は `src/trash.rs` / `src/safety.rs` シーム経由のみ(`tests/arch_seams.rs` が強制)
- **Cleaner trait / CommandRunner trait**: 全クリーナーが共通インターフェイスを実装、外部コマンドはモック可能
- **Outside-In TDD**: 詳細は `../tests/AGENTS.md`
- **macOS 専用**(arm64 + x86_64): `tests/arch_seams.rs` の `macos_only` pin が強制

実績数値(ターゲット数・テスト数)は変動するためここに書かない。実測は `sasurahime targets` と `make test` の結果で確認すること。

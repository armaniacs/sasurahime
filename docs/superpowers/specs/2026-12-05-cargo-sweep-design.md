# cargo-sweep 相当のネイティブ取り込み — 設計書 (B: 責務分離案)

- Date: 2026-12-05
- Status: approved (sections 1-5 confirmed by user)
- Scope: `cargo` = `~/.cargo` 専任 / `project-artifacts` = `target/` 専任。外部バイナリ委譲なし。

## 1. 背景

`sasurahime` の現状:

- `cargo` クリーナー (`src/cleaners/cargo.rs`): `~/.cargo/registry/cache` + HOME配下 (深さ5) の `target/` を丸ごと削除。鮮度を見ない。
- `project-artifacts` クリーナー (`src/cleaners/project_artifacts.rs`): `~/Playground` 配下の `target/` + `Cargo.toml` ペアを mtime 7日で判定。`Manual` 分類。

取り込みたい本家振る舞い (`cargo-sweep` / `cargo-cache` 情報より):

1. `cargo clean` = 丸ごと削除 (再生成可能なので安全)
2. `cargo sweep -r -t 30` = 30日以上アクセスされていないビルド成果物だけ削除
3. `cargo cache -a` = `~/.cargo` の可視化・掃除

合意済み条件: 全部まとめて / プロジェクト単位 mtime / ネイティブ実装のみ / `~/.cargo` は registry全体。

## 2. アーキテクチャ (責務分離)

- `CargoCleaner` から `find_target_dirs(HOME, 深さ5)` の walk を削除し、`~/.cargo` 専任にする。
- per-project の `target/` 掃除は `project-artifacts` に一本化 (`ARTIFACT_RULES` の `("target","Cargo.toml")` ペアはそのまま)。
- リスク分類は現状維持: `cargo` = `Moderate`、`project-artifacts` = `Manual`。`--yes` / `auto` の挙動は変えない。
- 既存 seam は温存: `detect()` は読むだけ、`clean(dry_run, reporter, opts)` 1本、`delete_ledger` + `seam_delete` 経由の削除、`uchg` 対応、`scan-cache` (detect のみ使用、clean は fresh `dir_size`)。

## 3. コンポーネント

### 3.1 `CargoCleaner` (`src/cleaners/cargo.rs`)

- 対象を `~/.cargo/registry/{cache,src}` + `~/.cargo/git/{db,checkouts}` の4固定パスに変更。
- 各パスの `dir_size` を個別に測り、`detect()` は合計を `Pruneable(total)` で返す。`--verbose` 時の `primary_target` は従来通り `registry/cache`。
- `clean()` は存在するパスのみ `delete_ledger` へ渡す。
- 鮮度判定の既定なし。その代わり `CleanOptions` のフィルタを `cargo` でも履行する (現行 `cargo.rs` は `opts` を無視しているため本PBIで是正): 各パスのディレクトリmtimeが `older_than_days` (グローバル `--older-than` と `[cleaner.cargo] older_than_days` の厳しい方) より新しい場合はスキップ、`dir_size` が `larger_than_mb` (同様に厳しい方) 未満の場合はスキップ。除外されたパスはスキップ理由を行表示し、予定バイト数に含めない（SkippedEntry化は削除フェーズの拒否のみ）。フィルタ未指定時は全パスが対象。
- 新規 config キーなし。

### 3.2 `ProjectArtifactsCleaner` (`src/cleaners/project_artifacts.rs`)

- ロジック変更なし。
- `recency_days` (既定7日、`[project-artifacts] recency_days` で変更可) とグローバル `older_than_days` の厳しい方が勝つ現行仕様 (`max()`) を `sweep -t 30` 相当の到達手段にする。
  - 例: `sasurahime clean project-artifacts --older-than 30` / `[policy] older_than_days=30` / `[cleaner.project-artifacts] older_than_days=30`
- `larger_than_mb` も同様に継続。
- `mtimeのみ保護・未コミット変更は見ない` の advisory 文言は維持。

## 4. データフロー

- `scan`: `cargo` は4パスとも `cached_dir_size` に切り替える (現行は `dir_size` 直測り。本PBIで `project-artifacts` と同一の `scan-cache.json` 経路に寄せる。mtimeキー・1時間失効。ミスマッチ時はフル walk へフォールバック)。削除経路はキャッシュを参照せず `dir_size` 再測定。`project-artifacts` は従来通り `detect_artifacts_inner(true)`。対象が重ならないため合計の二重計上なし。
- `clean --dry-run`: 削除せず `planned_result` で予定バイト数を返す。`[dry-run] would remove <path> (<size>)` を行表示 (`cargo` はパス単位、`project-artifacts` は artifact 単位)。
- `clean` 本番: `delete_ledger` + `seam_delete(runner, trash_mode)` 経由。`--permanent` 指定時のみ直削除、それ以外は Trash (`uchg` 自動解除、`is_safe_delete_target` の scope tripwire で拒否 → `SkippedEntry` 化)。削除直前に `dir_size` 再測定。
- `scan --json` / `targets` / GUI レジストリ: 新規ターゲット追加なし (56のまま)。`cargo` の説明文のみ「registry + git checkout」へ更新。

## 5. エラーハンドリング

- `cargo`: 4パスのうち存在しないパスは無視 (残りで集計。全滅時のみ `Clean`)。`~/.cargo` 自体が無い環境でも `Clean` を返す (`is_available` によるスキップはしない)。権限エラー・Trash 拒否は `SkippedEntry(Delete)` 化し残りを継続。部分成功は exit 0、全スキップは exit 1 (`clean all` 契約と同一)。
- `project-artifacts`: 変更なし。`roots` 不存在はスキップ、サイズ0は除外、symlink manifest は検出しない、max_depth 外のソースは保守的に recent 扱い。
- 外部コマンド委譲なしのため `CommandRunner::NotFound` 経路は触らない。

## 6. テスト (Outside-In TDD)

- `cargo.rs` の `find_target_dirs_*` 系 (HOME walk 前提) を削除・置換。4パス集計の unit テスト (有無パターン、`--verbose` 時の `primary_target` 維持、`dry_run` で消さない、`TrashBackendOverrideGuard` で skip 記録・exit 1)。
- `project-artifacts`: 既存テスト維持。新規は `--older-than 30` で10日古プロジェクトが残ること (sweep-30 到達性の pin) のみ。
- E2E: `tempdir` fixture で `~/.cargo` 模擬 + `Cargo.toml/target` ペア模擬の2ケース。
- ゲート: `cargo test` → `cargo clippy --tests -- -D warnings` → `cargo fmt --check`。
- 成功基準: `scan` で二重計上なし、`clean --dry-run` で予定表示、`clean` で Trash 既定・`--permanent` 直削除、`history.json` 記録。

## 7. 非スコープ (YAGNI)

- ファイル単位 atime/mtime の sweep (今回はプロジェクト単位 mtime のみ)。
- 外部 `cargo-sweep` / `cargo-cache` バイナリへの委譲・自動 `cargo install`。
- 新規 config キー、新規ターゲット名、デフォルト `recency_days` の変更 (7日のまま)。
- `registry/index` キャッシュの削除 (インデックス再取得コストが高いため対象外)。
- `rustup` ツールチェーンへの拡大。

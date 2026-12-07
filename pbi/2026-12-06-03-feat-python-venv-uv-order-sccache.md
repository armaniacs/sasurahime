# PBI: Python toolchain回収（.venv検出＋uv prune順序＋sccache）

## ユーザーストーリー
Python/Rust開発者として、不要な `.venv` を検出して消し、その後に `uv cache prune` でハードリンク参照外しまで回収し、残骸の `Mozilla.sccache` も掃除したい、なぜなら実戦で `.venv` 9個 1.2G→104M と `~/.npm/_npx` 987M を回収し、逆順（prune先）では `No unused entries` で1.5G残留したから

## ビジネス価値
- 回収効果: 実戦 1.2GB＋sccache 2.0GB。Python利用者に広く効く
- 順序の教訓（venv削除→prune）をコード化し、誰でも再現可能にする

## BDD受け入れシナリオ
```gherkin
Scenario: venvを消してからpruneする
  Given sandbox配下に stale な .venv が複数あり ~/.cache/uv がハードリンク参照中のとき
  When sasurahime clean python-toolchain（または project-artifacts拡張＋uv）を実行する
  Then .venvのみ削除（ソース・.git保持）→ uv cache prune --force が実行され、prune前後量が報告される

Scenario: sccache残骸を掃除する
  Given ~/Library/Caches/Mozilla.sccache が存在するとき
  When scan/clean する
  Then sccache が候補に載り、削除はディレクトリ単位でTrash経由になる
```

## 受け入れ基準
- [x] `.venv`（`pyvenv.cfg`組）が stale project-artifact として検出される（7日mtime＋manifest組） — `ARTIFACT_RULES` に `(".venv", "pyvenv.cfg")` を追加、`artifact_in` で venv 内側マーカー判定、`RECENCY_SKIP_DIRS` に `.venv` を追加。E2E `scan_detects_stale_venv_as_project_artifact` + 単体境界テスト（マーカーなし/シンボリック/最近接/venv内fresh）で green
- [x] `uv` cleanが `.venv` 削除後に実行される順序になる（単体clean順序または `clean all`/batch順序で保証、少なくともadvisoryで順序案内） — 新規 `clean python-toolchain`（`PythonToolchainCleaner` in `generic.rs`）が phase1 venv削除→phase2 `uv cache prune --force` を構造保証＋両 cleaner の advisory で順序案内。E2E `clean_python_toolchain_prunes_only_after_venv_deletion`（PRUNE_FIRST ガード）+ 単体呼出順ピンで green
- [x] `sccache` targetが `scan`/`targets` に載る（`~/Library/Caches/Mozilla.sccache`） — 新規 `src/cleaners/sccache.rs`（`SccacheCleaner`、ディレクトリ単位・Trash経由、Moderate）＋ registry 行。E2E `targets_lists_python_toolchain_and_sccache` / `scan_detects_sccache_cache_dir` で green
- [x] ソース・`.git`は保持。`pip`/`uv`稼働中の誤削除なし — E2E `clean_project_artifacts_removes_only_the_venv`（main.py保持）、`venv_project_with_git_dir_is_fail_closed`（未検証gitはskip＋exit 1）、単体「runner呼出⊆{chflags, uv}」ピンで green。`Risk::Manual` 維持（project-artifacts 側・composite とも）

## テスト戦略（t_wadaスタイル）
### E2Eテスト
- tempdirに fake venv（pyvenv.cfg＋lib）×N＋fake uv cacheを作り `clean` で venv消・ソース残・prune呼出順をassert（MockRunner呼出順）
### 統合テスト
- `CliCleaner::uv` 呼出順ピン、`PathCleaner` venv検出（pyvenv.cfg必須、実ファイル確認）
### 単体テスト
- venv manifest判定境界（pyvenv.cfgなしは対象外）、sccache path解決、prune失敗時のwarn継続＋skipped記録

## 見積もり
5 （要チームでの見積もり）

## 技術的考慮事項
- 依存関係: `generic.rs` の `CliCleaner::uv/bun/npm` 実装と `project_artifacts.rs` の manifest表（`ARTIFACT_RULES`）を拡張。`uv cache prune` は `safe_delete` シーム外（外部自削除）のため `df`遅延注記を付ける（C3）
- テスタビリティ: `CommandRunner` mockで `uv`/`pip` 有無を切替。HOME隔離必須
- 非機能要件: `.venv` は再生成コストあり（`pip install`）。`Risk` は `Manual`（project-artifacts側）維持

## 実装者向け注記
### 現状コードの確認
```bash
grep -rn "ARTIFACT_RULES\|pyvenv\|\.venv\|sccache\|uv cache prune" src/ | head -40
grep -rn "CliCleaner::uv\|CliCleaner::npm" src/cleaners/generic.rs | head -20
```
未実装確認済み：`.venv`検出なし、sccache targetなし。`uv`自体は実装済みのため順序＋検出が本PBIの差分。
### 実装手順
1. E2E（venv検出＋順序）を赤で書く
2. 統合（manifest拡張＋呼出順）を緑化
3. 単体（境界値）→リファクタ
### 落とし穴
- `.venv`丸消しと中身消しの混同。ソース保持をE2Eで固定すること
- prune先行の逆順にしない。順序をテストでpinすること
- 外部自削除の `uses_trash` 自己申告に頼らない（C3）。注記は `gated_post_clean_note` 経路に乗せること

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする（`tests/python_toolchain.rs` 10件 + `project_artifacts`/`generic`/`sccache` 単体テスト）
- [x] 呼出順序の回帰テストあり（E2E の PRUNE_FIRST ガード + `OrderRecordingRunner` による prune-last ピン）
- [x] clippy 0、fmt clean（`cargo clippy --workspace --all-targets -- -D warnings` / `cargo fmt --check` green）
- [ ] ドキュメント更新済み — 未対応: `docs/`・`README.md`・`CHANGELOG.md` は本タスクの編集禁止ファイルのため未更新（`docs/HOWTO-ADD-target.md` の手順4以降が残作業）

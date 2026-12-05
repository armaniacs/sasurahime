# PBI: cargo-sweep相当のネイティブ取り込み (責務分離)

## ユーザーストーリー
macOSのRust開発者として、使っていないビルド成果物と`~/.cargo`の古いキャッシュだけを安全に消したい、なぜならディスク逼迫時に`target/`丸ごと削除は乱暴で、`cargo-sweep -t 30`相当の鮮度ベース削除と`cargo-cache`相当の可視化を`sasurahime`単体で完結させたいから。

## ビジネス価値
- `sasurahime scan`でRust関連の reclaimable が二重計上なく正直に表示される。
- `sasurahime clean cargo`で`registry/cache・src`+`git/db・checkouts`を掃除でき、`clean project-artifacts --older-than 30`でsweep-30相当に到達できる。
- 測定: 手元再現で上記4点 (scan表示/dry-run/Trash既定/`history.json`記録) が通ること。

## BDD受け入れシナリオ

```gherkin
Scenario: cargoはregistry全体を集計しtargetを触らない
  Given ~/.cargo/registry/cache と registry/src と git/checkouts があり、配下に古いRustプロジェクトの target/ がある
  When sasurahime scan を実行する
  Then cargo行は4パスの合計を表示し、target/分を含まない
  And project-artifacts行が target/分を表示する (二重計上なし)

Scenario: sweep-30相当で古いプロジェクトだけ消える
  Given 10日前に更新されたプロジェクトAと40日前に更新されたプロジェクトBがあり、各々に target/ + Cargo.toml がある
  When sasurahime clean project-artifacts --older-than 30 を実行する
  Then Aのtargetは残り、BのtargetはTrashに移動する

Scenario: cargoのフィルタとdry-runが正直に動く
  Given ~/.cargo/registry/cache (100MB, 40日前) と registry/src (200MB, 2日前) がある
  When sasurahime clean cargo --older-than 30 --dry-run を実行する
  Then 削除予定はcacheのみでsrcはスキップ理由付きで表示され、何も削除されない

Scenario: 存在しないパスは無視される
  Given ~/.cargo/git が存在しない
  When sasurahime clean cargo を実行する
  Then 存在するパスのみ削除され、欠落パスで失敗しない
```

## 受け入れ基準
- [ ] `cargo`がHOME配下の`target/`をwalkしない (find_target_dirs撤去)
- [ ] `cargo`のdetect/clean対象が4固定パス (`registry/cache・src`、`git/db・checkouts`) のみ
- [ ] `cargo`のcleanが`CleanOptions`フィルタ (older_than/larger_than、グローバルと`[cleaner.cargo]`の厳しい方) を履行し、除外はスキップ理由を行表示し予定バイト数に含めない（SkippedEntry化は削除フェーズの拒否のみ）
- [ ] `cargo`のscanが`cached_dir_size`経路 (現行dir_size直測りから切替)、cleanはfresh `dir_size`
- [ ] `project-artifacts`の既定動作不変 (recency_days=7) で、`--older-than 30`等でsweep-30に到達できるpinテストあり
- [ ] `cargo test` green、`cargo clippy --tests -- -D warnings` 0、`cargo fmt --check` clean
- [ ] 設計書 `docs/superpowers/specs/2026-12-05-cargo-sweep-design.md` と整合

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- tempdirをHOMEに見立てた`~/.cargo`模擬 + `Cargo.toml/target`ペア模擬でscan/cleanの二重計上なしを確認

### 統合テスト
- `clean cargo --older-than 30 --dry-run`の足切り・スキップ表示
- `clean project-artifacts --older-than 30`で10日古が残ること

### 単体テスト
- cargo 4パス集計の有無パターン (全滅時はClean)
- `--verbose`時のprimary_target維持 (registry/cache)
- dry_runで消さない、Trash拒否時はskip記録・exit 1 (TrashBackendOverrideGuard)
- 既存`find_target_dirs_*`系の削除・置換

## 実装アプローチ
- **Outside-In**: E2Eテストから開始し、失敗を確認してから実装
- **Red-Green-Refactor**: TDDサイクルを各レイヤーで適用
- **リファクタリング**: グリーンになるたびに品質改善

## 見積もり
5 SP (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: なし (新規クレート・外部バイナリ委譲なし)
- テスタビリティ: SystemCommandRunner + TempDir + TrashBackendOverrideGuard、HOME隔離に注意
- 非機能要件: scanはキャッシュ経路のみ、削除経路はキャッシュ参照禁止。`uchg`/`is_safe_delete_target`はseamに委譲
- リスク分類は変更なし (`cargo`=Moderate、`project-artifacts`=Manual)。`--yes`/`auto`挙動不変

## 実装者向け注記

### 現状コードの確認
着手前に必ず実行すること。2026-12-05時点でsweep未実装を確認済み:
```bash
grep -rn "sweep\|cargo-cache" src/   # scan_cacheのコメントとweb jobsのコメントのみ、機能なし
grep -rn "find_target_dirs\|registry/cache" src/cleaners/cargo.rs
grep -rn "recency_days\|ARTIFACT_RULES" src/cleaners/project_artifacts.rs
sasurahime targets | grep -E "cargo|project-artifacts"
ls pbi/ | tail -5
```
- 既実装: `cargo`は`registry/cache`+HOME walk、`project-artifacts`は7日mtime判定。本PBIは改善タスク (再実装ではない)。

### 実装手順
1. E2E (失敗確認): tempdir HOME模擬でscan二重計上なし + sweep-30選択削除
2. 統合: cargoのフィルタ足切り・dry-run表示
3. 単体: 4パス集計・verbose・skip/exit・project-artifactsのolder-than pin
4. 実装: `src/cleaners/cargo.rs`からHOME walk撤去→4パス集計+`cached_dir_size`+フィルタ履行。`project-artifacts`は無変更 (テストのみ追加)
5. 文言: `cargo`のtargets説明を「registry + git checkout」へ更新 (56件数は不変)
6. ゲート: `cargo test` → `cargo clippy --tests -- -D warnings` → `cargo fmt --check`
7. `batch.rs`の行家族所有者表に触れた場合のみ同PRで更新 (触れない見込み)

### 落とし穴
- `cargo.rs`のcleanは現行`opts`無視 → 本PBIで`older_than/larger_than`のmax解決を入れること (trait契約違反の是正)
- `TempDir`は`/tmp`配下で`is_safe_delete_target`に拒否される → seam拒否のskipテストと混同しない (既存`clean_records_an_unsafe_artifact_path_as_a_skipped_entry`参照)
- `SCAN_CACHE`はテスト間で共有 → poison時は`init`パス分離・直列化に注意
- `registry/index`は対象外 (再取得コスト高)。`roots`既定`~/Playground`は変えない

## Definition of Done
- [ ] 全BDDシナリオが自動テストとして実装されパスする
- [ ] テストカバレッジが基準を満たす（E2E/統合/単体すべて）
- [ ] コードレビュー完了
- [ ] リファクタリング完了（グリーン後）
- [ ] ドキュメント更新済み

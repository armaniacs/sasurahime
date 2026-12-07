# PBI: code_sign_clone対応とAPFS実効量の正直表示

## ユーザーストーリー
macOS開発者として、`code_sign_clone.*` のようなAPFSクローン残骸を安全に掃除し、見かけ（du 22GB）と実回収（df 0.7GB）の乖離を正直に知りたい、なぜなら `du` を回収見込みにそのまま出すと「嘘」と感じ再実行ループに入るから

## ビジネス価値
- 回収効果: 実戦 0.7GiB（見かけ22GB）。効果よりUX誠実さの価値が大きい
- 汎用性: APFS 2軸表示（論理/物理・遅延注記）の全クリーナーへの雛形になる（C1/C2の解消の第一歩）

## BDD受け入れシナリオ
```gherkin
Scenario: clone残骸を親保持で削除する
  Given /private/var/folders/.../X/com.google.Chrome.code_sign_clone/code_sign_clone.{0..14} が存在するとき
  When sasurahime clean <新target> を実行する
  Then code_sign_clone.* のみ削除され親Xは残り、Chrome稼働中はスキップ＋理由表示になる

Scenario: 実効量を正直に表示する
  Given 削除前後で df差分がdu合計より大幅に小さいとき
  When clean が完了する
  Then Freed（論理）とdf差分（物理・遅延あり）が別行表示され、purgeable遅延注記が出る
```

## 受け入れ基準
- [x] 新target（例 `chrome-clone` または `varfolders-clone`）が `scan`/`targets`/`clean --dry-run` に載る → `varfolders-clone` を採用（PBIファイル名のslugに一致）。E2Eでpin: `targets_lists_varfolders_clone`, `scan_shows_the_varfolders_clone_row`, `dry_run_predicts_without_deleting`（`tests/varfolders_clone.rs`）
- [x] 削除は `code_sign_clone.*` のみ。親 `X`・`T` 本体は絶対に消さない（allowlist方式） → `is_clone_remnant`（container名exact + `code_sign_clone.` prefix）が唯一の関門。E2E `clean_deletes_only_clone_files_and_keeps_parents_with_two_axis_display` でX/T/clone-container/sibling残存をassert＋単体allowlist行列
- [x] Chrome稼働中（`pgrep -x Google Chrome`）は既定スキップ（fail-closed）。`Unknown`時は警告＋スキップ → `chrome_hold()` がRunning/Unknownともskip＋reason。E2E `running_chrome_skips_fail_closed` / `unknown_pgrep_deletes_nothing`＋単体probe分岐
- [x] 表示は `Logical freed: X / Physical df delta: Y (APFS clone共有のため乖離あり)` の2軸＋遅延注記 → `two_axis_line()` + `PURGEABLE_NOTE` を実cleanで表示。`bytes_freed` は物理df-delta（論理du-sumは表示のみ）。E2Eで3行ともassert＋単体文言pin

## テスト戦略（t_wadaスタイル）
### E2Eテスト
- tempdir配下に fake `X/com.google.Chrome.code_sign_clone/code_sign_clone.*`＋親Xを再現し `scan`→`clean --dry-run`→`clean` で親残存と2軸表示をassert
### 統合テスト
- `CommandRunner` mock（pgrep稼働/停止/失敗、df前後）で分岐網羅。`safe_delete` seam経由の削除範囲assert
### 単体テスト
- allowlist照合（`code_sign_clone.*`のみ、親・兄弟不一致は拒否）、`free_space_delta` None→0潰しの文言pin、十進/二進の単位表記境界

## 見積もり
5 （要チームでの見積もり。新規クリーナー＋2軸表示の最小実装）

## 技術的考慮事項
- 依存関係: `safety.rs` は `/private/var/folders` tempdirを許可済み（`is_safe_delete_target`）。`fs2::available_space` の測定点は `/System/Volumes/Data` に寄せるか注記（C5）
- テスタビリティ: 実`/private/var/folders`に触れない。constructorにbase dir注入しtempdirで検証。`df`比較は単体assert対象外→E2E/手動表に格下げ（C9）
- 非機能要件: `Risk::Safe` 可否は慎重に（Chrome稼働中削除の危険）。暫定 `Moderate` 推奨

## 実装者向け注記
### 現状コードの確認
```bash
grep -rn "code_sign\|var/folders\|VmSwap\|symlink_scope" src/ | head -30
grep -rn "free_space_delta\|Logical freed\|Physical" src/ | head -30
```
未実装確認済み：clone targetなし。`Logical/Physical`分離はTrash経路のみで汎用なし。`VmSwapCleaner` はreport-onlyの先例として参照。
### 実装手順
1. E2E（fake X＋2軸表示）を赤で書く
2. 統合（pgrep分岐＋allowlist）を赤→緑
3. 単体（allowlist/文言pin）→リファクタ（2軸表示ヘルパーを `batch.rs` へ寄せるかは別PBI判断）
### 落とし穴
- `du`合計を `bytes_freed` にそのまま積むとC2の混同が再発。論理/物理を分離すること
- pgrep fail-open（A1）を繰り返さない。`Unknown` はfail-closedに倒すこと
- 親X削除の誘惑に負けない。`is_safe_delete_target` が通ってもallowlistで絞ること

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする → `tests/varfolders_clone.rs` 6 E2E＋`src/cleaners/varfolders_clone.rs` 16単体/統合。`cargo test --workspace` 100% green
- [x] 親ディレクトリ残存の回帰テストあり → E2E（X/T/container/sibling残存）＋単体（sibling/subdir残存）
- [x] `cargo clippy -- -D warnings` 0、`cargo fmt --check` 通る → 両方確認済み
- [ ] ドキュメント更新済み → 未実施：本PBIの作業範囲では `docs/`・`README.md`・`CHANGELOG.md` は編集禁止のため。`SASURAHIME_VAR_FOLDERS` はrustdocに記載済み

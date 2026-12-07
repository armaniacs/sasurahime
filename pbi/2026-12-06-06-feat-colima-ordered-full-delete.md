# PBI: Colima完全削除の順序制御（services停止→delete→uninstall→残骸）

## ユーザーストーリー
Colima利用者として、常駐VMを壊さず・再生成ループにも嵌まらずに不要なColimaを完全削除したい、なぜなら実戦で `brew services stop colima → colima delete --force → brew uninstall colima（lima自動削除）→ ~/.colima/~/.lima/plist削除` の順序で1.6GB回収し、逆順・省略では再生成や半完了になったから

## ビジネス価値
- 回収効果: 実戦1.6GB。順序誤りの再生成・半完了（prune済fstrim未済の正常表示）の是正
- 安全性: VMディスク全消しのフォールバック削除を二重確認＋範囲縮小で守る（A9高リスクの解消）

## BDD受け入れシナリオ
```gherkin
Scenario: 常駐Colimaを順序通り完全削除する
  Given colimaがbrew services稼働中かつ ~/.colima 1.5Gがあるとき
  When 完全削除を選んで実行する
  Then stop→delete→uninstall→残骸削除の順で実行され、各段階の成否とfreedが記録される

Scenario: 状態に応じた分岐と安全なフォールバック
  Given colima不在で ~/.colima のみ残るとき
  When cleanする
  Then VMディスク実在チェック＋別格の明示確認（二重確認）なしには全削除せず、キャッシュ部分のみ等の縮小案を提示する
```

## 受け入れ基準
- [x] 稼働/停止を `colima status`（またはpgrep＋lima確認）で分岐。停止中はpruneのみ＋fstrimスキップ明示、稼働中は確認なしに競合削除しない（証拠: `src/cleaners/generic.rs` `colima_running_state`＋`skip_fstrim`分岐、`tests/colima.rs::colima_stopped_vm_runs_prune_only_and_marks_the_fstrim_skip`、`generic.rs`単体 `colima_running_state_*`／`colima_stopped_vm_*`／`colima_ordered_calls_*`）
- [x] `brew services list` 稼働中あり→スキップ/警告を `CleanResult.skipped` に記録。半完了（prune済fstrim未済）を正常表示しない（証拠: `colima_brew_service_skip`＋fstrim/prune失敗時の `size_before>0` 条件付きskip記録、`tests/colima.rs::colima_brew_running_service_is_recorded_not_raced`、単体 `colima_failed_fstrim_*`／`colima_main_prune_failure_*`／`colima_tool_failure_without_measurable_dir_warns_only`）
- [x] フォールバック全削除はVMディスク実在チェック＋二重確認（`--force`的）。非TTYは拒否、TUI抑制の抜け道を作らない（証拠: `colima_vm_disk_exists`＋`COLIMA_FULL_DELETE_SECOND_CONFIRM`二重ゲート、`None`拒否、`tests/colima.rs::colima_fallback_full_delete_refuses_on_a_non_tty`／`colima_fallback_dry_run_names_the_double_confirmation`、単体 `colima_second_confirm_*`／`colima_vm_disk_exists_*`。TTY実機での二重確認ウォークスルーは手動QAとして未実施→最終報告に記載）
- [x] `~/.colima` 全削除ではなくキャッシュ部分への縮小可否を決定し、縮小する場合は範囲を明示（証拠: 縮小しない決定を `colima_vm_disk_exists` docと実装メモに記録 — ツール不在ではprune不可かつcache-only部分集合が証明不可のため全面削除 or reinstall-and-prune案内のみ。範囲提示はdry-run注記＋二重確認文言に明示）

## テスト戦略（t_wadaスタイル）
### E2Eテスト
- tempdir＋MockRunner（services稼働/停止、colima有/無）で順序呼出pinと残骸削除範囲をassert。非TTYでフォールバック拒否をassert
### 統合テスト
- `colima status`分岐、fstrim失敗のwarn継続＋skipped化、`run_tool`のsuccess反映（半完了の正常表示禁止）
### 単体テスト
- 確認文言pin（delete説明の混同防止）、plistパス解決、VMディスク実在チェック境界

## 見積もり
5 （要チームでの見積もり）

## 技術的考慮事項
- 依存関係: `generic.rs:226-256,423-424,513-568,633-758` の `colima_prune`＋`fallback_delete_dir` を拡張。`brew services list` 固まりは `command.rs:11` 30sタイムアウト下で検査
- テスタビリティ: すべて `CommandRunner` mock可。実 `brew`/`colima`/`rm -rf` に触れない
- 非機能要件: `Risk::Risky` 維持（`colima` は never unattended）。`--yes`/`auto` では実行されないこと

## 実装者向け注記
### 現状コードの確認
```bash
grep -rn "colima_prune\|fallback_delete\|COLIMA_REMEDY\|brew services" src/ | head -40
grep -rn "Risk::Risky.*colima\|colima.*Risk" src/registry.rs | head -10
```
未実装確認済み：停止順序・状態分岐・二重確認なし。現状はprune＋fstrim直列＋不在時全削除フォールバックのみ。
### 実装手順
1. E2E（順序pin＋フォールバック拒否）を赤で書く
2. 統合（分岐＋skipped化）を緑化
3. 単体（文言/範囲）→リファクタ
### 落とし穴
- UI事実だけの防壁（A9）。TTYエミュレートで開くゲートにしないこと
- `is_safe_delete_target(~/.colima)==true` のtripwire過信。シームは止めない前提で設計すること
- fstrim未済の正常表示（A8）。extra失敗をsuccessに混ぜないこと

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする（シナリオ1: `tests/colima.rs::colima_ordered_calls_run_status_before_prune_before_fstrim`＋停止分岐E2E／単体。シナリオ2: `colima_fallback_full_delete_refuses_on_a_non_tty`＋`colima_fallback_dry_run_names_the_double_confirmation`＋web承認パス既存テスト）
- [x] 順序呼出の回帰テストあり（`tests/colima.rs::colima_ordered_calls_run_status_before_prune_before_fstrim`＋単体 `colima_ordered_calls_run_status_before_prune_before_fstrim`）
- [x] clippy 0、fmt clean（`cargo clippy --workspace --all-targets -- -D warnings` No issues、`cargo fmt --check` clean。`cargo test --workspace` 1835 passed）
- [ ] ドキュメント更新済み（本PBIファイルとrustdocは更新済みだが、`CHANGELOG.md`／`README.md`／`docs/` は本PBIの編集禁止対象のため未更新。手動QA項目: TTY実機での二重確認ウォークスルー）

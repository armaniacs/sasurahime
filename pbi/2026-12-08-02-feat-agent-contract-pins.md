# PBI: エージェント向け安全契約のテスト固定とCLI堅硬化

## ユーザーストーリー
sasurahimeの保守担当者として、4契約の振る舞いがテストで固定されてほしい、なぜなら将来の変更で無人削除の安全性が壊れるのを防ぎたいから

## ビジネス価値
- `--yes` のSafe限定、dry-run無副作用、exit code非対称、Unavailable除外の回帰を自動検出できる
- 外部AIが契約を信頼して呼べる（PBI-01の文書が嘘にならない）
- 測定方法: `cargo test --workspace` で契約違反の混入が即失敗すること

## BDD受け入れシナリオ

```gherkin
Scenario: YesはPruneableなSafeのみ実行する
  Given brew（Safe・Pruneable 2000B）とdocker（Moderate・Pruneable 3000B）がある
  When UnattendedPolicy::Yesで選択する
  Then brewだけがrunに入り、dockerはNeedsExplicitSelectionでskippedに入る

Scenario: Unavailableはrunにもskippedにも入らない
  Given mise（Moderate・Unavailable）がある
  When UnattendedPolicy::Yesで選択する
  Then miseはどちらのリストにも入らない

Scenario: 全スキップの単発はexit 1、バッチ部分成功はexit 0
  Given 単発cleanで全エントリがスキップされた
  When CleanResult::exit_code()を読む
  Then 1が返る
  And clean allの部分成功バッチはexit 0のまま報告される

Scenario: dry-runは何も残さない
  Given hintフローで削除候補がある
  When --dry-runで実行する
  Then 削除もhistory.jsonへの記録も行われない
```

## 受け入れ基準
- [ ] `UnattendedPolicy::Yes` の全Status（Pruneable(0)含む・Unavailable・NotFound・Clean・Unknown）×全Riskの振る舞いが単体テストで固定されている
- [ ] `CleanResult::exit_code()` の3条件（bytes==0＋failed skip→1、それ以外0、Plannedは失敗扱いしない）が単体テストで固定されている
- [ ] 単発→1 / バッチ→0の非対称がE2Eで固定されている（`clean all` 部分成功exit 0 vs 単発all-skipped exit 1）
- [ ] hintフローを含むdry-run無副作用（削除なし・historyなし）がテストで固定されている
- [ ] Safe＋quits_running_appsのAuto/Allでの扱いが「修正する／文書通り明記する」のどちらかに決着し、テストか文書に反映されている（現行は意図的非対称のコメントあり：`src/unattended.rs:632-654`）
- [ ] `make ci` が通る

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- 単発all-skippedがexit 1を返すこと（`clean <empty-target>` 系のspawned-binaryテスト）
- `clean all` 部分成功がexit 0で継続・報告すること
- 文書（PBI-01）の推奨呼び出し列の出力一致

### 統合テスト
- `run_and_exit`（単発）と`run_batch`（バッチ）のexit code分岐
- hintフローのdry-runがhistoryを書かないこと（history-guardフィクスチャで検証）

### 単体テスト
- `unattended.rs` 選択マトリクスの拡張（現行48セル＋全Status分）：`yes_excludes_unavailable_targets_from_both_lists` の全Risk版、`yes_runs_a_pruneable_zero_safe_target` の全Status版
- `cleaner.rs CleanResult::exit_code()` の3条件＋Planned除外
- `batch.rs` の非対称レンダリング（PBI 78 scope fence）の維持
- `delete_entries_all_skipped_reports_exit_code_one`（`src/trash.rs:1091`）の維持

## 実装アプローチ
- **Outside-In**: E2Eテストから開始し、失敗を確認してから実装
- **Red-Green-Refactor**: TDDサイクルを各レイヤーで適用
- **リファクタリング**: グリーンになるたびに品質改善

## 見積もり
5ストーリーポイント （要チームでの見積もり）

## 技術的考慮事項
- 依存関係: PBI-01（文書）とは独立にマージ可能。ただし文言の最終一致はPBI-01と突き合わせる
- テスタビリティ: `src/unattended.rs` のStubCleanerパターンを再利用。`history-guard` / `test-system-root` featureで実HOMEを汚さない（CHANGELOG 0.5.2の隔離を維持）
- 非機能要件: テスト追加による `cargo test --workspace` 時間の増加は `make test-nextest` で計測し、10分超なら分割を検討

## 実装者向け注記

### 現状コードの確認
着手前に必ず実行すること（Phase0確認済み：2026-12-08）。

```bash
# 選択マトリクスの現行ピン
grep -rn "selection_matrix_pins_the_three_policies\|yes_excludes_unavailable\|yes_runs_a_pruneable_zero" src/unattended.rs
# exit codeの現行ピン
grep -rn "exit_code" src/cleaner.rs src/trash.rs src/batch.rs | head -30
# dry-runの到達確認
grep -rn "dry_run" src/main.rs src/hint/mod.rs src/batch.rs | head -30
# Safe+quits非対称のコメント
sed -n '631,655p' src/unattended.rs
```

確認結果：選択マトリクス・exit code・dry-run無副作用は大部分が既実装（`unattended.rs` 48セル、`trash.rs:1091` all-skipped=1、`batch.rs:73` 非対称）。未実装は全Status分のYesカバレッジとE2Eのexit code対比表。よって本PBIは「不足ピンの追加＋CLI穴の決着」タスクとして扱う。

設計書：`docs/superpowers/specs/2026-12-08-agent-contract-design.md` §2

### 実装手順
1. E2Eテストを先に書く（単発all-skipped→1、clean all部分成功→0）。失敗を確認する
2. 統合テストを書く（run_and_exit分岐、hint dry-runのhistoryなし）。失敗を確認する
3. 単体テストを書く（Yes全Status×全Risk、exit_code 3条件）。失敗を確認する
4. テストを通す実装をする。Safe＋quitsのAuto/All非対称は、まず現行振る舞いをテストで固定し、直すべき穴か意図通りかを設計書§2の基準で判断する
5. PBI-01の文書と文言を突き合わせ、`make ci` を通す

### 落とし穴
- `ScanStatus::Pruneable(0)` のSafeはrunに入る（空キャッシュもcleanする）。0バイトの非SafeはNEITHER。混同しやすいのでマトリクスのExpectedをよく読むこと
- `SkipCause::Planned` はdry-run予測であり失敗扱いしない。`is_planned()` の除外を消さないこと
- `clean caches` はpolicy対象外で7つのModerateを無条件実行する（`unattended.rs:54-55`）。Yesマトリクスと混ぜないこと
- テストは実HOMEを汚さないこと（`history-guard` feature必須、system app rootsはフィクスチャ化）

## Definition of Done
- [ ] 全BDDシナリオが自動テストとして実装されパスする
- [ ] テストカバレッジが基準を満たす（E2E/統合/単体すべて）
- [ ] コードレビュー完了
- [ ] リファクタリング完了（グリーン後）
- [ ] ドキュメント更新済み

# PBI: poll_until のタイムアウト診断強化（E2-3）

出所: `pbi/2026-12-03-08-backlog-e2e-test-polish.md` E2-3。種別: test。規模: S（0.5 SP）。
優先度: 本ミニラウンド RICE 3 位（Batch 2・担当ファイル `tests/web.rs`）。RICE 0.8（Reach 2 / Impact 0.25 / Confidence 0.8 / Effort 0.5 SP）。
依存: `2026-12-03-09`（同一ファイルのため seed 右サイズ化の後に実行）。

## ユーザーストーリー

web E2E がタイムアウトで失敗したときの当番の開発者として、panic メッセージに最後の観測状態が
入っていてほしい。なぜなら、現状は `"timed out waiting for condition"` しか出ず、
サーバがどんな応答を返していたのかを捨ててしまうため、失敗の原因特定がローカル再現と
手動計測の付け直しになり、原因が残っている間は何度でも同じコストを払うから。

## ビジネス価値

- E2E 失敗 1 回あたりの原因特定コストが「CI ログだけで推定できる」レベルに上がる
  （最後の HTTP status / body / 判定条件の値が panic に出る）
- flake 調査（nextest retries 2 の失敗ログ）での再現コストが減る
- 測定: 意図的に壊した条件でタイムアウトさせ、panic に最終観測が載ることを RED→GREEN で示す

## 背景（2026-12-03 実測）

- 対象: `tests/web.rs:216` の `poll_until(timeout, step, done)`
- 現状: ループ条件 `done()` が false のまま deadline を過ぎると `panic!("timed out waiting for condition")`
  のみ。最後の `done()` 評価で見えた HTTP status や body は破棄される
- 呼び出し site: `tests/web.rs` 内 14 箇所（90s ×6、60s ×3、30s ×5）。`grep -n "poll_until" tests/web.rs` で再特定
- 設計方針: `done` クロージャの返り型を `bool` → `Option<String>`（None = 完了、Some = 未完了の理由/
  最終観測）に変え、タイムアウト panic に「経過時間 + 最後の Some 文字列」を載せる。
  全 14 site を機械的に移行する（多くは `Some(format!("status={status} body={body}"))` 系の短い記述）。
  クロージャがすでに body を取得している site がほとんどなので追加 HTTP 呼び出しは発生しない

## スコープ

- 対象: `tests/web.rs` の `poll_until` 定義 + 14 呼び出し site のみ。プロダクションコードは**一切変更しない**
- 逸脱時の注意: site によっては複数条件を `&&` で繋げている。理由文字列は「どの条件が false か」を
  区別できる程度にする（完璧な構造化は不要・1 行 format でよい）
- ヘルパーの変更で `HEAVY` の扱いや待機ロジック（step・deadline セマンティクス）は変えない

## BDD受け入れシナリオ

```gherkin
Scenario: タイムアウト時に最後の観測状態が panic に出る
  Given poll_until の条件が常に false を返す状態にする (RED 実験)
  When deadline を超過する
  Then panic メッセージに経過時間と 最後の未完了理由 (status / body 等) が含まれる

Scenario: 既存の待機挙動は変更前と同値
  Given 全 14 site が新しい返り型に移行している
  When web E2E 全体を実行する
  Then 待機完了時の挙動と step/deadline セマンティクスは変更前と同値で 全テスト green する
```

## 受け入れ基準

- [x] `poll_until` が最終観測を保持し、タイムアウト panic に「経過時間 + 最後の未完了理由」を含める
- [x] 14 呼び出し site がすべて移行済み（`grep -c "poll_until" tests/web.rs` で site 数を確認し経過記録に記載）
- [x] RED 実験の証跡: 意図的に壊した条件での panic メッセージ全文を経過記録に貼る（実験後 revert）
- [x] `src/` の変更が 0 行であることを `git diff --stat src/` で確認
- [x] web 関連テスト全 green + `cargo clippy --tests -- -D warnings` / `cargo fmt --check` パス

## テスト戦略（t_wadaスタイル）

- 本 PBI は新規の永続テストを作らない（テストヘルパーの改善）。RED→GREEN は実験ベースで証跡を残す
- RED: 条件を常に false にしてタイムアウトを 1 回起こし、panic 文面に最終観測が載ることを確認
- GREEN: 実験を revert し、全テスト green で確定
- 実行コスト配慮: RED 実験は step を大きく（例: 1s）・timeout を小さく（例: 2s）して数秒で終わらせる

## スコープ外

- 待機ロジックのセマンティクス変更（step・deadline・HEAVY）
- web.rs 以外への展開（`poll_until` を使うのは web.rs のみ。他に同型ヘルパーがあれば別途）
- プロダクションコードへの影響を伴う任何の変更

## Definition of Done

- [x] 受け入れ基準の全項目が消化されている
- [x] RED 実験の panic 文面が記録されている
- [x] タスクレビュー（spec 適合 + 品質）を通過している
- [x] 統合コミットが PBI 単位で作成されている

## 経過記録

- 2026-12-03: 起票。poll_until の現状（tests/web.rs:216）と 14 site の内訳（90s ×6 / 60s ×3 / 30s ×5）は台帳 `2026-12-03-08` 参照。
- 2026-12-03（実装完了）: worktree e2epolish/11 で実装・統合コミット `8a655bd`（tests/web.rs のみ +124/−23）。site 数は PBI 記載どおり 14（定義 1 + 呼び出し 14・行番号は 09 統合で移動）。
  - **新シグネチャ**: `done: impl FnMut() -> Option<String>`（None = 完了 / Some = 未完了の理由）。panic 文面: `poll_until timed out after {elapsed:?} (timeout {timeout:?}, step {step:?}); last observation: {last}`
  - **truncate**: poll_until 側で統一（200 文字以下は全文・超過は先頭 200 文字 + `...`・char 単位）。site 側は `Some(format!("status={status} body={body}"))` の 1 行。複数条件 site（scan_refresh / scan_matches / explore ×2）は `stale_cleared={bool} has_targets={bool}` 形式に名前付き分解・主張は元の `&&` 連鎖と論理同値
  - **設計判断 1 件（受容）**: 指定の "no observation recorded" フォールバックは、panic が done() の Some 返却後にしか到達しないため到達不能コードとなり clippy `-D warnings` に引っかかる → 削除し、理由をコメントに記録。panic 要件（経過時間 + 最終観測）は満たす
  - **RED→GREEN 証跡**（jobs_lifecycle を一時改変・2s/1s）: 変更前 `timed out waiting for condition`（観測なし）→ 変更後 `poll_until timed out after 2.015s (timeout 2s, step 1s); last observation: status=404 body={"error":{"code":"unknown_job",...}}`。truncate 検証: 341 文字観測が 200 文字 + `...` に打ち切り。実験後 revert 済み
  - 待機セマンティクス（step・deadline・HEAVY）無変更。タスクレビュー Approved（Critical/Important 0）

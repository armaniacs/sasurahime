# PBI: web クリーン完了後処理の 1 所有者化（C1）

出所: `pbi/2026-12-03-00-backlog-holistic-round12.md` C1。種別: refactor。規模: M（2 SP）。
優先度: round 12 実行順 1 位（Batch 1 並列・担当ファイル `src/web/api.rs`）。RICE 2.5（Reach 5 / Impact 1 / Confidence 1.0 / Effort 2 SP）。根拠: web 実行系の変更時に常に関与する重複の構造的排除。
依存: なし（Batch 1 で並列実行）。後続 PBI `2026-12-03-05`（web ジョブ履歴記録）と `2026-12-03-06`（api.rs 責務分割）の土台になる。

## ユーザーストーリー

Web UI のジョブ実行系を保守する開発者として、クリーン完了後の後処理（skipped details・sudo 特例・エラー分類・イベント発行）が 1 箇所に集約されていてほしい。なぜなら、新しい後処理（例: 新クリーナー特例）を足すたびに 3〜4 箇所の同型コードを同期修正するのは漏れとバグの温床だから。

## ビジネス価値

- Ok/Err の後段処理の所有者が 1 関数になり、後処理追加・変更時の同期修正箇所が 3〜4 箇所から 1 箇所になる
- apfs-snapshot の sudo 特例の所有者が 1 箇所になり、特例追加時の取りこぼしを構造的に防ぐ
- 測定: 後処理の同型ブロックが api.rs 内で 1 定義になり、parity テスト（外部挙動 byte 等価）が green のまま統合が完了すること

## 背景（round 12 フェーズA 実測）

以下は 2026-12-03 時点の実測（file:line）。着手時に行番号はずれている可能性があるため、シンボル名で再特定すること。

- Ok 結果の後段が同型で 3 重複: `src/web/api.rs` の `run_job`（2613-2641）、`run_batch` 項目ループ（2474-2533）、`run_preview_job`（2220-2273）
- 共通パターン: Ok → `build_skipped_details(&result.skipped, &state.deps.home)` + `target == "apfs-snapshot"` のときだけ `extract_apfs_sudo_commands` + finish 系（`finish_with_details` / `set_preview_details` / `finish_preview_with_details`）+ `push_event`（done / preview）。Err → `classify_error_summary` + eprintln + error イベント
- apfs-snapshot の sudo 特例が `run_job`（2617-2621）と `run_batch`（2480-2484）の 2 箇所に散在
- さらに scoped heartbeat スキャフォールド（`std::thread::scope` + `spawn_scoped_heartbeat` + reporter 構築）が 6 箇所に同型（api.rs の 394-395、965-966、1204-1205、2201-2202、2423-2424、2600-2601）。本 PBI では完了後処理の統合を主対象とし、スキャフォールド統合は任意の副目標とする（無理なら次の分割 PBI に残す。主目標の完了を阻害しないこと）

## BDD受け入れシナリオ

```gherkin
Scenario: run_job の成功後処理が統合 1 関数経由で従来と完全一致する
  Given web サーバが起動し ジョブ registry が初期化されている
  When run_job のクリーンが Ok で完了する
  Then skipped details の構築 sudo 特例の適用 finish 系の呼び出し done イベントの発行が すべて統合 1 関数経由で行われる
  And HTTP 応答とイベント列と registry 状態が統合前と完全一致する (parity)

Scenario: apfs-snapshot 以外のターゲットでは sudo 特例が発動しない
  Given apfs-snapshot 以外のターゲットでクリーンが Ok で完了する
  When 統合 1 関数が後処理を実行する
  Then extract_apfs_sudo_commands は呼ばれず sudo コマンド列は空のまま維持される
  And 統合前と同じイベント列になる

Scenario: クリーンが Err で終わった場合もエラー後処理が従来一致する
  Given web サーバが起動し クリーン実行がエラーで終わる
  When 統合 1 関数がエラー後処理を実行する
  Then classify_error_summary 経由の要約と eprintln 出力と error イベントが統合前と一致する
```

## 受け入れ基準

- [ ] Ok/Err 後段が 1 関数（例: `finish_clean_outcome` 的な 1 所有者）に集約され、`run_job` / `run_preview_job` / `run_batch` から呼ばれる
- [ ] 外部挙動（HTTP 応答・イベント列・registry 状態・eprintln 文言）は byte 等価。parity テストを先に pin してから統合する
- [ ] apfs-snapshot sudo 特例の所有者が 1 箇所になる
- [ ] `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / 対象テスト（web 関連）全緑
- [ ] 既存の api.rs 内 tests（3112 行以降の `mod tests`）が無修正で green 維持

## テスト戦略（t_wadaスタイル）

### Outside-In の順序

1. まず現行挙動の parity pin（イベント列・registry 状態を Golden として pin する統合テスト）を書いて green を確認する
2. 統合 1 関数へ後処理を寄せる実装を行う
3. pin が green のまま完了する（pin は最終テストとして残す）

### E2Eテスト
- `tests/web.rs` の既存ジョブ系テストが green 継続すること

### 統合テスト
- parity pin: `run_job` / `run_preview_job` / `run_batch` の Ok 結果・Err 結果それぞれで、HTTP 応答・イベント列・registry 状態を統合前の Golden と突き合わせる

### 単体テスト
- 統合 1 関数の分岐: apfs-snapshot のときだけ sudo 特例が適用されること
- 3 つの finish 系（`finish_with_details` / `set_preview_details` / `finish_preview_with_details`）が呼び分けられること

## 実装アプローチ

- **Outside-In**: parity pin（E2E/統合）を先に置き、そこから統合実装に入る。Red-Green-Refactor の Red は「統合前の現行挙動の pin」として機能させる
- 挙動を一切変えない純粋な refactor として行う。新しい振る舞いの追加はこの PBI ではしない（後続 `2026-12-03-05` / `2026-12-03-06` がこの土台の上で行う）

## 見積もり

2 SP（M）

## 技術的考慮事項

- 依存関係: なし。Batch 1 の並列 4 件（01 / 02 / 03 / 04）と担当ファイルが互いに重ならないため並列実行可能
- テスタビリティ: parity pin は既存の `CommandRunner` モック・テストフィクスチャの流儀に従う（`tests/AGENTS.md` 参照）
- 非機能要件: 挙動不変（byte-identical）。eprintln の文言も含めて 1 文字も変えない

## 実装者向け注記

### 現状コードの確認

本 PBI の file:line は round 12（2026-12-03）の実測値。着手時点でコードが動いている可能性があるため、行番号ではなくシンボル名で特定すること:

```bash
grep -n "build_skipped_details\|classify_error_summary\|extract_apfs_sudo_commands" src/web/api.rs
grep -n "finish_with_details\|set_preview_details\|finish_preview_with_details" src/web/api.rs
grep -n "spawn_scoped_heartbeat\|thread::scope" src/web/api.rs
```

### 実装手順

1. parity pin を先に書く（`run_job` / `run_preview_job` / `run_batch` × Ok / Err の Golden pin）。この時点で green を確認
2. Ok/Err 後段を 1 関数に集約する（モード差: 通常ジョブ / preview は引数または列挙で吸収）
3. apfs-snapshot sudo 特例を集約関数の 1 箇所へ移す
4. parity pin と `tests/web.rs` が green のまま完了
5. 任意の副目標: scoped heartbeat スキャフォールドの統合（6 箇所）。parity pin が壊れる・手間が 2 SP を超える場合は中止して次の分割 PBI に残し、本 PBI の完了条件には入れない
6. `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / web 関連テスト全緑を確認

### 落とし穴

- finish 系は 3 種類ある（`finish_with_details` / `set_preview_details` / `finish_preview_with_details`）。統合関数がこの呼び分けを漏らすと registry 状態がズレる。parity pin で拾うこと
- `push_event` のイベント種別と順序（done / preview / error）を 1 文字も変えない。フロント側の見た目はイベント列に依存する
- eprintln の文言変更も挙動変更とみなす。ログ確認の parity pin があれば拾える
- 行番号は参考値。2613-2641 等を機械的に信頼して編集しない

## 制約

- git 操作禁止（コミットは統合側が行う）
- `pbi/` の他ファイル編集禁止（本ファイルの新規作成のみ）
- 挙動不変（byte-identical）

## Definition of Done

- [ ] 全 BDD シナリオが自動テストとして実装されパスする
- [ ] parity pin で byte 等価を確認する
- [ ] `cargo clippy --tests -- -D warnings` / `cargo fmt --check` ゼロ警告
- [ ] コードレビュー完了
- [ ] リファクタリング完了（Ok/Err 後段の 1 所有者化）

# PBI: `ai_agents` クリーナーに agent テーブル seam を敷く（C4・PBI 2026-12-02-02 の前提整備）

- 種別: refactor / 規模: M（2 SP）
- 出所: holistic-code-improvement round 12 の C4（台帳: `pbi/2026-12-03-00-backlog-holistic-round12.md`）
- 優先度: round 12 実行順 2 位（Batch 1 並列・担当ファイル `src/cleaners/` 配下）。RICE 5.0（Reach 5 / Impact 2 / Confidence 1.0 / Effort 2 SP）
- 依存: **PBI 2026-12-02-02 本体の着手前提**（ユーザー裁定: 前提整備のみ今回実装、本体は次ラウンド/ユーザー着手）

## ユーザーストーリー

ai-agents クリーナーにエージェントを追加する開発者として、ルート・表示名・許可形状が 1 つのテーブル行で足せる構造になっていてほしい。なぜなら、現状は agent 次元がデータ化されておらず、2 つ目のエージェントを足すとコピーブロック増殖と候補 id 衝突が起きるから。

## 背景（file:line 実測）

### agent 次元が存在しない

- `src/cleaners/ai_agents.rs` は単一根 `CLAUDE_ROOT = ".claude"`（:42）
- `classify_rel` が agent 非依存の裸コンポーネント照合（:116-142）
- 候補 id が root 相対文字列（:324、:351、:380 — 例 `"shell-snapshots/old.sh"`）
- config が単一キー `[cleaner.ai-agents]`（:445-447 `with_config`）
- `root()`（:451-453）と存在ゲートが単一根前提（:498、:534、:604-606、:650）

### id 衝突リスク

2 エージェントが同名サブディレクトリ（例: `log/`）を持つと id が衝突し、`clean_selected`（:501-512、fail-closed で forged id は削除しない・テスト :1265-1284）の id 照合が誤マッチ/欠落する。

### 所内の参照モデル

`src/cleaners/app_support.rs:23-102` の `AppSupportTarget` テーブル。

### 重複実装の棚卸し（統一しないものを含む）

- 年齢ゲートの 4 実装:
  - `ai_agents.rs:228-233`（厳密 `>`）≡ `src/cleaners/log.rs:89-97`（厳密 `>`）— 共通ヘルパー化の対象
  - `src/cleaners/app_support.rs:967-971`（**日粒度 `>=` — 意図的に異なる意味**。統一しない、pin のみ）
  - `src/cleaners/generic.rs:904-927`（`#[cfg(test)]`）— ヘルパー利用側
- `newest_mtime` の双子:
  - `ai_agents.rs:241-255`（再帰・サブツリーにファイルがないときだけ自ディレクトリ mtime）
  - `app_support.rs:928-936`（浅い・常に自ディレクトリ mtime）
  - **契約が異なるため統一しない**、doc で差異を記録
- PBI 2026-12-02-02 は年齢ゲート再利用を期待（同 PBI :79）するが、現状は private で不可能

## ビジネス価値

- 進行中 PBI 2026-12-02-02（OpenCode/Codex/Gemini 追加）が想定する「表駆動の追加」には agent 次元の骨格が必要。このままだと同 PBI 自身の再計画トリップワイヤ（`pbi/2026-12-02-02-feat-ai-agents-add-opencode-codex-gemini.md:84`「骨格の変更(ポリシー分岐の新設など)が必要になった時点で、本 PBI は分割過剰と判断して中断・再計画する」）が確実に発火する
- agent 次元がテーブル行になれば、2 つ目以降のエージェント追加が「1 行追加 + 許可形状の記述」に縮む
- 測定: BDD シナリオ 1〜3 の自動テスト化と、既存テストの最小修正 green

## スコープ（この PBI）

- `AgentTarget` 風のテーブル構造（root・display・shapes・ポリシー区分）を導入し、現行の Claude Code 定義を 1 行として載せる
- 候補 id を agent プレフィックス付きに変更（単一エージェントでは外部から見える id の変化になるため、**id 変更は許容**するが scan 出力・selectable_items・clean_selected の整合を pin する）
- 年齢ゲートの共通ヘルパー化（ai_agents/log/generic の厳密 `>` を 1 所有者へ。app_support の日粒度 `>=` は「意図的差異」として pin のみ）
- PBI 2026-12-02-02 の実装手順セクションを新 seam 前提に更新する（この PBI の成果物の 1 つ。update するのは `pbi/2026-12-02-02-feat-ai-agents-add-opencode-codex-gemini.md` の「実装者向け注記」内の該当箇所のみ）
- 単一 Claude Code エージェントの挙動は byte 不変（id の agent プレフィックス分を除く）

## スコープ外（PBI 2026-12-02-02 本体）

- Codex 2 要素セッションファイル
- Gemini per-subdir 加齢ディレクトリ
- 単一 DB 拒否
- opencode logs との二重計上ガード
- `~/.codex` 等の新 root 追加本体

## BDD受け入れシナリオ

```gherkin
Scenario: 単一エージェント（Claude Code）の検出と削除は統合前と同等である
  Given 疑似 HOME の .claude 配下に統合前と同じフィクスチャ（例: shell-snapshots/old.sh）がある
  When ユーザーが sasurahime scan を実行する
  Then ai-agents の候補一覧は統合前と byte 等価である（候補 id の agent プレフィックス分を除く）
  And プレフィックス付きの候補 id 形状は pin テストで明示されている
  When 候補を選んでクリーンを実行する
  Then 削除結果は統合前と同一である

Scenario: テーブルの 2 行目（未導入扱い）は既存行の挙動を変えない
  Given agent テーブルにダミー root の 2 行目が登録されている
  And 実環境にその root は存在しない（is_available false）
  When ユーザーが sasurahime scan を実行する
  Then 2 行目は「未導入」としてスキップされ、エラーにならない
  And Claude Code 行の候補・削除結果は 2 行目追加前と変わらない

Scenario: 年齢ゲートの共通ヘルパーは既存テストを無修正で通す
  Given 厳密な `>` 比較の年齢ゲートが 1 所有者（共通ヘルパー）として存在する
  When ai_agents / log / generic の既存の年齢境界テストを無修正で実行する
  Then すべて green になる
  And app_support の日粒度 `>=` は現行のまま維持されている（pin テスト または doc で固定）
```

## 受け入れ基準

- [x] agent 定義がテーブル（構造体の行）で表現され、`classify_rel`・存在ゲート・`with_config` がテーブル駆動になる
- [x] 候補 id が agent プレフィックス付きになり、`clean_selected` の照合テストが pin される
- [x] 年齢ゲート（厳密 `>`）が 1 所有者になり、ai_agents/log/generic から利用される。app_support は現行 `>=` を維持（pin テスト or doc）
- [x] `newest_mtime` 2 種の契約差異が doc に記録される
- [x] PBI 2026-12-02-02 の実装手順が新 seam 前提に更新済み
- [x] 既存の ai_agents テスト群（`src/cleaners/ai_agents.rs:694` 以降の tests モジュール、ファイル全体 1442 行）が最小修正で green
- [x] `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test` 全緑

## テスト戦略（t_wadaスタイル）

**parity pin 先行**（単一エージェントの detect 出力・clean 結果を Golden 化）→ テーブル化 → pin 維持。

### E2Eテスト

- `tests/ai_agents.rs`: シナリオ 1（parity pin・Golden 化）とシナリオ 2（ダミー 2 行目のスキップ）を最初に書く → Red

### 統合テスト

- scan 出力・selectable_items・clean_selected を横断した id 照合の整合（fail-closed の維持、`ai_agents.rs:1265-1284` 相当）
- config（`[cleaner.ai-agents]`）との結合がテーブル駆動後も効くこと

### 単体テスト

- 年齢ゲート共通ヘルパーの境界値（厳密 `>`: ちょうど N 日は対象外）
- app_support の日粒度 `>=` が変わっていないことの pin
- テーブル行駆動の `classify_rel`・存在ゲート

## 実装アプローチ

- **Outside-In**: E2E（`tests/ai_agents.rs`）→ 統合 → 単体の順に Red → 実装 → Green
- まず現行挙動を Golden として pin してからテーブル化し、以降のリファクタリング中も pin が動き続けることを確認する（Red-Green-Refactor）
- id プレフィックス化は pin を先に更新してから内部を差し替える

## 見積もり

2 SP（M。要チームでの見積もり）

## 技術的考慮事項

- 依存関係: **PBI 2026-12-02-02 本体の着手前提**（ユーザー裁定: 前提整備のみ今回実装、本体は次ラウンド/ユーザー着手）。round 12 台帳では Batch 1 並列・担当ファイル `src/cleaners/{ai_agents,log,generic}.rs` + 共有ヘルパー配置先
- 参照モデル: `AppSupportTarget`（`src/cleaners/app_support.rs:23-102`）を構造の手本にするが、年齢ゲートと `newest_mtime` は**契約差異があるため統一しない**
- テスタビリティ: `home: &Path` 注入・純 fs 操作。外部コマンド不要
- 非機能要件: fail-closed（forged id は削除しない）を維持。ゴミ箱移動既定・`--permanent`・symlink 拒否は既存ヘルパー共有のまま

## 実装者向け注記

### 現状コードの確認（着手前に必ず実行）

```bash
cargo test
# agent 次元が未実装であることの再確認（2026-12-03 時点で AgentTarget 等は src/ に存在しないことを確認済み）
grep -rn "AgentTarget\|AgentSpec\|agent_prefix" src/
grep -n "CLAUDE_ROOT\|fn classify_rel\|fn with_config\|fn root" src/cleaners/ai_agents.rs
grep -rn "newest_mtime\|is_older_than" src/cleaners/
ls .plan/archived/ | grep -iE "agent|ai-agents"   # 同種 PBI の重複確認
```

### 実装手順（Outside-In の縦スライス順・parity pin 先行）

1. parity pin の Golden 化: 現行単一エージェント（Claude Code）の detect 出力・clean 結果を `tests/ai_agents.rs` に pin し、agent プレフィックス付きの新 id 形状もここで pin する → Red
2. `AgentTarget` 風のテーブル（root・display・shapes・ポリシー区分）を導入し、Claude Code 定義を 1 行として載せる。`classify_rel`・存在ゲート（:498、:534、:604-606、:650）・`with_config`（:445-447）・`root()`（:451-453）をテーブル駆動へ
3. 候補 id を agent プレフィックス付きへ変更（:324、:351、:380）し、`clean_selected`（:501-512）の照合と selectable_items の整合 pin を更新する
4. 年齢ゲート共通ヘルパーを 1 所有者として新設し、ai_agents/log/generic から利用させる。app_support の日粒度 `>=` は現行維持（pin テスト or doc）
5. `newest_mtime` 2 種の契約差異を doc（モジュール doc コメント等）に記録する
6. `pbi/2026-12-02-02-feat-ai-agents-add-opencode-codex-gemini.md` の「実装者向け注記」内の該当箇所（実装手順）を新 seam 前提に更新する（この PBI の成果物。更新は同セクションのみに留める）
7. `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test` 全緑を確認

### 落とし穴

- id プレフィックス化は**外部から見える id の変化**である。scan 出力・selectable_items・clean_selected・config（id を参照する per-cleaner フィルタがないか）の整合を pin してから内部を差し替えること
- 年齢ゲートの統一対象は厳密 `>` の ai_agents・log・generic（generic は `#[cfg(test)]`）の 3 実装だけ。app_support の日粒度 `>=` を「バグ」と思って統一すると日境界で削除対象が変わり、意味が壊れる
- `newest_mtime` は ai_agents 版（再帰・サブツリーにファイルがないときだけ自ディレクトリ mtime）と app_support 版（浅い・常に自ディレクトリ mtime）で契約が異なる。共通化せず doc で差異を記録すること
- テーブル 2 行目の動作確認に使うダミー root は実環境に存在してはならない（is_available false のスキップ経路の pin を兼ねる）
- 既存 tests モジュール（`src/cleaners/ai_agents.rs:694` 以降）は最小修正で green にすること。Golden pin の更新以外の大幅書き換えはスコープ外

## 制約

- git 操作禁止
- `pbi/` の編集はこの PBI ファイルと `pbi/2026-12-02-02-feat-ai-agents-add-opencode-codex-gemini.md` の「実装者向け注記」のみ。他の `pbi/` ファイルは編集しない
- 単一 Claude Code エージェントのユーザーから見える挙動は byte 不変（候補 id の agent プレフィックス分を除き、pin で明示）

## Definition of Done

- [x] 全 BDD シナリオが自動テストとして実装されパスする
- [x] 全テスト緑（`cargo test`）
- [x] `cargo clippy --tests -- -D warnings` と `cargo fmt --check` ゼロ警告
- [x] コードレビュー完了
- [x] PBI 2026-12-02-02 の実装手順更新完了
- [x] リファクタリング完了（parity pin が最後まで維持されていること）

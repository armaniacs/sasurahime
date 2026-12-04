出所: holistic-code-improvement round 12（継続ラウンド・差分スコープ）。フェーズA のレビューは holistic-code-review の手順（地図化 → 4観点 → file:line 実測）+ explore サブエージェント 2 体（tests/ fixture 全数監査・ai_agents 構造監査）で実施。報告書全文は会話ログ参照。

フェーズ0 確定値: 型検査 `cargo check` / lint `cargo clippy --tests -- -D warnings` + `cargo fmt --check` / テスト `cargo test`（nextest 利用可） / ビルド `cargo build`。INDEX = `.plan/00-INDEX.md`。アーカイブ先 = `.plan/archived/`（gitignored、`git mv` で移動）。ラウンド番号は round 11（autonomous-task-closer テスト最適化）が使用済みのため round 12。

# 2026-12-03-00-backlog-holistic-round12 — 大局的コード改善 round 12 台帳

## スコープ裁定（継続ラウンド）

- 差分スコープ: round 10（2026-11-21）以降に追加されたコード + 発火済み台帳トリガー。round 1〜11 で閉じたテーマ（CLI 計上・表示統合、BatchOptions、trait 裁定、scan-cache、trash override、exit-path、RFC3339 等）は再審査しない
- 進行中 PBI 裁定（ユーザー確認済み）: `2026-12-02-02-feat-ai-agents-add-opencode-codex-gemini.md` は **C4（前提整備）のみ今回実装**。3ツール追加本体は整備後の次ラウンド/ユーザー着手に残す
- 積み残しの graphify 再生成はユーザー指示で今回ラウンドに含める（C7）

## DoD 反映漏れ棚卸し

`pbi/` 直下の非台帳 PBI は `2026-12-02-02` のみ。チェックボックス全 `[ ]`、実装コミットなし、`src/cleaners/` に codex/gemini 実装なし（log.rs の opencode ログのみ）→ **未着手確定・DoD 反映漏れ 0 件**。アーカイブ済みとの同名重複なし。

## 台帳送りトリガーの発火状況（round 10 + prioritizer）

| 項目 | トリガー | 状態 |
|---|---|---|
| run_batch 全面移行 | stage 3 統合と同時 | ✅ 解決済み（PBI 05、2026-11-21） |
| SCAN_CACHE.set 脆弱点 | scan_cache 基盤を触る機会 | ✅ 解決済み（PBI 04） |
| RFC3339 helper 統合 | 同型 pin 3 箇所 | ✅ 解決済み（`a54c662`、`src/history.rs:232,240`） |
| exit-path 列挙 pin | フロー 15 超 | ⏳ 14/15 未発火（`run_web_flow` 追加で 13→14） |
| tests/ fixture 全数監査 | explore 系タスク時に併走 | 🔥 **発火** → C5 として PBI 化 |
| history O(n²) | nextest 60 秒超 等 | ✅ 解決済み（PBI 2026-12-04-01、`8ff5162`・テストコスト 12.0〜13.2s → 0.034〜0.041s。本体最適化は下記台帳送りに継続） |
| クリーナー内部 / 小モジュール監査 | 特定モジュール変更時 | ⏳ 未発火 |

## RICE 採点表（全候補 1 表）

| # | 候補 | PBI | Reach | Impact | Confidence | Effort | RICE |
|---|---|---|---|---|---|---|---|
| C3 | Web ジョブ履歴記録 + explore 迂回解消 | 2026-12-03-05 | 5 | 2 | 0.8 | 1 SP | 8.0 |
| C4 | ai_agents agent テーブル seam | 2026-12-03-02 | 5 | 2 | 1.0 | 2 SP | 5.0 |
| C5 | tests/common fixture 統合 | 2026-12-03-03 | 8 | 1 | 1.0 | 2 SP | 4.0 |
| C1 | web クリーン完了後処理 1 所有者化 | 2026-12-03-01 | 5 | 1 | 1.0 | 2 SP | 2.5 |
| C7 | graphify-out 再生成 | 2026-12-03-07 | 2 | 0.5 | 1.0 | 0.5 SP | 2.0 |
| C2 | web/api.rs 責務分割 | 2026-12-03-06 | 6 | 1 | 0.8 | 3 SP | 1.6 |
| C6 | views.js 分割 + 監視ライフサイクル統合 | 2026-12-03-04 | 4 | 1 | 0.8 | 3 SP | 1.1 |

## 実行順と逸脱理由

| バッチ | 内容 | PBI | 担当ファイル |
|---|---|---|---|
| Batch 1（並列 4 件） | C1 完了後処理統合 ∥ C4 agent seam ∥ C5 fixture 統合 ∥ C6 監視統合 | 01 ∥ 02 ∥ 03 ∥ 04 | `src/web/api.rs` ∥ `src/cleaners/{ai_agents,log,generic}.rs` + 共有ヘルパー配置先 ∥ `tests/*` + `src/safety.rs` + `src/test_helpers.rs` ∥ `src/web/{server,assets}.rs` + `src/web/assets/*` |
| Batch 2（直列） | C3 履歴記録 | 05 | `src/web/api.rs`（01 の後） |
| Batch 3（直列） | C2 api.rs 分割 | 06 | `src/web/api.rs` → 新サブモジュール群（05 の後） |
| Batch 4 | C7 graphify 再生成 + 最終ゲート | 07 | 統合側直接（gitignored 出力・コミットなし） |

- 純 RICE 順: C3 (8.0) > C4 (5.0) > C5 (4.0) > C1 (2.5) > C7 (2.0) > C2 (1.6) > C6 (1.1)
- **逸脱 1**: C1（2.5・4位）を C3（8.0・1位）より先に実行 — 依存優先ルール（C3 は C1 の同一関数群に依存）
- **逸脱 2**: C6（1.1・最下位）を Batch 1 に配置 — ファイル排他成立のため壁時計を浪費しない（round 10 と同様）
- **逸脱 3**: C2 を C3 の後に直列実行 — 小さい fix を先に着地してから 5855 行の移設を行う
- **並列戦略**: 既定（同一ディレクトリ + ファイル排他）。Batch 1 の 4 件は担当ファイルが互いに重ならない

## ユーザー確認記録

1. フェーズB（候補リスト）: 進行中 PBI は「C4 前提整備のみ」、候補 C1〜C6 承認、積み残しは graphify 再生成のみ今回に含める
2. フェーズC（RICE・実行順）: 承認

## 台帳送り（再検討トリガー付き）

| 候補 | 出所 | 再検討トリガー |
|---|---|---|
| 手書き TOML エディタの残存リスク（`exclude` 以外のマルチライン値での `find_key` 誤照合。検証ステップで parse 失敗は拾えるが「valid だが意味が違う」編集は検出不能） | round 12 テーマ1 | ✅ 解決済み（PBI 2026-12-03-06・`a2b74cc` で config_store.rs に誤照合防御テスト 3 件を併設済み — 2026-12-04 実見確認） |
| graphify-out 陳腐化の継続監視 | round 10 から引継 | C7 実施後は round 12 時点で更新済み。次の全体レビュー時に `graphify update .` を併走 |
| exit-path 列挙 pin | round 10 から引継（14/15） | フロー関数が 15 を超えたら |
| append_history 本体の O(n) 全量再書き込み（JSONL 移行等。テストコスト側は PBI 2026-12-04-01 で seed 方式により解決済み — なぜなぜ再分析 2026-12-04） | prioritizer 台帳（RICE 0.25） | (a) history 周辺の変更時 (b) MAX_HISTORY_ENTRIES 変更時（旧 (c) スイート 60 秒超はテストコスト解消により削除） |
| クリーナー内部実装監査 / 小モジュール監査 | prioritizer 台帳 | 該当クリーナー/モジュールへの変更依頼時に併走 |
| PBI 2026-12-02-02 本体（OpenCode/Codex/Gemini 追加） | 進行中 PBI | ✅ 解決済み（2026-12-04 再計画版として実装・`b13c0b1`。AgentShapes 無変更・テーブル 3 行・テスト +14 で 1646。対話選択形状は下の行に台帳送り分離） |
| ai-agents 対話選択ファイル形状の一般化（Codex `sessions/rollout-*` を対話選択候補にするには `AgentShapes` へ selection-only file 形状追加が要る。OpenCode セッションは SQLite 移行済みで部分削除不可のため対象外） | PBI 2026-12-02-02 再計画（2026-12-04・なぜなぜ分析 `.plan/whywhy-2026-12-04-pbi-0202-replan.md` の P3「実データのある形状だけを足す」） | (a) Codex 導入時（実環境で許可リストを再検証の上設計） (b) ai-agents 周辺の変更時 |

## 積み残しセクション

- web モジュールの細部監査（`classify_error_summary` の網羅性、`build_snapshot` の serialize→parse 往復 — round 12 終了時点で `src/web/api/snapshot.rs:129-135` に残存を最終全体レビューが確認。PBI 化不要・**トリガー: snapshot 周辺の変更時**。C2 分割では吸収されなかった）— 次ラウンドへ陽に繰り越し
- round 10 の積み残し（クリーナー内部監査・小モジュール監査）はトリガー未発火のため引き継ぎ

## 経過記録

- 2026-12-03: フェーズ0〜C 完了。ユーザー確認 2 回（候補リスト → RICE 承認）。フェーズA は直接検証 + explore サブエージェント 2 体並列。
- 2026-12-03（統合中訂正）: C3 の前提「Web ジョブは履歴記録ゼロ」は誤測定だった。実装着手時の再特定で、real clean は共有シーム（`src/batch.rs` の `report_single_target` → `write_history_entry_if_needed`）で記録済みであり、既存 E2E（`tests/web.rs` の `history_records_completed_job`）が pin 済み。フェーズA の web 監査が run_job 本体のみを追い、confirm → 実行シームの記録を見落としたもの。実残は explore 迂回（`append_history` 直呼び）のみで、PBI 2026-12-03-05 は explore の単一所有者化 + 記録契約 pin 強化として実装。統合側で BASE の E2E 実在とシーム定義（`batch.rs:469,551`）を直接裏取り済み
- 2026-12-03（実装完了）: Batch 1（01∥02∥03∥04 並列・worktree 分離）→ 統合 `5052481` / `a6bdec4` / `017245d` / `5b780d8`。Batch 2（05）→ `e8dbc5f`。Batch 3（06）→ `a2b74cc`。Batch 4（07）は `graphify update .` を直接実行しビルド元コミット `a2b74cce` = HEAD 一致（コミット不要）。タスクレビューは 6 PBI とも実施（01 は eprintln 退行で初回 ❌ → fix → 再レビュー ✅、03 は fixture ファミリー復元 fix、05 は恒真 pin fix、06 は合格）。最終ゲート: cargo check / fmt --check / clippy --tests -D warnings / build / cargo test **1632 passed（46 suites）**、テスト数 1615 → 1632 単調増加
- 2026-12-03（最終全体レビュー）: 判定 **close after fixes** — コード修正 0 件・Critical/Important 0 件。統合シーム（finish_clean_outcome 3 ランナー接続・PBI 06 による PBI 01/05 コード無劣化・履歴記録所有権分離・watch ファクトリ ↔ SSE 対称性・後続コミットの巻き戻し無し）を確認。handle_explore_clean の完了後処理統合対象外判断は**裁定維持**（ヘルパー共有 + 記録ガード共有が正しいシーム形・次ラウンド統合候補から外す）。Minor バックログ 25 件の裁定: 受容 15 / 解消済み 4 / 次ラウンド PBI 化 2（`api/validation.rs` 分割・server.rs `pending_chunk` 統合、ともに低優先度・トリガー付き）/ ラウンド内 docs 修正 1（tests/AGENTS.md + src/AGENTS.md への追記は実施済み）/ ユーザー作業 1（PBI 04 手動確認 5 項目）。ユーザー向け手動確認は PBI 04 の「ユーザー作業」セクション 5 項目を最終報告で引き渡し
- 2026-12-04: 台帳送り history O(n²) の**テストコストを解決**（なぜなぜ再分析 `.plan/whywhy-2026-12-04-history-append-revisit.md` → PBI 2026-12-04-01、統合 `8ff5162`）。fsync 分離実験により round 11 の「O(n²) 再書き込み」帰属を訂正（全コストの約 2%・実体は fsync 5.36ms/call と pretty JSON 往復）。単体 12.0〜13.2s → 0.034〜0.041s、nextest 17.1s → 10.5s、**1 秒超ロングテスト 0 件**。append_history 本体（fsync・整形・lock）は監査証跡契約として無変更。本体最適化（JSONL 移行等）は台帳送り表の更新どおりトリガー (a)(b) で継続・(c) は削除

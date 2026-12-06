出所: pbi-backlog-prioritizer スキル（2026-11-21）。入力 = round 10 台帳送り 5 件 + 積み残し 2 件（新規機能要求なし、ユーザー指示で混在採点）。
フェーズ0 確定値: 起票 `pbi/YYYY-MM-DD-NN-type-slug.md`（NN は日付内継続採番・本日は 04 から）、アーカイブ `.plan/archived/`、INDEX `.plan/00-INDEX.md`、検証 `cargo check` / `cargo clippy --tests -- -D warnings` + `cargo fmt --check` / `cargo test` / `cargo build`。
本スキルは PBI 化まで（実装は別判断）。

# 2026-11-21-00-backlog-prioritizer — 台帳送り+積み残しの一括採点台帳

## RICE 採点表（全候補 7 件・1 表）

| # | 候補 | Reach | Impact | Confidence | Effort | RICE | 判定 |
|---|---|---|---|---|---|---|---|
| 5 | `SCAN_CACHE.set` テストリセット脆弱点修正 | 2 | 1 | 1.0 | 0.5 SP | **4.0** | **PBI 化** → `2026-11-21-04` |
| 1 | stage 3 統合（form enum + BatchOptions 全面移行 + report_single_target、1 PR） | 4 | 2 | 0.8 | 3 SP | **2.13** | **PBI 化** → `2026-11-21-05` |
| 2 | exit-path 列挙 pin | 2 | 0.5 | 1.0 | 0.5 SP | 2.0 | 台帳送り（ゲート未発火: フロー 9/15） |
| 3 | RFC3339 形状 helper 統合 | 2 | 0.5 | 1.0 | 0.5 SP | 2.0 | 台帳送り（ゲート未発火: 同型 pin 2/3） |
| 7 | 小モジュール詳細監査 | 2 | 0.5 | 0.5 | 1 SP | 0.5 | 台帳送り（トリガー明確化） |
| 6 | クリーナー内部実装監査 | 3 | 0.5 | 0.5 | 2 SP | 0.375 | 台帳送り（トリガー明確化） |
| 4 | tests/ fixture 全数監査 | 2 | 0.5 | 0.5 | 2 SP | 0.25 | 台帳送り（ゲート未発火: explore 系タスク待ち） |

- Impact の目安: 3=圧倒的 / 2=大きい / 1=中 / 0.5=小 / 0.25=極小（スキル基準）
- 純 RICE 順からの逸脱なし。依存関係: 候補 5 と 1 は担当ファイル排他（scan_cache.rs tests vs batch.rs/main.rs/interactive.rs）で順序制約なし

## なぜなぜ分析（フェーズ4: 監査 2 件の Impact 不確かさ）

疑問: 「クリーナー内部監査・小モジュール監査の Impact を推定できない（見つかるか分からない）」
- なぜ不確か → 監査は探索だから
- なぜ見つかるか不明 → round 1〜10 の大局レビューで seams / 計上 / 表示の構造は収束済み。残るのは clean 本体のアルゴリズム詳細
- なぜ未踏破か → 大局レビューの主眼は構造で、個別クリーナーの正確性は追加時の PBI で pin 済み
- なら監査の価値は → 構造レビューが見ないロジックの微妙な誤り（境界・時間・権限）。ただし実測ベースの変更には parity pin が付くため、先行価値は「未 pin の既存ロジック」だけ
- **解（原因 → 示唆 → 解）**: 監査 2 件は Impact 0.5 / Confidence 0.5 が誠実。着手しない（台帳送り継続）し、トリガーを「該当クリーナー/モジュールへの変更依頼時に併走」と明確化して、次回の拾い忘れを防ぐ

## 台帳送りの再検討トリガー（更新後）

| 候補 | トリガー |
|---|---|
| exit-path 列挙 pin（#2） | フロー関数が 15 を超えたら（現在 9） |
| RFC3339 形状 helper 統合（#3） | 同型形状 pin が 3 箇所に増えたら（現在 2） |
| tests/ fixture 全数監査（#4） | explore 系タスクの実施時に併走 |
| 小モジュール詳細監査（#7） | installed_apps / disk_image / vm_swap / apfs_snapshot / orphan_containers のいずれかへの変更依頼時に併走 |
| クリーナー内部実装監査（#6） | uv / brew / mise 等の特定クリーナーへの変更依頼時に併走（変更時に parity pin を付ける運用が既存のため、監査は pin のない既存ロジックに絞る） |

## 深掘りセッション — 2026-11-21（deep-dig スキル・対象: PBI 2026-11-21-04 / 05）

スコープ判定: PBI 04 = 軽微（高リスク仮定 1 つのみ掘る）、PBI 05 = 中規模寄りの大規模（高リスク仮定を 2 段階掘る）。

### 挑戦した仮定
| 仮定 | リスク | 発見 | 決定 |
|------|--------|------|------|
| 05: 「form enum は gate 組み合わせから導出できる」 | 高 | 実測で 3 種の spinner mechanics が併存（single: SharedSpinner(false)・batch: animated / non-animated+show_spinner）。さらに round 7 契約は手段（enum）まで指定していた | **契約を目的に修正**: 「form enum plus stage 3」→「統合機構 plus stage 3」（1 PR 束ね要件は維持）。形状は実装判断・truth table pin で 1 所有者を検証（PBI 05 受け入れ基準に反映） |
| 05: 「report_single_target が Err 再構築契約を壊さない」 | 高 | 行家族表 #6（exit code）の非対称は CLI エラー慣習 vs report-only という本質的なセマンティクスの違い（PBI 78 で pin） | **#6 は統合対象外**: 表示 5 家族のみ統合し、#6 は行家族表に「意図的な非対称」として記録（PBI 05 受け入れ基準に反映） |
| 04: 「context::TEST_LOCK 流用で安全」 | 高 | std Mutex は非再入 — scan_cache テスト内から TEST_LOCK を取るコード（config.rs:533-536 系）を呼ぶと deadlock の溝が残る | **lock なし swap に確定**: get_or_init で必ず初期化 → Mutex 内 swap。境界トリガー「グローバルを触るテストが 2 本目になったら lock 導入を再判断」を PBI に記録 |

### 新たに発見したリスク
- 契約文言修正により「1 PR 束ね要件」が希釈されないよう、修正後文言でも BatchOptions 全面移行と stage 3 の同時実施を明記（PBI 05 受け入れ基準に反映済み）
- PBI 04 の lock なし swap は「グローバルを触るテスト 1 本」の間のみ決定的（残存リスクは PBI 04 技術的考慮事項に記録）

### 未解決の疑問
- なし（統合機構の最終形状は PBI 05 の実装時判断として意図的に開放 — truth table pin で契約を守る）

### 決定事項
1. PBI 05: 契約文言を「統合機構 plus stage 3」に修正（1 PR 束ね維持）、#6 は統合外・意図的な非対称として記録
2. PBI 04: lock なし swap + 境界トリガー（2 本目のテストで lock 再判断）
3. 両 PBI ファイルに裁定を反映済み（実装手順・受け入れ基準・技術的考慮事項を更新）

## 経過記録

- 2026-11-21: ユーザー確認 3 回（処理対象の指定 → 候補リスト → RICE 承認）。PBI 2 件（04・05）を起票、台帳送り 5 件のトリガーを明確化。実装は本台帳の範囲外（PBI 04・05 は着手段が整った状態）
- 2026-11-21: PBI 04・05 を pbi-create-bdd-workspace テンプレートへ書き直し（既実装確認・テストピラミッド・実装者向け注記・落とし穴・ロールバックを追加）
- 2026-11-21: deep-dig スキルで両 PBI の高リスク仮定を 2 段階掘り（上記「深掘りセッション」）
- 2026-11-21: autonomous-task-closer で PBI 04・05 を実装・アーカイブ（worktree 並列クローザー closer-04/closer-05 → cherry-pick で main 取り込み。04 → `018c4b7`、05 → `73ee699`。最終ゲート workspace 1303 passed 0 failed）。本台帳の PBI は全件完了
- 2026-11-21: テスト手法レビュー（round 11、アンカー 0481291）の対応策として PBI 06・07・08 を起票し、同日中に autonomous-task-closer で全件実装・アーカイブ（06 → `e8401d5`、07 → `af883c7`、08 → `d04ef87`。詳細は各アーカイブ済み PBI と `.plan/whywhy-round11-*.md`）。**新規候補 1 件を台帳送り**: history append の O(n²) テストコスト（`append_history_truncates_to_max_entries` が nextest 計測で 17.9s、全 1300 テスト中最大。追記最適化は監査証跡の書き込み原子性とトレードオフのため設計判断が必要）。トリガー: history 周辺の変更依頼時に併走、または次回 prioritizer ラウンドで候補化（`.plan/whywhy-round11-history-append-o-n2.md` 参照）
- 2026-11-22: v0.4.10 リリース（`f95314d` → tag → GitHub Release → crates.io → tap 更新、CI main/tag 両方 success）。リリース後の片付け: `brew upgrade sasurahime` で 0.4.6 → 0.4.10 を実機検証、1121z ブランチ削除、PBI 06・07・08 のコードレビュー完了を DoD に記録（`30de8c9`）
- 2026-11-22: history O(n²) 候補の深掘り判定（deep-dig、`.plan/whywhy-round11-history-append-o-n2.md`）。解候補 4 案（JSONL 形式変更 / バッチ flush API / fsync スキップシーム / 小さい max への pin 置換）をすべて互換性・原子性・pin 強度の観点で不採用と確認。prod 影響なし（1 append = 10〜15ms）、実害はテストスイート時間のみ。**RICE = 0.25 で台帳送り継続（PBI 化しない）**。トリガー更新: (a) history 周辺の変更時に併走、(b) MAX_HISTORY_ENTRIES 変更依頼時に形式を含めて設計、(c) nextest suite 時間が 60 秒超になったら再評価
- 2026-12-04: history O(n²) 台帳送り（テストコスト側）を**解決**。なぜなぜ再分析（`.plan/whywhy-2026-12-04-history-append-revisit.md`）で fsync 分離実験により本候補のコスト帰属を訂正した上で、truncate をステートレスな不変条件と捉え直し seed 方式 PBI（2026-12-04-01・統合 `8ff5162`）として実装。単体 12.0〜13.2s → 0.034〜0.041s・nextest 17.1s → 10.5s。本体最適化（JSONL 移行等）は引き続き不採用で、トリガー (a)(b) のみ round 12 台帳の台帳送り表に継承・(c) は削除

# 台帳: E2E テスト磨きミニラウンド（systematic-debugging 実測起点）

出所: ユーザー指示「e2eテストを磨きあげられるか考えてみて」+ systematic-debugging スキルによる
フェーズ 1（根拠収集）の実測。pbi-backlog-prioritizer で 6 候補を RICE 採点。
ユーザー確認: 候補 6 件提示 → 「prioritizer で PBI 化」を承認（2026-12-03）。

実装は AGENTS.md 規約どおりサブエージェント駆動（オーケストレーターは実装コードを書かない）。

## 実測サマリ（2026-12-03・2 回の nextest フル実行 + コンポーネント計測）

- スイート全体: cargo test 52.4s / nextest 28.7s・1628 全 green・flake 0（round 11 の 10 連続記録含む）
- 1 秒超ロングテスト: history O(n²) 19.3〜21.3s（**台帳送り済み・トリガー未発火**）、
  web jobs_lifecycle 13.6〜15.1s、scan empty_home 9.1〜14.5s、web SSE 系 3.3〜10.0s ×5、progress 系 ~1.0s ×9
- **コンポーネント分解の発見（重要・以後のチューニングの共有知識）**:
  - E2E テスト本体は高速（フィクスチャ 55ms + 子プロセス実行 7〜12ms + アサーション = 60〜100ms）。
    ハーネス直接実行で確認（0.11〜0.25s）
  - しかし nextest/cargo 経由では 1 テストあたり 0.5〜0.8s かかる。原因はプラットフォーム側:
    (1) `cargo nextest run` は無変更でも**バイナリ inode を毎回置き換える**（stat で確認: 203737224 → 203737250）
    (2) macOS では新規 inode の初回 exec に約 450〜490ms かかる（コールド exec 実測 492ms・同 inode の温まり exec は 7ms）
    (3) debuginfo 削減（27.3MB → 22.8MB、`profile.test.debug=0` + `strip="debuginfo"`）では課税は**減らない**
  - 結論: E2E 1 テストあたりの下限 ~0.5s は macOS + cargo ツールチェーン挙動が支配。テストコードからは除去できない。
    assert_cmd オーバーヘッドはゼロ（温まり時は std::Command と同等）、stdin pipe も無関係
  - 再検討トリガー: スイート 60 秒超（round 11 の既存トリガーと共通）。その際の有効レバーは
    E2E spawn 回数の削減（フィクスチャ軽量化やバイナリ縮小ではない）

## RICE 採点表（全候補 1 表）

| 候補 | RICE | 実測根拠 | 裁定 |
|---|:---:|---|---|
| E2-2 scan empty_home 非決定性除去 | 1.6 | 非 CI で開発機の実 HOME を全文スキャン（9.1〜14.5s 実測・テスト自身が CI では数分と自認）。実データ露出 + 機械依存。empty-HOME フィルタ本体は既に単体テスト済み | **実装 PBI 化** → `2026-12-03-10` |
| E2-1 web E2E seed 右サイズ化 | 1.2 | seed 4000 → 200 で jobs_lifecycle 13.6s → 0.93s 実測（14.7 倍）・全アサーション同値。上位 6 テストが seed 数にほぼ比例。web.rs の seed 指定は 50〜4000 と 80 倍の開きがある | **実装 PBI 化** → `2026-12-03-09` |
| E2-3 poll_until 診断強化 | 0.8 | タイムアウト panic が最終観測状態を捨てる（`tests/web.rs:216`）。E2E 失敗時の原因特定が再現ベースになるコスト | **実装 PBI 化** → `2026-12-03-11` |
| E2-4 SSE イベント列 pin | 0.6 | `jobs_lifecycle` 等 5 テストが `contains("event:")` までしか主張せず、単サイトのイベント型崩れ・順序逆転を非検出 | **台帳送り**（下記トリガー付き） |
| E2-5 progress フィクスチャ疎ファイル化 | 0.16 | 実測で価値が否定された: progress 系 1s はテスト本体（60〜100ms）ではなく exec 課税が支配。疎ファイル化（100MiB 実書き込み 53ms → 0.2ms）の総効果は 9 テストで約 0.5s | **不採用**（実測により・上記共有知識に記録） |
| E2-6 HEAVY mutex の WHY コメント | 0.18 | `tests/web.rs:18` の `static HEAVY` に存在理由の記録がない（web 追加コミット 8443090 から 22 箇所で使用）。nextest は 1 テスト 1 プロセスなので cargo test 時のみ意味を持つはず | **E2-1 に同梱**（同一ファイル・調査 + 文言化） |

## 実行順

Batch 1: `2026-12-03-09`（web.rs）∥ `2026-12-03-10`（scan.rs）並列 → Batch 2: `2026-12-03-11`（web.rs のため 09 の後）→ 最終ゲート（cargo test / clippy / fmt + スイート時間の前後実測記録）。

## 台帳送り（再検討トリガー付き）

| 候補 | 出所 | 再検討トリガー |
|---|---|---|
| SSE イベント列 pin（event 型 + 順序を stream_events ファミリごとに pin・round 12 の replay 契約 `server.rs:131-134` を基準にする） | 本台帳 E2-4 | stream_events / SSE フレーム形式 / ASSET_TABLE 周辺の次回変更時 |
| E2E per-test 下限 ~0.5s（exec 課税）の抜本対策 | 本台帳・共有知識 | スイート 60 秒超。レバーは E2E spawn 回数の削減 |
| history O(n²) | round 11 から引継 | ✅ 解決済み（PBI 2026-12-04-01、`8ff5162`・seed 方式で 15.0s → 0.04s。本体最適化は round 12 台帳の台帳送りにトリガー (a)(b) で継続） |

## 積み残しセクション

- なし（E2-5 は不採用として確定・再検討は上記トリガーで台帳送りに吸収）

## 経過記録

- 2026-12-03: systematic-debugging フェーズ 1 の実測（nextest フル 2 回・コンポーネント分解 5 実験・seed 比率 1 実験）で 6 候補を採点。ユーザー承認の上、実装 PBI 3 件（09/10/11）を起票。実測で否定された E2-5 は不採用として記録（将来の同じ仮説の再発掘を防ぐ）。
- 2026-12-03（実装完了・全 3 PBI 統合）: Batch 1（09 ∥ 10）→ Batch 2（11）でサブエージェント駆動実装。統合コミット: 09 → `9f1c7b9` / 10 → `f8e3864` / 11 → `8a655bd`。タスクレビュー 3 件とも Approved（Critical/Important 0・受容した逸脱/判断は各 PBI ファイルの経過記録に記録）。
  - **最終ゲート（quiet 再計測）**: cargo test フル **30.0s**（baseline 52.4s・−43%）/ nextest フル **17.1s**（baseline 28.7s・−40%）/ clippy --tests -D warnings 0 / fmt clean / 1632 passed（nextest 1628）。テスト数は 1632 から不変（本ラウンドは新規テストなし）
  - **代表テストの quiet 再計測**: `empty_home_never_writes_cwd_relative` 9.1〜14.5s → **0.446s** / `jobs_lifecycle_with_duplicate_conflict` 13.6〜15.1s → **0.917s**
  - **1 秒超ロングテストの残置**: `history::append_history_truncates_to_max_entries` 15.0s のみ（nextest 実測）。round 11 からの台帳送り継続（トリガー: スイート 60 秒超は未発火 — 本ラウンド後の nextest は 17.1s）
  - PBI 09 の site 数訂正（PBI 文の 9 → 実際 12）は実装側が git 履歴で発見・網羅。PBI 文への記載訂正済み
  - 実装レポート（worktree 内・gitignore）は worktree 削除で消滅。恒久記録は各 PBI ファイルの経過記録に転記済み
- 2026-12-04: 台帳送り history O(n²) が**解決**（なぜなぜ再分析 `.plan/whywhy-2026-12-04-history-append-revisit.md` → PBI 2026-12-04-01・統合 `8ff5162`）。単体 15.0s（quiet 12.0〜13.2s）→ 0.034〜0.041s、nextest 17.1s → 10.5s、**1 秒超ロングテスト 0 件**。fsync 分離実験で round 11 の「O(n²) 再書き込み」帰属を訂正（全コスト約 2%・実体は fsync 5.36ms/call と pretty JSON 往復）。本体（fsync・整形・lock）は監査証跡契約として無変更・最適化はトリガー (a)(b) で round 12 台帳に台帳送り継続

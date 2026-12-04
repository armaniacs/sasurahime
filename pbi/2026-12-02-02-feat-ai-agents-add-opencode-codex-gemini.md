# PBI: `ai-agents` クリーナーに OpenCode / Codex CLI / Gemini CLI を追加（現行 shapes 準拠・年齢ゲート範囲）

> **2026-12-04 再計画**: 実地調査 + なぜなぜ分析 3 グループ × 30 段
> （`.plan/whywhy-2026-12-04-pbi-0202-replan.md`）に基づき、現行 `AgentShapes` 無変更・
> `AGENTS` テーブル 3 行追加のみに縮小。元シナリオ 1・2（セッション対話削除）は
> 台帳送りに分離。ユーザー承認済み（2026-12-04・3 回の確認記録は末尾）。

## ユーザーストーリー

複数の AI コーディングエージェント（Claude Code 以外に OpenCode・Codex CLI・Gemini CLI）を
使い分ける開発者として、各エージェントが溜め続ける**堆積型の一時データ**（シェル履歴・
ツール出力・スナップショット・tmp・ログ）を、Claude Code と同じ操作で掃除したい。
なぜなら、ツールごとにディレクトリ構成や「消してはいけないファイル」を調べて手動削除するのは
危険で持続しないから。

## ビジネス価値

- `ai-agents` の対象が 1 エージェント → 3 エージェントに増え、マルチエージェント利用者の
  堆積データ（OpenCode snapshot 41MB は堆積型・数か月で GB 級）を一括回収できる
- 許可リスト（`cache_dirs`）が root 直下固定名という**一般カテゴリ**として既に一般化済み
  であることを実証し、次のエージェント追加を純粋な行追加にする
- 消してはいけないもの（SQLite 単一 DB・作業ツリー・認証・設定）の**非候補化 pin** で
  誤消去境界を機械的に固定する
- 測定: scan で 3 ツール分の候補が検出・報告されること（未導入ツールは候補ゼロ・エラーなし）

## スコープ(この PBI)

- `AGENTS` テーブルに 3 行を**追加するだけの薄い縦スライス**（`AgentShapes` 構造は無変更）:
  - **OpenCode**（root `.local/share/opencode`）: `cache_dirs = ["shell", "tool-output", "snapshot"]`
    - shell 1.8MB / tool-output 912KB / snapshot 41MB はハッシュ名ディレクトリの堆積データ
    - `newest_mtime`（再帰）+ `age::is_older_than`（厳密 `>`）で丸ごと年齢ゲート
  - **Codex CLI**（root `.codex`）: `cache_dirs = ["log"]` — **sessions は含めない**
    （対話選択形状は台帳送り・実環境にデータなしの仮説のため P3 原則で除外）
  - **Gemini CLI**（root `.gemini`）: `cache_dirs = ["tmp"]`
- **候補化しない（絶対・pin の主役）**:
  - OpenCode: `opencode.db`(+`-wal`/`-shm`・SQLite 単一 DB 304MB)、`worktree/`（1.4GB 作業ツリー
    実体）、`storage/`（migration マーカー同居）、`project/`（設定）、`bin/`（本体）、
    `account.json`・`auth.json`（認証）、`log/`（logs クリーナー管轄・二重計上除外）
  - Gemini: `settings.json`・`oauth_creds.json`・`google_accounts.json`・`state.json`・
    `user_id`・`installation_id`・`GEMINI.md`・`antigravity*/`・`config/`・`sandbox/`
  - Codex: `auth.json`・`config.toml`（導入時の保護対象として実装する）
- **ターゲットから外す**: `~/.cache/opencode/`（bin/npm/packages がプラグイン・ランタイム
  実体で安全に削除できる候補が存在しない — 実地調査確定・docs 手動案内に降格）
- 削除ポリシー: cache_dirs の既定（年齢ベース・既定 30 日・厳密 `>`）。`--yes` 非対応踏襲

## BDD受け入れシナリオ

```gherkin
Scenario: OpenCode の堆積データを年齢条件で自動候補にする
  Given 疑似 HOME の ~/.local/share/opencode/snapshot/abc123 内の内容が 60 日前である
  And ~/.local/share/opencode/shell/def456 と tool-output/tool_1 も 60 日前である
  And ~/.local/share/opencode/opencode.db と worktree/d563dc と auth.json が存在する
  When ユーザーが sasurahime scan を実行する
  Then ai-agents の候補に opencode/shell・opencode/tool-output・opencode/snapshot が現れる
  And opencode.db・worktree・storage・project・bin・auth.json は候補に含まれない
  And logs ターゲットが担当する opencode/logs は ai-agents の候補に含まれない (二重計上しない)

Scenario: Codex CLI は未導入でもエラーにならず、導入時は log だけが候補になる
  Given 疑似 HOME に ~/.codex が存在しない
  When ユーザーが sasurahime scan を実行する
  Then codex の候補はゼロでエラーにならない
  Given ~/.codex/log に 40 日前のログと auth.json と config.toml がある
  When scan を実行する
  Then codex/log のみが候補に現れる
  And auth.json と config.toml は候補に現れない

Scenario: Gemini CLI の tmp を年齢条件で自動候補にする
  Given 疑似 HOME の ~/.gemini/tmp/abc123 内の内容が 40 日前である
  And ~/.gemini/settings.json と oauth_creds.json が存在する
  When ユーザーが ai-agents のクリーン対話を開く
  Then gemini/tmp が既定で選択された候補として現れる
  And settings.json と oauth_creds.json は候補に現れない

Scenario: SQLite 単一 DB は部分削除せず候補から除外する (原則 pin)
  Given ~/.local/share/opencode に opencode.db(+wal/shm) が存在する
  When scan を実行する
  Then opencode.db はどのツールの候補にも含まれない (部分削除をしない原則)
```

## 受け入れ基準

- [x] 3 ツール分の候補が scan / clean / Web UI に現れ、PBI-01 と同じステータス語彙で表示される
- [x] 認証・設定・SQLite 単一 DB・worktree・storage・project・bin は**絶対に候補に上がらない**（pin テスト・28 パス）
- [x] `logs` クリーナーが既に担当する `~/.local/share/opencode/logs` は二重計上しない（統合テスト）
- [x] ツール未導入時は「未導入」表示でエラーにならない（not-installed ゲート流用・新規分岐を作らない）
- [x] `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test` / `cargo build` 全緑
- [x] docs(supported-en/ja)の `ai-agents` セクションに 3 ツール分の表を追記。
      Codex/Gemini 行に「**導入時に許可リストを実環境で再検証せよ**」、
      OpenCode に「db・worktree・~/.cache/opencode は手動案内」を明記
- [x] **`AgentShapes` 構造に diff がないこと**（diff 実見で確認・削除行は旧テーブルと旧コメントのみ）

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- tempdir 疑似 HOME に 3 ツール分のフィクスチャを組み、シナリオ 1〜4 を検証

### 統合テスト
- `logs` クリーナーとの二重計上がないこと（同一パスが両ターゲットの候補にならない）
- `--yes` で新規追分も実行されないこと

### 単体テスト
- 許可リスト照合: 保護パス（db・worktree・auth・settings 等）が `classify_rel`/`resolve_allowed`
  で拒否されること
- 年齢境界: `newest_mtime`（再帰）+ `age::is_older_than` 厳密 `>` の再利用確認
  （独自年齢実装を増やさない）
- cache_dirs 化ディレクトリの**作り直し安全性**: 削除後の再生成はツール側が行う前提
  （shell-snapshots 前例）を docs に記録

## 実装アプローチ

- **Outside-In**: E2E → 統合 → 単体の順に Red → 実装 → Green
- `ai_agents.rs` に対する**表駆動の行追加**に留める。`AgentShapes` 構造・ポリシー分岐に
  手を付す必要が出た時点で本 PBI は**中断・再計画**する（2026-12-04 裁定の継続）

## 見積もり

2 SP（再計画により縮小: テーブル 3 行 + pin テスト + docs）

## 技術的考慮事項

- 依存関係: PBI-01（骨格）・2026-12-03-02（agent テーブル seam）とも完了済み
- テスタビリティ: `home: &Path` 注入・純 fs 操作・外部コマンド不要（seam の `with_agents`
  テストシームで行を注入した単体テストが可能）
- 非機能要件: ゴミ箱移動既定、`--permanent` 完全削除、symlink 拒否を PBI-01 のヘルパーで共有
- 候補 id は `<agent-id>/<root相対パス>`（例: `opencode/shell`）— `prefixed_id` が単一所有者

## 実装者向け注記

### 実地調査結果（2026-12-04・オーケストレーター実測・確定済み）

**OpenCode `~/.local/share/opencode/`(計 ~1.8GB)**:
- `opencode.db` 304MB + `-wal` + `-shm`: **SQLite 単一 DB へ移行済み**（storage/migration
  マーカーあり）。候補化しない（手動案内）
- `worktree/` 1.4GB: ハッシュ名作業ツリー実体（ディレクトリ名 `d563dc/` が snapshot ハッシュ
  `d563dc6b40...` の先頭 6 桁と一致 = 活動中の作業場）。候補化しない
- `snapshot/` 41MB: `snapshot/<hash>/<hash>/` 2 段ハッシュ（復元ポイント履歴）。
  **cache_dirs で候補化** — `newest_mtime` が再帰的なため 2 段でも丸ごと判定可能（実装確認済み）
- `shell/` 1.8MB・`tool-output/` 912KB: `<hash>/` ディレクトリ列挙。**cache_dirs で候補化**
- `log/` 17MB: **既存 logs クリーナー管轄**（`src/cleaners/log.rs:55-56`）→ shapes に入れない
- `storage/`(108KB): `migration` マーカー + 旧 db が同居（再移行トリガーの誤消去リスク）。候補化しない
- `project/`(設定)・`bin/`(本体)・`account.json`・`auth.json`(認証): 絶対除外
- `~/.cache/opencode/`: `bin/`・`npm/`(プラグイン実体)・`packages/` がランタイム構成要素で
  安全に削除できる候補が**存在しない** → ターゲットから外す（docs 手動案内）

**Codex `~/.codex/`**: **未導入**（ディレクトリ自体が存在しない）。not-installed ゲートで
自動スキップ。許可リストは `log/` のみで実装（sessions は台帳送り）。**導入後に実環境で
再検証する制約を docs に明記**。

**Gemini `~/.gemini/`**: `tmp/` は実質空（.DS_Store のみ・16KB）だが `tmp/<hash>/` 構造は
PBI 記載どおり。**cache_dirs で候補化**。絶対除外: `settings.json`・`oauth_creds.json`・
`google_accounts.json`・`state.json`・`user_id`・`installation_id`・`GEMINI.md`。
スコープ外（候補化しない）: `antigravity*/`・`config/`・`sandbox/`

### 実装手順(Outside-In の縦スライス順)

1. E2E テスト（3 ツール分のフィクスチャ・シナリオ 1〜4）→ Red
2. `AGENTS` テーブルに 3 行追加（`AgentShapes` 構造は触らない。行の `id`
   （`opencode`・`codex`・`gemini`）が候補 id のプレフィックスになる。root が存在しない行は
   not-installed ゲートで自動スキップ — 新規分岐を作らない）
3. `logs` との二重計上ガードの統合テスト → 実装（opencode は `logs` を shapes に入れない
   ことで構造的に二重計上しない・それを pin）
4. 単体テスト（保護パス拒否・年齢境界・作り直し安全性の docs 記録）→ Green
5. docs 追記（supported-en/ja・導入時再検証の注記込み）、
   `cargo clippy --tests -- -D warnings` / `fmt` / `test` / `build`

### 落とし穴

- **`AgentShapes` に diff を出さない**。新カテゴリの誘惑（ハッシュ名ディレクトリの個別候補化等）
  は本 PBI では不要 — cache_dirs で丸ごと年齢ゲートすれば実害は同じで fail-safe の向きが安全側
- OpenCode `snapshot/` は 2 段ハッシュだが `newest_mtime` が再帰的なため 1 段目で
  丸ごと判定可能（`scan_caches` は `resolve_listed_dir` → `newest_mtime` → `is_older_than`）
- `~/.gemini/tmp` 丸ごと削除はツールが再生成する前提。実環境の tmp がほぼ空なのは
  現在使用していないだけ — フィクスチャでは `<hash>/` を作って形状を pin する
- scan の hints・Web UI の表示に新ターゲット分の文言(i18n)が必要か確認すること。
  必要なら既存キーのパターンに合わせて追加する
- Codex/Gemini の許可リストは**実環境なしの設計**であることを docs に明記
  （未検証の仮説を行として積まないための記録）

## Definition of Done

- [x] 全 BDD シナリオが自動テストとして実装されパスする
- [x] E2E/統合/単体のテストが揃い、`cargo test` 全緑
- [x] `cargo clippy --tests -- -D warnings` と `cargo fmt --check` ゼロ警告
- [x] コードレビュー完了
- [x] docs(supported-en/ja の ai-agents セクション)更新済み
- [x] リファクタリング完了

## 経過記録

- 2026-12-02: 起票（当時は agent テーブル seam 未導入・セッション対話削除を含むスコープ）
- 2026-12-03: C4（2026-12-03-02）で seam 導入。実装手順を seam 前提に更新
- 2026-12-04: 実地調査を実施（本ファイル実装者向け注記に結果を固定）。SQLite 移行・worktree
  1.4GB・~/.cache/opencode がランタイム実体を発見。ユーザー裁定 3 件:
  (1) shapes 拡張は「ポリシー分岐の新設」に該当として**中断・再計画**
  (2) `~/.cache/opencode/` はターゲットから外す
  (3) なぜなぜ分析 3 グループ × 30 段（`.plan/whywhy-2026-12-04-pbi-0202-replan.md`）に基づく
  再計画（現行 shapes 準拠・テーブル 3 行）を承認。実装開始
- 2026-12-04（実装完了）: worktree feat/ai-agents-3-tools で実装・統合コミット `b13c0b1`
  （5 files +741/−46: ai_agents.rs +402・tests/ai_agents.rs +258・supported-en/ja・main.rs）。
  - **shapes 無変更の実証**: `AgentShapes`・`classify_rel`・`scan_caches`・`resolve_allowed`・
    `newest_mtime` の diff はゼロ（diff 実見で確認・削除行は旧テーブルと旧コメントのみ）。
    テーブル 3 行 + shapes 定数 3 件（WHY コメントに実地調査事実を記録）。
    `projects_dir: "__unused__"` で fail-closed 維持
  - **テスト +14**（1632 → 1646）: E2E 6 件（シナリオ 1〜4・snapshot 2 段ハッシュ・
    logs 二重計上なし・`--yes`/`clean all` 不実行）+ 単体 8 件（保護パス 28 件の fail-closed
    拒否・`newest_mtime` 再帰 + 厳密 `>` 境界・テーブル SSOT・`with_agents` シーム 2 件）
  - **レビューと修正**: レビューで `main.rs:342` のクリーナー説明文が Claude Code 専用の
    まま残存を検出 → フォローアップで 4 エージェント構成に更新（`7b3785f`・既存 E2E pin と
    整合）。タスクレビュー Approved（Critical/Important 0）
  - **main ゲート**: cargo test **1646 passed**（46 suites・20.53s）/ clippy --tests
    -D warnings 0 / fmt --check clean / build ok
  - 台帳送り: 対話選択ファイル形状の一般化（Codex sessions）を round 12 台帳に登録
    （`97613f5`・トリガー: Codex 導入時 or ai-agents 周辺の変更時）

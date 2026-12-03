# PBI: `ai-agents` クリーナーに OpenCode / Codex CLI / Gemini CLI を追加

## ユーザーストーリー

複数の AI コーディングエージェント(Claude Code 以外に OpenCode・Codex CLI・Gemini CLI)を
使い分ける開発者として、各エージェントが `~/.local/share`・`~/.codex`・`~/.gemini` に
溜め続けるセッションデータ・キャッシュも同じ操作で掃除したい。なぜなら、ツールごとに
ディレクトリ構成や「消してはいけないファイル」を調べて手動削除するのは危険で持続しないから。

## ビジネス価値

- PBI-01 で作った `ai-agents` 骨格に対象が 1 エージェント → 4 エージェントに増え、マルチエージェント利用者の残骸が一括回収できる
- ツールごとの「消してよいパス」を許可リストとしてコードに固定し、手動削除事故を防ぐ
- 測定: scan で 4 エージェント分の候補が検出・報告されること

## スコープ(この PBI)

- PBI-01 の `ai-agents` クリーナーに、次の 3 ツールのターゲットを**追加**するだけの薄い縦スライス(骨格変更なし):
  - **OpenCode**: `~/.local/share/opencode/`(logs 以外のセッション・メッセージストレージ)、`~/.cache/opencode/`
  - **Codex CLI**: `~/.codex/sessions/`、`~/.codex/log/`
  - **Gemini CLI**: `~/.gemini/tmp/`
- 削除ポリシーは PBI-01 のハイブリッドを踏襲(セッション系=対話選択のみ、キャッシュ系=年齢ベース既定 30 日)
- `--yes` 非対応も踏襲する

## BDD受け入れシナリオ

```gherkin
Scenario: OpenCode のセッションストレージを検出して対話削除する
  Given 疑似 HOME の ~/.local/share/opencode/project/p1 に 60 日前のセッションデータがある
  And ~/.local/share/opencode/logs に古いログがある
  When ユーザーが sasurahime scan を実行する
  Then ai-agents の候補に OpenCode のセッションデータが現れる
  And logs ターゲットが担当する logs ディレクトリは ai-agents の候補に含まれない (二重計上しない)

Scenario: Codex CLI の古いセッションを消しても設定と認証が残る
  Given ~/.codex/sessions に 40 日前の "rollout-1.jsonl" がある
  And ~/.codex/auth.json と ~/.codex/config.toml が存在する
  When ユーザーが rollout-1.jsonl を選んでクリーンを実行する
  Then rollout-1.jsonl はゴミ箱へ移動する
  And auth.json と config.toml は変更されない
  And 候補一覧にそれらは表示されない

Scenario: Gemini CLI の tmp を年齢条件で自動候補にする
  Given ~/.gemini/tmp/abc123 に 40 日前のチャット一時データがある
  And ~/.gemini/settings.json が存在する
  When ユーザーが ai-agents のクリーン対話を開く
  Then tmp 配下の古いデータは既定で選択された候補として現れる
  And settings.json は候補に現れない

Scenario: OpenCode が SQLite 等の単一 DB ファイルで保存されている場合
  Given 着手時の実地調査で OpenCode のストレージが 単一 DB ファイルだった
  When 実装者がターゲット定義を書く
  Then 単一 DB きい値をまたぐ部分削除はせず、そのパスは候補から除外して手動案内にする
  (ファイル単位で安全に削除できるものだけを候補化する原則)
```

## 受け入れ基準

- [ ] 3 ツール分の候補が scan / clean / Web UI に現れ、PBI-01 と同じステータス語彙で表示される
- [ ] 各ツールの認証・設定(`~/.codex/auth.json`、`config.toml`、`~/.gemini/settings.json`、`~/.local/share/opencode/` の設定ファイル等)は許可リスト外として絶対に候補に上がらない
- [ ] `logs` クリーナーが既に担当するログディレクトリ(opencode logs 等)は二重計上しない
- [ ] ファイル単位で安全に削除できないストレージ(SQLite 単一 DB など)は候補化せず、手動案内(Finder 表示等)にフォールバックする
- [ ] ツール未導入時は「未導入」表示でエラーにならない
- [ ] `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test` / `cargo build` 全緑
- [ ] docs(supported-en/ja)の `ai-agents` セクションに 3 ツール分の表を追記

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- tempdir 疑似 HOME に 3 ツール分のフィクスチャを組み、シナリオ1〜3を検証

### 統合テスト
- `logs` クリーナーとの二重計上がないこと(同一パスが両ターゲットの候補にならない)
- `--yes` で新規追加分も実行されないこと

### 単体テスト
- ツール別許可リストの照合テスト(認証・設定パスの除外)
- OpenCode ストレージ形状の分岐(ファイル群 vs 単一 DB)の判定ロジック
- 年齢境界(logs と同じ厳密な `>` 比較)の再利用確認

## 実装アプローチ

- **Outside-In**: E2E → 統合 → 単体の順に Red → 実装 → Green
- PBI-01 の `ai_agents.rs` に対する**表駆動の追加**に留める。骨格の変更(ポリシー分岐の新設など)が必要になった時点で、本 PBI は分割過剰と判断して中断・再計画すること

## 見積もり

3 SP(要チームでの見積もり。OpenCode のストレージ形状調査の結果しだいで +1)

## 技術的考慮事項

- 依存関係: **PBI-01 に依存**(骨格が先)
- テスタビリティ: PBI-01 と同じく `home: &Path` 注入・純 fs 操作。外部コマンド不要
- 非機能要件: ゴミ箱移動既定、`--permanent` 完全削除、symlink 拒否を PBI-01 のヘルパーで共有

## 実装者向け注記

### 現状コードの確認(着手前に必ず実行)

```bash
cargo test
grep -rn "opencode\|codex\|gemini" src/cleaners/   # log.rs の opencode ログのみのはず
grep -rn "Codex\|Gemini" docs/_includes/            # docs 側に言及が無いことを確認
ls .plan/archived/ | grep -iE "agent|codex"         # 同種 PBI の重複確認
# 実環境でのストレージ形状調査(許可リスト確定に必須)
ls -la ~/.local/share/opencode/ ~/.cache/opencode/ 2>/dev/null
ls -la ~/.codex/ 2>/dev/null
ls -la ~/.gemini/ 2>/dev/null
du -sh ~/.local/share/opencode/* ~/.codex/sessions ~/.gemini/tmp 2>/dev/null
```

### 実装手順(Outside-In の縦スライス順)

> **2026-12-03 更新(PBI 2026-12-03-02 の agent テーブル seam 前提)**: `ai_agents.rs` には
> `AgentTarget` テーブル(`AGENTS`: `id`・`display`・`root`・`shapes`)が導入済み。候補 id は
> `<agent-id>/<root相対パス>` 形式(Claude Code は `claude/...`)で、scan 出力・selectable_items・
> clean_selected の 3 面がこの形式で整合済み(fail-closed 維持の pin テストあり)。厳密 `>` の
> 年齢ゲートは `crate::cleaners::age::is_older_than` 共有ヘルパー(単一所有者)。`classify_rel`・
> 存在ゲートはテーブル駆動。以下の手順はこの前提で読むこと。

1. 実環境調査(上記コマンド)で 3 ツールの実レイアウトを確定し、許可リスト案をこの PBI に追記する
2. E2E テスト(3 ツール分のフィクスチャ)→ Red
3. `AGENTS` テーブルに行を追加する(`AgentShapes` に各ツールの許可形状を定義)。行の `id`
   (例: `opencode`・`codex`・`gemini`)がそのまま候補 id のプレフィックスになり、同名
   サブディレクトリでも id 衝突しない。root が存在しない行は未導入として自動スキップされる
   (既存の not-installed ゲートを流用、新規分岐を作らない)
4. `logs` との二重計上ガードの統合テスト → 実装
5. 単体テスト(許可リスト・分岐)→ Green。年齢境界は `age::is_older_than`(厳密 `>`)を再利用し、
   クリーナー独自の年齢実装を増やさない(app_support の日粒度 `>=` は意図的差異として触らない)
6. docs 追記、`cargo clippy --tests -- -D warnings` / `fmt` / `test` / `build`

### 落とし穴

- **OpenCode のストレージはバージョンで形状が変わっている**(v1 は `storage/` 配下のファイル群、SQLite 移行の可能性)。必ず実地調査で確認し、単一 DB ファイルの場合は**部分削除をしない**(シナリオ4の原則)。無理に候補化しないことがこの PBI の品質の要
- `~/.codex/sessions` の rollout ファイルは1ファイル=1セッションだが、`~/.codex` 直下に `auth.json`・`config.toml` が同居する。許可リストは `sessions/`・`log/` に深さを固定する
- `~/.gemini/tmp/<hash>/` はハッシュ名のディレクトリ列挙になる。ハッシュ規則に依存せず「tmp 直下のディレクトリ単位」で扱い、mtime で判定する
- opencode logs は既存 `logs` ターゲット(`~/.local/share/opencode/logs`)の管轄。パスが重なる場合、ai-agents 側では**除外**する(どちらのターゲットでも消える状態を作らない)
- 表追加だけに見えて、scan の hints・Web UI の表示にも新ターゲット分の文言(i18n)が必要か確認すること。必要なら既存キーのパターンに合わせて追加する

## Definition of Done

- [ ] 全 BDD シナリオが自動テストとして実装されパスする
- [ ] E2E/統合/単体のテストが揃い、`cargo test` 全緑
- [ ] `cargo clippy --tests -- -D warnings` と `cargo fmt --check` ゼロ警告
- [ ] コードレビュー完了
- [ ] docs(supported-en/ja の ai-agents セクション)更新済み
- [ ] リファクタリング完了

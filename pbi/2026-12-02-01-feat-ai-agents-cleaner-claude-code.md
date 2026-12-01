# PBI: `ai-agents` クリーナー骨格 + Claude Code 残骸掃除

## ユーザーストーリー

macOS で AI コーディングエージェント(Claude Code など)を日常的に使う開発者として、
エージェントが `~/.claude` に溜め続けるセッション記録・スナップショット・キャッシュを
安全に掃除したい。なぜなら、セッション JSONL は放置すると GB 級に育ち、ディスク残量を
圧迫するが、設定や認証情報と同じディレクトリに同居しているため手動削除は事故るから。

## ビジネス価値

- AI エージェント利用者のディスク圧迫の主因(~/.claude/projects の JSONL は長期利用で数 GB)をワンコマンドで回収できる
- 「手動で rm すると設定・認証を壊すリスク」を許可リスト方式で構造的に排除する
- 測定: `sasurahime scan` で `ai-agents` ターゲットの検出バイト数が表示されること。自環境で実ファイル数 MiB 以上が検出されること

## スコープ(この PBI)

- 新クリーンターゲット `ai-agents` の骨格(Cleaner 実装・登録・scan/clean 統合・docs)
- 対応エージェントは **Claude Code (`~/.claude`)** のみ
- 削除ポリシーは**ハイブリッド**(後述)。OpenCode/Codex/Gemini CLI は `2026-12-02-02-feat-ai-agents-add-opencode-codex-gemini.md` で追加する

## BDD受け入れシナリオ

```gherkin
Scenario: Claude Code の残骸を検出してサイズを報告する
  Given 疑似 HOME の ~/.claude/projects/proj-a に 40 日前のセッション記録 "s1.jsonl" (12 MiB) がある
  And ~/.claude/shell-snapshots に 40 日前の "snap-1.sh" がある
  And ~/.claude/settings.json が存在する
  When ユーザーが sasurahime scan を実行する
  Then ai-agents ターゲットが「要確認」扱いで一覧に現れる
  And 検出サイズは s1.jsonl と snap-1.sh の合計を含む
  And 候補一覧に settings.json は含まれない

Scenario: セッション履歴は対話選択したものだけゴミ箱へ移す
  Given scan が 2 件のセッション記録 "s1.jsonl" と "s2.jsonl" を検出している
  When ユーザーがクリーン対話で "s1.jsonl" だけを選んで実行する
  Then s1.jsonl はゴミ箱へ移動する
  And s2.jsonl は変更されない
  And 実行結果の報告に移動先(ゴミ箱)が明記される

Scenario: キャッシュ系は年齢条件を満たすものだけ自動で候補になる
  Given ~/.claude/shell-snapshots に 40 日前の "old.sh" と 3 日前の "new.sh" がある
  When ユーザーが ai-agents のクリーン対話を開く
  Then old.sh は既定で選択された候補として現れる
  And new.sh は候補に現れない (既定 keep_days = 30、境界は厳密な > 比較)

Scenario: --yes (無人実行) では決して動かない
  Given 削除条件を満たす残骸が存在する
  When ユーザーが sasurahime --yes を実行する
  Then ai-agents ターゲットはスキップされ、何も削除されない

Scenario: ~/.claude が存在しない
  Given 疑似 HOME に ~/.claude ディレクトリが無い
  When sasurahime scan を実行する
  Then ai-agents は「未導入」表示になり、エラーにならない
```

## 受け入れ基準

- [x] `sasurahime scan` / `clean` / Web UI に `ai-agents` ターゲットが現れる(既存のターゲット表示パイプラインに乗る)
- [x] セッション記録(`projects/**/*.jsonl` 等)は**対話選択のみ**・既定未選択・`--yes` では実行されない
- [x] キャッシュ系(`shell-snapshots/`、`backups/`、`cache/`、`paste-cache/`、`telemetry/`)は年齢ベース(既定 30 日、`[cleaner.ai-agents] older_than_days` で上書き可)で自動候補。`debug/`・`statsig/` は許可リスト外のため候補にならない
- [x] 許可リスト外のパスは候補に上がらず、絶対に削除されない(`~/.claude.json`、`settings*.json`、認証・資格情報、todos、ide、plugins 等を含む)
- [x] 削除は既定でゴミ箱移動(`--permanent` で完全削除)。既存 trash 機構・uchg 対応ヘルパーを使う
- [x] シンボリックリンクは拒否する(app-support と同じ fail-closed)
- [x] `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test` / `cargo build` が全緑
- [x] `docs/_includes/supported-en.md` と `supported-ja.md` に新セクションを追加し、ターゲット総数(表記上の「55」)を更新

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- tempdir 疑似 HOME に `~/.claude` フィクスチャを組み、scan→clean 対話シーム経由で上記シナリオを検証

### 統合テスト
- クリーナー登録〜scan 一覧表示の契約(ステータス・リスク表示が他ターゲットと一貫すること)
- `--yes` 経路で ai-agents が実行対象に含まれないこと(`batch` / interactive の対象選択ロジック)

### 単体テスト
- 許可リスト照合(メンバー外・`..`・絶対パス・symlink の拒否)
- 年齢フィルタ境界(厳密な `>`、ちょうど N 日前は対象外)
- keep_days 設定読み込みと CLI フラグの優先順位(logs の既存挙動に合わせる)
- ゴミ箱/`--permanent` 切替

## 実装アプローチ

- **Outside-In**: E2E(シナリオ1)→ 統合(`--yes` 除外)→ 単体(許可リスト・境界)の順に Red を作り、実装して Green
- **Red-Green-Refactor** を各レイヤーで適用
- セッション/キャッシュの2種類の候補は、既存の「選択式アイテム」機構(library_caches / app-support の items パターン)に乗せる

## 見積もり

5 SP(要チームでの見積もり)

## 技術的考慮事項

- 依存関係: なし(PBI-02 は本骨格に依存するが、逆はない)
- テスタビリティ: クリーナーは既存パターンどおり `home: &Path` を注入可能にし、外部コマンド不要の純 fs 操作にする(CommandRunner モックは原則不要の見込み)
- 非機能要件: 削除競合回避のため mtime が最近のファイルは年齢フィルタで自然に除外。稼働中の claude プロセス検出は行わない(30 日超の JSONL が実行中セッションであることは実質ない)
- `--yes` 非対応はターゲットのリスク表示(Moderate / 要確認)でユーザーに明示する

## 実装者向け注記

### 現状コードの確認(着手前に必ず実行)

```bash
cargo test
# 既実装確認(2026-12-02 時点で未実装を確認済みだが、再確認すること)
grep -rn "claude" src/cleaners/        # log.rs のログターゲット(~/.local/share/claude/logs)しか無いはず
grep -rn "ai_agents\|ai-agents" src/   # 何も見つからないはず
ls .plan/archived/ | grep -i agent     # アーカイブに同種 PBI が無いか
```

### 実装手順(Outside-In の縦スライス順)

1. E2E/integration テストを `tests/` に追加(疑似 HOME + `~/.claude` フィクスチャ、シナリオ1〜3)→ Red 確認
2. `--yes` 除外の統合テスト → Red 確認
3. `src/cleaners/ai_agents.rs` を新規作成。許可リスト構造は `app_support.rs` の `AppSupportTarget`(root + subpaths 許可リスト + fail-closed ゲート)を雛形にする
4. `src/cleaners/mod.rs` に登録し、scan/interactive/clean パイプラインに乗ることを確認
5. 設定キー `[ai_agents] keep_days`(既定 30)を追加。既存 `[logs] keep_days` の読み込み・CLI 上書きパターンを踏襲
6. 単体テスト(許可リスト・境界・symlink・trash 切替)を Green に
7. `docs/_includes/supported-{en,ja}.md` に「### sasurahime clean ai-agents」セクション追加、ターゲット総数表記を更新
8. `cargo clippy --tests -- -D warnings` / `cargo fmt --check` / `cargo test` / `cargo build`
9. 新ターゲット追加に伴い `src/batch.rs` の行家族所有者表(status/cancel/note/freed/skip/exit)に `ai-agents` の行を追加・更新が必要か確認し、必要なら同じ PR で更新する

### 落とし穴

- **`~/.claude` の構成はバージョンで変わる。** 着手時に実ディスクで `du -sh ~/.claude/*` と `ls ~/.claude` を必ず確認し、許可リストを確定してから実装すること。`projects/` の下はパスをエンコードしたディレクトリ名になるが、**エンコード規則に依存せずファイル単位で扱う**こと
- `~/.claude/projects/**/*.jsonl` には現在進行中のセッションもある。年齢フィルタ(30日)で除外されるが、テストでは境界を必ず pin する
- `file-history/`(ファイル履歴スナップショット)は大きくなりがちだが復元データでもあるため、本 PBI では扱わない(候補に出さない)。後続検討
- ゴミ箱移動は既存の trash 機構(`trash_mode`)経由にすること。`remove_dir_all` を直接呼ばない。uchg 不変フラグ対応は既存ヘルパー経由で満たす
- docs のターゲット総数(「55」)は複数箇所(SUPPORTED.md の description 等)に出る。検索して全部更新すること
- ステータス表示: `~/.claude` 無し=未導入、許可リスト内が空=クリーン、候補あり=要確認。既存ターゲットの語彙に合わせる

## Definition of Done

- [ ] 全 BDD シナリオが自動テストとして実装されパスする
- [ ] E2E/統合/単体のテストが揃い、`cargo test` 全緑
- [ ] `cargo clippy --tests -- -D warnings` と `cargo fmt --check` ゼロ警告
- [ ] コードレビュー完了(サブエージェント駆動・レビューサイクル)
- [ ] docs(supported-en/ja、ターゲット総数)更新済み
- [ ] リファクタリング完了(Green 後、parity pin 不要の新規ロジック)

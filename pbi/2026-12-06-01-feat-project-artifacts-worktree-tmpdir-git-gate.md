# PBI: worktree/TMPDIR対応とgit保護ゲート（project-artifacts拡張）

## ユーザーストーリー
macOS開発者として、リポジトリ直下だけでなく `.worktrees/*/target` と `$TMPDIR` 配下の `target/` も stale 検出してほしい、なぜなら実戦で 4.4GB（opencode runs）＋5.1GB（worktree）＋5.1GB/3.3GB（本体）が分散し、手動 `cargo clean --manifest-path` で計約17GB回収したから

## ビジネス価値
- 回収効果: 実戦最大（約17GB）。汎用性高（Rust worktree/$TMPDIRを使う全員）
- 安全性: dirty worktree誤削除防止（B1高リスクの解消）。`git worktree list`無傷を保証

## BDD受け入れシナリオ
```gherkin
Scenario: worktreeとTMPDIRのtargetを検出する
  Given ~/Playground/foo/.worktrees/w1/target と $TMPDIR/opencode/aca2-runs/a/target が7日超 stale のとき
  When sasurahime scan を実行する
  Then 両方とも project-artifacts の候補に含まれ、worktree本体や当日ログ・.git は含まれない

Scenario: dirtyリポジトリは削除しない
  Given 候補projectに未コミット変更（git status --porcelain 非空）があるとき
  When sasurahime clean project-artifacts を実行する
  Then そのprojectはスキップされ、理由（dirty worktree）と git status 確認導線が表示される
```

## 受け入れ基準
- [ ] `detect` が `.worktrees/*/target`（linked worktree列挙）と `$TMPDIR/**/target`（manifest組のみ）を検出する
- [ ] `clean` 前に `git status --porcelain` と `git worktree list` で fail-closed ゲート（dirty/不明時はSkippedEntry）
- [ ] 本体/` .git`/当日ログを消さない。`git worktree list` が実行後も無傷
- [ ] `scan --json` に worktree か否かの注記が出る

## テスト戦略（t_wadaスタイル）
### E2Eテスト
- tempdir HOMEに fake repo＋linked worktree＋fake $TMPDIR runs/target を作り `scan`  stdout に両targetが載ること。dirty worktreeで `clean` が exit 0＋skip表示になること
### 統合テスト
- `ProjectArtifactsCleaner` に worktree列挙root注入：`detect_artifacts_inner` が分散targetを返すこと。`CommandRunner` mockで `git status` 非空→スキップ、`git` 失敗→fail-closed
### 単体テスト
- manifest組判定（target＋Cargo.toml、実ファイル確認）、recency（`.git/FETCH_HEAD`除外と`git log -1` OR の境界値）、ID正規化（同名node_modulesの衝突なし）

## 見積もり
8 （要チームでの見積もり。worktree列挙＋git注入＋TUI/Web ID整理を含むため上限）

## 技術的考慮事項
- 依存関係: `CommandRunner` に `git worktree list --porcelain` / `git status --porcelain` / `git log -1 --format=%ct` を追加。`project_artifacts.rs:79-133,139-161,195-196` が現状runnerなし→コンストラクタ注入が必要
- テスタビリティ: `MockRunner` でgit出力を固定。HOME隔離（`TEST_LOCK`＋`HomeGuard`）。実`cargo clean`は呼ばず `dir_size`＋`safe_delete` seam経由
- 非機能要件: `roots max_depth=5` 外のworktreeは列挙統合で走査（速度回帰に注意）。`is_safe_delete_target`＋`symlink_scope`は検出側にも前倒し

## 実装者向け注記
### 現状コードの確認
```bash
grep -rn "ProjectArtifacts\|RECENCY_SKIP\|detect_artifacts_inner" src/
grep -rn "worktree" src/ | head -20
ls .plan/archived/ | grep -i artifact
```
未実装確認済み：worktree列挙・TMPDIR・git gateはいずれも未実装（`advisory()`文言のみ）。`selectable_items`/`sub_targets`未実装のためTUI部分選択不可は本PBIでID設計まで含めること。
### 実装手順
1. E2E（worktree＋TMPDIR検出、dirty skip）を先に赤で書く
2. 統合（runner注入＋gate分岐）を赤→緑
3. 単体（manifest/recency/ID）を赤→緑→リファクタ（`resolve_allowed`相当共通化は別PBI化可）
### 落とし穴
- `.git`除外と活発誤判定の両立（B2）。`FETCH_HEAD`自動更新とHEAD更新を区別すること
- フルパスIDの揺れ（B10）。不透明ID＋再解決を必須化し表示パスを信用しないこと
- TUI（`sub_targets`）とWeb（`selectable_items`）の二重実装化（B6）。正規IDを一本化すること

## Definition of Done
- [ ] 全BDDシナリオが自動テストとして実装されパスする
- [ ] `cargo test` 緑、`cargo clippy -- -D warnings` 0、`cargo fmt --check` 通る
- [ ] `git worktree list` 無傷の検証がE2Eにある
- [ ] ドキュメント（SUPPORTED/HOWTO-ADD-target 影響あれば）更新済み

# PBI: エージェント向け安全契約の文書化

## ユーザーストーリー
外部AIエージェント（Claude Code / OpenCode等）の開発者として、安全な呼び出し手順（scan → dry-run → clean、--yesはSafeのみ）が読みたい、なぜなら誤削除なくsasurahimeをエージェントから使えるようにするためだから

## ビジネス価値
- エージェントからの誤用（Moderate/Riskyの無人削除、quit系の勝手な終了）を文書で防げる
- AI・デジタル改革原則の原則1（AI-Ready基盤）・原則2（人間主導）に直結する
- 測定方法: 新規エージェント利用者が docs/AGENT-CONTRACT.md だけを読んで正しい順序で呼べること（レビューで確認）

## BDD受け入れシナリオ

```gherkin
Scenario: エージェントが安全な順序でキャッシュを掃除する
  Given エージェントがsasurahime 0.5.3のマシン上にいる
  When エージェントがAGENT-CONTRACT.mdを読んでscan --json → clean uv --dry-run → clean uvの順に実行する
  Then 削除前にプレビューが行われ、history.jsonにtrash/delete区別が記録される

Scenario: エージェントが--yesの対象外を理解する
  Given docker（Moderate）に回収可能バイトがある
  When エージェントがsasurahime --yesを実行する
  Then dockerはNeedsExplicitSelectionとしてスキップされ、明示選択が必要な旨が分かる

Scenario: 計測不能ターゲットを合計に含めない
  Given 権限不足で読めない保護パスがある
  When エージェントがscan結果を読む
  Then 該当行はUnavailableとして合計から除外され、0 Bとして扱われないことが分かる
```

## 受け入れ基準
- [ ] `docs/AGENT-CONTRACT.md` が存在し、4契約（--yes=Safeのみ、dry-run→confirm、exit code、Unavailable）を過不足なく記載している
- [ ] Status表（Pruneable/Clean/NotFound/Unavailable/Unknown）とSkipReason表（NeverUnattended/NeedsOptIn/NeedsExplicitSelection）がある
- [ ] exit code表（単発→1 / バッチ→0の非対称、all-skipped=1）がある
- [ ] 推奨呼び出し（scan --json → dry-run → clean）がコピペ可能な形で載っている
- [ ] README / HOWTO-USEからのリンクがあり、既存文書の書き換えはリンク追加のみ
- [ ] 日英の置き場所が既存パターン（docs/ja/ 分離 or 同一併記）と整合している
- [ ] `make ci` が通る（fmt + clippy + tests + e2eに影響なし）

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- 文書内の推奨コマンド列（scan --json、clean <target> --dry-run）を実機でなぞり、出力と文書の記述が一致することを目視確認する

### 統合テスト
- なし（文書PBIのためコード変更なし）

### 単体テスト
- なし（文書PBIのためコード変更なし）

## 実装アプローチ
- **Outside-In**: E2Eテストから開始し、失敗を確認してから実装
- **Red-Green-Refactor**: TDDサイクルを各レイヤーで適用
- **リファクタリング**: グリーンになるたびに品質改善

## 見積もり
3ストーリーポイント （要チームでの見積もり）

## 技術的考慮事項
- 依存関係: なし（PBI-02のテスト固定とは独立にマージ可能）
- テスタビリティ: 文書と実コードの対応表を設計書 `docs/superpowers/specs/2026-12-08-agent-contract-design.md` §1と突き合わせる
- 非機能要件: なし

## 実装者向け注記

### 現状コードの確認
着手前に必ず実行すること（Phase0確認済み：2026-12-08）。

```bash
# 契約のコード実体を探す
grep -rn "UnattendedPolicy::Yes" src/unattended.rs | head -20
grep -rn "auto_clean_allowed" src/cleaner.rs src/registry.rs | head -20
grep -rn "exit_code" src/cleaner.rs src/main.rs src/batch.rs | head -20
grep -rn "Unavailable" src/scanner.rs src/cleaner.rs | head -20
# 既存コマンド一覧
cargo run -q -- --help
cargo run -q -- scan --help
cargo run -q -- clean --help
cargo run -q -- auto --help
```

確認結果：未実装なのは文書のみ。振る舞い自体は `src/unattended.rs`（48セルマトリクス＋quit除外）、`src/cleaner.rs:309 CleanResult::exit_code`、`src/main.rs:run_and_exit`、`src/batch.rs:73` 非対称、`src/scanner.rs` Unavailable除外に既実装。よって本PBIは「調査・改善」ではなく新規文書作成として扱う。

設計書：`docs/superpowers/specs/2026-12-08-agent-contract-design.md` §1・§3

### 実装手順
1. E2E目視テスト：文書案のコマンド列を実機で実行し、出力との差分をメモする（失敗＝文書がない状態）
2. `docs/AGENT-CONTRACT.md` を§3の6章構成で作成する（4契約表＋Status表＋SkipReason表＋exit code表＋推奨呼び出し）
3. README / HOWTO-USE（en/ja）からリンクを追加する
4. `make ci` で回帰なしを確認する

### 落とし穴
- `clean caches` は7つのModerateを無条件実行する例外。文書で例外として明記しないとエージェントが誤解する
- `--yes` に `--include-manual` フラグはない（`UnattendedPolicy::Yes` はopt-inを見ない）。文書で混同させない
- 日英分離パターンを既存（`docs/_includes/howto-use-en.md` / `-ja.md`）に合わせる。どちらかにだけ書いて終わりにしない

## Definition of Done
- [ ] 全BDDシナリオが自動テストとして実装されパスする（本PBIは文書＋目視E2Eで代替し、その旨をPRに記載する）
- [ ] テストカバレッジが基準を満たす（E2E/統合/単体すべて）
- [ ] コードレビュー完了
- [ ] リファクタリング完了（グリーン後）
- [ ] ドキュメント更新済み

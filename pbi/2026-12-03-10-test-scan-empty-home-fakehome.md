# PBI: scan empty_home E2E の非決定性除去（E2-2）

出所: `pbi/2026-12-03-08-backlog-e2e-test-polish.md` E2-2。種別: test。規模: S（0.5 SP）。
優先度: 本ミニラウンド RICE 1 位（Batch 1 並列・担当ファイル `tests/scan.rs`）。RICE 1.6（Reach 2 / Impact 0.5 / Confidence 0.8 / Effort 0.5 SP）。
依存: なし。

## ユーザーストーリー

ファイルの多い開発機（Xcode device support・シミュレータ・各種キャッシュ）で作業する開発者として、
E2E テストが自分の実 HOME をスキャンしないでほしい。なぜなら、テスト時間が機械の状態に依存して
非決定的になり（本機実測 9.1〜14.5s・重いマシンでは数分）、プライバシーの面でも実データを
読まれるのは望ましくないから。

## ビジネス価値

- テスト時間がマシン状態に依存しなくなり、flaky 判定（nextest retries 2 のスローレーン）と
  開発機でのストレートな待ち時間が消える
- テストが実ユーザーデータ（実 HOME のメタデータ全文スキャン）を読まなくなる
- 測定: `empty_home_never_writes_cwd_relative` が本機で 9.1〜14.5s → 数百 ms 台になることを経過記録に残す

## 背景（2026-12-03 実測）

- 対象: `tests/scan.rs:735` `empty_home_never_writes_cwd_relative`
- 現状: 非 CI では `HOME=""` をセットして実行し、バイナリ側の `config::home()` フォールバックが
  **開発機の実 HOME** に解決される。結果、実 HOME の全文メタデータスキャンがテスト内で発生する
  （本機 2 回の nextest フル実行で 9.13s / 14.5s。テスト自身のコメントも
  「CI では runner の実 HOME の冷たいスキャンで数分」と認めている）
- すでにある救済: CI 分岐は `tmp/fakehome` を使う。また empty-HOME フィルタ本体は
  単体テスト `config::resolved_home_dir_filters_an_empty_home_var` がカバーしている
- 主張の再確認: この E2E が主張するのは (1) empty HOME で scan が成功すること
  (2) scan キャッシュが CWD 相対に書かれないこと — の 2 点のみ。どちらも実 HOME スキャンを要求しない

## スコープ

- 対象: `tests/scan.rs:735` の 1 テストのみ。CI 分岐と非 CI 分岐の差をなくし、**常に fakehome を使う**
- プロダクションコード（`src/config.rs` のフォールバック挙動を含む `src/`）は**一切変更しない**。
  empty-HOME → 実 HOME フォールバックという本番挙動は単体テストとこの E2E の分岐で pin され続ける
  （fakehome は「フォールバック先」として与える。HOME="" のまま変えない）
- コメント更新: 「CI では実 HOME スキャンが数分かかる」という前提のコメントは fakehome 統一後は不正確に
  なるため、実態に合わせて書き直す（英語）

## BDD受け入れシナリオ

```gherkin
Scenario: 非 CI でも empty-HOME E2E が fakehome で走る
  Given 開発機（非 CI）でテストを実行する
  When empty_home_never_writes_cwd_relative が実行される
  Then バイナリは HOME="" で起動し フォールバック先は tempdir の fakehome である
  And 開発機の実 HOME は一切読まれない

Scenario: 主張は変更前と同値
  Given fakehome 統一後のテストが実行される
  When scan が完了する
  Then 終了コードは成功で scan キャッシュは CWD 相対に存在しない
```

## 受け入れ基準

- [x] `empty_home_never_writes_cwd_relative` が CI / 非 CI とも同一コードパス（fakehome）で動く
- [x] `src/` の変更が 0 行であることを `git diff --stat src/` で確認
- [x] テストの主張（成功・CWD 相対キャッシュ不在）は無修正。変更は fixture 分岐とコメントのみ
- [x] 対象テストの実行時間が経過記録に記録される（変更前後）
- [x] `cargo test` 全緑 + `cargo clippy --tests -- -D warnings` / `cargo fmt --check` パス

## テスト戦略（t_wadaスタイル）

- 本 PBI は新規テストを作らない。既存の主張を固定点として fixture の決定性を上げるリファクタリング
- RED 相当の証跡: 変更前のテストが実 HOME を読んでいることを確認する（例: fakehome に含まれない
  実機固有のパスが scan 結果に入る、または実行時間の機械依存）。確認方法と結果を経過記録に残す
- 実行コスト配慮: 個別実行 `cargo nextest run -E 'test(empty_home_never_writes_cwd_relative)'` で検証

## スコープ外

- `src/config.rs` の `home()` フォールバック挙動（本番挙動の変更は別 PBI）
- 他テストの HOME 利用（web.rs 等はすでに tempdir HOME）
- スキャンキャッシュ自体の設計

## Definition of Done

- [x] 受け入れ基準の全項目が消化されている
- [x] 変更前後の実測（対象テストの時間）が記録されている
- [x] タスクレビュー（spec 適合 + 品質）を通過している
- [x] 統合コミットが PBI 単位で作成されている

## 経過記録

- 2026-12-03: 起票。実測（9.13s / 14.5s の 2 回）とテスト自己言及コメントの証跡は台帳 `2026-12-03-08` 参照。
- 2026-12-03（実装完了）: worktree e2epolish/10 で実装・統合コミット `f8e3864`（tests/scan.rs のみ +10/−17）。変更は (1) CI/非 CI 分岐の削除と常時 fakehome 化 (2) コメント書き直し (3) 未使用 import（`use sasurahime::config;`）除去の 3 点。主張行・テスト名・起動形は無修正。
  - **実測**: 本機単独 nextest 個別実行で baseline 6.1〜7.6s（3 回）→ after 0.51〜0.75s（2 回・約 10〜12 倍）。after の下限は台帳共有知識の exec 課税（約 0.5s）に一致
  - **実 HOME 非読み取りの因果実証**: テスト実行前後で実 HOME の `~/.local/share/sasurahime/scan-cache.json` mtime を比較。変更前はテスト実行で `22:17:58 → 22:18:13` に更新（テストが実 HOME に書いていた実証）・変更後は不変
  - **RED 側コードパス**（file:line）: 旧 tests/scan.rs:755（HOME=""）→ src/config.rs:153-157（空 HOME を filter し dirs フォールバック）→ dirs-sys 0.5.0 lib.rs:34-47（getpwuid）→ src/main.rs:1982/2039（実 HOME 起点 scan・cache 書き込み）
  - **逸脱 1 件（受容）**: PBI スコープの「HOME="" のまま変えない」と「常に fakehome」は両立不可能（空 HOME のフォールバック先は getpwuid の実 HOME のみ）。受け入れ基準を優先し、empty-HOME フィルタの pin は単体テスト `config::resolved_home_dir_filters_an_empty_home_var`（src/config.rs:530）に一本化。旧 CI 分岐も filter を通っていなかったため pin の所在は実質不変。タスクレビュー Approved（Critical/Important 0）
  - ゲート: cargo test 1632 passed / clippy --tests -D warnings 0 / fmt clean（worktree 内・並行ビルドのため cargo test の wall 90.45s は誤差込み。quiet 再計測は最終ゲートで実施）

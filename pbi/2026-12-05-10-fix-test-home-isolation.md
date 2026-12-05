# PBI: テストを利用者の実 HOME から隔離する

種別: fix。見積もり: 2 SP。依存: なし。

## ユーザーストーリー

sasurahime の開発者かつ利用者として、テストを実行しても自分の実行履歴が変わらないでほしい。
なぜなら、fixture の行が混ざると `sasurahime stats` の解放量と回数が信用できなくなるから。

## ビジネス価値

`cargo test --workspace` の前後で `~/.local/share/sasurahime/history.json` が 1 バイトも変わらない。

## BDD受け入れシナリオ

```gherkin
Scenario: 全テストが履歴を実 HOME に書かない
  Given 空の一時ディレクトリを HOME にする
  When 全テストを実行する
  Then その HOME 直下に履歴ファイルが作られない

Scenario: 端末の下でテストを実行しても固まらない
  Given 疑似端末の下でテストを実行する
  When prompt 系のテストが走る
  Then 入力待ちにならず終了する
```

## 受け入れ基準

- [ ] 履歴に書き込むテストをすべて特定し、一時 HOME を注入して隔離する
- [ ] 隔離漏れが再発したら失敗する仕組みがある（テストビルドで実 HOME への履歴書き込みを拒否する等）
- [ ] 全テスト実行の前後で実履歴ファイルのハッシュが一致する
- [ ] 疑似端末の下で prompt 系テストが完走することを確認する
- [ ] `cargo test --workspace` / clippy / fmt が通る

## テスト戦略

- 統合: 一時 HOME で全テストを実行し、生成された履歴の有無と内容で漏れを列挙する
- 単体: 再発防止の仕組みが実 HOME への書き込みを拒否することを pin する

## 実装者向け注記

- 調査は必ず `HOME=<一時ディレクトリ>` で行い、実 HOME で全テストを走らせない
  （`CARGO_HOME` / `RUSTUP_HOME` は実体を指定する）
- 既知の漏れ: `src/main.rs` の `skipped-test` を記録するテスト
- 履歴に `probe` / `xcode` / `colima` / `hints` 等の fixture らしい行がある。どのテスト由来かを特定する
- `std::env::set_var("HOME", ..)` はプロセス全体に効く。並列テストでは引数注入を優先する
- テストコード以外の挙動は変えない

## Definition of Done

- [ ] BDD シナリオが確認されている
- [ ] タスクレビューを通過している

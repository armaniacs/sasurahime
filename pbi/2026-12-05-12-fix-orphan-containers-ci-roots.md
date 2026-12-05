# PBI: 環境変数 CI があってもインストール済みアプリのデータを残骸と判定しない

種別: fix。見積もり: 2 SP。依存: PBI 2026-12-05-11。

## ユーザーストーリー

orphan-containers を使う利用者として、シェルに `CI` が設定されていても正しい候補だけを見たい。
なぜなら、インストール済みアプリのデータが残骸として提示されると、削除してデータを失うから。

## 背景

アプリの検索 root は `CI` があると `~/Applications` だけになる。テストの実行時間を抑えるための縮小が
本番の削除系の判定にも効き、`/Applications` のアプリのコンテナが残骸扱いになる。

## BDD受け入れシナリオ

```gherkin
Scenario: CI が設定されていてもインストール済みアプリは所有者として扱う
  Given システムの検索 root にあるアプリのコンテナがある
  And 環境変数 CI が設定されている
  When orphan-containers を走査する
  Then そのコンテナは候補に出ない

Scenario: 検索 root を調べきれない場合は断定しない
  Given システムの検索 root が走査対象から外れる状況
  When orphan-containers を走査する
  Then 候補は提示されない
```

## 受け入れ基準

- [ ] 本番ビルドの orphan-containers は、環境変数だけで検索 root が縮小しない
- [ ] 同じ縮小に依存する他の判定を洗い出し、削除対象に影響するものは同様に直す
- [ ] テストは root の注入などで実行時間を保つ (CI の所要時間を悪化させない)
- [ ] README / docs の記述を最新仕様にする

## 実装者向け注記

- 対象: `src/installed_apps.rs` の `default_app_roots`
- 実 HOME への clean は実行しない

## Definition of Done

- [ ] BDD シナリオが自動テストになっている
- [ ] タスクレビューを通過している

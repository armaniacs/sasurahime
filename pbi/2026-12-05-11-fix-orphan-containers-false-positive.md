# PBI: orphan-containers がインストール済みアプリの共有領域を残骸と判定しない

種別: fix。見積もり: 3 SP。依存: なし。

## ユーザーストーリー

orphan-containers を使う利用者として、インストール済みアプリのデータを残骸として提示されたくない。
なぜなら、選んで削除すると復元できないデータ喪失になりうるから。

## 背景

判定はフォルダ名とインストール済み bundle ID の突き合わせだけで、アプリが entitlements で宣言する
`com.apple.security.application-groups` を見ない。標準の「ショートカット」(`com.apple.shortcuts`) が
宣言する `group.is.workflow.my.app` と `group.is.workflow.shortcuts` が残骸と判定される。

## BDD受け入れシナリオ

```gherkin
Scenario: 宣言された共有領域は残骸にならない
  Given インストール済みアプリが application-groups に group.example.shared を宣言している
  And その名前のフォルダが Group Containers にある
  When orphan-containers を走査する
  Then そのフォルダは一覧に出ない

Scenario: entitlements を読めない場合もショートカットの領域は守られる
  Given entitlements の取得が失敗する
  And group.is.workflow.my.app と group.is.workflow.shortcuts がある
  When orphan-containers を走査する
  Then どちらも一覧に出ない

Scenario: 本当の残骸は引き続き検出する
  Given どのアプリも所有も宣言もしていないフォルダがある
  When orphan-containers を走査する
  Then そのフォルダは一覧に出る
```

## 受け入れ基準

- [ ] インストール済みアプリ (システムアプリを含む) が宣言する application-groups を残骸から除外する
- [ ] アプリに同梱された拡張 (appex、helper) だけが宣言する領域の扱いを調査し、必要なら含める
- [ ] `is.workflow` の領域は entitlements の取得可否に関係なく保護する
- [ ] entitlements の取得は `command::CommandRunner` 経由で、読み取り専用
- [ ] 取得の失敗が多い場合の挙動は安全側に倒す
- [ ] CLI、web、GUI、scan のサイズ集計が同じ判定を使う
- [ ] 走査時間の増加を実測して報告する

## テスト戦略

- 単体: entitlements 出力の解析 (配列、空、壊れた出力)、判定の除外
- 統合: mock の CommandRunner と一時 HOME で走査し、除外と検出を確認する
- 実機確認: 読み取り専用の走査で `is.workflow` が出ないこと

## 実装者向け注記

- 対象: `src/cleaners/orphan_containers.rs`、`src/installed_apps.rs`
- entitlements は `codesign -d --entitlements - --xml <app>` で読める
- 削除は一切実行しない。実 HOME の走査は読み取りのみ

## Definition of Done

- [ ] BDD シナリオが自動テストになっている
- [ ] タスクレビューを通過している

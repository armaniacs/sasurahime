# PBI: GUI のコード署名・公証（Apple Developer Program / notarytool）

出所: `/rust-tauri-gui` スキルの配布ガードレール（署名コストは所有者の明示 trigger が無い限り
実装しない）。種別: backlog。規模: 未見積（要調査）。依存: PBI 2026-12-04-06。

## ⚠️ ON HOLD — skip unless explicitly triggered by owner

この PBI は **着手しない**。ユーザーが「署名して」「公証して」「Developer ID を使って」と
明示したときだけ着手する。年額費用（Apple Developer Program $99/年）と外部登録が発生する。

## ユーザーストーリー

sasurahime を配布するメンテナとして、GUI .app に Developer ID 署名と公証を付けたい。
なぜなら、未署名 .app は macOS 15+ の Gatekeeper で「Open Anyway」の手順が必要で、
非開発者ユーザーがここで脱落するから。

## ビジネス価値

- ダウンロード → ダブルクリックで起動する完結体験（初回起動脱落の解消）
- 測定: `spctl -a -vv` が accepted、公証済みチケットが stapler で確認できる

## 背景

- PBI 2026-12-04-06 で未署名 + 初回起動手順ドキュメントで shipped する
- 署名に必要なもの: Apple Developer Program 登録（$99/年）、Developer ID Application
  証明書（CI secrets: 証明書 P12 + パスワード）、notarytool 用 App-specific password か
  App Store Connect API key、`codesign --options runtime` + `xcrun notarytool submit` +
  `xcrun stapler staple`
- Tauri v2 の bundle 設定に signingIdentity を渡す経路があるが、本リポジトリは
  tauri CLI を使わず `scripts/build-macos-app.sh` で組み立てるため、codesign を
  スクリプトに足す形になる

## スコープ（着手時の想定）

- `scripts/build-macos-app.sh` に `codesign --deep --options runtime
  --timestamp` を追加（署名 identity が環境変数で与えられたときだけ）
- release-gui.yml に notarytool submit + stapler の step（secrets が設定されているときだけ）
- README の初回起動手順を「署名済みなら不要」に分岐
- 二要素: hardened runtime 有効化時に `open -R`（Finder reveal）が動くかの確認
  （entitlements 調整が必要になる可能性）

## BDD受け入れシナリオ

```gherkin
Scenario: 署名済み .app が Gatekeeper を素通りする
  Given CI secrets に署名 material が設定されている
  When release pipeline が .app を署名・公証する
  Then spctl -a -vv が accepted を返す
  And stapler の確認でチケットが付いている

Scenario: secrets 無しでもリリースが壊れない
  Given 署名 secrets が未設定である
  When release pipeline が走る
  Then 未署名のまま従来通り assets が出る (署名 step はスキップ)
```

## 受け入れ基準（着手時に確定）

- [ ] secrets 未設定環境で pipeline が失敗しない（条件分岐）
- [ ] `make release` フローとの整合（二重署名・二重公証が起きない）
- [ ] ドキュメント更新

## スコープ外

- Windows コード署名（Azure Trusted Signing 等）— 本リポジトリは macOS 専用
- Mac App Store 配布

## 実装者向け注記

- 着手前に `.plan/` への調査メモ（証明書フロー・entitlements・コスト）を出すこと
- `xcrun notarytool` は CI runner に Xcode が入っていれば追加インストール不要
- hardened runtime と `open -R` の相性（AppleEvents）は entitlements
  `com.apple.security.automation.apple-events` で調整する可能性がある

## Definition of Done

- [ ] （着手時に確定）

## 経過記録

- 2026-12-04: 起票（ON HOLD）。rust-tauri-gui スキルのガードレール「署名/公証を無断で
  実装しない・ON HOLD PBI として記録」に従い、実装は所有者の明示 trigger 待ち

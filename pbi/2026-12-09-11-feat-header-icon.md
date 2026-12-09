# PBI: ヘッダーとファビコンにアプリアイコンを表示する

## ユーザーストーリー
macアプリ／Web UIを使う開発者として、ヘッダー左上とブラウザタブにほうきと月のアプリアイコンがほしい、なぜならSpotlightで見た愛着のある見た目をアプリ内でも感じたいから

## ビジネス価値
- 製品の一体感（バンドルアイコンと画面内表示の一致）による愛着・信頼感の向上
- 測定方法: Tauriアプリ起動時にヘッダー左に28pxアイコンが、ブラウザタブにファビコンが表示されること（手動スモークで確認）

## BDD受け入れシナリオ

```gherkin
Scenario: GUIヘッダーにアイコンが表示される
  Given Tauriアプリを開いている
  When ヘッダーを見ると
  Then タイトルの左にほうきと月のアイコンが28px・角丸で表示される

Scenario: Web UIのヘッダーとタブにアイコンが表示される
  Given ブラウザでWeb UIを開いている
  When ヘッダーとブラウザタブを見ると
  Then ヘッダー左にアイコンが、タブにファビコンが表示される

Scenario: 画像が読めなくても意味が伝わる
  Given 画像の読み込みに失敗した状態で開いている
  When ヘッダーを見る（スクリーンリーダーを含む）と
  Then altテキストでアイコンの意味が伝わる
```

## 受け入れ基準（自動検証済みのみ✅・2026-12-09実装分）
- [x] GUIヘッダー（`gui/dist/index.html`）のタイトル左に28px・角丸22%のアイコンがあること
- [x] Webヘッダー（`src/web/assets/index.html` のtopbar）に同仕様のアイコンがあること
- [x] Webにファビコン（`<link rel="icon">`）が設定されていること
- [x] 両imgともaltが空でないこと
- [x] `node --check` と `./scripts/e2e-gui.sh` とWeb関連テスト（55 passed）が green であること
- [ ] 実機（Tauriアプリ＋ブラウザタブ）での目視確認が記録されていること（ユーザースモーク待ち）

## 実装メモ（2026-12-09 self-review）
- 差分はマークアップのみ＋generate-icon.pyコメント。Web配信層（`include_str!` 専用）に手を入れずdata URIで回避した判断を維持
- gui/dist/icon.png は icons/icon.png とバイト同一のはず（コピー）。検証: `cmp` で確認すること（下記PR前チェックに含める）
- 未検証：実機の見た目（28px表示・角丸・ファビコンタブ表示・alt読み上げ）→ ユーザースモーク待ち

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- 手動スモーク（WebView自動化・見た目検証は自動化対象外のため）: 上記3シナリオを実機で確認し、結果をPBIに記録する

### 統合テスト
- `e2e-gui.sh` ゲート全通（frontendファイル存在＋node --check＋pinテスト）
- Web UIの既存テスト（`cargo test --test web` 等）でアセット変更の退行がないこと

### 単体テスト
- 静的マークアップ変更のため新規単体テストは不要。`node --check` が構文ゲートを兼ねる

## 実装アプローチ
- **Outside-In**: 手動スモーク手順（上記E2E相当）を先に書き、現状ヘッダーに画像がないこと＝失敗を確認してから実装
- **Red-Green-Refactor**: 変更はマークアップのみ。グリーン（ゲート通過）後に見た目を整える
- **リファクタリング**: グリーンになるたびに品質改善

## 見積もり
2ストーリーポイント （要チームでの見積もり）

## 技術的考慮事項
- 依存関係: なし（両フロントエンド内の静的変更のみ）
- テスタビリティ: 自動化はゲート系のみ。見た目は手動スモーク＋記録
- 非機能要件: zero-build制約を維持（npm不要・成果物コミット）。a11y（alt必須）

## 実装者向け注記

### 現状コードの確認
（着手前に必ず実行すること）
```bash
# ヘッダー構造（両方ともテキストのみ・画像なしのはず）
sed -n 13,24p gui/dist/index.html
sed -n 11,13p src/web/assets/index.html
# アイコン素材（11.3KB、ほうき＋月）
ls -la gui/src-tauri/icons/icon.png
# 配信層の制約（Webは include_str! 専用＝バイナリ配置不可）
grep -n "include_str!" src/web/assets.rs | head -3
```

確認済みであること: GUI・Webの両ヘッダーはテキストのみで画像なし、ファビコンなし。バンドル用icon.png（icns含む）は存在しSpotlight表示と同一。
Web配信層は `embedded_body`/`lookup` が `&str` 型のため、PNG配置にはサーバー改修が必要になる。よってWeb側は **index.html内にbase64 data URIでインライン化** する（ヘッダーimg＋favicon linkの2箇所）。パイプライン改修は行わない。

### 実装手順
1. 手動スモーク手順を書き、現状ヘッダーに画像がないこと＝失敗を確認する
2. `gui/src-tauri/icons/icon.png` を `gui/dist/icon.png` にコピーする（中身は同一）
3. `gui/dist/index.html` の `.app-title-wrap` 内、h1の前に `<img src="icon.png" width="28" height="28" style="border-radius:22%" alt="さすらひめ アプリアイコン">` を追加する
4. `src/web/assets/index.html` のtopbar h1の前に同仕様のimg（data URI）を、head内に `<link rel="icon" href="data:image/png;base64,...">` を追加する（base64はコピーしたPNGから生成）
5. `scripts/generate-icon.py` の出力物一覧コメントにheader/favicon用コピーを追記する（将来の作り直し時の再コピー手順）
6. `node --check`（両JSは無変更のはずだがゲートとして通す）、`./scripts/e2e-gui.sh`、`cargo test --test web` を通す
7. 実機スモーク（Tauriアプリ＋ブラウザタブ＋alt確認）を行い、結果をこのPBIに追記する

### 落とし穴
- TauriのfrontendDistルートは `gui/dist`。`../src-tauri/icons/` 等の外部パス参照は配信されない。GUI側は必ず `gui/dist/` 配下の実ファイルを参照すること
- Web側で新規ルート（例：`/icon.png`）を足すと `ASSET_TABLE`＋`embedded_body`＋MIME対応が必要になる。今回は足さない（data URIで回避）。将来バイナリ配信が必要になったら別PBI化すること
- About画面はmacOSネイティブダイアログでバンドルicnsがそのまま出るため対象外。カスタムAboutを作る場合は別PBI
- 28px指定でもCSS側で上書きされる可能性がある。実機でサイズを確認し、ずれていたらHTML属性ではなくCSSクラス側を直す

## Definition of Done
- [ ] 全BDDシナリオが自動テストとして実装されパスする（見た目は手動スモーク＋記録で代替。スモーク待ち）
- [ ] テストカバレッジが基準を満たす（E2E/統合/単体すべて。自動ゲートは green、手動スモーク待ち）
- [ ] コードレビュー完了（独立レビュー待ち）
- [x] リファクタリング完了（グリーン後。マークアップのみで臭いなし）
- [x] ドキュメント更新済み（generate-icon.pyの出力物コメント更新を含む）

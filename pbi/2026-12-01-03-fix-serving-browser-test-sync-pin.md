# PBI: ブラウザ対応表の Rust と JS の値同期をテストで pin し正制御を強化する

## ユーザーストーリー
保守担当者として、ブラウザファミリー対応表の二重情報源 (src/hint/apps.rs の Rust テーブルと src/web/assets/flow.js の JS マップ) がずれたらテストで即検知したい。なぜなら silent mismatch は「行が無効化されない」「409 が通る」などの静かな壊れにつながるから。

## ビジネス価値
- drift を回帰テストとして検出でき、将来ブラウザ追加時 (apps.rs と flow.js の両方を編集する運用) の追加忘れを防ぐ。
- 測定: flow.js から対応値を削除した状態でテストが失敗することで確認。

## 背景と現状 (コードレビュー発見 4, 5)
- apps.rs の BROWSER_FAMILY_PATH_SUFFIXES / BROWSER_FAMILY_DISPLAY_NAMES と flow.js の FAMILY_BY_APP_NAME / FAMILY_BY_PATH_SUFFIX は手動同期。コメントで指示するのみ (apps.rs:283 付近)。
- assets.rs の静的資産検査 (assets_include_serving_browser_badge_and_skip_strings) はヘルパー関数名の存在しか見ないため、マップの値 (BraveSoftware / Google/Chrome / Microsoft Edge / Brave Browser / Google Chrome) の欠落を検出できない。
- また api.rs の jobs_reject_the_serving_browsers_hint_items の正制御が `assert_ne!(status, 409)` で、400 (検証エラー) も通過扱いになる。現在は seed で実在する行なので非空虚だが、将来の検証変更に対して弱い。

## BDD受け入れシナリオ

```gherkin
Scenario: JS マップから対応値が消えると検査が失敗する
  Given flow.js の FAMILY_BY_PATH_SUFFIX から BraveSoftware の行が削除されている
  When 静的資産検査 (cargo test --lib assets) を実行する
  Then テストが失敗し、欠落した対応値がメッセージから分かる

Scenario: 正制御は成功系のステータスを主張する
  Given ヒント項目 (Diagnostic Reports) が列挙されるテスト環境がある
  When 接続中でないファミリーの items ジョブを作成する
  Then ステータスは成功系 (2xx) であり 409 でないことを直接主張する
```

## 受け入れ基準
- [ ] assets.rs の静的資産検査が、family id (brave / chrome / edge)、パス接尾辞 (BraveSoftware / Google/Chrome / Microsoft Edge)、display name (Brave Browser / Google Chrome / Microsoft Edge) の全値を flow.js 本文に要求する
- [ ] api.rs の正制御が `assert!(resp.status.is_success())` (または同等の 2xx 主張) になる
- [ ] 既存テストを壊さない (`cargo test` 全グリーン)
- [ ] `cargo fmt --check` / `cargo clippy --tests -- -D warnings` グリーン

## テスト戦略 (t_wadaスタイル)

### E2Eテスト
- 追加なし (既存 TCP E2E が契約を pin 済み)

### 統合テスト
- 正制御の強化 (api.rs:3286 付近の 1 行)

### 単体テスト
- 静的資産検査の拡張 (assets.rs、文字列存在アサートの追加)

## 実装アプローチ
- **Outside-In**: 検査強化は資産検査の延長なので、まず検査を赤にする (flow.js の値を仮に消す実験で失敗形を確認してから戻す)
- **Red-Green-Refactor**: アサート追加は即緑になる純追加。失敗形は一時的な値削除で手動確認

## 見積もり
1 SP

## 技術的考慮事項
- 依存関係: feat/web-self-browser-skip のマージ後
- テスタビリティ: 資産本文は embedded_body で取得済み (assets.rs:33)。追加コストは数行
- 非機能要件: なし (テストのみ、生成コードやビルド同期は導入しない)

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "assets_include_serving_browser" src/web/assets.rs
grep -n "FAMILY_BY" src/web/assets/flow.js
grep -n "jobs_reject_the_serving_browsers_hint_items" src/web/api.rs
```
2026-12-01 時点で値 pin は未実装を確認済み。

### 実装手順
1. assets.rs の既存検査テストに、flow_js に対する値アサートを追加 (各 family id / 接尾辞 / display name)
2. api.rs の正制御を `assert!(resp.status.is_success())` に変更 (RawResponse.status は u16)
3. 失敗形の確認: flow.js の値を一時的に削り `cargo test --lib assets` が赤になることを見て戻す
4. 全ゲート実行

### 落とし穴
- 値の検査は「含まれること」だけでよい (順序や形式を pin しない。実装詳細の固定は脆くなる)
- Rust 側テーブルから JS を生成する仕組み (include_str やコード生成) にはしないこと。ビルドなし ES Modules の方針と YAGNI により、手動同期 + pin が現時点の最適解
- RawResponse の status フィールド名が将来変わった場合は既存テストに追従する (現状 `resp.status` で統一済み)

## Definition of Done
- [ ] 全 BDD シナリオが検証済み (失敗形の実験を含む)
- [ ] 既存テスト全グリーン (fmt / clippy / cargo test)
- [ ] コードレビュー完了
- [ ] ドキュメント更新済み (不要ならその旨を記録)

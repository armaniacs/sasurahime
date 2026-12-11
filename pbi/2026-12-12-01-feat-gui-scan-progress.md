# PBI: GUI再スキャン中の詳細進捗表示

## ユーザーストーリー
GUIでスキャンするmacOSユーザーとして、再スキャン実行中に「今何を確認しているか」（クリーナー名・完了件数・検出済みサイズ・経過秒）が見たい、なぜなら数十秒の沈黙がフリーズ誤認と不安を招くから

## ビジネス価値
- 体感待ち時間の不安解消と、Web UI（SSE配信で進捗表示済み）との体験 parity
- 測定方法: 実機の再スキャンで `#scan-progress` 行がクリーナー完了ごとに更新されること、文言が Web の「{done}/{total} 完了・検出済み {size}・確認中: {name}」＋経過秒と整合すること

## BDD受け入れシナリオ

```gherkin
Scenario: 再スキャン中に進捗が逐次表示される
  Given GUIのスキャンタブを開いている
  When 再スキャンボタンを押す
  Then 完了したクリーナーごとに「スキャン: <名前> (<n>/<N>, <サイズ>)」と経過秒が表示され、最後まで沈黙しない

Scenario: 遅いクリーナーがあっても全体は止まらない
  Given 外部CLIがタイムアウトするクリーナーがある（最大30s、プラグインは各10s）
  When 再スキャンを実行する
  Then タイムアウトはUnavailableとして計上され、スキャン全体は完了して結果表が表示される
```

## 受け入れ基準
- [ ] 再スキャン実行中、クリーナー完了ごとに tick が `#scan-progress` 行に表示されること（実機スモーク待ち。配線は単体テスト＋コードレビューで確認済み）
- [x] tick 文言にクリーナー名・完了件数/総数・検出済みサイズ・経過秒が含まれること（Web文言と整合。`scan_tick_message` 単体テストで固定）
- [x] `build_scan_json_document` の出力バイトが従来と同一であること（既存pinテスト＋新規同一性テストが green）
- [x] フロントエンドの変更は最小限（既存 `renderProgress` 経路の流用。新規バーUIは作らない。JS差分ゼロ）
- [x] キャンセル機能は本PBIの対象外であること（detect_allに中断機構がなく大改修になるため。理由を明記）

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- 実機スモーク: 再スキャン実行中に tick 行が更新されることを目視確認（自動化なし、結果を記録）

### 統合テスト
- 新バリアント（コールバック付きビルダ）にモック reporter を渡し、tick が単調な done カウントで届くこと
- Tauri `run_scan` 経路のテスト（既存の payload pin テスト群に追加）

### 単体テスト
- コールバックなしの既存ビルダがバイト同一であること（既存pinテストがそのまま通ること）
- tick メッセージ組み立て（名前・件数・サイズ・経過秒の書式）

## 実装アプローチ
- **Outside-In**: まず Tauri `run_scan` にモック reporter を当てたテストを書き（tickゼロ件で失敗を確認）、実装してグリーンにする
- **Red-Green-Refactor**: TDDサイクルを各レイヤーで適用
- **リファクタリング**: グリーンになるたびに品質改善

## 見積もり
5ストーリーポイント （要チームでの見積もり）

## 技術的考慮事項
- 依存関係: なし（Tauri コマンド内の配線変更＋scanner への純粋追加のみ）
- テスタビリティ: tick はコールバック経由で収集可能。rayon 並列のため到着順は不定、前提にしない（done カウントの単調性だけを検証）
- 非機能要件: スキャン完了までの wall time は変えない（計測パスのみ追加）

## 実装者向け注記

### 現状コードの確認
（着手前に必ず実行すること）
```bash
# Tauri 側の進捗基盤（init/tick/finish は完成済み、tick 未使用）
grep -n "progress_tick\|progress_init\|progress_finish" gui/src-tauri/src/main.rs | head
# ライブラリ側のコールバック付き検出（Web が使用中）
grep -n "detect_selected_with_progress" -r src/ | head
# バイト同一契約の pin テスト（壊してはならない）
grep -n "build_scan_json_document_is_exactly_what_run_scan_json_prints" -r src/ tests/
# フロントの表示先（変更不要のはず）
grep -n "renderProgress\|scan-progress" gui/dist/app.js | head
```

確認済みであること: Tauri `run_scan` は init→無言→finish のみを送信する（`build_scan_json_document` が `detect_all` を使うため）。`TauriProgressReporter::progress_tick` とフロントの `renderProgress` は完成済みで、tick を呼ぶだけで表示される。Web UI は `detect_selected_with_progress`＋SSE で配信済み。

### 実装手順
1. Tauri `run_scan` にモック reporter を当て、tick が 0 件であるテストを書いて失敗を確認する
2. `build_scan_json_document` は触らず、コールバック付きバリアント（例: `build_scan_json_document_with_progress(cleaners, home, on_progress)`）を追加し、`run_scan` から reporter.tick を渡す。経過秒はペイロード側で付与する（Web digest と単一発生源にするため。フロント計時はしない）
3. tick で `tick_message("スキャン", ...)` 形式＋経過秒の文言になるよう組み立てる（Web文言と整合）
4. 既存 pin テスト（バイト同一）とフルテストを通す
5. 実機で再スキャンし、tick 更新と最終結果表を目視確認して記録する

### 落とし穴
- `build_scan_json_document` 本体には手を付けない（CLI `run_scan_json` とのバイト同一契約が pin されている）。必ず別バリアント追加で対応する
- rayon 並列のため tick 到着順は不定。フロントは最新メッセージ表示のみに使い、順序前提のロジックを入れない
- `detect_all` の panic 隔離（per-cleaner catch_unwind 相当）を新バリアントでも維持する。`detect_selected_with_progress` が既に持っている性質なので、流用すれば自動的に満たす
- キャンセルは対象外。`--yes` 同様、ボタン無効化のままにする

## Definition of Done
- [ ] 全BDDシナリオが自動テストとして実装されパスする（E2Eは実機スモーク待ち）
- [ ] テストカバレッジが基準を満たす（単体・統合は green、E2Eは手動待ち）
- [ ] コードレビュー完了
- [x] リファクタリング完了（グリーン後。重複・デッドコードなしの最小差分）
- [x] ドキュメント更新済み（CHANGELOG Unreleased・新規fnのdocコメント）

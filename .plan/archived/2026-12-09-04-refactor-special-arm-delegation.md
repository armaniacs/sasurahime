# PBI: run_clean_flow の pure-construct 系 special arm を registry 委譲に置き換える

## 優先度・順位・RICE・根拠・依存

- 種別: refactor
- 優先度: C (クリーンアップ群)
- 順位: Rank 4
- RICE: 0.8 (R3/I1/C0.8/E3)
- 根拠: 重複排除による保守性向上が目的であり、挙動変更を伴わないため Impact は 1。同一ファイル領域の変更につき工数 E3 を要する。
- 依存: C1 の後に実施すること (same file region, serial)。C1 と同一ファイル領域を変更するため直列実行。

## ユーザーストーリー

開発者として、run_clean_flow 内の単純な construct + run_and_exit の繰り返しを registry 委譲に置き換えたい。なぜなら factory 行と special arm の二重管理は修正漏れの温床であり、統一 seam に寄せることで今後の target 追加・変更を一箇所で済ませたいからだ。

## 背景

- src/main.rs run_clean_flow (644-961) hand-builds cleaners in special arms; Box::new(SystemCommandRunner) appears 14 times in src/main.rs; CleanTarget:: referenced 17 times.
- Unified seams exist: macro-generated dispatch_clean (src/registry.rs:161-175) and clean_by_name (src/registry.rs:868), used by hint flow (src/main.rs:342), TUI (src/main.rs:498), web (run_web_flow mirrors dispatch via clean_by_name).
- Pure construct+run_and_exit arms (e.g. ollama/library_logs/device_support/vm_swap shape) duplicate factory rows already in the registry table. Arms with genuine pre-logic (xcode running-note, trash report-only, custom/plugin resolution, hints double-history guard at src/main.rs:858-863) stay bespoke.

すなわち、委譲可能な arm は既に registry table に factory 行として存在しており、重複して手組みする必要がない。一方で事前ロジックを持つ arm は委譲対象外として bespoke のまま残す。

## BDD シナリオ (Gherkin)

```gherkin
Scenario: pure-construct arm が registry 委譲で同一結果になる
  Given 対象 target の factory 行が registry table に存在する
  When run_clean_flow で該当 target を指定して実行する
  Then dispatch_clean または clean_by_name 経由で実行され
  And 従来の手組み実行と同一のクリーン結果・終了コードになる
```

```gherkin
Scenario: bespoke arm は委譲されず従来通り動作する
  Given xcode / trash / custom・plugin / hints のいずれかを指定する
  When run_clean_flow で該当 target を実行する
  Then 従来の bespoke 分岐が実行され
  And running-note 表示・report-only・解決処理・double-history guard が維持される
```

## 受け入れ基準

- [x] pure-construct 系の arm のみが registry 委譲 (dispatch_clean / clean_by_name) に置き換えられていること。
- [x] bespoke arms は手をつけずに残し、委譲対象外とした理由 (xcode の running-note、trash の report-only、custom/plugin の解決処理、hints の double-history guard) がコードコメントまたは PBI 記録として残っていること。
- [x] 影響を受ける clean target の既存 E2E がすべて green であること。
- [x] `cargo clippy` が clean であること (警告ゼロ)。
- [x] `Box::new(SystemCommandRunner)` の重複出現が削減され、`CleanTarget::` の直接参照による手組みが pure-construct arm に残っていないこと。
- [x] hint / TUI / web 経路の既存委譲動作に回帰がないこと。

## テスト戦略

- 既存 clean-target E2E をパリティテストとして使う。
- 手順: (1) 変更前に影響対象 target の E2E を実行し結果を記録する、(2) リファクタ後に同一 E2E を再実行し、結果・終了コード・主要ログが一致することを確認する。
- bespoke arm (xcode / trash / custom・plugin / hints) については E2E または手動実行で事前ロジックが維持されていることを確認する。
- `cargo clippy -- -D warnings` および `cargo test` をゲートとする。

## 見積もり

- 3pt (refactor、同一ファイル領域の整理、E2E パリティ確認込み)。

## DoD

- [ ] pure-construct arm の registry 委譲が実装されている。
- [ ] bespoke arm が未変更であり、対象外理由が記録されている。
- [ ] 影響 target の E2E が green である (変更前後パリティ確認済み)。
- [ ] clippy clean である。
- [ ] `cargo test` が green である。

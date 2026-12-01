# PBI: 形状 (裸ターゲット) の serving_browser 拒否を実 run set の解決に置き換える

## ユーザーストーリー
Safari や Firefox で Web UI を使うユーザーとして、接続中ブラウザのキャッシュが削除対象に存在しないのにもかかわらず削除を拒否されたくない。なぜなら誤った拒否は機能への信頼を損ない、CLI への迂回を強いるから。

## ビジネス価値
- 誤 409 (接続中ファミリーのエントリが run set に無いのに拒否) の解消。現状は保守側に倒した一括拒否で、Safari/Firefox ユーザー (hints エントリなし) や Chrome 利用時の library-caches 裸ジョブが UI から拒否され得る。
- 測定: 接続中ファミリーのエントリを含まない裸ターゲットジョブが成立すること、含む場合は 409 のままであることで確認。

## 背景と現状 (コードレビュー発見 3)
- 実装: api.rs の `serving_family_hits` が裸ターゲット (sub も items も無い) のとき `BROWSER_FAMILY_CARRIER_TARGETS` (hints / library-caches / app-support) に該当すれば、ファミリーの有無にかかわらず 409 を返す (api.rs:2001, 2022 付近)。
- これは保守的な失敗方向 (拒否側) で安全だが、仕様 3 節の文言「そのターゲットの実行セットに接続中ファミリーのエントリが 1 件でも含まれる → 409」から外れる。
- さらに仕様の前提「UI はこの形状を送らない」が現在不正確: views.js の createSelectionPreviews (views.js:2038 付近) はドロワー未展開のキャリア行に対して裸 `{target}` を送る。つまり UI から形状 に到達可能で、誤 409 が現実に起こり得る。

## BDD受け入れシナリオ

```gherkin
Scenario: 接続中ファミリーのエントリが run set に無い裸ジョブは成立する
  Given Safari でページを表示しており、hints の既知エントリに Safari ファミリーが無い
  When 裸 {"target":"hints"} のジョブを作成する
  Then 409 にならずジョブが成立する

Scenario: 接続中ファミリーのエントリが run set に含まれる裸ジョブは拒否される
  Given Brave でページを表示しており、hints の既知エントリに Brave Browser がある
  When 裸 {"target":"hints"} のジョブを作成する
  Then 409 serving_browser で拒否される

Scenario: library-caches の裸ジョブは実キャッシュの有無で判定される
  Given Chrome でページを表示しており、library-caches の走査結果に Google/Chrome 配下が無い
  When 裸 {"target":"library-caches"} のジョブを作成する
  Then 409 にならずジョブが成立する
```

## 受け入れ基準
- [ ] `serving_family_hits` の裸ターゲット分岐が、キャリア一括ではなく接続中ファミリーのエントリが run set に存在するかで判定する
- [ ] run set 解決はジョブ作成パスでディスク走査 (selectable_items の IO) を新たに伴わない設計であること (静的テーブル近似または既に計算済みのスナップショット参照)
- [ ] 判定が静的近似になる場合、「真の run set より広い (保守側)」ことを仕様書とコードコメントに明記する
- [ ] 仕様書 docs/superpowers/specs/2026-12-01-web-self-browser-skip-design.md の 3 節と「UI はこの形状を送らない」の記述を現実に合わせて修正する
- [ ] 単体テスト: Safari ヘッダ + 裸 hints が成立 / Brave ヘッダ + 裸 hints が 409 / Chrome ヘッダ + Chrome キャッシュ無しの裸 library-caches が成立
- [ ] 既存 E2E (batches_reject_the_serving_browsers_app_over_tcp) が劣化しない
- [ ] `cargo fmt --check` / `cargo clippy --tests -- -D warnings` / `cargo test` 全グリーン

## テスト戦略 (t_wadaスタイル)

### E2Eテスト
- 既存 TCP E2E に 1 シナリオ追加: Safari Sec-CH-UA で裸 hints ジョブが成立する (409 でない)

### 統合テスト
- api.rs 単体レベルで 3 シナリオ (上記受け入れ基準) を handle_api 直接呼び出しで検証 (jobs_reject_the_serving_browsers_caches と同じ型にはめ)

### 単体テスト
- run set 解決の純粋関数 (既知エントリ x ファミリー) の境界: ファミリー不一致、エントリ無し、skip エントリの扱い

## 実装アプローチ
- **Outside-In**: 統合テスト (赤) を先に書き、`serving_family_hits` の分岐実装で緑にする
- **Red-Green-Refactor**: hints は静的解決で先行し、library-caches / app-support はスナップショット参照で段階導入

## 見積もり
3 SP (run set 解決の設計判断を含む)

## 技術的考慮事項
- 依存関係: feat/web-self-browser-skip のマージ後。PBI 01 (409 UI 経路) と独立だが、順に着手するのが読みやすい
- テスタビリティ: deps の list_cleaners は既存の seam。IO を伴う解決はテスト用 deps で置換可能
- 非機能要件: ジョブ作成レイテンシを増やさない (ディスク走査の追加呼び出しをしない)

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "BROWSER_FAMILY_CARRIER_TARGETS" src/web/api.rs
grep -n "serving_family_hits" src/web/api.rs
grep -n "browser_family_for_path\|browser_family_for_hint_name" src/hint/apps.rs
```
2026-12-01 時点の実装はキャリア一括拒否 (api.rs:2001, 2022 付近)。hints の既知エントリは src/hint/apps.rs の KNOWN_ENTRIES に browser_family 情報を付ける形状が PBI 01 の前提と整合するか先に確認すること。

### 実装手順
1. 仕様書の該当節を先に修正し、「run set は何で近似するか」を決める (静的テーブル近似案が有力: KNOWN_ENTRIES の path_suffixes とファミリー表から、キャリアターゲットごとのファミリー出現を静的に判定)
2. 統合テストを赤で追加 (3 シナリオ)
3. `serving_family_hits` の裸ターゲット分岐を静的近似に置換 (hints: KNOWN_ENTRIES 由来 / library-caches: BROWSER_FAMILY_PATH_SUFFIXES 由来 / app-support: 同)
4. library-caches で Chrome のキャッシュが無い場合の成立テストを、スナップショット参照か静的近似のどちらの挙動に寄せるか決めてから書く (しきい値未満の実キャッシュは静的近似では「有る」扱いになる: 保守側であることを仕様に明記)
5. E2E に Safari 裸 hints シナリオを追加
6. 全ゲート実行

### 落とし穴
- run set を selectable_items で解決するとジョブ作成がディスク走査を伴いレイテンシとテスト不安定さを持ち込む。新たに呼ばないこと (items 指定時のみ既存が呼ぶ)
- 静的近似は「実キャッシュがしきい値未満でも有るとみなす」広めの判定になる。狭めすぎると接続中ブラウザを終了させる事故に戻るため、迷ったら保守側に倒す
- 仕様書修正を忘れると次のレビューで「実装が仕様違反」と誤認される。仕様と実装を同じ PR で直す

## Definition of Done
- [ ] 全 BDD シナリオが自動テストとして実装されパスする
- [ ] テストカバレッジが基準を満たす (統合 3 シナリオ + E2E 1 + 単体)
- [ ] コードレビュー完了
- [ ] リファクタリング完了 (グリーン後)
- [ ] ドキュメント更新済み (仕様書 3 節の現実化)

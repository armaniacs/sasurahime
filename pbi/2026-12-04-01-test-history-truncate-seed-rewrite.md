# PBI: history truncate テストの seed 方式書き換え（主張強化つき）

出所: `.plan/whywhy-2026-12-04-history-append-revisit.md`（round 11 分析の再検討・ユーザー承認済み）。
種別: test。規模: XS（0.5 SP）。依存: なし。

## ユーザーストーリー

スイートを回す開発者として、truncate 不変条件のテストが「主張なき endurance」で 13.2s を
消費しないでほしい。なぜなら、truncate はステートレスな不変条件（ファイル状態 + 1 エントリ →
新ファイル状態 ≤ MAX）なので、>MAX の状態 + 1 append で同じコードパスを主張でき、
1010 回の実呼び出し（スイートの 88%）はコストだけで価値がないから。

## ビジネス価値

- nextest スイート 17.1s の約 88% を占める 1 テストが数十 ms になり、スイートは実質
  I/O と本来の主張だけになる（1 秒超ロングテストが 0 件になる）
- 主張が現行より強くなる: 現行は `loaded.len() == MAX_HISTORY_ENTRIES` の 1 つだが、
  書き換え後は「sort + truncate の合成で最新エントリが先頭に残る」も pin する
- 測定: 対象テストの単体時間を本 PBI の経過記録に残す（baseline 13.2s）

## 背景（2026-12-04 実測・なぜなぜ文書参照）

- 対象: `src/history.rs` の `#[cfg(test)] mod tests` 内 `append_history_truncates_to_max_entries`
  （現在 :626 付近・シンボルで再特定すること）
- 現状: `for i in 0..MAX_HISTORY_ENTRIES + 10` で 1010 回実 append_history を呼び、
  主張は len == 1000 の 1 つ
- コスト内訳（分離実験）: 純再書き込み 1010 回 = 0.26s（約 2%）に対し、fsync ありは
  5.41s（5.36 ms/call）。残りは 200KB 級 pretty JSON の parse + pretty serialize 往復
- プロダクションの `append_history`（lock → load → push → sort → truncate →
  to_string_pretty → fsync → rename）は**一切変更しない**。fsync と pretty 整形は
  監査証跡の設計契約（round 11 裁定の維持）
- 近傍の `concurrent_appends_all_land`（40 append）が「連続 append で全件載る」を
  すでに担うため、endurance を失ってもカバレッジの穴にはならない

## スコープ

- 変更対象: `append_history_truncates_to_max_entries` のテスト本体のみ。
  diff は `src/history.rs` の `mod tests` 内に限られる（非テストコードへの変更は 0）
- 新テスト構造（seed 方式）:
  1. seed 用に `Vec<HistoryEntry>` を 1001 件作る（タイムスタンプはユニークかつ昇順に並ぶ
     ISO 文字列・例: 時分を i から導出）。freed_bytes は seed 群と区別できる値にしない
  2. `serde_json::to_string_pretty` で 1 回書いて history.json を用意する
     （append_history が生成するのと完全同形状であること。自前の JSON 文字列を手で
     組まない = serde に一元化）
  3. `append_history` を 1 回呼ぶ。appended エントリは seed より新しいタイムスタンプ +
     seed 群にない区別可能な freed_bytes（例: 424242）を持つ
  4. 主張: (a) `loaded.len() == MAX_HISTORY_ENTRIES`（現行と同値）
     (b) `loaded[0].freed_bytes == 424242`（sort + truncate の合成で最新が先頭に残る）
  - テスト名は変えない（同一の不変条件を pin し続ける）
- `MAX_HISTORY_ENTRIES` 定数やシームの追加はしない（seed が 1001 件なら定数参照のみで足りる）

## BDD受け入れシナリオ

```gherkin
Scenario: truncate 不変条件が 1 append で主張できる
  Given history.json に 1001 件の seed が 同形状で書かれている
  When append_history を 1 回呼ぶ
  Then ロード結果はちょうど 1000 件になる
  And appended エントリが先頭に残る (sort + truncate の合成)

Scenario: スイートから endurance コストが消える
  Given seed 方式への書き換えが完了している
  When 対象テストを単体実行する
  Then 実行時間は 数百 ms 未満になる (baseline 13.2s)
```

## 受け入れ基準

- [x] `append_history_truncates_to_max_entries` が seed 方式（同形状 seed + append 1 回）になり、主張が len == MAX に加えて「appended エントリが先頭に残る」に強化されている
- [x] diff が `src/history.rs` の `mod tests` 内のみ（プロダクションコード無変更・`git diff` の hunk 位置で確認）
- [x] seed は `serde_json::to_string_pretty` 経由で書かれ、手書き JSON 文字列が無い
- [x] 対象テストの単体時間（before/after）を経過記録に記録
- [x] `cargo test` 全緑 + `cargo clippy --tests -- -D warnings` / `cargo fmt --check` パス

## テスト戦略（t_wadaスタイル）

- 本 PBI は既存 1 テストの書き換え。新規テストは作らない（主張の強化は同テスト内）
- RED 相当: 現行テストの主張一覧（len のみ）を記録した上で、書き換え後の主張 2 件を確認。
  さらに「先頭が appended エントリ」の主張が seed の並べ方に依存しないことを、
  seed のタイムスタンプが appended より古いことで構造的に担保する
- 実行コスト配慮: 個別実行 `cargo nextest run -E 'test(append_history_truncates_to_max_entries)'`

## スコープ外

- `append_history` 本体の最適化（JSONL 移行等は round 11 裁定のまま・トリガー付き台帳送り継続:
  (a) history 周辺の変更時 (b) MAX_HISTORY_ENTRIES 変更時 — round 12 台帳の台帳送り表参照。
  旧トリガー (c) スイート 60 秒超は本 PBI によるテストコスト解消で削除）
- 他の history テスト（lock・concurrent）の変更
- `MAX_HISTORY_ENTRIES` の値変更・シーム追加

## Definition of Done

- [x] 受け入れ基準の全項目が消化されている
- [x] before/after の単体時間が記録されている
- [x] タスクレビュー（spec 適合 + 品質）を通過している
- [x] 統合コミットが PBI 単位で作成されている

## 経過記録

- 2026-12-04: 起票。なぜなぜ再分析（`.plan/whywhy-2026-12-04-history-append-revisit.md`）と
  fsync 分離実験の証跡を参照。baseline: 対象テスト単体 13.2s（quiet）。
- 2026-12-04（実装完了）: worktree polish/history-truncate で実装・統合コミット `8ff5162`（src/history.rs のみ +48/−17・単一 hunk が `mod tests` 内に収まることを diff 実見で確認）。
  - **実装**: seed 1001 件（`MAX_HISTORY_ENTRIES + 1` 定数導出・`timestamp_for(i)` でゼロパディング付き ISO を生成し辞書順=時系列を構造的に担保）を `serde_json::to_string_pretty` で 1 回書き、`append_history` 1 回（`timestamp_for(seed_count)` = 全 seed より新しい + freed_bytes 424_242）。主張は len == MAX に加えて `loaded[0].freed_bytes == 424_242`（sort + truncate 合成で最新先頭残存）。WHY コメントにステートレス不変条件の理由を記録
  - **実測**: 対象テスト単体 11.993s → **0.034〜0.041s**（約 300 倍）/ nextest フル 17.1s → **10.6s**（worktree）・**10.48s**（main quiet 再計測・1628 green）/ cargo test 1632 passed（総数変化なし）
  - 1 秒超ロングテストが **0 件**になった（history 関連テスト群 15.0s → 1.231s / 44 tests）
  - append_history 本体（fsync・pretty 整形・lock 契約）は無変更。タスクレビュー Approved（Critical/Important 0）

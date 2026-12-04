# PBI: Tauri GUI 探索ビュー（preset 走査 + 個別削除 + Finder 表示）

出所: `/rust-tauri-gui` スキル・スコープ会話（web UI フルパリティ・スライス 4）。
種別: feat。規模: 3 SP。依存: PBI 2026-12-04-03（GUI コア）。

## ユーザーストーリー

GUI を使う macOS 開発者として、`sasurahime explore` / web の探索タブと同じく
「キャッシュの実ディレクトリを一覧し、怪しい 1 件だけ削除し、Finder で中身を確認」したい。
なぜなら、target 単位の clean は粒度が粗く、「このディレクトリだけ消したい」場面が
実際の運用で頻発するから。

## ビジネス価値

- web 探索タブの 3 操作（走査・個別削除・Finder 表示）が GUI で完結し、web UI フルパリティが
  達成される
- 測定: GUI 探索ビューで 1 preset を走査 → 1 項目をゴミ箱へ削除 → Finder で親が開く、が
  `scripts/e2e-gui.sh` と手動スモークで確認できる

## 背景（2026-12-04 実装前調査）

- 探索の engine は lib 側 `src/explorer.rs`:
  `preset_roots(home, preset)` / `default_roots(home)` / `ExploreOptions { roots, top,
  dry_run }` / `explore_results_with_progress(home, opts, tick_fn)` — AppState 非依存で
  GUI から直接呼べる
- web 層（`web/api/explore.rs`）はこれを SSE digest に包むだけ。GUI は progress イベントで
  同等の進捗を出す（web と同じ tick 情報: path/size/completed/total/total_bytes）
- 個別削除: web `handle_explore_clean`（explore.rs:237）が現行オーナー。
  削除は trash 経由（trash/safety 系縫い目）で、GUI はこれと同じ経路を使う
  （**GUI 独自の rm を書かない**）。実装時に handle_explore_clean の呼び出し先を確認し、
  lib 側縫い目が private なら web と GUI の共有関数として pub 化する
- Finder 表示: `open -R`。web は `WebDeps.explore_runner` に注入してテスト。
  GUI は PBI-03 の `reveal_in_finder` コマンドを再利用する
- 安全規約: `explore_results_with_progress` の走査は読み取り専用。削除は明示アクションのみ

## スコープ

- IPC コマンド:
  - `explore_presets` → preset 一覧（web 探索タブと同じ選択肢。現行の preset 名は
    explorer モジュール参照）
  - `explore_scan(preset)` → spawn_blocking で `explorer::preset_roots` +
    `explore_results_with_progress` を実行し、進捗を `sasurahime://progress` に emit、
    完了で managed/unmanaged 2 系統の結果 JSON を返す（view shape は web
    `to_explore_item_views` と同等。必要ならこの写像も共有化）
  - `explore_clean(item)` → web と同一の削除経路（trash 経由・dry-run 対応）。
    実行前に確認ダイアログ（フロントエンドで 2 段構え — clean ボタンは確認後のみ有効）
  - `reveal_in_finder` は PBI-03 のものを使う
- フロントエンド: 探索タブ — preset 選択 → 走査（進捗）→ managed/unmanaged 一覧
  （パス・サイズ）→ 行操作（Finder 表示 / 削除）。web 探索タブの語彙・ソート順を踏襲
- backend 単体テスト: preset→roots 解決・結果 DTO 写像・`explore_clean` が trash 経路で
  dry_run を透過すること（MockRunner / tempdir home の既存流儀）

## BDD受け入れシナリオ

```gherkin
Scenario: preset 走査が GUI で完結する
  Given GUI の探索タブを開いている
  When preset を選んで走査を実行する
  Then managed/unmanaged の項目がパス・サイズ付きで一覧される
  And 走査中は進捗が表示される (削除は起きない)

Scenario: 1 項目だけをゴミ箱へ消す
  Given 走査結果に 1 項目が選択されている
  When 削除を確認する
  Then その項目が macOS のゴミ箱に移動し、一覧から消える
  And 他の項目は残る (個別削除)

Scenario: Finder で実体を確認できる
  Given 走査結果の 1 項目がある
  When 「Finder で表示」を押す
  Then 該当パスが選択された状態で Finder が開く (open -R)

Scenario: 走査は読み取り専用
  Given 探索タブで走査を何度も実行している
  When 走査が完了する
  Then 削除・移動・リネームが一切起きていない (コードレビュー + 既存 explorer テストで pin)
```

## 受け入れ基準

- [ ] 削除経路が web `handle_explore_clean` と同一（共有化 or 呼び出し共有）であり、
      GUI 独自の削除実装が無い
- [ ] `explore_scan` 中の tick が `sasurahime://progress` として流れる
- [ ] trash モード設定（config）を explore clean も尊重する（呼び出し毎再読み込み規約）
- [ ] `cargo test --workspace` 全緑 / clippy / fmt / `./scripts/e2e-gui.sh` パス
- [ ] web 探索タブの挙動・語彙と矛盾しない（preset 名・managed/unmanaged の区分）

## テスト戦略（t_wadaスタイル）

- 単体: DTO 写像・preset 解決・dry_run 透過。tempdir home + MockRunner でプロセスを
  起動しない（web テストと同じ制約）
- 統合: tempdir home に実ディレクトリを作り、走査 → 1 項目削除（trash backend override は
  既存テスト流儀）→ 結果一覧の反映まで
- E2E: e2e-gui.sh + 手動スモーク（実機 trash で 1 項目）

## スコープ外

- 自由パス入力での走査（web も preset 制限。パス安全性は既存の unsafe-path 拒否規約を維持）
- 走査中のキャンセル（web も無い）
- unmanaged 項目の一括削除（web に無い操作は足さない）

## 実装者向け注記

### 現状コードの確認

```bash
grep -n "pub fn preset_roots\|pub fn default_roots\|pub struct ExploreOptions\|pub fn explore_results_with_progress" src/explorer.rs
grep -n "fn handle_explore_clean" src/web/api/explore.rs   # 削除経路の実オーナーを確認
grep -n "fn to_explore_item_views" src/web/api/explore.rs  # view 写像の共有可否
```

### 実装手順

1. `handle_explore_clean` の削除経路を読み、lib 側関数として GUI から呼べる形に整える
   （既に lib 関数なら何もしない。private なら web の挙動を変えず pub 化）
2. `explore_presets` / `explore_scan` / `explore_clean` を実装（spawn_blocking + progress emit）
3. 単体テスト（DTO・dry_run・preset 解決）→ フロントエンド探索タブ
4. 手動スモーク: preset 走査 → Finder 表示 → trash で 1 項目削除
5. 全ゲート（clippy/fmt/test --workspace/e2e-gui.sh）

### 落とし穴

- `explore_results_with_progress` の tick コールバックは高頻度で来る — 1 tick 1 emit で
  webview が詰まる前に、GUI 側で間引き（例: 100ms サロゲート or 件数間引き）を入れる。
  web の DigestCollector が同じ問題をどう解いているか参照
- `open -R` はパスが存在しないと失敗する — 削除直後の行で Finder 表示を押すとエラーに
  なる。UI では削除済み行のボタンを無効化する
- managed/unmanaged の区分名・語彙は web と一致させる（表記ゆれはパリティ崩壊として
  レビューで弾く）

## Definition of Done

- [ ] 全 BDD シナリオが自動テストとして実装されパスする
- [ ] 受け入れ基準の全項目が消化されている
- [ ] タスクレビュー（spec 適合 + 品質）を通過している
- [ ] 統合コミットが PBI 単位で作成されている（`feat(gui): explore view`）

## 経過記録

- 2026-12-04: 起票。GUI スライス 4/5。web 探索タブ（SSE digest）とのパリティを
  progress イベントで同等実現する

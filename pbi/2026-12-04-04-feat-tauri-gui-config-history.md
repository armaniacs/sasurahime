# PBI: Tauri GUI 設定ビュー + 履歴ビュー

出所: `/rust-tauri-gui` スキル・スコープ会話（web UI フルパリティ・スライス 3）。
種別: feat。規模: 3 SP。依存: PBI 2026-12-04-03（GUI コア）。

## ユーザーストーリー

GUI を使う macOS 開発者として、設定ファイルを手で編集せずに GUI から trash モード等を
変えたいし、過去の clean 実績（いつ・何 target・何 GB）を GUI で見たい。なぜなら、
web UI ではタブで出来ることが GUI で出来ないと「GUI は簡易版」という印象になり、
置き場所が決まらないから。

## ビジネス価値

- web UI の config/履歴タブと同じ操作が native ウィンドウで完結する（パリティ完了）
- 測定: GUI から trash モードを off→on に変えると、次回 GUI clean がゴミ箱経由になり、
  `~/.config/sasurahime/config.toml`（実パスは config モジュール参照）の当該行が更新される

## 背景（2026-12-04 実装前調査）

- config: `src/config.rs:86` `Config { logs_keep_days, logs_extra_targets, trash_mode,
  suppress, deep_suppress, exclude, custom, per_cleaner, project_artifacts, policy }`。
  `Config::load_from_path` あり。web の PUT /api/config（`web/api/config_store.rs`）が
  検証付き書き込みの現行オーナー
- web の規約（main.rs `run_web_flow` の WHY コメント）: 設定は **呼び出し毎にファイルから
  再読み込み**（起動時 capture だと mid-process 書き込みが反映されない）。
  GUI コマンドもこれを踏襲する（PBI-03 の clean_target は実装済み）
- 履歴: `src/history.rs` — `default_history_dir` / `load_history` / `compute_stats` /
  `format_stats_last`。web historyView が消費する JSON shape は `web/api/snapshot.rs` ではなく
  historyView.js 参照
- GUI コア（PBI-03）で「準備中」プレースホルダになった設定/履歴タブを本 PBI で中身入りにする

## スコープ

- IPC コマンド:
  - `get_config` → 現行 `Config` を JSON 化して返す（GUI DTO は GUI 側で定義）
  - `set_config(patch)` → web `config_store` と同一の検証・同一のファイル書き込み経路
    （可能なら `config_store` の検証関数を pub 化して再利用。複製しない）。
    書き込み後は戻り値で新 config を返す
- 設定ビュー（第一弾・web 設定タブと同範囲）: trash モード / suppress / deep_suppress /
  logs_keep_days / exclude 一覧。custom target・policy 等の複雑系は「config.toml を開く」
  ボタン（`reveal_in_finder` 再利用）に委ね、GUI フォーム化はしない
- 履歴ビュー: 履歴一覧（日時/target/freed/モード）+ サマリ（合計・直近 N 件）。
  `history::*` を直接消費。web historyView と同 shape の JSON を GUI 側 DTO で組み立てる
- フロントエンド: 設定タブ・履歴タブの実装（「準備中」撤去）。フォーム変更は明示保存ボタン
  （勝手に書かない — web と同じ確定フロー）
- backend 単体テスト: `set_config` の検証（不正値 → エラーメッセージ化）・書き込み後の
  再読み込み一致・`get_history` の空配列/1 件/上限件

## BDD受け入れシナリオ

```gherkin
Scenario: GUI から trash モードを切り替える
  Given config.toml の trash_mode が true である
  When 設定ビューで trash モードをオフにして保存する
  Then config.toml の trash_mode が false に更新される
  And 検証エラーが無いかぎり他の設定行は変わらない

Scenario: 不正な設定値は保存前に弾かれる
  Given 設定ビューを開いている
  When logs_keep_days に負の数を入れて保存する
  Then 保存は失敗し日本語のエラーメッセージが出る
  And config.toml は書き換わらない

Scenario: 履歴が空でも GUI が壊れない
  Given 履歴ファイルが存在しない
  When 履歴ビューを開く
  Then 「履歴はまだありません」の空状態が出る (エラー画面にならない)

Scenario: clean の結果が履歴に即座に反映される
  Given GUI で clean が 1 回完了している
  When 履歴ビューを開く
  Then 直近のエントリに当該 target と freed バイトが載っている
```

## 受け入れ基準

- [ ] `get_config`/`set_config` が web `config_store` と同一の検証・書き込み経路を共有する
      （検証ロジックの複製が無い）
- [ ] trash_mode を GUI で変えると、次の GUI clean が新しいモードで走る（呼び出し毎再読み込み）
- [ ] 履歴ビューが `history::load_history` の実データを表示し、空状態を持つ
- [ ] `cargo test --workspace` 全緑 / clippy（--workspace --all-targets -D warnings）/ fmt パス
- [ ] `./scripts/e2e-gui.sh` 全緑
- [ ] 設定フォームの保存は明示アクションのみで行われる

## テスト戦略（t_wadaスタイル）

- 単体: `set_config` DTO→`Config` 写像の正常系/境界（0・上限値・不正文字列）、
  エラーの日本語メッセージ化。`get_history` の空/1 件/複数件
- 統合: tempdir home + config_path で set→get 往復一致、書き込みファイルの内容一致
  （既存 web config_store テストの fixture 流儀を踏襲）
- E2E: e2e-gui.sh（変更点: なし。frontend の文法チェックが既存のままで通ること）

## スコープ外

- custom target / per_cleaner / policy のフォーム編集（reveal で config.toml を開く動線のみ）
- 履歴の削除・エクスポート（web にも無い）
- 探索ビュー（PBI 2026-12-04-05）

## 実装者向け注記

### 現状コードの確認

```bash
grep -n "pub fn load_from_path\|pub struct Config" src/config.rs
ls src/web/api/config_store.rs && grep -n "fn handle_config_put\|fn validate" src/web/api/config_store.rs
grep -n "pub fn load_history\|pub fn compute_stats\|pub fn default_history_dir" src/history.rs
```

### 実装手順

1. `config_store` の検証/書き込み関数を確認し、pub 化して GUI から使える形にする
   （web ハンドラ側は既定動作を変えない）
2. `get_config`/`set_config` コマンド実装 + 単体テスト
3. `get_history` コマンド（`history::load_history` + DTO 化）+ 単体テスト
4. フロントエンド: 設定タブ（フォーム + 保存 + エラー表示）と履歴タブ（一覧 + サマリ +
   空状態）。textContent 原則・[hidden] ガードは PBI-03 の CSS を流用
5. 手動スモーク: 設定変更 → clean → 履歴反映の 1 巡

### 落とし穴

- `Config` に `HashMap`（per_cleaner）がある — serde_json への変換はキー順が非決定になる。
  GUI DTO では per_cleaner を表示しない（スコープ外）ので問題にならないが、
  もし触るなら BTreeMap に写像してから返す
- 履歴ファイルの同時アクセス: GUI が読むだけなら `load_history` で良い。
  書き込みは `run_clean_target` 経由の既存経路だけにすること（GUI から append しない）
- web の config 書き込みは原子置換（rename）をしているはず — GUI 側で独自の
  `fs::write` 直書きにしない（web と同一経路を pub 化して使う）

## Definition of Done

- [ ] 全 BDD シナリオが自動テストとして実装されパスする
- [ ] 受け入れ基準の全項目が消化されている
- [ ] タスクレビュー（spec 適合 + 品質）を通過している
- [ ] 統合コミットが PBI 単位で作成されている（`feat(gui): config and history views`）

## 経過記録

- 2026-12-04: 起票。GUI スライス 3/5。web 設定タブ・履歴タブとのパリティを価値基準に置く

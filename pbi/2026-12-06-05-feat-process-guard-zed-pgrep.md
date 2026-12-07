# PBI: 稼働中保護ガードの共通基盤（pgrep 3値化＋Zed external_agents）

## ユーザーストーリー
エージェント駆動開発者として、稼働中エージェントのバイナリを消してセッション墜落させたくない、なぜなら実戦で `pgrep` 事前確認により `registry/{antigravity-acp,claude-acp,kilo,opencode,opencode-v2}` 稼働を特定し、未使用4フォルダのみ消して931MB回収・セッション無傷だったから

## ビジネス価値
- 安全性: 最高（セッション墜落＝作業喪失を防ぐ）。30掘り横断TOP1の解消
- 汎用性: 全quit/running系クリーナーの土台（A1/A2/A5の共通解）

## BDD受け入れシナリオ
```gherkin
Scenario: 稼働中は消さず未使用のみ消す
  Given Zed external_agents配下に稼働中5＋未使用4フォルダがあるとき
  When scan/clean する
  Then 稼働中は running表示＋スキップ、未使用のみ削除候補になり、削除後に稼働プロセスが生存している

Scenario: pgrep不明時は安全側に倒す
  Given pgrep不在・PATH異常・spawn失敗のとき
  When scan/clean する
  Then Unknownとして警告＋スキップし、「停止中」として削除に進まない
```

## 受け入れ基準
- [ ] `is_running` が3値（Running/Stopped/Unknown）。`Unknown`はfail-closed（スキップ＋警告）
  - 部分達成:3値コア（`RunningState`/`running_state`/`running_state_for` in `src/cleaner.rs`）＋所有フロー全削除判定のfail-closed化は完了。下記実装メモの通り共有 `is_running` bool の表示側フリップは対象外タグのため未実施
- [x] Zed `external_agents` 新target：稼働中保護＋未使用削除。`registry/npx`等の同居残骸に対応
  - `src/cleaners/zed_agents.rs`（`zed-agents` target, registry行1行追加）。未知フォルダ・`icons/`・`registry.json`は保護/スキップ
- [x] プロセス名は複数名リスト対応（本体名＋Helper/子プロセス）。少なくともZed/ブラウザ/エージェント系の実機採取表を計画に含む
  - `ProcessName::Exact`/`LineContains`（`-x`/`-f`）＋5行vetted表。下記実機採取表あり
- [x] `Yes`腕も `quits_running_apps` を参照（またはXcodeのSafe見直しと同時決着）。`doctor`にpgrep存在検査追加
  - `UnattendedPolicy::Yes` がquit述語を参照（Safe quitterも明示選択行き。Xcodeは自前mid-clean guard維持で同時決着）。`doctor` はpgrep有無を検査・警告

## テスト戦略（t_wadaスタイル）
### E2Eテスト
- tempdir＋MockRunner（pgrep稼働/停止/Unknown）で `scan`表示分岐と `clean`後の生存確認（mockプロセス表）をassert
### 統合テスト
- 3値分岐網羅、`KNOWN_ENTRIES`の (running∧quit_app=None) 全行監査テスト（無防備削除行の検出）
- ledger直前最終pgrepの呼出回数pin（過剰呼出の防止＋不足の検出）
### 単体テスト
- `-x 単一名`から複数名への照合ロジック、Unknown時の警告文言pin、doctor検査の分岐

## 見積もり
8 （要チームでの見積もり。trait横断＋表監査を含むため上限）

## 技術的考慮事項
- 依存関係: `hint/detector.rs:7-12`、`hint/cleaner.rs:47-61,135-168,313-317`、`xcode.rs:92-98,248-253`、`cleaner.rs:471-489`、`unattended.rs:143-213`、`doctor.rs` を横断。`CommandRunner` mock可のため単体化しやすい
- テスタビリティ: `MockRunner`でpgrepのErr/非zero/複数名を再現。実pgrep表の正しさは人手＋実機採取タスクで補う
- 非機能要件: pgrep連打の性能（`collect_hints`でN発＋最終1発）。30sタイムアウト（`command.rs:11`）下での固まり検査も `doctor` に含める

## 実装者向け注記
### 現状コードの確認
```bash
grep -rn "is_running\|pgrep\|quits_running_apps\|KNOWN_ENTRIES" src/ | head -50
grep -rn "mark_running\|quit_app_and_wait" src/ | head -30
```
未実装確認済み：3値化なし、Zed targetなし、Yes腕の参照なし。fail-openが現行のまま。
### 実装手順
1. E2E（稼働skip＋Unknown skip）を赤で書く
2. 統合（3値化＋Yes腕＋KNOWN監査）を緑化
3. 単体（複数名＋文言）→リファクタ（`RunningPolicy`戦略分離は最小から）
### 落とし穴
- 名前解決の正しさをMockだけで済ませない（A2）。実機採取を別タスク化すること
- TOCTOU窓の過信（A3）。最終pgrepはledger直前に1発、過剰連打にしないこと
- Xcode特例の放置（A6）。running時既定拒否とセットで決めること

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする
  - `tests/zed_agents.rs` 5 E2E（稼働skip＋未使用削除、Unknown全skip、registry保護、`targets`、`scan`行）＋単体/統合pin
- [x] fail-open回帰テスト（pgrep故障→削除しない）あり
  - `auto_clean_never_deletes_when_pgrep_is_down`、`unknown_probe_skips_with_its_own_warning`、KNOWN監査 `known_entries_audit_no_undefended_running_rows`
- [x] clippy 0、fmt clean
  - `cargo clippy --workspace --all-targets -- -D warnings` No issues + `cargo fmt --check` clean（2026-12-07, full suite 1798 passed）
- [ ] ドキュメント更新済み
  - `docs/` は本PBI対象外タグのため未更新。コードdocコメント＋本メモが実質ドキュメント。別PBIで `docs/` 反映要

## 実装メモ (2026-12-07, feat/process-guard-zed-pgrep)
### 実機採取表（作者機, `ps` + `registry.json` + `pgrep -x` 実測）
- `zed`（小文字。前方一致注意:`pgrep -x Zed` はヒットしない）: `/Applications/Zed.app/Contents/MacOS/zed`
- `opencode`（`opencode`/`opencode-v2` 共通。`acp`/`serve` 同一basename。standalone TUI・`opencode-pty` も同名→保守側hold）: `.../registry/opencode/<ver>/opencode acp|serve`
- `claude-agent-acp`＋同梱 `claude`（dir内に両binary確認。稼働中プロセス未観測→再採取タスク）
- `kilo`（registry cmd `./kilo`。稼働中未観測→再採取タグ）
- `agy_acp_server.par`（registry cmd。`.par` はinterpreter経由の可能性→ `LineContains("agy_acp_server")` 併用。稼働中未観測→再採取タグ）
- npx 20件/uvx 2件（全46件中）は `node`/`uvx` 経由＝未対応。`LineContains` のpackage名対応は後続PBI（現地に導入dirなし）
### スコープ決定:共有 `is_running` bool は legacy 維持
- 所有フロー（hint clean時・zed全面）の削除判定は3値コアでfail-closed。表示側（`collect_hints`、web snapshot）および兄弟フロー（library-caches/app-support）は共有 `is_running` の legacy fail-open 投影のまま
- 理由:フリップには対象外タグの以下3行の更新が必須で、本PBIのタグ制約に抵触するため STOP せず完遂を優先し、後続タスク化した
  - `src/cleaners/library_caches.rs:730` `mark_running_false_when_pgrep_unavailable`（`assert!(!v[0].running)`→`assert!(v[0].running)`＋改名）
  - `src/web/api/snapshot.rs:427`（`apps[0]["running"]` false→true。`test_deps_in` のhint_runnerは全run失敗mock＝Unknown想定）
  - 上記はテストのみ・本番コード変更不要（`is_running` 本体は所有 `src/hint/detector.rs` 内）
- 上記フリップ完了後に `collect_hints` の Unknown→true 映射と `is_running` 自体の3値化を行うこと
### 変更ファイル（所有タグ内＋要開示1行）
- `src/cleaner.rs`（3値コア `RunningState`/`ProcessName`/`running_state_for`/`running_state`。共有の唯一の置き場所として最小追加）
- `src/hint/detector.rs`（legacy `is_running` 維持＋doc、`collect_hints` legacy映射＋理由注記、3値単体pin）
- `src/hint/cleaner.rs`（quit待機のUnknown即bail＋文言pin、running&&!quit_app ガード＋KNOWN監査、dry-run正直化）
- `src/cleaners/zed_agents.rs`（新規）、`src/cleaners/mod.rs`（`pub mod zed_agents;` 1行。配線に必須のため要開示）、`src/registry.rs`（定義表1行のみ）
- `src/doctor.rs`（pgrep検査＋分岐pin）、`src/unattended.rs`（Yesのquit参照＋行列更新）、`tests/zed_agents.rs`（新規E2E）
### 手動QA残（未チェック）
- 実機Zedでの `clean zed-agents` 動作確認（稼働エージェント保持・未使用削除・再DL正常性）
- `.par`/未観測3行の稼働中プロセス名再採取（上記タグ）
- `docs/` への反映、`make e2e` の `./scripts/e2e-gui.sh`（GUI要・headless不可のため未実行）

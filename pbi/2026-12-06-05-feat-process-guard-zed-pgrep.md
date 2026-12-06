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
- [ ] Zed `external_agents` 新target：稼働中保護＋未使用削除。`registry/npx`等の同居残骸に対応
- [ ] プロセス名は複数名リスト対応（本体名＋Helper/子プロセス）。少なくともZed/ブラウザ/エージェント系の実機採取表を計画に含む
- [ ] `Yes`腕も `quits_running_apps` を参照（またはXcodeのSafe見直しと同時決着）。`doctor`にpgrep存在検査追加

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
- [ ] 全BDDシナリオが自動テストとして実装されパスする
- [ ] fail-open回帰テスト（pgrep故障→削除しない）あり
- [ ] clippy 0、fmt clean
- [ ] ドキュメント更新済み

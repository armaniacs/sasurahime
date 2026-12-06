# PBI: Colima完全削除の順序制御（services停止→delete→uninstall→残骸）

## ユーザーストーリー
Colima利用者として、常駐VMを壊さず・再生成ループにも嵌まらずに不要なColimaを完全削除したい、なぜなら実戦で `brew services stop colima → colima delete --force → brew uninstall colima（lima自動削除）→ ~/.colima/~/.lima/plist削除` の順序で1.6GB回収し、逆順・省略では再生成や半完了になったから

## ビジネス価値
- 回収効果: 実戦1.6GB。順序誤りの再生成・半完了（prune済fstrim未済の正常表示）の是正
- 安全性: VMディスク全消しのフォールバック削除を二重確認＋範囲縮小で守る（A9高リスクの解消）

## BDD受け入れシナリオ
```gherkin
Scenario: 常駐Colimaを順序通り完全削除する
  Given colimaがbrew services稼働中かつ ~/.colima 1.5Gがあるとき
  When 完全削除を選んで実行する
  Then stop→delete→uninstall→残骸削除の順で実行され、各段階の成否とfreedが記録される

Scenario: 状態に応じた分岐と安全なフォールバック
  Given colima不在で ~/.colima のみ残るとき
  When cleanする
  Then VMディスク実在チェック＋別格の明示確認（二重確認）なしには全削除せず、キャッシュ部分のみ等の縮小案を提示する
```

## 受け入れ基準
- [ ] 稼働/停止を `colima status`（またはpgrep＋lima確認）で分岐。停止中はpruneのみ＋fstrimスキップ明示、稼働中は確認なしに競合削除しない
- [ ] `brew services list` 稼働中あり→スキップ/警告を `CleanResult.skipped` に記録。半完了（prune済fstrim未済）を正常表示しない
- [ ] フォールバック全削除はVMディスク実在チェック＋二重確認（`--force`的）。非TTYは拒否、TUI抑制の抜け道を作らない
- [ ] `~/.colima` 全削除ではなくキャッシュ部分への縮小可否を決定し、縮小する場合は範囲を明示

## テスト戦略（t_wadaスタイル）
### E2Eテスト
- tempdir＋MockRunner（services稼働/停止、colima有/無）で順序呼出pinと残骸削除範囲をassert。非TTYでフォールバック拒否をassert
### 統合テスト
- `colima status`分岐、fstrim失敗のwarn継続＋skipped化、`run_tool`のsuccess反映（半完了の正常表示禁止）
### 単体テスト
- 確認文言pin（delete説明の混同防止）、plistパス解決、VMディスク実在チェック境界

## 見積もり
5 （要チームでの見積もり）

## 技術的考慮事項
- 依存関係: `generic.rs:226-256,423-424,513-568,633-758` の `colima_prune`＋`fallback_delete_dir` を拡張。`brew services list` 固まりは `command.rs:11` 30sタイムアウト下で検査
- テスタビリティ: すべて `CommandRunner` mock可。実 `brew`/`colima`/`rm -rf` に触れない
- 非機能要件: `Risk::Risky` 維持（`colima` は never unattended）。`--yes`/`auto` では実行されないこと

## 実装者向け注記
### 現状コードの確認
```bash
grep -rn "colima_prune\|fallback_delete\|COLIMA_REMEDY\|brew services" src/ | head -40
grep -rn "Risk::Risky.*colima\|colima.*Risk" src/registry.rs | head -10
```
未実装確認済み：停止順序・状態分岐・二重確認なし。現状はprune＋fstrim直列＋不在時全削除フォールバックのみ。
### 実装手順
1. E2E（順序pin＋フォールバック拒否）を赤で書く
2. 統合（分岐＋skipped化）を緑化
3. 単体（文言/範囲）→リファクタ
### 落とし穴
- UI事実だけの防壁（A9）。TTYエミュレートで開くゲートにしないこと
- `is_safe_delete_target(~/.colima)==true` のtripwire過信。シームは止めない前提で設計すること
- fstrim未済の正常表示（A8）。extra失敗をsuccessに混ぜないこと

## Definition of Done
- [ ] 全BDDシナリオが自動テストとして実装されパスする
- [ ] 順序呼出の回帰テストあり
- [ ] clippy 0、fmt clean
- [ ] ドキュメント更新済み

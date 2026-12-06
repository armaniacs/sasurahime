# PBI: 部分削除の共通化（kilo indexing/snapshot/log＋LM Studio）

## ユーザーストーリー
AIツール利用者として、会話DB・認証・設定は残したまま `indexing`/`snapshot`/`log` だけを消したい、なぜなら実戦でkilo 3.8G→1.6G回収しつつ `kilo.db`・`storage`・`auth.json` を保護し、LM Studioも `conversations`・`settings.json` 残しで3.7G回収できたから

## ビジネス価値
- 回収効果: 実戦 1.6GB＋3.7GB。AIツール肥大に広く効く雛形
- 安全性: 部分削除（DB・認証保持）の共通パターン化。丸消しの事故を防ぐ

## BDD受け入れシナリオ
```gherkin
Scenario: kiloを部分削除する
  Given kiloが前日まで稼働し indexing 1.2G＋snapshot 342M＋log 35M＋kilo.db 1.7G があるとき
  When 対象を選んでcleanする
  Then indexing/snapshot/logのみ削除され kilo.db・storage・auth.json は残り、稼働中はスキップ＋理由表示になる

Scenario: LM Studioを選んで削除する
  Given .lmstudio に extensions 2.6G＋models 736M＋.internal 299M と conversations＋settings.json があるとき
  When cleanする
  Then 既定は部分削除案（会話・設定保持）を提示し、丸消しは明示承認時のみ実行される
```

## 受け入れ基準
- [ ] kilo：`indexing`/`snapshot`/`log` のみ削除。`kilo.db`・`storage`・`auth.json` はallowlist保護
- [ ] LM Studio：新規target（またはai-agents拡張）で `extensions/models/.internal` を候補化。`conversations`・`settings.json` は既定保護
- [ ] 稼働中（`pgrep -f kilo`等）は既定スキップ。`Unknown`はfail-closed
- [ ] `selectable_items`＋`web_confirmations` で部分/丸消しを選択可能。TUIでも同粒度

## テスト戦略（t_wadaスタイル）
### E2Eテスト
- tempdirに fake kilo tree＋fake .lmstudioを作り `clean` で保護ファイル残存と部分削除量をassert。稼働中mockでスキップ表示をassert
### 統合テスト
- allowlist解決（`resolve_allowed`相当）の symlink/範囲外拒否。`RunningPolicy`分岐（running時skip vs quit確認なしの使い分け）
### 単体テスト
- 部分IDの安定性（`root/sub`完全一致、traversal拒否pin）、最終更新日表示、部分/丸消しの既定選択値

## 見積もり
8 （要チームでの見積もり。kilo拡張＋LM Studio新規＋選択UI統一を含むため上限）

## 技術的考慮事項
- 依存関係: `log.rs`（kilo/logのみ）では不足。`app_support.rs:165-198 resolve_allowed` と `library_caches.rs:333-349 interactive_select` を参照し、選択UIのみ共通化・実行ガードは戦略分離（B8）
- テスタビリティ: `CommandRunner` mockでpgrep制御。`selected_items` IDは不透明ID＋再解決（B10）
- 非機能要件: `Risk::Manual` 維持。`--yes`/`auto` では実行されないこと

## 実装者向け注記
### 現状コードの確認
```bash
grep -rn "kilo\|lmstudio\|resolve_allowed\|RunningPolicy\|mark_running" src/ | head -40
grep -rn "selectable_items\|web_confirmations" src/cleaners/*.rs | head -20
```
未実装確認済み：kilo部分削除なし（logのみ）、LM Studioなし。`app_support`のallowlistが最良の先例。
### 実装手順
1. E2E（保護残存＋部分量）を赤で書く
2. 統合（allowlist＋running分岐）を緑化
3. 単体（ID/traversal/既定値）→リファクタ（共通選択ヘルパー化は最小に）
### 落とし穴
- quit/skip意味論の潰し（B8）。kilo実行中をkillして消す設計にしないこと
- IDにフルパスを使わない（B10）。別project誤削除の筋を作らないこと
- 警告文言免責にしない（B5）。`web_confirmations`未実装のままにしないこと

## Definition of Done
- [ ] 全BDDシナリオが自動テストとして実装されパスする
- [ ] 保護ファイル残存の回帰テストあり
- [ ] clippy 0、fmt clean
- [ ] ドキュメント更新済み

# 深掘りセッション — 2026-12-06 安全ガード30x3

対象: mac-disk-cleanup 6ガードのsasurahime取込（安全ガード起点サブプロジェクト）
形式: 10仮定×3領域＝30仮定、各3段なぜ（計90掘り）。3班並列実施。
現状根拠: src/safety.rs, cleaner.rs, doctor.rs, hint/, cleaners/{project_artifacts,library_caches,app_support,orphan_containers,xcode,brew,generic}, unattended.rs, batch.rs, trash.rs

## 領域A: pgrep / brew services（10仮定）

| 仮定 | リスク | 発見 | 決定への示唆 |
|------|--------|------|------|
| A1 pgrep失敗=停止扱い(fail-open) | 高 | detector/xcodeがErr/非successをfalseに畳む。故障時に稼働中削除へ直結 | is_running 3値化(Running/Stopped/Unknown)、Unknownはfail-closed＋doctor pgrep検査 |
| A2 `pgrep -x 単一名`で正確 | 高 | Helper別名・同名別物に対応なし。表メンテ依存でテストなし | 複数名リスト化＋実機採取で表検証を計画化 |
| A3 削除直前1回pgrepで十分 | 中 | pgrep→削除の窓残存。quit後再起動の再チェックなし | ledger直前最終pgrep追加（コスト小） |
| A4 quit失敗=削除しない成立 | 中 | quit_app=Noneはquitせず削除、Xcodeはwarn継続 | KNOWN_ENTRIES全行の(running∧quit=None)監査 |
| A5 quits_running_appsが締め出す | 高 | Yes腕は同述語を見ない。Safe+Xcodeで素通り | Yes腕にも参照or Xcode Safe見直しor running時hard-skipの三択 |
| A6 Xcode実行中は警告で足りる | 中 | 非TTYで素通りしうる。CI/エージェントこそ危険 | running時は警告＋既定拒否へ |
| A7 brew cleanupは無関係実行可 | 高 | services確認なし。Safeで--yes無条件＋シーム外 | clean前にservices list→skip/警告を最小、停止→起動を最大案 |
| A8 colima prune/fstrimは状態不問 | 高 | 稼働競合・停止半完了とも正常表示 | status分岐（停止=pruneのみ明示、稼働=確認） |
| A9 colima不在時~/.colima全削除は確認で守れる | 高 | プロンプト1枚＋TUI抑制＋scan誘導。範囲過大 | 二重確認or範囲縮小（キャッシュのみ） |
| A10 doctorはFDAのみでよい | 低→中 | 新ガードの前提診断なしで切分け不能 | doctor --check-runnable拡張（pgrep/brew/colima、read-only） |

## 領域B: worktree / 部分削除（10仮定）

| 仮定 | リスク | 発見 | 決定への示唆 |
|------|--------|------|------|
| B1 mtime 7日で未コミットも可 | 高 | git status未参照。dirty喪失 | status/worktreeのfail-closedゲートor Skipped化 |
| B2 .git除外は無害 | 高 | fetch/gc若返り回避と活発誤判定の両立不能 | git log -1 ORor自動/HEAD区別 |
| B3 roots depth5でworktree網羅 | 中 | linked worktree分散で片側削除 | worktree list統合or対象外明示 |
| B4 is_file確認でsymlink安全 | 高 | 逆方向・親symlink・gitfile未検査。検出表示汚染 | 検出側前倒し検査or resolve_allowed共通化 |
| B5 advisory一文で免責 | 中 | Web/--jsonで素通り。runnerなし | web_confirmations昇格or block条件＋runner注入 |
| B6 selectable_itemsで足りる | 中 | TUI sub_targets未実装で全件削除のみ | 正規IDをsub_targetsと統一or OwnedPaths流用を決定 |
| B7 閾値モデル一般化可 | 高 | サイズvs時間の軸違い。二重基準伝播 | 時間/サイズ直交化＋per_cleaner_filters突合後に共通化 |
| B8 対話型3者共通化可 | 中 | quit/skip意味論相違（skip/kill/なし） | UI共通＋RunningPolicy戦略分離 |
| B9 削除直前再測定済み | 低 | 部分削除UIで滞留時間発生し乖離 | 選択確定後再測定＋再表示を義務化 |
| B10 selected_items ID一般化可 | 高 | フルパスIDは揺れ直撃。別project誤削除 | 不透明ID＋再解決を必須条件化 |

## 領域C: APFS実効/df・機密＋横断（10仮定）

| 仮定 | リスク | 発見 | 決定への示唆 |
|------|--------|------|------|
| C1 df前後差=回収量 | 高 | Clone/purge遅延で0表示→再実行誘発。free_space_delta None→0潰し | Freed(論理)vs df差分(物理)2軸＋遅延注記必須。測定点/Data統一 |
| C2 bytes合計=物理量 | 高 | 来歴4種混在を単一Freed表示。Trashのみ分離 | freed_messageにdf軸追加。dry-run文言分離 |
| C3 Trash分離で解決済み | 中 | 外部ツール自削除は分離なし。Trash holds単発 | Trash外にも遅延定型注記（gated_post_clean_note経路） |
| C4 snapshot注記で待てる | 中 | 十進/二進ずれ＋urgency4中断。/固定測定 | thin前3点確認をConfirmationRequirementへ。df再測時期明記 |
| C5 df測定は/で足りる | 中 | Tier2主戦場が測定点外。Tier2再測定配線なし | /System/Volumes/Data統一or複数df。最低scanにbaseline行 |
| C6 読まなければ機密安全 | 高 | read_dir可否・履歴パス突合で行動推測。秘密名出力 | verbose/skip/historyマスキング・履歴抑制・0600を約束化 |
| C7 read_dirプローブ無害 | 中 | Denied一覧=利用宣言。--json/snapshot共有漏れ | 既定vs verbose限定。Missing/Denied秘匿維持か決定 |
| C8 --yes/autoはSafeのみで不要 | 高 | Safeでもdf不変。autoは期待値なし削除 | 無人3政策別df注記。auto --dry-run必須化検討 |
| C9 mock+tempdirでdf/APFS試験可 | 中 | fs2/tmutil/purgeはmock不可。flake化 | df比較はE2E/手動格下げ。単体は文言pin限定 |
| C10 履歴ローカルで自由 | 低→中 | stats/historyで行動履歴化。丸読み共有 | フルパス記録可否・表示mask・permissionを受入条件化 |

## 新たに発見したリスク（横断TOP5）

1. fail-openの連鎖: pgrep Unknown→停止扱い→quitせず削除（A1+A4+A5）
2. Safe≠稼働中安全の等価扱い: --yesで実行中Xcode/brew/colimaが走る（A5+A6+A7）
3. dirty喪失: mtimeのみ＋advisory免責＋Web素通り（B1+B5）
4. 論理/物理混同: 単一Freed＋dfなし→再実行ループ（C1+C2+C8）
5. メタデータ漏洩: Denied一覧＋履歴パス＋json共有（C6+C7+C10）

## 未解決の疑問

- プロセス名複数化の実機採取範囲（Zed/ブラウザHelper/エージェント子）の担当と期限
- colima範囲縮小時の「キャッシュ部分」の定義（prune対象との重複整理）
- df測定点の統一先（/ vs /System/Volumes/Data）とTier2複数dfの要否
- 履歴マスキングの既定（フルパス残すか）と0600化の互換影響

## 決定事項（次段への申送り）

1. 安全ガード起点で進める（全体診断・不足ターゲット・対話UXは後続サブプロジェクト）
2. LLM連携は見送り（完全ローカル維持）
3. 実装はA推奨のpreflight基盤＋C相当レポートを共通モジュールとして実装する方向で設計へ（B小刻みは不採用の見込み・最終承認待ち）

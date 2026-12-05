# PBI: dry-run が計画解放バイト数を CleanResult で返す（web/GUI プレビューの試算表示を実用化）

出所: ユーザー手動スモーク（2026-12-04）で判明。GUI プレビューが「解放見込み: 0 B」を表示し、
実行では 37.6 GiB 解放された。web も同一表示（`freed_bytes: 0`）であり、原因は CLI 時代の
dry-run 規約（計画は stdout 印字のみ、戻り値は `CleanResult::empty`）が web/GUI プレビューに
そのまま漏れていること。種別: feat。規模: 5 SP。依存: なし（lib 単独で完結）。

## ユーザーストーリー

web/GUI で掃除のプレビューを見る開発者として、プレビュー画面に「解放見込み」の実効的な
数字（対象ディレクトリの合計サイズ）を出したい。なぜなら、0 B 表示は「掃除しても無駄」
と誤読され、プレビュー機能の信用を損なうから。

## ビジネス価値

- web と GUI のプレビューが「試算値」を報告するようになり、実行前の判断ができる
- 測定: cargo 等 file 由来クリーナーのプレビューで、スキャンと同等量の見込みが
  `freed_bytes` として流れる。外部ツール委譲クリーナー（brew 等）は算出不能であることを
  web 語彙（「プレビューは試算を報告しません」相当）で表明できる

## 背景（実装前調査）

- CLI 規約: `clean(dry_run=true)` は計画を stdout に印字し `CleanResult::empty()` を返す
  （cargo.rs:105-121 ほか全クリーナー）。`CleanResult::empty` は `bytes_freed: 0` /
  `uses_trash: false`（cleaner.rs:186-190）
- 例外（既に dry-run で freed を返す箇所）: ai_agents.rs:715 / generic.rs:673 /
  ios_backup.rs:126 / library_logs.rs:305 / ollama.rs:174,183
- web プレビュー: `finish_preview_with_details(artifacts.freed /* =0 */)` →
  `preview.freed_bytes: 0`（jobs.rs テストで pin）。web フロントは sub-target のみ
  スキャンサイズ + 「プレビューは試算を報告しません」のフォールバック表示を持つ
  （wizard.js:668-687）、file クリーナーは「解放: 0 B」と出る
- GUI プレビュー: preview DTO `bytes_freed` をそのまま「解放見込み」表示（uses_trash 表示は
  切り離して GUI 側で修正済み — resolve_trash_mode 由首に変更済みのはず）
- CLI 側の出力: `run_clean_target` → `batch::report_single_target` に `dry_run` フラグが渡って
  おり、freed 行の表示は report エンジン側で gating されている。dry-run 戻り値を変えても
  CLI の印字はクリーナー自身の `[dry-run]` 行が担当 — 二重印字にならないか report 側で要確認

## スコープ

- **規約の定義**: `clean(dry_run=true)` は、削除計画の合計バイトを `CleanResult::freed`
  （または同等コンストラクタ）で返す。算出できる場合の `uses_trash` は呼び出し時の
  `opts.trash_mode` に整合させる。算出不能（外部ツール委譲等）な場合は従来どおり empty
  （= 未算出シグナル）
- **中央ヘルパ**: `delete_ledger` 系クリーナー（items: Vec<(PathBuf, u64)> を持つ形）の
  dry-run 分岐から呼べる `planned_result(name, &items, uses_trash)` 相当のヘルパを
  trash.rs / batch.rs に追加し、各クリーナーの dry-run 分岐を差し替え（cargo / uv /
  browser / device_support / huggingface / project_artifacts / rustup / log /
  library_logs / library_caches / app_support / orphan_containers / gradle / mise /
  ai_agents / apfs_snapshot / xcode / vm_swap / custom / ollama … 全_file 由来分）。
  外部ツール系（brew / generic / pre_commit / plugin / manual_only）は empty のまま
- **CLI 出力の整合**: dry-run 戻り値の bytes が report エンジン（report_single_target /
  batch summary）で「解放: X」と印字されないことを確認（既存 gating を pin する
  テスト、必要なら明示抑止）。`auto --dry-run` / batch の集計が dry-run bytes を
  「解放済み」と誤集計しないこと
- **web**: `preview.freed_bytes` に実数字が流れるようになることの追試。jobs.rs:1342 の
  `== 0` pin は「算出可能クリーナーでは >0」に更新。wizard.js の sub-target フォールバック
  （スキャンサイズ + 未算出注記）を file クリーナー全体に拡張するかは表示側の任意改善
  とし、未算出（0）のとき「解放: 0 B」ではなく未算出注記を出す修正を含める
- **GUI**: 表示フォールバック（スキャン時試算）は既に実装済みのため、dry-run が実数字を
  返すようになれば自然に実数字側へ移行する。GUI テスト `preview_via_the_seam_reports_zero_freed_bytes`
  の pin を新規約に更新

## BDD受け入れシナリオ

```gherkin
Scenario: file 由来クリーナーのプレビューが計画バイトを報告する
  Given .cargo/registry/cache に 1 KiB のダミーと project/target/ に 2 KiB のダミーがある
  When cargo の clean を dry_run=true で実行する
  Then 戻り値の bytes_freed は 3 KiB 相当 (>0) である
  And uses_trash は opts.trash_mode の解決と一致する
  And ファイルは削除されていない

Scenario: 外部ツール委譲クリーナーは未算出を表明する
  Given brew が PATH に存在する (または mock)
  When brew の clean を dry_run=true で実行する
  Then 戻り値の bytes_freed は 0 (未算出シグナル) である
  And web/GUI の表示は「0 B」ではなく未算出を示す語彙になる

Scenario: CLI の dry-run 出力は従来どおり
  Given cargo target が存在する
  When sasurahime clean cargo --dry-run を実行する
  Then [dry-run] 行が印字される
  And 「解放済み」行は印字されない (dry-run gating が維持される)
```

## 受け入れ基準

- [ ] 算出可能クリーナーの dry-run が計画 bytes を返す（テスト: 代表 3 クリーナー以上で
      bytes>0・非破壊・uses_trash 整合を pin）
- [ ] 算出不能クリーナーは empty のまま（未算出シグナル）で、web 表示が未算出注記に変わる
- [ ] CLI の dry-run 印字（[dry-run] 行 / 解放行の抑止）が従来どおり（既存 CLI テスト無改悪）
- [ ] `cargo test --workspace` 全緑 / clippy / fmt / e2e-gui.sh パス
- [ ] web の preview pin テストが新規約に更新されている

## テスト戦略（t_wadaスタイル）

- 単体: planned_result ヘルパ（空 items / 複数 items / trash&Permanent 両モード）
- 単体: 代表クリーナー（cargo, library_caches, log）の dry-run 非破壊 + bytes>0
- 単体: CLI report gating（dry-run で freed 行が出ない）
- 統合: web jobs の preview freed_bytes（算出可能/不能の両系統）
- E2E: 既存 e2e-gui.sh

## スコープ外

- GUI フロントの表示語彙の追加変更（既存フォールバックで吸収）
- trash_mode 解決規約の変更（呼び出し毎再読み込みのまま）

## 実装者向け注記

### 現状コードの確認

```bash
grep -rn "CleanResult::empty" src/cleaners/*.rs | wc -l
grep -n "dry_run" src/batch.rs | head -20
grep -n "fn delete_ledger" src/trash.rs
```

### 落とし穴

- report_single_target の dry_run gating: 戻り値が非ゼロになっても CLI に「解放: X」を
  印字させない。既存の gating 規約を読んでから手を入れる
- `uses_trash` を dry-run で返す場合、CleanResult::freed(name, bytes, uses_trash) の
  uses_trash 引数に呼び出し時の解決値を渡す。hint/cleaner.rs:540 の `summary.uses_trash |=`
  集計が dry-run を拾わないか（hints 経路）確認
- 外部ツール系を無理に算出しようとしない（brew の dry-run で cleanup を実行してしまう等の
  事故 = 未算出のままが正）

## Definition of Done

- [ ] 全 BDD シナリオが自動テストとして実装されパスする
- [ ] 受け入れ基準の全項目が消化されている
- [ ] タスクレビュー（spec 適合 + 品質）を通過している
- [ ] 統合コミットが PBI 単位で作成されている（`feat(clean): dry-run が計画解放バイトを報告`）

## 経過記録

- 2026-12-05: 起票。ユーザー手動スモークで GUI プレビューの「解放見込み: 0 B」と
  実行 37.6 GiB の乖離が判明、web も同一表示であることを確認し library 起因として縦スライス化

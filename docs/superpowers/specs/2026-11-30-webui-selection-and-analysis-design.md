# WebUI 選択削除とアプリ分析 - 設計

- 日付: 2026-11-30
- 状態: 承認済み (ユーザー選択: スナップショット拡張 / 個別ジョブ+一括 confirm / ターゲット行+hints 展開 / 警告+手動コマンド+Notes 移植)
- 対象: `src/web/` (api.rs, mod.rs, assets/)、`src/main.rs` (run_web_flow)、`tests/web.rs`

## 背景

- CLI の `scan` はテーブルの後に出力が続く: hints 行と app-support / library-caches 行の重複を説明する注意文 (`src/scanner.rs:280`)、クリーナーの `advisory()` を集めた Notes (colima の fstrim 警告、vm-swap の説明、project-artifacts の mtime-only 警告、`src/scanner.rs:301`)、そして hints のアプリ別内訳 (アプリ名・サイズ・実行中ラベル・手動コマンド、`src/hint/cleaner.rs:596` の `print_hints`)。
- WebUI のスキャン表示は `scan_json_document` 由来のスナップショットのみで、advisory も hints 内訳も含まない (`src/scanner.rs:131`)。v0.5.0 のスキャン画面は「hints 4.0 GiB」の集計行しか見せない。
- Web のスキャン refresh は hints の `detect()` 内で既に `collect_hints()` を実行しアプリ別サイズと実行状態を計算しているが、集計して捨てている (`src/hint/cleaner.rs:354`)。
- Web ジョブ API は単一 `target` のみで sub 非対応 (`src/web/api.rs` の `handle_jobs_create` は `clean_by_name` に常に `None` を渡す)。一方 CLI/TUI は `clean_by_name(name, Some(display_name))` でアプリ指定削除ができ、このパスは StdinPrompt に依存しない静的解決 (`src/main.rs:1106`、`src/hint/cleaner.rs:405` の subs = Some)。
- hints は `Risk::Moderate` + `quits_running_apps() = true` で、削除時に osascript で実行中アプリを終了してからキャッシュを消す (`src/hint/cleaner.rs:325`)。Web には per-app の y/N プロンプトが無いため、confirm がその同意を担う。

## 設計

### 1. スナップショット拡張 (案 A)

- Web のバックグラウンド refresh スレッド (`refresh_snapshot`) で、`scan_json_document` の結果をパースし、次の 3 セクションを注入してからスナップショットへ保存する:
  - `advisories`: `[{ "target": String, "note": String }]` — 利用可能なクリーナーの `advisory()` を収集。
  - `notes`: `Vec<String>` — hints 行が Pruneable のときの重複注意文 (CLI の `src/scanner.rs:280` と同一条件・同一文言)。
  - `hints_apps`: `[{ "name", "size_bytes", "running", "commands": [String] }]` — `hint::collect_hints()` の出力をそのまま生成する (CLI の Tip セクションと同一集合: 閾値以上の既知アプリ)。全エントリは KNOWN_ENTRIES の display_name と一致し、sub 指定削除が可能 (削除シームは top5 外・閾値下の既知アプリも静的解決できる)。全件 (閾値下含む) 表示は要望が出てから検討する (YAGNI)。
- `collect_hints` 用の `CommandRunner` を `WebDeps` に追加し、テストではモックを注入できるようにする。
- CSV / JSON / HTML エクスポートはスナップショット読みなので、JSON / HTML に新セクションが自動的に入る。CSV は現状維持。
- トレードオフ: `collect_hints` は hints の `detect()` 内でも走るため refresh 中に 2 回ディスクウォークが発生する。バックグラウンド処理なので許容し、コアの `ScanResult` 構造は変更しない。

### 2. ジョブ API の sub 対応

- `POST /api/jobs` のボディに任意の `sub` を追加: `{"target": "hints", "sub": "Microsoft Edge", "dry_run": true}`。
- 検証: `sub` があれば、その target が許容する sub 名と完全一致必須。検証ソースは `sub_targets()` ではなく target 固有の検証に委譲する — hints は `is_known_hint_name` (KNOWN_ENTRIES 全体)。`sub_targets()` は top5 打ち切り契約のため検証に使うと「消せるのに 400 になる」名前を生む (dig 項目 9)。不一致 400、sub 非対応ターゲットへの sub は 400、unknown target は 404、frozen は既存どおり 409。`all` / `caches` / `trash` は sub の有無にかかわらず既存の拒否を継続。
- `WebDeps::clean_by_name` は既に `Option<&str>` を受けるので、ハンドラの `None` 固定を外して通すだけ。confirm / cancel / SSE は変更なし (sub ジョブも 1 ジョブ = 1 プレビュー = 1 confirm)。

### 3. UI (スキャン画面)

- チェックボックス列: スキャン表の各行の先頭にチェックボックス。**Pruneable 状態の行のみ選択可**で、not found / unavailable / clean 行は disabled + 理由 tooltip (0 bytes プレビューの無意味な confirm を防ぐ)。ヘッダーの全選択/全解除は選択可能行のみ対象。frozen では無効化。
- 選択バー: 選択数と合計サイズを表示し、「プレビュー作成」ボタンで選択ごとに個別ジョブを作成。
- 候補カード: 作成されたジョブの一覧 (dry-run の freed_bytes / skipped) と「まとめて確認して削除」ボタン。confirm はジョブを順次実行し、各ジョブの SSE 進捗を既存のライブ表示で見せる。完了後、スキャンを refresh。カードには**プレビュー取得時刻**を表示する (ジョブは ID ベースで refresh 後も生存するため、値の鮮度をユーザーが確認できる)。
- hints 展開: hints 行のトグルでアプリ別サブテーブル (チェックボックス・アプリ名・サイズ・実行中ラベル・手動コマンド+コピーボタン)。アプリ行のチェックは sub 付きジョブになる。
- 排他ルール: アプリにチェックがある場合、hints 行自体のチェックは自動解除。hints 行をチェックするとアプリのチェックは全解除。トップ 5 一括とアプリ指定の混在を構造的に防ぐ。
- 手動コマンドのコピーボタンは `navigator.clipboard` を使用 (127.0.0.1 は secure context)。失敗時はコマンドテキストを選択状態で表示するフォールバックを付ける。
- **Web からシェルコマンドを実行することはない** (表示とコピーのみ)。手動コマンドの実行はユーザーのターミナルで行う。
- 選択・展開の state は views.js 内のモジュール変数に持ち、再描画 (`renderScan` の clearNode) をまたいで復元する。チェックボックスの選択は DOM に任せられない状態であるため。
- Notes カード: 表の下に `advisories` (target 名付き) と `notes` を読み取り専用で表示。
- 展開ヘッダーに「app-support / library-caches 行と重複、合計からは除外」の常設注意文。
- 新規文字列は `i18n.js` (日本語単一の T オブジェクト) に追加する。

### 4. 安全性

- 実行中アプリを含む sub ジョブの confirm 時に「実行中のアプリを終了 (osascript) させてからキャッシュを削除します」と明示する。プレビュー段階でも running ラベルで事前告知。
- confirm 時、選択ターゲットに advisory があれば confirm ダイアログ内に再表示する (チェック時の情報と消す瞬間の情報を一致させる)。
- frozen モードは UI 無効化 + サーバ 409 の二重ガード。
- 新規リクエストは既存の bearer 認証ディスパッチャを通る。新しいガードは追加しない。
- 一括 confirm の警告は**要約形式**で提示する: 実行中アプリの一覧と件数、最も重い advisory 1 件、プレビュー合計。個別警告の羅列は読まれず同意が形骸化するため。

### 5. エラー処理

- バッチ confirm の部分失敗: 最初の失敗で停止し、「成功 / 失敗 / 未実行」を一覧表示。未実行ジョブは preview 状態のまま残り、個別に再 confirm できる。
- プレビュー失敗: 既存の cancel パスに委ね、候補カードにエラー行を表示して続行。
- 候補作成後の scan refresh でジョブは無効化されない (ジョブは ID ベース)。

### 変更しないもの

- コアの `ScanResult` / `Cleaner` トレイト構造。
- CLI / TUI の動作と出力。
- `WEB_UNSUPPORTED_JOB_TARGETS` (`all` / `caches` / `trash` の排除)。
- CSV エクスポートの列構成。
- ジョブのライフサイクル (Preview → Running → Done/Cancelled) と confirm の単位。

## テスト

- スナップショット拡張: refresh 後のスナップショットに `advisories` / `notes` / `hints_apps` が含まれる。`collect_hints` の `CommandRunner` は `WebDeps` 経由でモック注入し、既知の hints (サイズ・実行中・コマンド) を返す。
- jobs sub: 正常系 (Some(sub) がシームに渡る)、不一致 sub → 400、sub 非対応ターゲット → 400、unknown target → 404、frozen → 409。
- `all` / `caches` / `trash` は sub 付きでも拒否される。
- エクスポート: JSON に新セクションが載り、CSV は従来どおり。
- フロントエンド: JS テスト基盤なしの方針を維持。選択合計計算と排他ルールは単純関数として views.js に切り出し、手動検証。

## 実装の分割 (計画フェーズで PBI 化)

1. PBI-1: 分析表示 — スナップショット拡張 + hints 展開 + Notes カード (読み取り専用、削除なし)。
2. PBI-2: 選択削除 — チェックボックス + sub ジョブ API + バッチ confirm (PBI-1 の展開 UI の上に構築)。

縦切り順序: PBI-1 で「見る」が完成し、PBI-2 で「消す」が乗る。

## 深掘りセッション — 2026-11-30

- 完全文書: 同ディレクトリの `2026-11-30-webui-selection-and-analysis-dig.md` (設計上の決定・仮定 30 項目 × なぜ 3 段階)。

### 決定事項

1. sub 検証は target 固有の検証に委譲する (hints は `is_known_hint_name`)。`sub_targets()` は top5 打ち切り契約のため検証ソースに使わない (dig 項目 9、設計バグ修正)。
2. Pruneable 以外の行はチェック disabled + 理由 tooltip (dig 項目 15)。
3. hints 内訳は v1 では閾値以上のみ (CLI Tip と同一集合)。全件表示は要望次第 (dig 項目 4)。
4. 選択・展開 state は再描画をまたいで復元する (dig 項目 17)。
5. 一括 confirm の警告は要約形式 (dig 項目 22)。
6. clipboard フォールバック、候補カードへのプレビュー取得時刻表示 (dig 項目 18・13)。
7. Web からのシェル実行は行わない (dig 項目 19)。

### 未解決の疑問

- なし (上記 1〜7 として決定済み)。

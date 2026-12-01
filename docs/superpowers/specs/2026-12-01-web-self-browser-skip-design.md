# WebUI 接続ブラウザの分類と自己キャッシュ強制スキップ - 設計

- 日付: 2026-12-01
- 状態: 承認済み (ユーザー選択: 強制スキップ / ファミリー全体を除外 / Brave・Chrome・Edge・Safari・Firefox の 5 分類 / 対応表は hint/apps.rs・強制は Web 層のハイブリッド)
- 対象: `src/web/` (browser.rs 新設, api.rs, mod.rs, assets/)、`src/hint/apps.rs`、`tests/web.rs`

## 背景

- ヒント掃除は実行中アプリに対し osascript で `quit app "Brave Browser"` し、削除後に `open -a` で再起動する (`src/hint/cleaner.rs` の `quit_app_script` と `relaunch_app`、`Restarting {}...` は 88 行)。Web からこのジョブを実行すると、**ページを表示しているブラウザ自身が終了させられ、ジョブの途中で画面への接続が切れる**。再起動後もトークンはメモリ保持のため再サインインが必要で、ジョブ結果をその画面で見られない。
- 該当エントリは KNOWN_ENTRIES に実行中終了付きで登録済み: Brave (`src/hint/apps.rs:68`、`path_suffixes: ["BraveSoftware"]`、quit/relaunch とも "Brave Browser")、Edge (`src/hint/apps.rs:13`)、Chrome (`src/hint/apps.rs:183`)。Safari と Firefox のエントリは存在しない。
- Web スタックはヘッダ参照の素地のみを持ち (`RawRequest.headers`、`src/web/http.rs:29` の `matching_values`)。User-Agent や Sec-CH-UA の解釈は未実装。
- **Brave の User-Agent は Chrome と同一** (プライバシー方針で Brave トークンを送らない)。Brave/Chrome の区別には `Sec-CH-UA` の "Brave" ブランドが必要。Edge は UA の `Edg/` トークン、Safari は `Safari/` かつ `Chrome/` なし、Firefox は `Firefox/` で判別できる。
- Web ジョブの選択形状は 3 種: ① `sub` 付き (hints のアプリ指定。UI からのバッチは常に `items.push({ target: "hints", sub: app })` のアプリ別ジョブ、`src/web/assets/views.js:2042`)、② `items` 付き (library-caches 等の個別アイテム選択)、③ 裸ターゲット (クリーナ全体。UI も送る: `createSelectionPreviews` はアイテム未展開の行に対して裸 `{ target: name }` をバッチに積む、`src/web/assets/views.js:2038`)。
- 既存の確認ゲート (`resolve_confirmations` / `confirmed_warnings`) は「実行中アプリを終了する」警告を持つが、「その警告対象＝今ページを表示しているブラウザ」という概念がない。

## 設計

### 1. 検出: `classify_browser` (新設 `src/web/browser.rs`)

- 純粋関数 `classify_browser(headers: &[(String, String)]) -> BrowserFamily`。`BrowserFamily` は `Brave | Chrome | Edge | Safari | Firefox | Unknown`。
- 優先順:
  1. `Sec-CH-UA` のブランド部分照合: `"Brave"` → Brave、`"Microsoft Edge"` → Edge、`"Google Chrome"` → Chrome、`"Chromium"` のみ → Unknown (Chromium のキャッシュ先は Google/Chrome とは別で、スキップ対象が存在しないため)。
  2. `User-Agent` フォールバック: `Edg/` → Edge、`Firefox/` → Firefox、`Chrome/` を含む → Chrome、`Safari/` を含み `Chrome/` `Chromium/` を含まない → Safari、その他 → Unknown。
  3. 両ヘッダ欠落・解釈不能 → Unknown。**Unknown では何もスキップしない** (現行挙動、fail-open)。
- ヘッダ名の照合は既存 `matching_values` 同様に大文字小文字を区別しない。`Sec-CH-UA` はカンマ区切りの引用付きブランド列なので、引用と空白を剥がしてから部分照合する。
- 判定はリクエスト単位で行い、サーバ側に状態を持たない (セッションにファミリーを保存しない)。

### 2. 対応表: `src/hint/apps.rs` を単一情報源に

- `HintEntry` 構造体は触らず、`apps.rs` 内にファミリー対応表を置く: ファミリー→キャッシュパス接尾辞のテーブルと、ファミリー→display_name のテーブル、および純粋関数 `browser_family_for_path(path)` / `browser_family_for_hint_name(name)` (既存 3 ファミリー: brave=`BraveSoftware`/`Brave Browser`, chrome=`Google/Chrome`/`Google Chrome`, edge=`Microsoft Edge`/`Microsoft Edge`)。
- item ID・パス・アプリ名のどれからでも同じ表で判定でき、将来ブラウザ (例: Safari や Firefox のキャッシュエントリ、Vivaldi 等) を追加する編集箇所はここ 1 箇所。25 件の `HintEntry` リテラル全部にフィールドを足すより差分が小さく、追加忘れも表を見れば分かる。

### 3. 適用: ジョブ組み立て時のヒット判定と 409

- `GET /api/session` (認証必須) を新設し `{ "serving_browser": "brave" | "chrome" | ... }` を返す。フロントエンドは起動時に 1 回取得してバッジと行無効化に使う。
- 強制は `handle_jobs_create` / `handle_jobs_preview` / バッチ作成ハンドラのターゲット組み立て段階で、リクエスト自身のヘッダから判定したファミリーに対して行う:
  - 形状 ① (sub): `sub` の display_name のファミリーが一致 → 409 `serving_browser`。
  - 形状 ② (items): item ID をパスへ解決し `browser_family_for_path` が一致 → 409 `serving_browser`。
  - 形状 ③ (裸ターゲット): 接続中ファミリーがそのターゲットの実行セットに入るかを、状態を持たない浅い近似で判定する → 409 `serving_browser`。ファミリーを実行セットありとみなすのは、(a) ファミリーの表がそのターゲットの項目宇宙にエントリを持つこと (hints は KNOWN_ENTRIES の表示名対応 `browser_family_for_hint_name`、library-caches と app-support は `BROWSER_FAMILY_PATH_SUFFIXES`) かつ (b) ファミリーのキャッシュルート (接尾辞の先頭パス要素。`Google/Chrome` なら `Google`) がそのターゲットの基底ディレクトリ下に存在すること (`Path::try_exists` のみ。ファミリー数回の stat で、`selectable_items` の走査もサイズ計算も行わない)。ルートが存在しても実キャッシュが閾値未満の場合は拒否される。つまりこの近似は真の実行セットより広い (保守側: 誤って成立させるより拒否側に倒す)。表にエントリのないファミリー (Safari / Firefox) は実行セットに入り得ず、409 にならない。UI もこの形状を送る (ドロワー未展開のキャリア行で `createSelectionPreviews` が裸 `{ target: name }` を送る) ため、この判定は UI からの通常操作に直結する。手動 API 呼び出しと古い画面状態に対するバックストップでもある。
- ヒット時は既存の `conflict()` ヘルパーで 409 `serving_browser` を返す (エラーボディは `src/web/http.rs` の `error_response` が全エラーで共通のネスト契約 `{"error":{"code":"serving_browser","message":"serving_browser"}}`。http.rs のテストがこの形状を pin する。表示文言は UI 側がコードから i18n で生成する:「このページを表示しているブラウザのため削除できません」)。バッチは 1 件でもヒットすれば全体を 409 にする (要求を黙って書き換えるより、拒否して説明する方が誤解がない)。
- 接続中ファミリーのエントリは confirmations_required の「実行中アプリを終了します」警告にそもそも到達しない (ジョブが組み立てられないため)。

### 4. UI

- ヘッダに「接続中: Brave」バッジ (Unknown では非表示)。`GET /api/session` の結果を表示する。
- スキャン表: 接続中ファミリーに属する行 (hints 展開のアプリ行、library-caches の item 行) はチェックボックスを disabled にし、「接続中のブラウザ」バッジを添える。ユーザーはその行を選べないので、ジョブ作成段階の 409 は通常発生しない (古い画面状態や手動 API 用の防御)。
- 新規文字列は `i18n.js` の既存 T オブジェクト (日本語単一) に追加する。
- ヒント展開のアプリ行と library-caches の item 行で無効化理由の tooltip を既存のもの (Pruneable 以外の行) と同じ機構で出す。

### 5. 安全性・限界

- 強制はサーバ側 (ジョブ組み立て) にあり、フロントエンドの無効化は UX 上の予防にすぎない。直接 API を叩いても 409 で止まる。
- 既知の限界: Brave で `Sec-CH-UA` が欠落した場合、UA フォールバックで Chrome と誤判定し、スキップ対象が Brave から Chrome に入れ替わる (ページは守られない)。Brave は 127.0.0.1 (secure context) の同一オリジンリクエストに Sec-CH-UA を送るため通常発生しないが、E2E で実ヘッダを固定化して回帰に備え、この限界をコードコメントとここに明記する。
- Safari / Firefox は現状スキップ対象となるエントリがないため、検出と表示のみに効く。
- CLI / TUI は「接続ブラウザ」という概念を持たないため、挙動は一切変わらない。

### 6. エラー処理

- 判定不能 (Unknown) はエラーにしない。現行どおりスキップなしで通す。
- ヘッダの多重度・引用形式の揺れは `matching_values` 流の寛容なパースで吸収し、解釈失敗は Unknown へ落とす。
- 409 `serving_browser` は既存の `conflict()` ヘルパーで返す。エラーボディは `error_response` のネスト契約 `{"error":{"code":...,"message":...}}` に従い、`already_running` / `frozen_mode` と同型。

### 変更しないもの

- `hint/cleaner.rs` の quit / relaunch ロジックと CLI / TUI の挙動。
- `Cleaner` トレイトと `CleanOptions` (オプション構造は触らない)。
- ジョブのライフサイクル、confirm の単位、`WEB_UNSUPPORTED_JOB_TARGETS`。
- スキャンスナップショットの契約 (`serving_browser` はスナップショットに入れず、`GET /api/session` で独立させる)。

## テスト

- 単体 (`classify_browser`): テーブル駆動。Brave の Sec-CH-UA 実サンプル、Chrome、Edge (Sec-CH-UA + UA `Edg/`)、Safari、Firefox、Chromium のみ、curl、ヘッダ欠落、引用形式の揺れ。
- 単体 (対応表): `BraveSoftware` → brave、`Google/Chrome/Default/Cache_Data` → chrome、`Microsoft Edge` → edge、既存 3 エントリの `browser_family`。
- 単体 (ソケット不要): ヘッダ付き `handle_api` で、形状 ①②③ それぞれの 409 と、接続中でないファミリーのジョブが通ることを検証。
- E2E (`tests/web.rs`): TCP 接続で `Sec-CH-UA` に Brave を含むヘッダを送り、`GET /api/session` が brave を返すこと、Brave+Chrome のアプリを選んだバッチが 409 になること、Chrome 単独のバッチが成立すること。
- 静的資産検査: バッジ・disabled チェックボックスのマークアップと i18n キーの存在。
- 既存ゲート: `cargo fmt --check`、`cargo clippy --tests -- -D warnings`、`cargo test`。

## 実装の分割 (計画フェーズで PBI 化)

1. PBI-1: 検出と対応表 (`browser.rs` + `apps.rs` + `GET /api/session`) とジョブ組み立ての 409 (サーバ側の強制)。
2. PBI-2: UI (バッジ、行無効化、スキップ理由表示)。

縦切り順序: PBI-1 で「効く」を完成させ、PBI-2 で「見える」を乗せる。

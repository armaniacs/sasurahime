# PBI: Web UI の迷わない単一導線化とリロード自動復帰・ブラウザ終了

- 種別: `feat`
- 作成日: 2026-12-01
- 仕様書: [`docs/specs/web.md`](../docs/specs/web.md) (1, 3, 5, 6, 7, 8 章)
- 前提: 第 1 波（Slice 1–3）が実装済みであること

## ユーザーストーリー

ローカルの macOS 開発者として、ブラウザで `sasurahime web` を開いた瞬間から「①選ぶ → ②試算確認 → ③実行・結果」の 1 本の迷わない導線で操作でき、リロードや操作後の終了でもターミナルに戻らずブラウザ上で完結したい。なぜなら、起動直後に空画面が出たり画面内で導線が重複・散乱していたり、リロードのたびに端末の再起動を強いられると、安心して掃除を進められないからである。

## ビジネス価値

- **迷いの解消**: 初回アクセス時の「スキャン結果がありません」誤解をなくし、全削除操作を 3 ステップの単一フローへ統合することで操作迷子をゼロにする。
- **判断ミスの防止**: 日本語ステータス／リスク表示と「設定＋方針試算」の同一画面統合により、状態の意味と保存前影響を一目で理解できる。
- **端末非依存**: リロード（Cmd+R）後の自動セッション復帰、交換コード猶予延長（180 秒）、およびブラウザからの安全なサーバー終了により、一度ブラウザを開いたら端末へ戻る必要がなくなる。

## 既実装確認結果（フェーズ 0）

- `src/web/assets/app.js` (69 行): `loadAll()` は `GET /api/views/scan` を 1 回呼ぶだけで、`snapshot.stale == true` の間も `pollScanUntilFresh` を自動起動しない（`[再スキャン]` クリック時のみ呼ばれる）。結果、起動直後に `0 B` と「スキャン結果がありません」が表示される。
- `src/web/assets/views.js` (1,284 行):
  - `#panel-scan` 内に「選択バー（上）→ テーブル → 再スキャン（下）→ ノート → 候補カード（クリック後に表の下へ出現）→ 書き出し → 単発削除ジョブフォーム（二重導線）→ ポリシー試算（設定タブと分離）」が縦積みされている。
  - `statusLabel()` (`views.js:142`) は `i18n.js` の `ok / skipped / error` しか持たず、`pruneable / clean / not found / unavailable / unknown` が英語のまま表示される。
- `src/web/auth.rs` (259 行): `ExchangeStore::mint` は有効期限 `now_secs + 30` 秒の使い切りコードを発行。`api.js` はメモリクロージャのみにトークンを保持するため、ページリロードで `#exchange` 消費後は `gate-view` に落ち、端末の再起動が必要になる。
- `src/web/server.rs` (343 行): `stop: Arc<AtomicBool>` は `serve()` 内のローカル変数であり、`AppState` 経由で HTTP から停止指示を出せない。
- `src/web/assets.rs` (168 行): `ASSET_TABLE` と `embedded_body()` が許可表管理。JS モジュールを追加する場合は両方への登録が必須。

## BDD 受け入れシナリオ

```gherkin
Feature: 迷わない単一導線と端末不要のセッション継続・終了

  Scenario: 起動直後に初回スキャン中でも空結果と誤認させない
    Given サーバーが起動直後で初回スキャンが未完了 (stale = true, targets = []) である
    When ユーザーが有効な交換コードで Web UI を開く
    Then 「初回スキャンを実行中です」の案内と 3 ステップ導線 (①選択 → ②試算 → ③実行) が表示される
    And 初回スキャン完了後に自動でターゲット一覧が描画される

  Scenario: 選択から試算・実行まで重複導線なし・視界内で完結する
    Given 初回スキャンが完了し、削除可能なターゲットが存在する
    When ユーザーがターゲットを選択して「選択した対象を試算する」を押す
    Then ステップ表示が「② 試算を確認」へ切り替わり、試算結果カードがスクロール迷子にならず表示される
    And 表の下に重複した単発「削除ジョブ」フォームは存在しない

  Scenario: ページリロードしても端末に戻らず自動復帰する
    Given ユーザーが #exchange=<code> でサインイン済みである
    When ユーザーがブラウザでページを再読み込み (Cmd+R) する
    Then クライアントは POST /api/auth/resume で同一セッションのトークンを自動復帰する
    And localStorage や sessionStorage や URL クエリにはトークンを保存しない
    And 再入力ゲート画面には遷移しない

  Scenario: 不正なオリジンやクッキーなしの復帰要求は拒否される
    Given リロード復帰用の HttpOnly クッキーを持たない、または Origin が一致しないクライアント
    When POST /api/auth/resume を送信する
    Then 401 unauthorized または 403 forbidden_origin が返りトークンは発行されない

  Scenario: 設定画面内でポリシー試算してから保存できる
    Given ユーザーが「設定・方針試算」タブを開いている
    When しきい値案を入力して「この案で試算する」を押す
    Then 設定ファイルを書き換えずに実行対象・除外一覧・見積もり容量が同画面に表示される
    And `--frozen` モード時も試算は成功し、保存のみ 409 frozen_mode で拒否される

  Scenario: ブラウザから Web UI サーバーを安全に終了できる
    Given ユーザーが Web UI で操作を完了した
    When ヘッダの「終了する」を押して確認ダイアログで確定する
    Then POST /api/server/shutdown が 200 を返し、終了案内画面が表示される
    And サーバープロセスは全スレッドを結合して終了コード 0 で停止する
```

## 受け入れ基準

### 機能・UX
- [ ] 初回ロード時に `stale == true` の場合、自動で完了監視を開始し「スキャン実行中」状態を表示して完了時に自動再描画する
- [ ] 主導線を **①対象を選ぶ → ②試算を確認 → ③実行・結果** の 3 ステップウィザードバーとして常設し、ステップ切替時に該当領域へ自動フォーカス／スクロールする
- [ ] 表下の重複していた単発「削除ジョブ」フォームを廃止し、チェックボックス選択または行内クイック試算から同一の ② 試算ステップへ統合する
- [ ] `[再スキャン]` ボタンと状態フィルタ（`削除可能のみ` / `すべて` / キーワード検索）をテーブル上部に配置する
- [ ] スキャン状態（`削除可能` / `クリーン` / `未導入` / `権限不足` / `サイズ非計測`）とリスク（`安全` / `中程度` / `要注意` / `手動確認`）がすべて日本語ラベル・色付きバッジで表示される
- [ ] `denied_paths` が 1 件以上ある場合、スキャン画面上部に警告バナーと「診断タブで確認する」導線を表示する
- [ ] 「ポリシー試算」を「設定・方針試算」タブへ統合し、設定変更前の試算と保存を 1 画面で完結させる
- [ ] リロード時に `POST /api/auth/resume` で自動復帰でき、起動時の `#exchange` コード有効期限は 180 秒とする
- [ ] ブラウザ上の「終了する」操作（確認ステップ付き）で `POST /api/server/shutdown` を呼び出し、`--frozen` 時でもサーバーを停止できる

### Rust 設計・並行性・エラー処理
- [ ] `AppState` に `stop: Arc<AtomicBool>` と `resume_secret`（CSPRNG 32 バイト）を持たせ、`server::serve` の受付ループおよびワーカー・スキャンスレッドを安全に停止できる
- [ ] `POST /api/auth/resume` は `http.rs` の値型で検証可能にし、`tiny_http` に依存しない単体テストで検証する

### セキュリティ・プライバシー
- [ ] `SessionToken` は引き続き `api.js` の閉じた変数のみに保持し、`localStorage` / `sessionStorage` / DOM 属性 / URL クエリ / エクスポート HTML に一切出さない
- [ ] 復帰用クッキーは `HttpOnly; SameSite=Strict; Path=/api/auth/resume` 属性を付与し、トークン値そのものではなく独立した `resume_secret` の固定時間比較で照合する
- [ ] `POST /api/auth/resume` および `POST /api/server/shutdown` は `Host`・`Origin` 検証に加え、`resume` ではカスタムヘッダ `X-Sasurahime-Intent: resume` を必須とする
- [ ] `innerHTML` / `outerHTML` / `insertAdjacentHTML` / 外部 URL 禁止の静的資産検査が緑のまま通る

### アーキテクチャ・配布・ゲート
- [ ] 新規クレート追加なし（`tiny_http` / `getrandom` / `ctrlc` のまま）
- [ ] 新規 JS/CSS ファイルを追加する場合は `src/web/assets.rs` の `ASSET_TABLE` と `embedded_body` に登録し、`cargo package --list` に含まれる
- [ ] `cargo fmt --check`、`cargo clippy --tests -- -D warnings`、`cargo test` がすべてパスする

## テスト戦略（t_wada スタイル）

### E2E テスト（`tests/web.rs`）
- `sasurahime web --no-open --port 0` を起動し、`#exchange` で交換した際に `Set-Cookie` (`HttpOnly; SameSite=Strict; Path=/api/auth/resume`) が返ることを検証
- 受け取ったクッキー＋`Origin`＋`X-Sasurahime-Intent: resume` で `POST /api/auth/resume` を叩くと同一の認証済みフローが継続できることを検証
- 認証済み `POST /api/server/shutdown` を送り、サーバープロセスが終了コード `0` で終了することを検証（`--frozen` 時も同様）

### 統合テスト
- `POST /api/auth/resume` で `Origin` 欠落・クッキー不一致・`X-Sasurahime-Intent` ヘッダ欠落時に 401/403 が返ることを実 TCP 接続で確認
- 既存 `tests/web.rs` の全テスト（特に `/api/policy/preview`、`--frozen`、認証テスト）が非破壊でパスすることを確認

### 単体テスト（ソケット不要）
- `auth.rs`: `ExchangeStore` の 180 秒境界（180 秒は OK、181 秒は `invalid_code`）、`resume_secret` の固定時間比較と `Debug` の `[REDACTED]` 出力
- `mod.rs`: `handle_request_at` での `/api/auth/resume` ヘッダ・クッキー検証、`/api/server/shutdown` の認証必須と停止フラグセット、`--frozen` 下での許可
- 静的資産検査: 全 JS/HTML/CSS 資産に対する `localStorage` / `sessionStorage` / `innerHTML` / 外部 URL 禁止チェック、ステップ導線要素・日本語ステータス文言の存在確認

## 実装アプローチ

- **Outside-In**: まず `tests/web.rs` に復帰エンドポイント・シャットダウン E2E テストを追加し（Red）、次に `auth.rs` / `mod.rs` / `api.rs` のソケット不要ユニットテスト（Red → Green）、最後に `server.rs` と `src/web/assets/` の導線刷新（Green → Refactor）の順で進める。
- **Red-Green-Refactor**: 既存のスキャン選択・排他ロジック（`hints` と個別アプリ選択の相互排他）の振る舞いを壊さないよう、ステップ状態管理を純粋関数として整理しながらリファクタリングする。

## スコープ境界

- **含む**: 3 ステップ導線統合、初回スキャン自動追従、日本語ステータス／リスクバッジ、設定＋ポリシー試算の同一タブ統合、診断バナー誘導、リロード復帰（`POST /api/auth/resume`）、交換コード 180 秒延長、ブラウザからのサーバー終了（`POST /api/server/shutdown`）。
- **含まない（後続 PBI に委譲）**:
  - スキャン／ジョブ中の 2 秒以内ダイジェスト SSE ストリーミング（`2026-12-01-02`）
  - 対話型クリーナー（`library-caches` 等）のアイテム選択・確認プロンプト承諾 UI（`2026-12-01-03`）
  - 管理外ディレクトリの探索実行＆クリーン（`2026-12-01-04`）

## 見積もり

8 SP

## 技術的考慮事項

- **依存関係**: なし（第 2 波の基盤 PBI）
- **テスタビリティ**: `AppState` のテストヘルパー（`src/web/mod.rs`, `src/web/api.rs`）に `stop` と `resume_secret` の初期値を追加する必要があるため、既存のテスト初期化関数（`test_state_in`）に集約して変更箇所を最小化する。
- **非機能要件**:
  - `HttpOnly` クッキーの `Path=/api/auth/resume` 制限により、他の API リクエストにはブラウザからクッキーが送信されないようにする。
  - `Set-Cookie` は `127.0.0.1`（HTTP）で動作するため `Secure` 属性は付けず、`HttpOnly; SameSite=Strict; Path=/api/auth/resume` とする。

## 実装者向け注記

### 現状コードの確認
```bash
# 認証・有効期限・リクエスト配送
grep -rn "ExchangeStore\|handle_request_at\|check_origin" src/web/
# フロントエンドのタブ・選択・ジョブフォーム・ポリシー試算
grep -rn "renderScan\|renderJobs\|renderPolicyPreview\|pollScanUntilFresh" src/web/assets/
# サーバー停止フラグと起動シーケンス
grep -rn "stop\|ctrlc\|recv_timeout" src/web/server.rs src/main.rs
```

### 実装手順（Outside-In 縦スライス順）
1. `tests/web.rs` に E2E テストを追加する（交換時の復帰クッキー発行、`POST /api/auth/resume` による再認証成功・不正拒否、`POST /api/server/shutdown` による終了コード 0 停止）。
2. `src/web/auth.rs` に `resume_secret` 生成・固定時間比較・`ExchangeStore::mint` 有効期限 180 秒化と単体テストを追加し、`src/web/mod.rs` の `AppState`（`stop: Arc<AtomicBool>`, `resume_secret`）と `src/main.rs` の初期化を接続する。
3. `src/web/api.rs` / `src/web/http.rs` に `POST /api/auth/resume`（`Set-Cookie` 解析、`X-Sasurahime-Intent: resume` 検査）と `POST /api/server/shutdown` を実装し、ソケット不要ユニットテストをパスさせる。
4. `src/web/server.rs` の `serve()` が `state.stop` を共有するように変更し、シャットダウン後に全スレッドが結合することを確認する。
5. `src/web/assets/`（`index.html`, `styles.css`, `i18n.js`, `api.js`, `app.js`, `views.js`）を更新する：
   - `api.js` に `resume()` / `shutdown()` を追加（トークンはクロージャのみ保持、`credentials: "same-origin"` を `/api/auth/exchange` と `/api/auth/resume` に指定）。
   - `app.js` 起動時、`#exchange=` がない場合に `resume()` を先に試行し、失敗時のみ `gate-view` を表示。認証成功後は `snapshot.stale` を監視して自動再描画。
   - `index.html` / `views.js` / `styles.css` で 5 タブ構成・3 ステップウィザードバー・上部サマリ＆フィルタ・日本語ステータス/リスクバッジ・単発ジョブフォーム廃止・設定画面へのポリシー試算統合・終了ボタンを実装。
6. 静的資産検査（`localStorage` / `sessionStorage` / `innerHTML` 禁止）および `cargo test` / `cargo clippy --tests -- -D warnings` / `cargo fmt --check` を通す。

### 落とし穴
- `fetch` で `Set-Cookie` を保存・送信させるには、`/api/auth/exchange` と `/api/auth/resume` で `credentials: "same-origin"` が必要（ブラウザ既定は `same-origin` だが明示が安全）。
- `src/web/api.rs` の `tests` モジュール内に `AppState { ... }` を直接構築している箇所が複数ある（`1209`, `1480` 等）。共通ビルダーや `Default` ヘルパーに寄せないとコンパイル修正箇所が膨らむ。
- `views.js` は現在 1,284 行あるため、ステップ導線・状態管理を切り出す場合は `src/web/assets.rs` の `ASSET_TABLE` と `embedded_body()` への追加を忘れないこと。
- 既存の `tests/web.rs` の E2E（特に `exchange_code_single_use` など 30 秒前提やリスポンス形式）を壊さないよう確認する。

## Definition of Done

- [ ] 全 BDD シナリオが自動テスト（E2E / 統合 / 単体 / 静的資産検査）として実装されパスする
- [ ] `cargo fmt --check` と `cargo clippy --tests -- -D warnings` が警告ゼロで通る
- [ ] `cargo test` および `cargo package --list` のアセット同梱確認が通る
- [ ] PBI 完了後は `.plan/archived/` へ移し一覧を更新する

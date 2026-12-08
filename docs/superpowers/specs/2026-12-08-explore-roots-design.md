# 探索ルート再定義 (XDG準拠 + 条件つき2階層) — Design

- Date: 2026-12-08
- Status: approved (sections 1–3 reviewed in brainstorming)
- Scope: `sasurahime explore` の走査ルートと `~/.local/share` / `~/.local/state` の2階層表示

## 1. 背景と定義

現行 `explorer::default_roots()` (4件) は Apple標準2つ + XDGのうち2つだけのハイブリッドで、
根拠が文書化されていない。加えて以下の乖離がある:

- `pre_commit` 掃除側は `~/.cache/pre-commit` (XDG_CACHE準拠) なのに探索側
  `MANAGED_PATTERNS` は `~/.local/share/pre-commit` を指している。
- `log` 掃除対象 (`~/.local/share/kilo/log` 等) は本来 `~/.local/state` に
  あるべきものが `share` 下に混在している。
- `~/.local/state` 自体が走査対象外のため、正しく置くツールが取りこぼされる。

参照した定義:

- Apple File System Programming Guide: `~/Library/Application Support` (永続データ、
  バックアップ対象)、`~/Library/Caches` (再生成可能、バックアップ対象外)。
  `~/.local` の概念はmacOSに存在しない。
- XDG Base Directory: `XDG_DATA_HOME` (既定 `~/.local/share`、永続データ)、
  `XDG_STATE_HOME` (既定 `~/.local/state`、状態・ログ・履歴)、
  `XDG_CACHE_HOME` (既定 `~/.cache`、再生成可能キャッシュ)、
  `XDG_CONFIG_HOME` (既定 `~/.config`、設定)。`~/.local/bin` はspec外の慣習。

## 2. セクション1: 標準ルートの定義 (土台)

- `default_roots()` を4→5件に:
  `~/Library/Application Support`、`~/Library/Caches`、
  解決後のCACHE、解決後のDATA、解決後のSTATE。
- XDG解決 (いずれも `safety::resolve_env_dir(var, "", default, "explore")` を再利用、
  不正値は警告の上で既定にフォールバック):
  - `XDG_CACHE_HOME` → 既定 `~/.cache`
  - `XDG_DATA_HOME` → 既定 `~/.local/share`
  - `XDG_STATE_HOME` → 既定 `~/.local/state`
- `~/Library/*` 2件は固定。`~/.config` は走査対象外のまま
  (設定ファイルは小さく費用対効果が低い)。
- `MANAGED_PATTERNS` のずれ修正: `~/.local/share/pre-commit` → `~/.cache/pre-commit`。
- プリセット (`preset_roots`) の4択 (`default/home/library/caches`) は維持。
  UI文言を更新: `標準ルート (Application Support / Caches / .cache / .local/share / .local/state)`。
  長尺のため短縮表記 `標準ルート (5か所)` も許容する。
- `is_managed` は既定パスと解決後パスの両方にマッチさせる
  (例: `~/.cache/uv` と `$XDG_CACHE_HOME/uv`)。カスタムXDG配下を unmanaged に誤分類しないため。

## 3. セクション2: 条件つき2階層展開 (表示C案)

- 対象の親: 解決後のDATA/STATEディレクトリの第1階層のみ
  (`.cache/*` と `Library/*` は対象外)。
- 対象の子名 (3系統6名で固定): `logs` / `log` / `cache` / `caches` / `tmp` / `temp`。
  `crashpad` / `staging` 等は入れない。
- 展開条件 (OR): 子サイズが **100MiB (104,857,600 bytes) 以上** または **親サイズの30%以上 (以上を含み、等しい場合を含む)** のときだけ別行追加。
- データモデル: `ExploreEntry` に `parent_size: Option<u64>` を追加
  (`None` = 第1階層、`Some` = 第2階層、「親の39%」表示用)。
  親サイズは合計のまま (減算しない)。TUI/Web注釈に二重計上の一行注意書きを追加。
- 子の `managed` 判定: 子自身が `MANAGED_PATTERNS` に一致すればそれを採用し、
  なければ親の判定を継承 (例: `share/mise/logs` → `mise`)。
- 表示: `↳ logs  2.1 GB (親の39%)` 形式。親子まとめてサイズ降順ソートし、
  `top` 絞り込みは展開後の全行に適用 (既存 `apply_top` のまま)。
- コスト: 親1件あたり最大6回の `dir_size` 追加。進捗コールバックの内側で処理する。

## 4. セクション3: エラーハンドリングとテスト

- 親の消失・権限不足・symlinkループ → 現行通りスキップ (行に出さない)。
- 子の `dir_size` 失敗 → その子だけ省略し親行は残す。
- `~/.local/state` 等の不存在 → `read_dir` 失敗として無視。
  不正XDG値はスキャン範囲を拡大せず既定にフォールバックする。
- テスト (`explorer.rs` に追加):
  1. `default_roots` が5件で解決後のSTATEを含むこと。
  2. `pre-commit` が `~/.cache/pre-commit` に一致し `~/.local/share/pre-commit` に誤マッチしないこと。
  3. 大きい子 (`share/tool/logs`) は別行になり `parent_size` が親と一致すること。
  4. 小さい子 (1KBの `tmp`) は省略されること。
  5. 子の `managed` 継承 (親mise → 子logs) が成立すること。
  6. `top` が展開後の全行に適用されること。
  7. `XDG_CACHE_HOME` 上書き時に roots と `uv` 判定が追従すること。
  8. `XDG_DATA_HOME=/` 等の不正値で警告＋既定フォールバックし範囲拡大しないこと。

## 5. 対象外

- `XDG_DATA_DIRS` 等の複数ディレクトリ対応、`~/.config` 走査、6名以外の子名対応、
  GUIプリセットの追加、環境変数つき `MANAGED_PATTERNS` の完全一般化はやらない。

## 6. 影響ファイル (実装時の目安)

- `src/explorer.rs` (本体 + テスト)、`src/web/assets/i18n.js`、
  `gui/dist/index.html` のプリセット文言、`docs/_includes/howto-use-ja.md` の既定スキャン対象の記述。

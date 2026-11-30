# huggingface クリーナーの直接削除化 - 設計

- 日付: 2026-12-01
- 状態: 承認済み (ユーザー選択: アプローチ A 常時直接削除 / Web バッチは最初の失敗で停止を維持)
- 対象: `src/cli_fallback.rs`、`src/cleaners/huggingface.rs`、`src/cleaners/pre_commit.rs` (config 更新のみ)、`docs/_includes/`、`CHANGELOG.md`

## 背景

- 2026-12-01、Web UI の一括削除で huggingface ジョブが失敗し、バッチが最初の失敗で停止した (ユーザー報告、スクリーンショット: `[web] job 4 clean failed: huggingface-cli failed with exit code Some(2)`、`unrecognized arguments: --yes`)。
- 根本原因: `src/cleaners/huggingface.rs:16` が `huggingface-cli delete-cache --yes` を実行するが、`delete-cache` サブコマンドに `--yes` は存在しない。ユーザー環境での実地確認 (`huggingface-cli delete-cache --help` と `hf cache delete --help`) では、選択肢は `--dir` / `--disable-tui` / `--sort` のみで、旧 0.30 系 (`huggingface-cli`) と新 1.x (`hf`) のどちらも同じ。つまりこの呼び出しは exit 2 で常に失敗する。
- さらに `delete-cache` は対話専用コマンド (TUI multiselect + confirm)。`--disable-tui` を付けても番号選択と確認プロンプトが残るため、無人実行できる呼び出しは存在しない。
- アダプタ `clean_cli_or_fallback` (`src/cli_fallback.rs:119`) はツールの非ゼロ終了を fatal で bail する (`:161`)。ツールが PATH にあればこの壊れたパスが常に選ばれ、「ツール無し環境」向けに設計済みの直接削除フォールバック (`:171` から `:194`) に到達できない。
- 影響は Web に限らない: CLI の `sasurahime clean huggingface` も `huggingface-cli` がインストール済みの環境なら必ず失敗する。
- 自動テストで検出できなかった理由: テストの runner がツール実行をモックし成功を返すため (`src/cleaners/huggingface.rs:118` 付近の `CliToolRunner`)。

## 目標 / 非目標

目標:
- huggingface のクリーニングが `huggingface-cli` の有無にかかわらず常に成功し、どの環境でも同じ結果になる。
- 削除対象と安全検証 (HF_HOME 解決、`is_safe_delete_target` 検証) は一切変更しない。

非目標:
- Web バッチの停止方針の変更 (ユーザー選択により「最初の失敗で停止」を維持)。
- HF CLI の将来バージョン追従 (非対話モードが将来追加された時点で設定を戻す)。

## 検討したアプローチ

- **A 常時直接削除 (採用)**: huggingface は CLI を一切実行せず、常に既存の直接削除フォールバックへ統一する。CLI パスの報告値 (`freed` = 事前 `dir_size`、`src/cli_fallback.rs:147`) はスキャンと同じディレクトリ測定で、直接削除と完全に等価。トレードオフ: HF CLI 独自の GC (symlink 整合) を使わないが、ディレクトリ全体の一括削除 + 再作成のため dangling ref は発生しない。
- **B 失敗時フォールバック切替 (却下)**: usage エラー (exit 2) を分類して直接削除へ切り替える案。`--yes` を外しても `delete-cache` は TUI を起動するため、Web ジョブが今度は TUI 描画でハングまたは端末汚染する。失敗分類の複雑さに見合わない。
- **C 正しい非対話フラグへ変更 (却下)**: 非対話モードが存在しないため不可能。

## 設計

### 1. `CliFallbackConfig` の再構成: `CliTool` enum

`src/cli_fallback.rs` の設定を次に変える:

```rust
pub enum CliTool<'a> {
    /// Run the tool with these args; fall back to direct deletion when the
    /// tool is missing. For tools with a real non-interactive invocation.
    Unattended { tool: &'a str, args: &'a [&'a str] },
    /// The tool is an interactive-only command (TUI / prompts): never run
    /// it. The cleaner always deletes the directory directly.
    InteractiveOnly,
}

pub struct CliFallbackConfig<'a> {
    pub tool: CliTool<'a>,
    /// Whether to recreate the cache directory after fallback deletion.
    pub recreate: bool,
}
```

- enum を採用する理由: bool フラグ + 実行されない `args` という「ありえない状態」を型で排除する。2 参加者 (huggingface, pre-commit) の実際の違いがそのまま型になる。
- 挙動:
  - `Unattended`: 現行どおり。ツール存在なら dry-run は "would run" 行、実行して非ゼロ終了は fatal bail。ツール不在なら直接削除フォールバック。
  - `InteractiveOnly`: ツールの存在に関係なく常に直接削除フォールバック。dry-run は既存の "would remove" 行 (`src/cli_fallback.rs:173`)。WHY コメントを enum 定義に書く: `delete-cache` は TUI multiselect 専用で非対話モードが存在せず、`--yes` は実在しないフラグ (exit 2 で必ず失敗)。対話コマンドを無人コンテキスト (Web ジョブスレッド) で実行すると TUI が端末を握るため有害。
- `clean_cli_or_fallback` のシグネチャは変更しない (分岐は config の中身だけ)。

### 2. `huggingface.rs`

- `config()` を `tool: CliTool::InteractiveOnly, recreate: true` に変更する。
- 削除対象は現行のまま: constructor で一度だけ解決した `hub/` ディレクトリ (PBI 88 の `HF_HOME` 解決と unsafe path 検証を含む)。直接削除後、`recreate: true` で空ディレクトリを再作成する。
- 報告値の意味は変わらない: `freed` = 事前 `dir_size` (現行 CLI パスと同一の測定)。

### 3. `pre_commit.rs`

- `tool: CliTool::Unattended { tool: "pre-commit", args: &["clean"] }, recreate: false` へのリテラル更新のみ。挙動変更なし。

### 4. テスト

- `huggingface.rs`:
  - CLI パス想定の既存 runner (`CliToolRunner` / `CliToolRunnerFailing`) を削除し、次で置き換える。
  - 「`huggingface-cli` が存在しても実行されない」: `run()` が `huggingface-cli` を受け取ったら fail する runner (`chflags` は許可) で clean を実行し、ディレクトリ削除 + 再作成、`freed` = 事前サイズを pin する。
  - dry-run (ツールあり / なし両方): "would remove" 行を出し、何も削除しない。
- `cli_fallback.rs`: `InteractiveOnly` 分岐のテスト (ツールが存在しても直接パスを通る) を追加する。
- `pre_commit.rs` の既存テストは config リテラル更新のみで無変更のまま通ること。

### 5. ドキュメント

- `docs/_includes/supported-en.md` の §23 と ja 版対応節: "How clean works" を「`hub/` を直接削除し再作成する。`huggingface-cli delete-cache` は対話専用のため実行しない」に更新し、Safety 行の "CLI takes precedence over direct deletion" を修正する。
- `docs/_includes/howto-use-en.md` / ja 版のクリーナー表の行「via CLI or fallback」を「direct delete」に更新する。
- `CHANGELOG.md` の `[0.5.0]` `### Fixed` に 1 行追加: huggingface クリーナーが `huggingface-cli` インストール環境で必ず失敗していた (実在しない `--yes`) のを、常に直接削除に統一して修正した旨。

### 6. ゲート

- `cargo test`、`cargo clippy --tests -- -D warnings`、`cargo fmt --check`、すべてゼロ警告 / 差分なし。
- 実環境での手動確認は dry-run のみ (`sasurahime clean huggingface --dry-run` が "would remove" を出して成功)。実削除の検証は fixture HOME のテストで行い、実環境への実削除はユーザーが Web UI から行う。

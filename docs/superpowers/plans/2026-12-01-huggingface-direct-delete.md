# huggingface 直接削除化 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** huggingface クリーナーが `huggingface-cli delete-cache --yes` (実在しないフラグで必ず exit 2) を実行して失敗するのを直し、常に対話不要の直接削除に統一する。

**Architecture:** `CliFallbackConfig` の `tool`/`args` を `CliTool` enum (`Unattended` / `InteractiveOnly`) に再構成し、`clean_cli_or_fallback` は `InteractiveOnly` のツールを一切実行せず直接削除フォールバックへ進む。huggingface は `InteractiveOnly`、pre-commit は `Unattended` (挙動不変)。

**Tech Stack:** Rust (既存の `CommandRunner` モック、assert_cmd E2E)。spec: `docs/superpowers/specs/2026-12-01-huggingface-direct-delete-design.md`

**Branch:** `feat/webui-selection-analysis` (PR #10 に追加)。作業ディレクトリ: リポジトリルート。

---

### Task 1: `CliTool` enum と huggingface の直接削除化

**Files:**
- Modify: `src/cli_fallback.rs` (config 型、アダプタ本体 `clean_cli_or_fallback`、テストモジュール)
- Modify: `src/cleaners/pre_commit.rs:14-18` (config リテラル)
- Modify: `src/cleaners/huggingface.rs:13-19` (config) + テストモジュール
- Test: `tests/huggingface.rs` (E2E 追加)

- [ ] **Step 1: E2E の失敗テストを書く (赤)**

`tests/huggingface.rs` の `clean_huggingface_fallback_deletes_hub_contents` の直後 (53 行目の `}` の後) に追加。既存のヘルパー `sasurahime` と `use` をそのまま使う (`PermissionsExt` の import を追加):

```rust
#[test]
fn clean_huggingface_succeeds_even_with_the_cli_installed() {
    // delete-cache is an interactive-only TUI command with no
    // non-interactive mode: the stub mimics the real CLI's refusal of the
    // unknown --yes flag (exit 2). The cleaner must still succeed by
    // deleting the hub/ directory directly instead of running the CLI.
    let tmp = TempDir::new().unwrap();
    let stub_bin = tmp.path().join("bin");
    fs::create_dir_all(&stub_bin).unwrap();
    let stub = stub_bin.join("huggingface-cli");
    fs::write(
        &stub,
        "#!/bin/sh\necho \"unrecognized arguments: --yes\" >&2\nexit 2\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();

    let hub = tmp.path().join(".cache/huggingface/hub");
    fs::create_dir_all(&hub).unwrap();
    fs::write(hub.join("model.bin"), b"dummy").unwrap();

    let output = sasurahime(tmp.path())
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", stub_bin.display()),
        )
        .args(["--permanent", "clean", "huggingface"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "the clean must succeed without the CLI: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(hub.exists(), "hub/ should be recreated");
    assert!(
        !hub.join("model.bin").exists(),
        "contents should be removed"
    );
}
```

- [ ] **Step 2: E2E テストが失敗することを確認する**

Run: `cargo test --test huggingface clean_huggingface_succeeds_even_with_the_cli_installed`
Expected: FAIL (現行コードはスタブ CLI を実行し exit 2 で bail するため、`output.status.success()` が false)

- [ ] **Step 3: cli_fallback.rs に InteractiveOnly の単体テストを追加 (型が無くてコンパイルエラー = 赤)**

`src/cli_fallback.rs` のテストモジュールに `FallbackNoToolRunner` (235-250 行目) の後に追加:

```rust
    /// A runner that reports the tool as installed but must never be asked
    /// to run it: an InteractiveOnly config deletes directly even when the
    /// tool exists.
    struct ToolInstalledNeverRunRunner;
    impl CommandRunner for ToolInstalledNeverRunRunner {
        fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
            assert_eq!(program, "chflags", "unexpected program {program}");
            std::process::Command::new("chflags")
                .args(args)
                .output()
                .map_err(|e| anyhow::anyhow!("chflags failed: {e}"))
        }
        fn exists(&self, program: &str) -> bool {
            program == "interactive-tool" || program == "chflags"
        }
    }

    #[test]
    fn interactive_only_config_never_runs_the_tool() {
        // delete-cache is an interactive-only command (TUI multiselect, no
        // non-interactive mode): InteractiveOnly must take the direct-delete
        // path even when the tool is installed, because running it would
        // hang an unattended run on an invisible prompt.
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("cache");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("data.bin"), vec![0u8; 1024]).unwrap();
        let cleaner = CliFallbackCleaner::with_parts(
            "test-interactive",
            CliFallbackConfig {
                tool: CliTool::InteractiveOnly,
                recreate: true,
            },
            dir.clone(),
            Box::new(ToolInstalledNeverRunRunner),
        );
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert!(result.bytes_freed > 0, "the direct delete freed bytes");
        assert!(dir.exists(), "recreate=true must recreate the cache dir");
        assert!(!dir.join("data.bin").exists(), "the contents must be gone");
    }
```

Run: `cargo test --lib interactive_only_config_never_runs_the_tool`
Expected: コンパイルエラー (`cannot find type CliTool` / `no field tool` 想定) = 赤

- [ ] **Step 4: cli_fallback.rs に enum と本体を実装する**

1) 18-24 行目の `CliFallbackConfig` を次で置き換える:

```rust
/// The configured CLI tool and how the adapter may run it.
pub enum CliTool<'a> {
    /// Run the tool with these args; fall back to direct deletion when the
    /// tool is missing. For tools with a real non-interactive invocation.
    Unattended {
        tool: &'a str,
        args: &'a [&'a str],
    },
    /// The tool is an interactive-only command (TUI / prompts): never run
    /// it, even when installed. The cleaner always deletes the directory
    /// directly. Precedent: `huggingface-cli delete-cache` is a TUI
    /// multiselect with no non-interactive mode -- `--yes` never existed
    /// and the run failed with exit 2 on every installed version, so
    /// running it could only hang an unattended run on the TUI.
    InteractiveOnly,
}

/// Configuration for [`clean_cli_or_fallback`].
pub struct CliFallbackConfig<'a> {
    pub tool: CliTool<'a>,
    /// Whether to recreate the cache directory after fallback deletion.
    pub recreate: bool,
}
```

2) `clean_cli_or_fallback` (119-169 行目) の CLI 分岐を次で置き換える。`if !dir.exists() { ... }` の直後から、フォールバック直接削除 (`// Fallback: delete directly` のコメント) の直前まで:

```rust
    // Prefer the CLI when it may run unattended and is installed.
    // InteractiveOnly tools are never spawned: running an interactive-only
    // command (TUI / prompts) would hang an unattended run on an invisible
    // prompt (web job threads, --yes scripts).
    let unattended = match &config.tool {
        CliTool::InteractiveOnly => None,
        CliTool::Unattended { tool, args } => Some((*tool, *args)),
    };
    if let Some((tool, args)) = unattended {
        if runner.exists(tool) {
            if dry_run {
                println!(
                    "[dry-run] [{name}] would run: {} {}",
                    tool,
                    args.join(" ")
                );
                let size = dir_size(dir);
                println!(
                    "[dry-run] [{name}] would free: {}",
                    crate::format::format_bytes(size)
                );
                return Ok(CleanResult::empty(name));
            }
            let size_before = dir_size(dir);
            let output = runner.run(tool, args)?;
            if !output.status.success() {
                // The warning wording rides the shared helper (PBI 81); the
                // outcome stays here — a failure must bail, because continuing
                // would report `freed` bytes that were never freed.
                let _ = crate::command::warn_tool_failure(
                    &mut std::io::stderr(),
                    name,
                    tool,
                    args,
                    &output,
                    None,
                );
                anyhow::bail!(
                    "{} failed with exit code {:?}",
                    tool,
                    output.status.code()
                );
            }
            println!("[{name}] ran {} {}", tool, args.join(" "));
            return Ok(CleanResult::freed(name, size_before, false));
        }
    }
```

(bail メッセージの文言 `"{} failed with exit code {:?}"` は現行と同一に保つこと)

3) 110-112 行目の `clean_cli_or_fallback` doc コメントを更新:

```rust
/// Run the configured CLI tool when it may run unattended and is installed,
/// falling back to direct deletion otherwise (the tool is missing, or the
/// config is [`CliTool::InteractiveOnly`]).
```

4) テストモジュール内の `CliFallbackConfig` リテラル 4 箇所 (~264, ~308, ~372, ~412 行目、いずれも `tool: "definitely-not-installed-tool", args: &[],`) を、それぞれ次の形に置き換える (意味は同じ: ツール不在でフォールバック経路をテスト):

```rust
                tool: CliTool::Unattended {
                    tool: "definitely-not-installed-tool",
                    args: &[],
                },
```

- [ ] **Step 5: pre_commit.rs の config リテラルを更新する (挙動不変)**

`src/cleaners/pre_commit.rs:14-18`:

```rust
fn config() -> crate::cli_fallback::CliFallbackConfig<'static> {
    crate::cli_fallback::CliFallbackConfig {
        tool: crate::cli_fallback::CliTool::Unattended {
            tool: "pre-commit",
            args: &["clean"],
        },
        recreate: false,
    }
}
```

- [ ] **Step 6: huggingface.rs を InteractiveOnly に切り替え、CLI パスのテストを置き換える**

1) `config()` (13-19 行目) を次で置き換える:

```rust
fn config() -> crate::cli_fallback::CliFallbackConfig<'static> {
    crate::cli_fallback::CliFallbackConfig {
        // delete-cache is an interactive-only TUI command (multiselect +
        // confirm): it has no non-interactive mode -- `--yes` never existed
        // and the run failed with exit 2 on every installed version. The
        // cleaner never runs it: the direct delete of the resolved hub/
        // directory is the unattended path.
        tool: crate::cli_fallback::CliTool::InteractiveOnly,
        recreate: true,
    }
}
```

2) テストモジュールから `CliToolRunner` (118-137 行目) と `CliToolRunnerFailing` (139-157 行目) を削除し、次に置き換える:

```rust
    /// A runner that reports huggingface-cli as installed but must never be
    /// asked to run it: the cleaner deletes directly regardless
    /// (delete-cache is interactive-only).
    struct ToolPresentNeverRunRunner;

    impl CommandRunner for ToolPresentNeverRunRunner {
        fn run(&self, program: &str, args: &[&str]) -> Result<Output> {
            assert_eq!(
                program, "chflags",
                "unexpected program {program}"
            );
            std::process::Command::new("chflags")
                .args(args)
                .output()
                .map_err(|e| anyhow::anyhow!("chflags failed: {e}"))
        }
        fn exists(&self, program: &str) -> bool {
            matches!(program, "huggingface-cli" | "chflags")
        }
    }
```

3) テスト `clean_uses_cli_when_tool_available` (248-261 行目) と `clean_dry_run_uses_cli_when_tool_available` (263-280 行目) を削除し、次に置き換える:

```rust
    #[test]
    fn clean_deletes_directly_even_when_the_tool_is_installed() {
        // delete-cache is an interactive-only TUI command with no
        // non-interactive mode (--yes never existed; the run failed with
        // exit 2). The cleaner must never run it: the direct delete is the
        // only unattended path.
        let tmp = TempDir::new().unwrap();
        let reporter = crate::progress::VerboseProgress::new();
        let hub = tmp.path().join(".cache/huggingface/hub");
        fs::create_dir_all(&hub).unwrap();
        fs::write(hub.join("model.bin"), b"dummy").unwrap();

        let cleaner =
            HuggingFaceCleaner::with_cache_dir(hub.clone(), Box::new(ToolPresentNeverRunRunner));
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert!(result.bytes_freed > 0);
        assert!(hub.exists(), "hub/ should be recreated");
        assert!(
            !hub.join("model.bin").exists(),
            "contents should be removed"
        );
    }

    #[test]
    fn clean_dry_run_does_not_run_the_tool_or_delete() {
        let tmp = TempDir::new().unwrap();
        let reporter = crate::progress::VerboseProgress::new();
        let hub = tmp.path().join(".cache/huggingface/hub");
        fs::create_dir_all(&hub).unwrap();
        fs::write(hub.join("model.bin"), b"dummy").unwrap();

        let cleaner =
            HuggingFaceCleaner::with_cache_dir(hub.clone(), Box::new(ToolPresentNeverRunRunner));
        cleaner
            .clean(true, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert!(
            hub.join("model.bin").exists(),
            "dry-run must not delete files"
        );
    }
```

- [ ] **Step 7: 全ゲートを実行する**

Run: `cargo test && cargo clippy --tests -- -D warnings && cargo fmt --check`
Expected: cargo test 全 PASS (E2E の新テスト含む)、clippy/fmt 差分なし。

- [ ] **Step 8: コミット**

```bash
git add src/cli_fallback.rs src/cleaners/pre_commit.rs src/cleaners/huggingface.rs tests/huggingface.rs
git commit -m "fix(huggingface): delete the hub cache directly instead of the broken CLI run"
```

---

### Task 2: ドキュメントと CHANGELOG

**Files:**
- Modify: `docs/_includes/supported-en.md` (§23, ~624-638 行目)
- Modify: `docs/_includes/supported-ja.md` (§23, ~554-570 行目)
- Modify: `docs/_includes/howto-use-en.md:152`
- Modify: `docs/_includes/howto-use-ja.md:150`
- Modify: `CHANGELOG.md` ([0.5.0] ### Fixed)

- [ ] **Step 1: supported-en.md §23 を更新する**

`## 23. \`sasurahime clean huggingface\`` 節の **How clean works** と **Safety** を次で置き換える (detect の動作と step 3 の `$HF_HOME` 検証行は現状維持):

```markdown
**How clean works:**
1. Deletes the resolved `hub/` directory contents directly (recreates the
   `hub/` directory after deletion).
2. `huggingface-cli delete-cache` is an interactive-only TUI command with no
   non-interactive mode, so sasurahime never runs it.
3. `$HF_HOME` is validated against `is_safe_delete_target` — unsafe paths cause
   a fallback to the default.

**Safety:** `$HF_HOME` is validated against a blocklist of system paths.
Deletion targets the resolved `hub/` directory only.
```

(上の step 3 は既存行の流用。既存テキストにある横棒文字はそのまま保持する)

- [ ] **Step 2: supported-ja.md §23 を更新する**

```markdown
**clean の動作:**
1. 解決済みの `hub/` ディレクトリの内容を直接削除します（削除後に `hub/` ディレクトリを再作成）。
2. `huggingface-cli delete-cache` は対話専用の TUI コマンドで非対話モードが存在しないため、sasurahime から実行しません。
3. `$HF_HOME` は `is_safe_delete_target` で検証されます。

**安全性:** `$HF_HOME` はシステムパスのブロックリストに対して検証されます。削除対象は解決済みの `hub/` ディレクトリのみです。
```

- [ ] **Step 3: howto-use の表の行を更新する**

`docs/_includes/howto-use-en.md:152`:

```markdown
| `huggingface`   | Hugging Face model cache (`hub/`), direct delete                       |
```

`docs/_includes/howto-use-ja.md:150`:

```markdown
| `huggingface`   | Hugging Face モデルキャッシュ（`hub/`）直接削除                          |
```

(前後の行とパディングを揃える)

- [ ] **Step 4: CHANGELOG の [0.5.0] ### Fixed に追記する**

既存の "Web jobs no longer block on terminal prompts" バレットの後に追加:

```markdown
- **The huggingface cleaner no longer fails on every run.** It ran
  `huggingface-cli delete-cache --yes`, but the flag does not exist in any
  CLI version (exit 2 every time). `delete-cache` is an interactive-only
  TUI command, so the cleaner now always deletes the resolved HF `hub/`
  directory directly (the same behavior as machines without the CLI) and
  recreates the empty directory.
```

- [ ] **Step 5: 文字種チェックと実環境 dry-run 検証**

Run: `python3 /Users/yaar/.agents/skills/docs-charset/scripts/check_docs_chars.py docs/_includes/supported-en.md docs/_includes/supported-ja.md docs/_includes/howto-use-en.md docs/_includes/howto-use-ja.md CHANGELOG.md`
Expected: OK (終了コード 0)

Run: `cargo run --quiet -- clean huggingface --dry-run`
Expected: `[dry-run] [huggingface] would remove: ...` 行を出して exit 0 (実環境に huggingface-cli があっても失敗しない)。削除はしない。

- [ ] **Step 6: 全ゲート再実行とコミット**

Run: `cargo test && cargo clippy --tests -- -D warnings && cargo fmt --check`
Expected: 全 PASS

```bash
git add docs/_includes/supported-en.md docs/_includes/supported-ja.md docs/_includes/howto-use-en.md docs/_includes/howto-use-ja.md CHANGELOG.md
git commit -m "docs: huggingface cleans by direct deletion"
```

---

## Self-review メモ

- spec 全項目の対応: enum 設計 (Task 1 Step 4) / huggingface 設定 (Step 6) / pre_commit 無変更等価 (Step 5) / テスト戦略 (Steps 1-3, 6) / docs (Task 2) / ゲート (Task 1 Step 7, Task 2 Step 6)。
- 型の一致: `CliTool::Unattended { tool, args }` / `CliTool::InteractiveOnly`、`CliFallbackConfig { tool, recreate }` で統一。
- bail 文言と dry-run の行形式は現行と同一 (下流の文言 pin を壊さない)。

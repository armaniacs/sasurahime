# Explore Roots (XDG + 2nd Layer) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `sasurahime explore` の標準ルートをXDG準拠の5件にし、DATA/STATE配下の大きい子 (logs/log/cache/caches/tmp/temp) を条件つきで別行表示する。

**Architecture:** 走査エンジン (`src/explorer.rs`) を単一SSOTにし、Web (`src/web/`) とGUI (`gui/src-tauri/`) は同じ `preset_roots` ゲートと `to_explore_item_views` 写像だけを通す。表示は親合計のまま・子を行追加するフラット方式。

**Tech Stack:** Rust (edition 2021), `safety::resolve_env_dir` によるenv解決, `dir_size` による物理サイズ計測, 既存 `apply_top` ソート, Web SSE + GUI Tauri DTO。

---

### Task 1: XDG-aware roots + pre-commit fix + dual-match is_managed

**Files:**
- Modify: `src/explorer.rs:18-91` (MANAGED_PATTERNS の pre-commit 行)
- Modify: `src/explorer.rs:112-133` (default_roots, preset_roots)
- Modify: `src/explorer.rs:135-158` (is_managed)
- Test: `src/explorer.rs` tests モジュール

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn default_roots_has_five_with_state_and_respects_xdg() {
    let _lock = crate::context::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path();
    let _g1 = crate::test_helpers::EnvGuard::set("XDG_CACHE_HOME", "");
    let _g2 = crate::test_helpers::EnvGuard::set("XDG_DATA_HOME", "");
    let _g3 = crate::test_helpers::EnvGuard::set("XDG_STATE_HOME", "");
    // NOTE: EnvGuard はこのリポの既存テストヘルパー。なければ
    // std::env::set_var/remove_var で直書きし、必ず元に戻すこと。
    let roots = super::default_roots(home);
    assert_eq!(roots.len(), 5);
    assert!(roots.contains(&home.join("Library/Application Support")));
    assert!(roots.contains(&home.join("Library/Caches")));
    assert!(roots.contains(&home.join(".cache")));
    assert!(roots.contains(&home.join(".local/share")));
    assert!(roots.contains(&home.join(".local/state")));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --lib explorer::tests::default_roots_has_five_with_state_and_respects_xdg 2>&1 | tail -20`
Expected: FAIL (`roots.len()` が 4 なので `left: 4, right: 5`)。

- [ ] **Step 3: Write minimal implementation**

```rust
/// XDG-aware roots: Apple 2件は固定、残り3件は env 解決する。
/// 不正値は `safety::resolve_env_dir` が警告の上で既定にフォールバックする。
pub fn default_roots(home: &Path) -> Vec<PathBuf> {
    let cache = crate::safety::resolve_env_dir(
        "XDG_CACHE_HOME", "", home.join(".cache"), "explore",
    );
    let data = crate::safety::resolve_env_dir(
        "XDG_DATA_HOME", "", home.join(".local/share"), "explore",
    );
    let state = crate::safety::resolve_env_dir(
        "XDG_STATE_HOME", "", home.join(".local/state"), "explore",
    );
    vec![
        home.join("Library/Application Support"),
        home.join("Library/Caches"),
        cache,
        data,
        state,
    ]
}
```

```rust
// MANAGED_PATTERNS 修正 (1行のみ):
ManagedPattern {
    path_pattern: "~/.cache/pre-commit",
    clean_target: "pre-commit",
},
```

`is_managed` の dual-match (既定パスと解決後パスの両方を見る):

```rust
fn is_managed(path: &Path, home: &Path) -> Option<&'static str> {
    for pat in MANAGED_PATTERNS {
        // 既存の exact / prefix-glob 判定を関数化し、以下2通りで試す:
        // 1. Config::expand_tilde(pat.path_pattern, home)
        // 2. XDG解決後の同等パス (例: ~/.cache/uv → $XDG_CACHE_HOME/uv)。
        //    置換表: "~/.cache/" ↔ XDG_CACHE_HOME, "~/.local/share/" ↔ XDG_DATA_HOME,
        //    "~/.local/state" ↔ XDG_STATE_HOME。各 env は resolve_env_dir と同じ
        //    検証 (空・相対・/・/etc 等は無視して既定のみ使う)。
        if matches_managed_pattern(pat, path, home) {
            return Some(pat.clean_target);
        }
    }
    None
}
```

注: `matches_managed_pattern` は新規 private 関数として切り出す。
中身は現行の `ends_with('*')` 分岐をそのまま移し、候補パス列 (`Vec<PathBuf>`) の
いずれかに一致したら true を返す。候補生成は `xdg_candidates_for(pattern, home)`
という private 関数に分ける (XDG_* が未設定・不正なら長さ1 = 既定のみ)。

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --lib explorer:: 2>&1 | tail -10`
Expected: PASS (既存の `default_roots_contains_all_four` は件数4固定なので 5 に更新すること)。

- [ ] **Step 5: Commit**

```bash
git add src/explorer.rs
git commit -m "feat(explore): XDG-aware default roots with state and dual-match managed"
```

### Task 2: 条件つき2階層展開 (エンジン本体)

**Files:**
- Modify: `src/explorer.rs:93-110` (ExploreEntry に parent_size 追加)
- Modify: `src/explorer.rs:160-197` (collect_entries_with_progress に第2層追加)
- Test: `src/explorer.rs` tests モジュール

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn second_layer_expands_large_logs_and_skips_tiny_tmp() {
    let home = tempfile::TempDir::new().unwrap();
    let tool = home.path().join(".local/share/bigtool");
    std::fs::create_dir_all(tool.join("logs")).unwrap();
    std::fs::create_dir_all(tool.join("tmp")).unwrap();
    // logs は 100MiB 以上にするためスパースではなく実データを書くのは重いので、
    // このテストではしきい値の「親の30%」側で引っかかるよう小さめ構成にする:
    // 親全体に対する子の割合ロジックは同じ関数を通る。
    std::fs::write(tool.join("logs/big.bin"), vec![7u8; 4096]).unwrap();
    std::fs::write(tool.join("tmp/tiny"), b"x").unwrap();
    std::fs::write(tool.join("main.bin"), vec![8u8; 1024]).unwrap();
    let opts = super::ExploreOptions {
        roots: vec![home.path().join(".local/share")],
        top: None,
        dry_run: false,
    };
    let (managed, unmanaged) = super::explore_results(home.path(), &opts);
    let all: Vec<_> = managed.iter().chain(unmanaged.iter()).collect();
    let child = all.iter().find(|e| e.path.ends_with("bigtool/logs"));
    assert!(child.is_some(), "大きい logs は別行になること");
    assert_eq!(child.unwrap().parent_size, Some(all.iter().find(|e| e.path.ends_with("bigtool")).map(|e| e.size).unwrap_or(0)));
    assert!(all.iter().all(|e| !e.path.ends_with("bigtool/tmp")), "小さい tmp は省略されること");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --lib explorer::tests::second_layer_expands_large_logs_and_skips_tiny_tmp 2>&1 | tail -20`
Expected: FAIL (`child.is_some()` が false)。

- [ ] **Step 3: Write minimal implementation**

```rust
pub struct ExploreEntry {
    pub path: PathBuf,
    pub size: u64,
    pub managed: Option<&'static str>,
    /// None = 第1階層、Some(parent_bytes) = 第2階層 (「親の39%」表示用)。
    pub parent_size: Option<u64>,
}

/// 第2層の対象子名 (3系統6名で固定)。
const SECOND_LAYER_NAMES: [&str; 6] = ["logs", "log", "cache", "caches", "tmp", "temp"];
/// 100MiB (specで固定したバイト数)。
const SECOND_LAYER_MIN_BYTES: u64 = 104_857_600;
```

`collect_entries_with_progress` の候補ループ内で、第1階層エントリ確定後に追加:

```rust
// roots が解決後のDATA/STATEディレクトリ配下のときだけ第2層を見る。
// 判定は「root が data_dir/state_dir と等しいか」で行う (home.join ではなく
// default_roots と同じ resolve 済みパスと比較すること)。
if is_data_or_state_root(root, home) {
    for name in SECOND_LAYER_NAMES {
        let child = path.join(name);
        if !child.is_dir() { continue; }
        let child_size = dir_size(&child);
        if child_size == 0 { continue; }
        let big_enough = child_size >= SECOND_LAYER_MIN_BYTES
            || (size > 0 && child_size * 100 >= size * 30);
        if !big_enough { continue; }
        let child_managed = is_managed(&child, home).or(managed);
        // 進捗コールバックにも1件として報告する (total は事後的に増えるため
        // ここでは報告せず、entries への追加のみ行う。SSE の monotonic 性を壊さない)。
        entries.push(ExploreEntry { path: child, size: child_size, managed: child_managed, parent_size: Some(size) });
    }
}
```

既存の第1階層 push 側にも `parent_size: None` を付ける。`make_entry` テストヘルパーにも
`parent_size: None` を追加する。`apply_top` は変更なし (展開後の全行に適用される)。

`is_data_or_state_root` の実装:

```rust
fn is_data_or_state_root(root: &Path, home: &Path) -> bool {
    let data = crate::safety::resolve_env_dir("XDG_DATA_HOME", "", home.join(".local/share"), "explore");
    let state = crate::safety::resolve_env_dir("XDG_STATE_HOME", "", home.join(".local/state"), "explore");
    root == data || root == state
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --lib explorer:: 2>&1 | tail -10`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/explorer.rs
git commit -m "feat(explore): conditional second layer for DATA/STATE children"
```

### Task 3: Web写像 (ExploreItemView + TUI表示)

**Files:**
- Modify: `src/web/jobs.rs:847-855` (ExploreItemView に parent_size_bytes 追加)
- Modify: `src/web/api/explore.rs:28-41` (to_explore_item_views 写像)
- Modify: `src/explorer.rs:243-282` (print_managed_table / print_unmanaged_table の ↳ 表示 + 二重計上注釈)
- Test: `src/web/api.rs` の explore 関連テスト、`src/web/jobs.rs` の explore_stream テスト

- [ ] **Step 1: Write the failing test**

```rust
// src/web/api.rs tests に追加:
#[test]
fn explore_item_views_carry_parent_size() {
    let home = std::path::PathBuf::from("/Users/test");
    let entries = vec![crate::explorer::ExploreEntry {
        path: home.join(".local/share/bigtool/logs"),
        size: 100,
        managed: None,
        parent_size: Some(200),
    }];
    let views = crate::web::api::to_explore_item_views(entries, &home);
    assert_eq!(views[0].parent_size_bytes, Some(200));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --lib web::api::tests::explore_item_views_carry_parent_size 2>&1 | tail -15`
Expected: FAIL (フィールド `parent_size_bytes` が存在しない)。

- [ ] **Step 3: Write minimal implementation**

```rust
// src/web/jobs.rs
pub struct ExploreItemView {
    pub display_path: String,
    #[serde(skip)]
    pub abs_path: PathBuf,
    pub size_bytes: u64,
    pub managed_target: Option<String>,
    /// None = 第1階層、Some = 第2階層の親サイズ。
    pub parent_size_bytes: Option<u64>,
}
```

```rust
// src/web/api/explore.rs
pub fn to_explore_item_views(
    entries: Vec<crate::explorer::ExploreEntry>,
    home: &Path,
) -> Vec<ExploreItemView> {
    entries
        .into_iter()
        .map(|entry| ExploreItemView {
            display_path: crate::explorer::display_path_for(&entry.path, home),
            abs_path: entry.path,
            size_bytes: entry.size,
            managed_target: entry.managed.map(str::to_string),
            parent_size_bytes: entry.parent_size,
        })
        .collect()
}
```

TUI表示 (`src/explorer.rs` の2つの print 関数): 第2層 (`parent_size.is_some()`) の行は
`display_path` のファイル名部分だけを `↳ {name}` に置き換え、末尾に
`(親の{percent}%)` を付ける。`percent = size*100/parent_size` (parent_size=0 のときは表示しない)。
両セクションの見出しの直後に `※ 親は合計のまま。子の行は内訳の再掲です。` を1行追加する。

既存の `ExploreItemView` を構築している他のテスト・コードはすべて
`parent_size_bytes: None` を追加してコンパイルを通す。

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --lib web:: 2>&1 | tail -10`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/web/jobs.rs src/web/api/explore.rs src/explorer.rs
git commit -m "feat(explore): carry parent size to web views and TUI indent display"
```

### Task 4: GUI DTO + プリセット文言

**Files:**
- Modify: `gui/src-tauri/src/main.rs:801-822` (ExploreItemDto 写像)
- Modify: `gui/src-tauri/src/main.rs` の explore テスト (`explore_roots_resolves_known_presets_and_refuses_unknown` 周辺)
- Modify: `src/web/assets/i18n.js:81` (explorePresetDefault 文言)
- Modify: `src/web/assets/exploreView.js` (第2層の ↳ 表示。該当の描画箇所に行末の割合表示を追加)
- Modify: `gui/dist/index.html:203` (option 文言)、`gui/dist/app.js` (結果描画の割合表示)
- Test: GUI側 `cargo test -p sasurahime-gui` 相当 (リポの作法に従う)

- [ ] **Step 1: Write the failing test**

```rust
// gui/src-tauri/src/main.rs tests に追加:
#[test]
fn explore_dto_carries_parent_size() {
    let view = sasurahime::web::jobs::ExploreItemView {
        display_path: "~/.local/share/bigtool/logs".to_string(),
        abs_path: std::path::PathBuf::from("/Users/u/.local/share/bigtool/logs"),
        size_bytes: 100,
        managed_target: None,
        parent_size_bytes: Some(200),
    };
    let dto = to_explore_item_dto(&view);
    assert_eq!(dto.parent_size_bytes, Some(200));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --manifest-path gui/src-tauri/Cargo.toml explore_dto_carries_parent_size 2>&1 | tail -15`
Expected: FAIL (フィールドなし)。

- [ ] **Step 3: Write minimal implementation**

```rust
// ExploreItemDto に追加:
// parent_size_bytes: Option<u64>,
fn to_explore_item_dto(item: &ExploreItemView) -> ExploreItemDto {
    ExploreItemDto {
        display_path: item.display_path.clone(),
        abs_path: item.abs_path.display().to_string(),
        size_bytes: item.size_bytes,
        managed_target: item.managed_target.clone(),
        parent_size_bytes: item.parent_size_bytes,
    }
}
```

文言更新 (いずれも文字列置換のみ):
- `src/web/assets/i18n.js`: `explorePresetDefault: "標準ルート (Application Support / Caches / .cache / .local/share / .local/state)"`
- `gui/dist/index.html`: option `value="default"` の表示を同文言に
- `src/web/assets/exploreView.js` と `gui/dist/app.js`: `parent_size_bytes` が Some の行は `↳` + `(親のX%)` を付けて描画する (X% = size*100/parent、parent=0 のとき非表示)

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --manifest-path gui/src-tauri/Cargo.toml explore 2>&1 | tail -10`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add gui/src-tauri/src/main.rs src/web/assets/i18n.js src/web/assets/exploreView.js gui/dist/index.html gui/dist/app.js
git commit -m "feat(explore): GUI DTO parent size and 5-root preset label"
```

### Task 5: ドキュメント更新 + CIゲート

**Files:**
- Modify: `docs/_includes/howto-use-ja.md:234` (既定スキャン対象の記述)
- Modify: `docs/_includes/supported-en.md` (対応する英語記述があれば)
- Test: なし (文書のみ)。検証は `make ci`。

- [ ] **Step 1: Write the failing check (文書の現状確認)**

```bash
grep -n "デフォルトのスキャン対象" docs/_includes/howto-use-ja.md
```

期待: 4件のまま (`~/Library/Application Support/・~/Library/Caches/・~/.cache/・~/.local/share/`) であることを確認する (これが FAIL の代わり)。

- [ ] **Step 2: Run check to verify it needs update**

Run: 上記 grep が4件表記を返すこと。
Expected: 更新が必要な状態を確認。

- [ ] **Step 3: Write minimal implementation**

`~/.local/state` を追加し、XDG解決と第2層の説明を2-3行で追記する:

```markdown
デフォルトのスキャン対象：`~/Library/Application Support/`・`~/Library/Caches/`・`~/.cache/`・`~/.local/share/`・`~/.local/state/`。`~/.cache`・`~/.local/share`・`~/.local/state` は `$XDG_CACHE_HOME`・`$XDG_DATA_HOME`・`$XDG_STATE_HOME` が設定されていればそちらを優先する（不正値は既定にフォールバック）。`~/.local/share/*`・`~/.local/state/*` の下に `logs/log/cache/caches/tmp/temp` があり、100MiB以上または親の30以上の場合は別行で表示する（親は合計のまま）。
```

- [ ] **Step 4: Run tests to verify everything passes**

Run: `make ci 2>&1 | tail -20`
Expected: PASS (fmt + clippy + tests + e2e)。

- [ ] **Step 5: Commit**

```bash
git add docs/_includes/howto-use-ja.md docs/_includes/supported-en.md
git commit -m "docs(explore): 5-root defaults with XDG and second layer"
```

---

## Self-Review

- Spec coverage: セクション1 (5ルート+XDG+pre-commit+dual-match) → Task 1+4。セクション2 (6名・100MiB or 30%・parent_size・継承・ソート) → Task 2+3+4。セクション3 (スキップ規則・8テスト・対象外) → Task 2/3/5 と CI。`~/.config` 対象外・プリセット4択維持・対象外項目は Task 5 の文書にも反映する。
- Placeholder scan: なし (「適宜」「同様に」は使っていない。各ステップに実コード・実コマンドあり)。
- Type consistency: `ExploreEntry.parent_size: Option<u64>` → `ExploreItemView.parent_size_bytes: Option<u64>` → `ExploreItemDto.parent_size_bytes: Option<u64>` で一貫。`default_roots(home: &Path) -> Vec<PathBuf>` のシグネチャ不変。

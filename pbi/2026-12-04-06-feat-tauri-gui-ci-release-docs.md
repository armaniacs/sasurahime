# PBI: Tauri GUI の配線（Makefile / CI / タグ起動リリース / ドキュメント）

出所: `/rust-tauri-gui` スキル Phase 4・スコープ会話（タグ起動リリース・ユーザー承認済み）。
種別: feat。規模: 3 SP。依存: PBI 2026-12-04-03（GUI コア）。

## ユーザーストーリー

sasurahime を配布するメンテナとして、`v*` リリース公開だけで GUI の .app が GitHub Release
に自動で載ってほしい。なぜなら、現行の `make release`（tag → gh release → crates.io →
tap）に手作業が増えるとリリースが後回しになり、GUI が「ソースをビルドする人の特典」に
なってしまうから。

## ビジネス価値

- リリース公開をトリガーに .app zip + SHA256SUMS.txt + build provenance 証明が自動付帯する
- 測定: release published → 数分後に release assets に `sasurahime-gui-macos-*.app.zip` と
  `SHA256SUMS.txt` が出現し、`gh attestation verify` が通る

## 背景（2026-12-04 実装前調査）

- CI は `.github/workflows/ci.yml` の macOS 単一 job。clippy は
  `cargo clippy -- -D warnings`（workspace 対象外）で、GUI 追加後は
  `--workspace --all-targets` が必要
- release workflow は存在しない。`make release` が tag push → `gh release create` →
  crates.io → tap 更新の順に手動実行する既存フローがある
- **トリガー設計**: `push.tags` 起動だと `gh release create` との競合で release が二重作成
  されうる。既存フローを壊さないため **`release: types: [published]`** 起動とし、
  Makefile が作った release に assets を付帯させる形にする（ユーザー承認済み方針の
  実装上の確定事項）
- 署名/公証はしない（ON HOLD PBI 2026-12-04-07）。Gatekeeper/SmartScreen の
  初回起動手順をドキュメントで埋める

## スコープ

- **Makefile**（既存ターゲットは壊さず追加）:
  - `build-gui` / `release-gui`（cargo build -p sasurahime-gui）
  - `app`（`./scripts/build-macos-app.sh`）/ `run-gui`（cargo run -p sasurahime-gui）
  - `icon`（`python3 scripts/generate-icon.py`）
  - `check`（fmt --all --check + clippy --workspace --all-targets -D warnings +
    node --check gui/dist/app.js + bash -n scripts/*.sh）
  - `test` を `cargo test --workspace` に更新（workspace 化に追従）
  - `e2e`（既存 CLI e2e + `./scripts/e2e-gui.sh`）/ `ci`（check test e2e）
  - `install-app`（`ditto dist/sasurahime.app /Applications/sasurahime.app`）
- **ci.yml**: macOS job を workspace 対応に（`cargo clippy --workspace --all-targets --
  -D warnings`、`cargo test --workspace`、node --check、bash -n、
  `./scripts/e2e-gui.sh`）。rustdoc 対策の既存手順は温存
- **`.github/workflows/release-gui.yml`**（新設）:
  - 起動: `release: types: [published]`。top-level `permissions: contents: read`（最小権限）
  - job `build-macos`（macos-latest）: `./scripts/build-macos-app.sh` →
    `ditto -c -k --sequesterRsrc --keepParent dist/sasurahime.app
    release-assets/sasurahime-gui-macos-*.app.zip` → artifact upload
  - job `publish-gui-assets`（needs: build-macos）: `permissions: { contents: write,
    id-token: write, attestations: write }` / download artifact →
    `SHA256SUMS.txt`（`shasum -a 256` ソート付き）→
    `actions/attest-build-provenance@v2`（subject-path: release-assets 内 zip）→
    `softprops/action-gh-release@v2`（files 付き・**generate_release_notes は false**、
    既存 release に追記する形）
- **ドキュメント**:
  - README（EN + JA 両セクション）に GUI セクション追加: `make app` / Release からの
    ダウンロード / 初回起動手順
  - 初回起動（未署名）: macOS 15+ の System Settings → Privacy & Security → Open Anyway、
    「壊れている」と出た場合の `xattr -dr com.apple.quarantine /Applications/sasurahime.app`、
    `shasum -a 256 -c SHA256SUMS.txt --ignore-missing` と
    `gh attestation verify --repo armaniacs/sasurahime` の検証コマンド
  - CHANGELOG に GUI 追加を記載
  - docs/HOWTO-ADD-target.md に「クリーナー追加は registry 1 拠点、GUI は自動追従」の追記
- `.gitignore` に `dist/`（.app 出力先）

## BDD受け入れシナリオ

```gherkin
Scenario: リリース公開で GUI 資産が自動付帯する
  Given maintainer が make release で v* release を公開した
  When release published イベントが発火する
  Then release assets に sasurahime-gui-macos-*.app.zip と SHA256SUMS.txt が追加される
  And build provenance の attestation が作成される

Scenario: 通常の CI が GUI を検査する
  Given GUI コードに fmt 違反か clippy 警告がある PR を出す
  When CI が走る
  Then workspace 全体の clippy (-D warnings) で落ちる

Scenario: ローカル開発の入口が 1 コマンド
  Given リポジトリを clone した直後である
  When make app を実行する
  Then dist/sasurahime.app が組み上がる (npm 不要)
```

## 受け入れ基準

- [ ] `make check` / `make test` / `make e2e` / `make ci` が定義通り動く
- [ ] 既存 Makefile ターゲット（build/test/lint/install/release/publish/tap-update）の
      意味が壊れていない（`test` の workspace 化は意図した変更として記録）
- [ ] ci.yml が workspace clippy/test + node --check + bash -n + e2e-gui.sh を回す
- [ ] release-gui.yml が最小権限（top-level contents: read、write は publish job のみ）で、
      `generate_release_notes: false` で既存 release に追記する
- [ ] README（EN/JA）に未署名初回起動手順がある（macOS 15+ 実手順）
- [ ] `bash -n` 全スクリプト通過・`node --check gui/dist/app.js` 通過
- [ ] ローカルでの `make app` → `plutil -lint` が通る

## テスト戦略（t_wadaスタイル）

- E2E: e2e-gui.sh（既存）+ CI workflow の実行そのもの（PR で検証）。
  release-gui.yml は次回実際の release で初発火 — workflow_dispatch も付けて
  ドライラン可能にしておく（本 PBI の受け入れで dispatch 実行し artifact 確認）
- 単体/統合の追加はなし（インフラ PBI。スクリプトは bash -n + 実行で検証）

## スコープ外

- コード署名・公証（ON HOLD PBI 2026-12-04-07）
- Linux/Windows 向けリリース資産（macOS 専用裁定）
- Homebrew tap への .app 配布（cask 化は将来検討）
- 自動アップデート機構

## 実装者向け注記

### 現状コードの確認

```bash
cat .github/workflows/ci.yml
grep -n "release:" Makefile
ls scripts/
```

### 実装手順

1. Makefile 追記（既存ターゲットの意味変更は `test` のみ — コメントで理由を書く）
2. ci.yml の clippy/test を workspace 化 + 静的検査追記
3. release-gui.yml 新設（workflow_dispatch + release published）
4. README（EN/JA）・CHANGELOG・HOWTO-ADD-target・.gitignore
5. `make check` / `make test` / `make e2e` → PR → CI 緑確認
6. workflow_dispatch で release-gui.yml を手動発火し、artifact に .app.zip が載ることまで確認
   （本物の release への付帯は次回 release で）

### 落とし穴

- `cargo test --workspace` にすると web UI の Playwright 系 E2E が CI で走る —
  既存 ci.yml の rustdoc 対策手順を壊さないこと（あの工作は suite が自身のキャッシュを
  掃いた実害の対策。削除禁止）
- `softprops/action-gh-release@v2` は既定で release notes を生成しないが、
  **generate_release_notes: false を明示**（既存リリース文が書き換わる事故防止）
- `ditto` の zip でなく `zip` コマンドだと macOS リソースフォークが落ちて
  Gatekeeper が「壊れている」を言之出す。ditto を使う
- attestation は zip（subject）に対して付く。バイナリ単体に付けない
- Makefile の `test` 変更で nextest ターゲット（test-nextest）も `--workspace` に揃える
  （nextest が無い環境のフォールバック文言は現状維持）

## Definition of Done

- [ ] 全 BDD シナリオが検証されている（CI 実行・dispatch 実行の証跡を経過記録に残す）
- [ ] 受け入れ基準の全項目が消化されている
- [ ] タスクレビュー（spec 適合 + 品質）を通過している
- [ ] 統合コミットが PBI 単位で作成されている（`feat(ci): tauri gui release pipeline`）

## 経過記録

- 2026-12-04: 起票。GUI スライス 5/5。タグ起動ではなく release published 起動を採用
  （make release の gh release create と二重作成しないため）

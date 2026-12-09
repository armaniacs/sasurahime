# Code Scanning Alerts 対処 — Design (2026-12-09)

対象: https://github.com/armaniacs/sasurahime/security/code-scanning のopen 7件
（CodeQL、severityは全件 warning）。方針: 最小修正＋却下併用（案A）。

## §1 対象と方針

| # | アラート | 対応 | 変更先 |
|---|---------|------|--------|
| 1 | ci.yml権限未設定 (`actions/missing-workflow-permissions`) | `permissions: contents: read` をトップレベル追加 | `.github/workflows/ci.yml` |
| 6,7 | assert内のsecret展開 (`rust/cleartext-logging`, `tests/orphan_containers.rs:137,141`) | `{secret}` を除去、ダンプは残す | `tests/orphan_containers.rs` |
| 2-5 | test helperのpanic内パス (`rust/cleartext-logging`, `src/test_helpers.rs:143,145`, `tests/common/mod.rs:221,223`) | `used_in_tests` でdismiss（根拠記録） | GitHub API（コード不変） |

検証：PR作成→CI green（cache stepの警告有無も確認）→アラート再取得で0 openを確認。

## §2 ci.ymlの権限ブロック

`release-gui.yml` の前例に倣い、トップレベル（`concurrency` の直後、`jobs:` の前）に追加：

```yaml
# Least privilege: read-only by default (mirrors release-gui.yml).
# If the cache step ever needs more, CI will show it and we elevate
# that step only.
permissions:
  contents: read
```

根拠：CIのjobはcheckout→toolchain→cache→fmt/clippy/test/e2eのみで書き込み不要。
懸念のcache stepはCI実行で検証し、警告・失敗が出たらそのstepだけに
`actions: write` を付与する方針に切り替える（設計変更として記録）。

## §3 assertメッセージのsecret展開除去

`tests/orphan_containers.rs` の2箇所：

```rust
// before
"stdout leaked {secret}:\n{stdout}"
"stderr or log leaked {secret}:\n{stderr}"
// after
"stdout leaked a forbidden test-secret value:\n{stdout}"
"stderr or log leaked a forbidden test-secret value:\n{stderr}"
```

線引き：除去するのは期待値定数の展開のみ。`{stdout}`/`{stderr}` ダンプは
診断に必須のため残す（失敗時に限り秘密値を含みうる点は受容し、記録する）。
`src/installed_apps.rs` 側は定数展開がなく対象外。
完全なredact（ダンプのスクラブ）は過剰と判断し今回はやらない。将来本物の
秘密を扱うテストが出たら再検討する。

## §4 #2〜#5のdismiss手続き

コード不変。GitHub APIで `used_in_tests` として却下する：

```
POST /repos/armaniacs/sasurahime/code-scanning/alerts/{2,3,4,5}/dismissals
  dismissed_reason: "used_in_tests"
  dismissed_comment: "Test-only helper (src/test_helpers is #[cfg(test)]-gated;
  tests/common is its documented copy for integration tests). The flagged
  values are tempdir paths, not secrets — CodeQL taint labels (uuid/secret)
  are heuristic noise. Panic messages keep paths for debuggability."
```

根拠の3点セット：`src/test_helpers` は `#[cfg(test)]` で本番バイナリに
含まれない（`src/lib.rs:41`）；`tests/common` の複製は意図的でコメントに明記；
書き込まれるのはtempdirパスであり秘密情報ではない。
実行後にアラート再取得で7件とも open 以外を確認する。再検出時は
CodeQL設定側の見直しを別PBI化する。

## §5 検証と全体の流れ

1. 実装（1ブランチ `fix/code-scanning-alerts` に集約）
2. 検証：PR→CI green（cache stepの警告有無をログ確認）→アラート再取得で0 open
3. マージはCI green後、`--merge`（リポジトリ規約）
4. spec docにdismiss理由文を残す（将来の再発時の判断材料。本書がそれ）

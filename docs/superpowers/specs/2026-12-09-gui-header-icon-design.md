# GUI/Web ヘッダーアイコン追加 — Design (2026-12-09)

ビジュアルコンパニオンでB案（28px・角丸22%）を選定済み。クリック記録あり（`b28`）。

## §1 適用箇所と仕様

- GUIヘッダー（`gui/dist/index.html`）: タイトル横に `<img width=28 height=28 style="border-radius:22%" alt="さすらひめ アプリアイコン">`
- Webヘッダー（`src/web/assets/index.html` のtopbar）: 同仕様で追加
- ファビコン（Web）: 同一アイコンを `<link rel="icon">` に
- About: 対応不要（macOSネイティブダイアログはバンドルicnsをそのまま出す）

## §2 素材パイプライン

制約：両フロントエンドとも zero-build（npm不要、成果物はリポジトリにコミット）。
Tauri の frontendDist は `gui/dist` 配下しか配信できず、Web UI も
`src/web/assets/` 配下に置く必要がある（外部パス参照不可）。

- 置き場所：`gui/dist/icon.png`（現行 `gui/src-tauri/icons/icon.png` 11.3KB のコピー。TauriはfrontendDist配下の静的ファイルをそのまま配信する）。Web UI側は配信層が `include_str!`（UTF-8文字列）専用のためバイナリ配置は不可。代わりに `src/web/assets/index.html` 内に base64 data URI でインライン化する（ヘッダーimg＋favicon linkの2箇所。パイプライン改修は invasive なので見送り）
- 生成手順：`scripts/generate-icon.py` の出力物一覧コメントに header/favicon 用コピーを追記し、将来の作り直し時の再コピー手順を残す。新規スクリプトは作らない
- 表示サイズはHTML側の `width`/`height` で制御。1024px→28pxのブラウザ縮小の鮮明度は実機目視で検証する
- 角丸はCSS `border-radius: 22%`（実機で違和感があれば調整）

## §3 検証計画

- `node --check`（両フロントエンドのJS。HTML/CSS変更は目視）
- `./scripts/e2e-gui.sh`（GUIゲート全通。ヘッダー追加が既存pinを割らないこと）
- Web UI側の既存テスト（`cargo test --test web` 等、assets変更の影響確認）
- 実機目視：Tauriアプリのヘッダー28px表示、ブラウザタブのファビコン表示、Webヘッダー表示。確認結果をPBI記録に残す
- a11y：`alt` 必須（空にしない）。既存の日本語UI文言に合わせる

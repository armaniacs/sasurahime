# PBI: detect失敗理由の保持seam追加

## 優先度・順位・RICE・根拠・依存

- 種別: refactor / 規模: M
- 順位: 2位 / RICE: 2.13 (R4/I2/C0.8/E3)
- 根拠: agent契約の `Unavailable` 処理と直結。自力切り分け不能は実害級だが、保持形式（field追加か並列channelか）に設計判断が残る
- 依存: なし（C2が本PBIに依存）

## ユーザーストーリー
外部AIエージェントの開発者として、`scan --json` の `unavailable` 行に理由がほしい、なぜなら権限不足・tool不在・parse失敗で対処（sudo案内・tool導入促進・バグ報告）が変わるから

## 背景

- `Cleaner::detect() -> ScanResult` はinfallible（`src/cleaner.rs:517`）
- `ScanResult` のフィールドは name/status/primary_target のみ（`src/cleaner.rs:104-111`）。失敗の「なぜ」は保持されない
- brewのparse失敗注記（`src/cleaners/brew.rs:108,128` のeprintln）等はログに流れるだけで、`build_scan_json_document`（`src/scanner.rs:399`）の行に理由は載らない
- 緩和済みの範囲: doctorのFDA診断、scanの保護パス注記。未カバー: cleaner固有のコマンド失敗・parse失敗
- 先行例: `primary_target: Option<String>`＋`with_target` ビルダ（`src/cleaner.rs:113-128`）と同型で `reason: Option<String>`＋`with_reason` を足すのが最小 ripple（`ScanResult::new` の全呼び出しは不変）

## BDD受け入れシナリオ

```gherkin
Scenario: 計測不能の理由が保持される
  Given 外部コマンドの失敗で計測不能になったクリーナーがある
  When scanが実行される
  Then 結果に理由が保持され、ステータスは従来どおりUnavailableのままである

Scenario: 理由のない行は従来どおり
  Given 理由を付けない従来の検出パス
  When scanが実行される
  Then reasonは空で、既存の全テスト・golden出力に差分がない
```

## 受け入れ基準

- [x] `ScanResult` に理由保持の手段があること（`reason: Option<String>`＋`with_reason` ビルダを既定案とする。並列channelを選ぶ場合は理由をPBIに記録すること）
- [x] 既存の `ScanResult::new(...)` 呼び出しがすべて無変更でコンパイルできること
- [x] 代表2箇所のproducer（例: brewのparse失敗、`mise ls` 失敗時fail-closed）が理由を付けて返すこと
- [x] 理由なしパスはバイト同一であること（既存テスト・golden全green）
- [x] clippyがクリーンであること

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- なし（seam追加のみ。露出はC2）

### 統合テスト
- producer 2箇所の失敗パスを模してreason付きUnavailableになることを確認

### 単体テスト
- `with_reason` ビルダのroundtrip、`new()` はreason空のまま
- 既存のUnavailable系テストが全件 green（アサーション不変）

## 見積もり
3ストーリーポイント

## 技術的考慮事項
- 依存関係: なし
- `ScanResult` がClone/比較される箇所への影響を確認（`PartialEq` 導出の有無に注意）
- scan --json のシリアライズ経路が手動マッピングか確認し、C2まで出力に含めないこと

## 実装者向け注記

### 現状コードの確認
```bash
grep -n "pub struct ScanResult" -A 10 src/cleaner.rs
grep -rn "ScanResult::new" src/ --include="*.rs" | wc -l
```

### 実装手順
1. `reason` field＋`with_reason` ビルダを追加する（`with_target` に倣う）
2. 代表2箇所のproducerに理由付けする
3. 単体テストを書いてから実装する（TDD）
4. フルlib＋clippy＋fmt を通す

### 落とし穴
- `#[derive(PartialEq)]` されている場合、reason付きと空の比較に注意（テスト fixture は `new()` のまま＝空のはず）
- JSON出力には含めない（C2の仕事）。含めるとgoldenが割れる

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする
- [x] テストカバレッジが基準を満たす
- [x] コードレビュー完了
- [x] リファクタリング完了（グリーン後）
- [x] ドキュメント更新済み（seamのdocコメント）

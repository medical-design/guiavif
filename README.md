# avifq — 品質保証つき AVIF/WebP 変換ツール

PNG / JPEG を、**見た目の品質を数値で保証しながら**できるだけ小さい AVIF に変換するツールです。
知覚品質メトリック [SSIMULACRA2](https://github.com/cloudinary/ssimulacra2) のスコアが目標値
(デフォルト 85)以上になる最小の品質設定を自動で探索し、さらに WebP lossless とサイズを
比較して小さい方を出力します。

- **avifq** — CLI 版(Windows / macOS)。AI エージェントやスクリプトから使いやすい `--json` 出力つき
- **avifq-gui** — GUI 版(Windows / macOS)。ウィンドウに画像をドロップするだけ

## 仕組み

```
入力 PNG/JPEG
   │
   ├─ WebP lossless を生成(libwebp、サイズ比較用)
   │
   └─ avifenc の品質値 q を多分割探索
        未確定区間に k 点を等間隔配置し、各点の試行
        (エンコード → デコード → SSIMULACRA2 スコア計算)を「並列」実行(1 波)
        → 1 波ごとに区間が 1/(k+1) に縮小、「スコア ≥ 目標」を満たす最小の q を発見
        (k=1 なら従来の二分探索: 逐次 7 回 / k=4 なら 3 波で完了)
   │
   └─ AVIF と WebP lossless の小さい方を採用して書き出し
```

並列化の設計メモ: aom のエンコードは 1MP 程度の静止画では 12 スレッド前後で飽和する
(実測 0.53MP: `-j 6` 1.49 秒 / `-j 24` 1.46 秒)ため、「全コア × 1 本」の逐次実行より
「少コア × k 本」の同時実行が実効効率で勝ります。総エンコード回数は増える
トレードオフ(k=4 で約 7 → 11 回)ですが、壁時計時間は大きく縮みます。

- SSIMULACRA2 の目安: **90+** ほぼ見分けがつかない / **70+** 高品質 / **50** 中品質
- スコア計算・WebP 生成はライブラリとしてバイナリに直接リンク(外部プロセスなし)
- AVIF エンコードのみ、品質面で最良の公式 libavif(aom)の `avifenc` を利用

## 使い方

### CLI

```console
$ avifq image.png
$ avifq *.jpg --target 90            # 目標スコアを 90 に
$ avifq image.png --no-webp          # WebP 比較を無効化(常に AVIF)
$ avifq image.png --json --quiet     # 結果を JSON Lines で取得(AI・スクリプト向け)
$ avifq *.png --jobs 4               # 4 ファイル並列で処理(0 = 自動)
$ avifq big.png --search-jobs 4      # 品質探索を 4 点同時プローブ(0 = 自動、1 = 逐次二分探索)
```

並列化は 2 段階あり、どちらもスレッド予算(コア数)を自動配分します:

- **ファイル並列** `--jobs`(自動: コア数の 1/4、最大 8)— 複数ファイルを同時に処理。
  ログには `[ファイル名]` プレフィックスが付きます
- **探索並列** `--search-jobs`(自動: 1 ファイルあたりのスレッド予算 ÷ 6、最大 4)—
  1 ファイル内の品質探索を複数 q の同時プローブで実施。ファイル並列で予算が
  少ない場合は自動的に逐次二分探索へフォールバックします

JSON 出力例(1 ファイル 1 行):

```json
{"input":"image.png","output":"image.avif","format":"avif","quality":55,"score":85.37,
 "target":85.0,"target_met":true,"input_size":7712,"avif_size":3227,"webp_size":4224,
 "output_size":3227,"trials":[...],"elapsed_ms":3412}
```

終了コード: `0` = 全ファイル成功 / `1` = エラーあり / `2` = 目標スコア未達あり(q=100 を採用)

進捗ログは標準エラーに出るため、`--json` の標準出力と混ざりません。

### GUI

`avifq-gui` を起動して PNG / JPEG をドロップするだけ。出力は入力と同じフォルダに書き出されます。
目標スコア・同時処理数・WebP 比較・最前面固定はウィンドウ上部で変更でき、終了時に自動保存されます。
複数ファイルをまとめてドロップすると「同時処理数」までファイル単位で並列処理されます。

## 必要なもの(avifenc / avifdec)

AVIF エンコーダのみ外部ツールです。次の順で探索されます:

1. 環境変数 `AVIFQ_AVIFENC` / `AVIFQ_AVIFDEC`
2. 実行ファイルと同じ場所の `tools/`(旧配置の `avif/` も可)、または直下
3. カレントディレクトリの `tools/` / `avif/`
4. PATH

- **Windows**: [libavif の GitHub Releases](https://github.com/AOMediaCodec/libavif/releases) から
  公式バイナリを取得し `tools/` に配置(本リポジトリの配布物には同梱)
- **macOS**: `brew install libavif`

## ビルド

[Rust](https://rustup.rs/) が必要です(1.85 以降推奨)。

```console
# Windows(要 Visual Studio Build Tools)
$ cargo build --release
# → target/release/avifq.exe, avifq-gui.exe

# macOS
$ brew install libavif        # avifenc / avifdec
$ cargo build --release
# → target/release/avifq, avifq-gui
```

## 外部ソフトウェアの出典・ライセンス

[THIRD_PARTY.md](THIRD_PARTY.md) を参照してください。

## 履歴

初代は C++/Win32 で書かれた Windows 専用 GUI(`guiavif.exe`)で、SSIMULACRA2 計測(as2c)や
WebP 生成(cwebp)も外部 exe に依存していました。v2.0 で Rust に書き直し、
外部依存を avifenc / avifdec のみに削減、CLI と macOS 対応を追加しました。
旧ソースは git 履歴(初回コミット)に残っています。

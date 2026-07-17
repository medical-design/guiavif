# サードパーティソフトウェア一覧

本プロジェクトが利用している外部ソフトウェアの出典・バージョン・ライセンスの一覧。
ブログ等での紹介時・再配布時はこのファイルを参照すること。

## 外部ツール(サブプロセスとして実行)

AVIF のエンコード/デコードのみ、品質面で最良の公式 libavif(aom)を外部プロセスとして利用する。

| ツール | バージョン | 出典 | ライセンス |
|---|---|---|---|
| avifenc / avifdec | 1.4.1 | [AOMediaCodec/libavif](https://github.com/AOMediaCodec/libavif) の [GitHub Releases](https://github.com/AOMediaCodec/libavif/releases) 公式 Windows バイナリ | BSD 2-Clause |

- 同バイナリに静的リンクされている主要コーデック: aom 3.13.2(BSD 2-Clause + AOM Patent License 1.0)、dav1d 1.5.3(BSD 2-Clause)、libyuv 1922(BSD 3-Clause)
- Windows では `tools/` に同梱。macOS / Linux では `brew install libavif` 等で導入し PATH から解決される
- バージョン確認: `avifenc --version`

## 静的リンクしている主要ライブラリ(Rust クレート)

| ライブラリ | バージョン | 出典 | ライセンス | 用途 |
|---|---|---|---|---|
| ssimulacra2 | 0.5.1 | [rust-av/ssimulacra2](https://github.com/rust-av/ssimulacra2) | BSD 2-Clause | 品質スコア(SSIMULACRA2)計算 |
| libwebp(libwebp-sys 0.9.6 / webp 0.3.1 経由) | — | [Google libwebp](https://chromium.googlesource.com/webm/libwebp) | BSD 3-Clause(ラッパーは MIT) | WebP lossless エンコード |
| image | 0.25.10 | [image-rs/image](https://github.com/image-rs/image) | MIT OR Apache-2.0 | PNG / JPEG デコード |
| eframe / egui | 0.35.0 | [emilk/egui](https://github.com/emilk/egui) | MIT OR Apache-2.0 | GUI フレームワーク |
| clap | 4.6.2 | [clap-rs/clap](https://github.com/clap-rs/clap) | MIT OR Apache-2.0 | CLI 引数パース |

その他の間接依存クレートは `cargo tree` / `cargo license` で確認できる。

## 旧バージョン(C++/Win32 版)で使用していたもの

現行の Rust 版では以下の外部 exe は不要になった(履歴として記録)。

| ツール | バージョン | 出典 | ライセンス | 置き換え先 |
|---|---|---|---|---|
| as2c(SSIMULACRA2 CLI) | 0.1.3 | [BuyMyMojo/another_ssimulacra2_cli](https://github.com/BuyMyMojo/another_ssimulacra2_cli)(2024-12 アーカイブ済み) | BSD 2-Clause | ssimulacra2 クレートを直接リンク |
| cwebp | 1.6.0 | [Google libwebp 公式配布](https://developers.google.com/speed/webp/download) | BSD 3-Clause | libwebp を静的リンク |
| avifgainmaputil | 1.4.1 | libavif 公式バイナリ同梱 | BSD 2-Clause | 未使用のため削除 |

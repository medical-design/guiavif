//! avifq-core: AVIF変換パイプラインの共通ロジック
//!
//! - `tools`   : 外部ツール(avifenc/avifdec)のパス解決と実行
//! - `metric`  : SSIMULACRA2 による品質スコア計算(in-process)
//! - `pipeline`: 品質二分探索と WebP lossless サイズ比較

pub mod metric;
pub mod pipeline;
pub mod tools;

// GUI などの利用側が画像デコーダのバージョンを別途揃えなくて済むよう再公開
pub use image;

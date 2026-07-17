//! 2 画像間の SSIMULACRA2 スコアを表示する開発用ユーティリティ。
//!
//! 使い方: avifq-score <元画像> <比較画像>
//! ベンチマークや記事執筆時の計測用。変換パイプラインとは独立。

use avifq_core::metric::{ssimulacra2_score, RgbFrame};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let [_, src, dst] = args.as_slice() else {
        eprintln!("使い方: avifq-score <元画像> <比較画像>");
        std::process::exit(2);
    };
    let a = RgbFrame::from_image(&image::open(src)?);
    let b = RgbFrame::from_image(&image::open(dst)?);
    println!("{:.4}", ssimulacra2_score(&a, &b)?);
    Ok(())
}

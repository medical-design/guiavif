//! SSIMULACRA2 による品質スコア計算。
//!
//! 旧バージョンでは外部 exe(as2c)にファイルパスを渡してスコアを得ていたが、
//! as2c の実体である rust-av/ssimulacra2 クレートを直接リンクすることで、
//! サブプロセス起動・一時ファイル・出力パースをすべて排除した。
//!
//! 色空間は as2c のデフォルトと同じ sRGB transfer + BT.709 primaries。

use image::DynamicImage;
use ssimulacra2::{compute_frame_ssimulacra2, ColorPrimaries, Rgb, TransferCharacteristic};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MetricError {
    #[error("画像サイズが一致しません ({src_w}x{src_h} と {dst_w}x{dst_h})")]
    SizeMismatch {
        src_w: usize,
        src_h: usize,
        dst_w: usize,
        dst_h: usize,
    },

    #[error("スコア計算用フレームの構築に失敗しました")]
    Creation,

    // 8x8 未満の画像などはメトリック側の制約で計算できない
    #[error("SSIMULACRA2 の計算に失敗しました: {0}")]
    Compute(#[from] ssimulacra2::Ssimulacra2Error),
}

/// スコア計算用の f32 RGB フレーム(sRGB、アルファは無視)
pub struct RgbFrame {
    data: Vec<[f32; 3]>,
    width: usize,
    height: usize,
}

impl RgbFrame {
    pub fn from_image(img: &DynamicImage) -> Self {
        let rgb = img.to_rgb32f();
        let (width, height) = (rgb.width() as usize, rgb.height() as usize);
        let data = rgb.pixels().map(|p| p.0).collect();
        Self {
            data,
            width,
            height,
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    fn to_rgb(&self) -> Result<Rgb, MetricError> {
        Rgb::new(
            self.data.clone(),
            self.width,
            self.height,
            TransferCharacteristic::SRGB,
            ColorPrimaries::BT709,
        )
        .map_err(|_| MetricError::Creation)
    }
}

/// SSIMULACRA2 スコアを計算する。
///
/// 目安: 90+ = ほぼ見分けがつかない / 70+ = 高品質 / 50 = 中品質。
/// 本プロジェクトのデフォルト目標は 85。
pub fn ssimulacra2_score(source: &RgbFrame, distorted: &RgbFrame) -> Result<f64, MetricError> {
    if source.width != distorted.width || source.height != distorted.height {
        return Err(MetricError::SizeMismatch {
            src_w: source.width,
            src_h: source.height,
            dst_w: distorted.width,
            dst_h: distorted.height,
        });
    }
    Ok(compute_frame_ssimulacra2(
        source.to_rgb()?,
        distorted.to_rgb()?,
    )?)
}

//! 変換パイプライン本体。
//!
//! 1. 元画像(PNG/JPEG)を読み込む
//! 2. (有効時)WebP lossless をライブラリ(libwebp)で生成しサイズ比較の対抗馬にする
//! 3. avifenc の品質値 q を二分探索し、SSIMULACRA2 スコアが目標以上になる最小の q を求める
//! 4. AVIF と WebP lossless の小さい方を入力と同じ場所に書き出す
//!
//! 旧バージョン(C++)は q=68 起点のステップ探索だったが、単純な二分探索
//! (最大 7 回の試行)に置き換え、目標を満たした試行結果のファイルを保持する
//! ことで最終的な再エンコードも不要にした。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde::Serialize;
use thiserror::Error;

use crate::metric::{ssimulacra2_score, MetricError, RgbFrame};
use crate::tools::{run, ToolError, Tools};

#[derive(Debug, Error)]
pub enum PipelineError {
    #[error("対応していない拡張子です(png / jpg / jpeg のみ): {0}")]
    Unsupported(PathBuf),

    #[error("画像の読み込みに失敗しました: {0}")]
    Decode(#[from] image::ImageError),

    #[error(transparent)]
    Tool(#[from] ToolError),

    #[error(transparent)]
    Metric(#[from] MetricError),

    #[error("入出力エラー: {0}")]
    Io(#[from] std::io::Error),

    #[error("WebP エンコードに失敗しました: {0}")]
    WebpEncode(String),
}

/// avifenc に渡す YUV フォーマット
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YuvMode {
    /// PNG → 444(劣化なしのクロマ)、JPEG → 420(元が 420 のことが多い)
    Auto,
    Y420,
    Y444,
}

#[derive(Debug, Clone)]
pub struct Options {
    /// 目標 SSIMULACRA2 スコア(これ以上になる最小品質を探す)
    pub target_score: f64,
    /// WebP lossless とサイズ比較し、小さい方を採用する
    pub webp_compare: bool,
    pub yuv: YuvMode,
    /// avifenc の -s(0-10、小さいほど高圧縮・低速)
    pub speed: u8,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            target_score: 85.0,
            webp_compare: true,
            yuv: YuvMode::Auto,
            speed: 3,
        }
    }
}

/// 最終的に採用したフォーマット
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Avif,
    Webp,
}

/// 品質探索の 1 試行(--json やブログ用の素材としてそのまま使える)
#[derive(Debug, Clone, Serialize)]
pub struct Trial {
    pub quality: u8,
    pub score: f64,
    pub size: u64,
}

/// 1 ファイル分の変換結果
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub input: PathBuf,
    pub output: PathBuf,
    pub format: OutputFormat,
    /// 採用した avifenc の -q 値
    pub quality: u8,
    /// 採用した AVIF の SSIMULACRA2 スコア
    pub score: f64,
    pub target: f64,
    /// q=100 でも目標に届かなかった場合のみ false(その場合 q=100 を採用)
    pub target_met: bool,
    pub input_size: u64,
    pub avif_size: u64,
    /// WebP 比較が有効だった場合のみ Some
    pub webp_size: Option<u64>,
    pub output_size: u64,
    pub trials: Vec<Trial>,
    pub elapsed_ms: u128,
}

/// 一時ファイル(スコープを抜けたら削除)
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// 一時ファイル名の衝突防止(同一プロセス内の連番 + プロセス ID)
fn temp_path(tag: &str) -> TempFile {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    TempFile(std::env::temp_dir().join(format!("avifq-{}-{n}-{tag}", std::process::id())))
}

fn kib(bytes: u64) -> u64 {
    bytes / 1024
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 1 ファイルを変換する。進捗は `log` コールバックへ流す(CLI は標準エラー、GUI はログ欄)。
pub fn process_file(
    input: &Path,
    tools: &Tools,
    opts: &Options,
    log: &dyn Fn(&str),
) -> Result<Report, PipelineError> {
    let started = Instant::now();

    let ext = input
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let is_jpeg = matches!(ext.as_str(), "jpg" | "jpeg");
    if !is_jpeg && ext != "png" {
        return Err(PipelineError::Unsupported(input.to_path_buf()));
    }

    let input_size = fs::metadata(input)?.len();
    log(&format!("--- 開始: {} ({} KB) ---", file_name(input), kib(input_size)));

    // 元画像(スコア計算の基準・WebP 生成の入力)
    let src_img = image::open(input)?;
    let src_frame = RgbFrame::from_image(&src_img);

    // WebP lossless(サイズ比較の対抗馬)。旧版は cwebp.exe だったが libwebp を直接リンク。
    let webp_data: Option<Vec<u8>> = if opts.webp_compare {
        let rgba = src_img.to_rgba8();
        let encoder = webp::Encoder::from_rgba(rgba.as_raw(), src_img.width(), src_img.height());
        let mem = encoder
            .encode_simple(true, 75.0)
            .map_err(|e| PipelineError::WebpEncode(format!("{e:?}")))?;
        log(&format!("WebP lossless: {} KB", kib(mem.len() as u64)));
        Some(mem.to_vec())
    } else {
        None
    };

    let yuv = match opts.yuv {
        YuvMode::Auto if is_jpeg => "420",
        YuvMode::Auto => "444",
        YuvMode::Y420 => "420",
        YuvMode::Y444 => "444",
    };

    let probe_avif = temp_path("probe.avif");
    let probe_png = temp_path("probe.png");
    let best_avif = temp_path("best.avif");

    // q を 1 回試す: AVIF エンコード → デコード → スコア計算
    let evaluate = |q: u8| -> Result<(f64, u64), PipelineError> {
        run(
            &tools.avifenc,
            [
                "-j".as_ref(),
                "all".as_ref(),
                "-s".as_ref(),
                opts.speed.to_string().as_ref(),
                "-q".as_ref(),
                q.to_string().as_ref(),
                "-y".as_ref(),
                yuv.as_ref(),
                input.as_os_str(),
                probe_avif.0.as_os_str(),
            ],
        )?;
        let size = fs::metadata(&probe_avif.0)?.len();

        let _ = fs::remove_file(&probe_png.0);
        run(
            &tools.avifdec,
            [probe_avif.0.as_os_str(), probe_png.0.as_os_str()],
        )?;
        let decoded = image::open(&probe_png.0)?;
        let score = ssimulacra2_score(&src_frame, &RgbFrame::from_image(&decoded))?;

        log(&format!("q={q:<3} -> スコア {score:6.2} ({} KB)", kib(size)));
        Ok((score, size))
    };

    // 二分探索: score(q) は q に対して単調増加とみなし、目標を満たす最小の q を求める
    let mut trials: Vec<Trial> = Vec::new();
    let mut best: Option<(u8, f64, u64)> = None;
    let mut last: (u8, f64, u64) = (0, 0.0, 0);
    let (mut lo, mut hi) = (0i32, 100i32);
    while lo <= hi {
        let mid = ((lo + hi) / 2) as u8;
        let (score, size) = evaluate(mid)?;
        trials.push(Trial { quality: mid, score, size });
        last = (mid, score, size);
        if score >= opts.target_score {
            // 目標を満たした試行のファイルを保持 → 最後の再エンコードが不要になる
            fs::copy(&probe_avif.0, &best_avif.0)?;
            best = Some((mid, score, size));
            hi = mid as i32 - 1;
        } else {
            lo = mid as i32 + 1;
        }
    }

    // 全滅時(q=100 でも目標未達)は最後の試行 = q=100 をベストエフォート採用。
    // 二分探索の性質上、全滅した場合の最終試行は必ず q=100 になる。
    let target_met = best.is_some();
    let ((quality, score, avif_size), avif_path) = match best {
        Some(b) => (b, &best_avif.0),
        None => {
            log(&format!(
                "q=100 でも目標 {:.1} に届きませんでした(q=100 を採用)",
                opts.target_score
            ));
            (last, &probe_avif.0)
        }
    };

    // AVIF vs WebP lossless: 小さい方を採用
    let webp_size = webp_data.as_ref().map(|d| d.len() as u64);
    let use_webp = webp_size.is_some_and(|w| w < avif_size);

    let (output, format, output_size) = if use_webp {
        let out = input.with_extension("webp");
        fs::write(&out, webp_data.as_deref().unwrap())?;
        log(&format!(
            "WebP lossless の勝ち ({} KB vs AVIF {} KB)",
            kib(webp_size.unwrap()),
            kib(avif_size)
        ));
        (out, OutputFormat::Webp, webp_size.unwrap())
    } else {
        let out = input.with_extension("avif");
        fs::copy(avif_path, &out)?;
        if let Some(w) = webp_size {
            log(&format!(
                "AVIF の勝ち ({} KB vs WebP {} KB)",
                kib(avif_size),
                kib(w)
            ));
        }
        (out, OutputFormat::Avif, avif_size)
    };

    let elapsed_ms = started.elapsed().as_millis();
    log(&format!(
        "完了: {} (q={quality}, スコア {score:.2}, {} KB → {} KB, {:.1} 秒)",
        file_name(&output),
        kib(input_size),
        kib(output_size),
        elapsed_ms as f64 / 1000.0
    ));

    Ok(Report {
        input: input.to_path_buf(),
        output,
        format,
        quality,
        score,
        target: opts.target_score,
        target_met,
        input_size,
        avif_size,
        webp_size,
        output_size,
        trials,
        elapsed_ms,
    })
}

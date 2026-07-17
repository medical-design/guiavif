//! 変換パイプライン本体。
//!
//! 1. 元画像(PNG/JPEG)を読み込む
//! 2. (有効時)WebP lossless をライブラリ(libwebp)で生成しサイズ比較の対抗馬にする
//! 3. avifenc の品質値 q を多分割探索し、SSIMULACRA2 スコアが目標以上になる最小の q を求める
//! 4. AVIF と WebP lossless の小さい方を入力と同じ場所に書き出す
//!
//! # 品質探索アルゴリズム(多分割探索)
//!
//! 「score(q) は q に対して単調増加」とみなし、目標を満たす最小の q を区間縮小で探す。
//! 未確定区間 (fail_max, pass_min) に k 点を等間隔に置き、各点の
//! エンコード → デコード → スコア計算を **並列に** 実行する(1 波)。
//! 波の結果で区間は 1/(k+1) に縮む。k=1 は従来の二分探索と同一(逐次 7 回)、
//! k=4 なら 3 波で完了する。
//!
//! 並列化の根拠(実測 24 論理コア環境):
//! - aom のエンコードは 1MP 程度の静止画では 12 スレッドで飽和する
//!   (0.53MP: -j 6 → 1.49 秒 / -j 24 → 1.46 秒)。少コア × k 本の同時実行は
//!   単発実行とほぼ同じ壁時計時間で k 点を測れる
//! - 大きい画像(2MP+)ではエンコードがスレッド数に応じて伸びるため
//!   利得は縮むが、スコア計算とエンコードが自然に重なる分の利得は残る
//! - スコア計算を波後にまとめて遅延実行する案は、エンコードとの重なりを
//!   失いかえって遅くなることが実測で判明したため採用していない
//!
//! 総エンコード回数は増える(k=4 で 7 → 約 11 回)トレードオフがあり、
//! k はスレッド予算(コア数 ÷ ファイル並列数)から自動決定される。
//!
//! 旧バージョン(C++)は q=68 起点のステップ探索・毎回全コアで逐次実行だった。
//! 目標を満たした試行結果のファイルは保持され、最終的な再エンコードも不要。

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
    /// avifenc の -j(None = all)。ファイル並列時はコア数を分け合う
    pub encoder_threads: Option<u32>,
    /// 品質探索の同時プローブ数(None = スレッド予算から自動決定)。
    /// 1 で従来の逐次二分探索。増やすと壁時計時間は縮むが総 CPU 仕事量は増える
    pub search_parallel: Option<usize>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            target_score: 85.0,
            webp_compare: true,
            yuv: YuvMode::Auto,
            speed: 3,
            encoder_threads: None,
            search_parallel: None,
        }
    }
}

/// 品質探索の同時プローブ数の自動決定。
///
/// 1 プローブ(avifenc + デコード + スコア計算)におよそ 6 スレッドを
/// 確保できる範囲で並列化する。予算 6 未満なら逐次二分探索に落ちる。
/// 上限 4 は「区間 101 を 3 波で狭められる」点と総仕事量増のバランス。
fn auto_search_parallel(thread_budget: u32) -> usize {
    (thread_budget / 6).clamp(1, 4) as usize
}

/// ファイル並列数の自動決定。
///
/// 1 ファイルの変換でも avifenc(-j)や SSIMULACRA2(rayon)が内部で
/// マルチスレッド動作するため、ファイル並列はコア数の 1/4 程度に抑え、
/// メモリ使用量(画像 1 枚ごとに f32 フレームを保持)も考慮して上限 8 とする。
pub fn auto_jobs() -> usize {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    (cores / 4).clamp(1, 8)
}

/// ファイル並列数 `jobs` に応じた avifenc 1 プロセスあたりのスレッド数
pub fn encoder_threads_for(jobs: usize) -> u32 {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    (cores / jobs.max(1)).max(1) as u32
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

    let best_avif = temp_path("best.avif");

    // スレッド予算(ファイル並列時は呼び出し側で分配済みの値が入る)
    let budget = opts.encoder_threads.unwrap_or_else(|| {
        std::thread::available_parallelism().map_or(4, |n| n.get()) as u32
    });
    // 探索の同時プローブ数と、1 プローブあたりの avifenc スレッド数
    let probes = opts
        .search_parallel
        .unwrap_or_else(|| auto_search_parallel(budget))
        .max(1);
    let per_probe_threads = (budget / probes as u32).max(1).to_string();
    let speed_str = opts.speed.to_string();

    if probes > 1 {
        log(&format!(
            "品質探索: {probes} 点同時プローブ(avifenc 各 {per_probe_threads} スレッド)"
        ));
    }

    // 1 プローブ = エンコード → デコード → スコア計算まで一括。
    // スコア計算をプローブスレッド内で行うことで、他プローブのエンコードと
    // 自然に重なり(パイプライン効果)、波バリアによる待ちを最小化する
    let evaluate = |q: u8| -> Result<(f64, u64, TempFile), PipelineError> {
        let avif = temp_path(&format!("q{q}.avif"));
        let png = temp_path(&format!("q{q}.png"));
        let q_str = q.to_string();
        run(
            &tools.avifenc,
            [
                "-j".as_ref(),
                per_probe_threads.as_ref(),
                "-s".as_ref(),
                speed_str.as_ref(),
                "-q".as_ref(),
                q_str.as_ref(),
                "-y".as_ref(),
                yuv.as_ref(),
                input.as_os_str(),
                avif.0.as_os_str(),
            ],
        )?;
        let size = fs::metadata(&avif.0)?.len();

        run(&tools.avifdec, [avif.0.as_os_str(), png.0.as_os_str()])?;
        let decoded = image::open(&png.0)?;
        let score = ssimulacra2_score(&src_frame, &RgbFrame::from_image(&decoded))?;
        Ok((score, size, avif))
    };

    // 多分割探索(モジュール先頭のコメントを参照)。probes=1 なら二分探索と同一
    let mut trials: Vec<Trial> = Vec::new();
    let mut fail_max: i32 = -1; // 目標未達が確定した最大の q
    let mut pass_min: i32 = 101; // 目標達成が確定した最小の q
    let mut best: Option<(u8, f64, u64)> = None;
    let mut fallback100: Option<(f64, u64, TempFile)> = None; // 全滅時に採用する q=100

    while pass_min - fail_max > 1 {
        let gap = pass_min - fail_max;
        let n = probes.min((gap - 1) as usize);
        // 開区間 (fail_max, pass_min) に n 点を等間隔配置(昇順)
        let points: Vec<u8> = (1..=n as i32)
            .map(|i| (fail_max + gap * i / (n as i32 + 1)) as u8)
            .collect();

        let mut results: Vec<(u8, Result<(f64, u64, TempFile), PipelineError>)> = if n == 1 {
            vec![(points[0], evaluate(points[0]))]
        } else {
            log(&format!("プローブ: q={points:?} を並列評価"));
            let evaluate = &evaluate;
            std::thread::scope(|s| {
                let handles: Vec<_> = points
                    .iter()
                    .map(|&q| s.spawn(move || (q, evaluate(q))))
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("探索プローブのスレッドが panic しました"))
                    .collect()
            })
        };
        results.sort_by_key(|(q, _)| *q);

        for (q, res) in results {
            let (score, size, tmp) = res?;
            log(&format!("q={q:<3} -> スコア {score:6.2} ({} KB)", kib(size)));
            trials.push(Trial { quality: q, score, size });

            if score >= opts.target_score {
                pass_min = pass_min.min(q as i32);
                if best.is_none_or(|(bq, _, _)| q < bq) {
                    // 最小の合格 q の成果物を保持 → 最後の再エンコードが不要になる
                    fs::rename(&tmp.0, &best_avif.0)?;
                    best = Some((q, score, size));
                }
            } else {
                fail_max = fail_max.max(q as i32);
                if q == 100 {
                    fallback100 = Some((score, size, tmp));
                }
            }
        }
    }

    // 全滅時(q=100 でも目標未達)は q=100 をベストエフォート採用。
    // 探索の性質上、全滅した場合は必ず q=100 が評価されている
    let target_met = best.is_some();
    let (quality, score, avif_size) = match best {
        Some(b) => b,
        None => {
            log(&format!(
                "q=100 でも目標 {:.1} に届きませんでした(q=100 を採用)",
                opts.target_score
            ));
            let (s, sz, tmp) = fallback100.expect("q=100 は評価済みのはず");
            fs::rename(&tmp.0, &best_avif.0)?;
            (100u8, s, sz)
        }
    };
    let avif_path = &best_avif.0;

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

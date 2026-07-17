//! avifq: 品質スコア(SSIMULACRA2)を保証しつつ最小サイズの AVIF/WebP を生成する CLI。
//!
//! AI エージェントやスクリプトからの利用を想定し、`--json` で結果を
//! JSON Lines(1 ファイル 1 行)として標準出力へ書き出す。進捗ログは
//! 標準エラーに出すため、JSON とログが混ざることはない。
//!
//! 複数ファイルは `--jobs` に応じてファイル単位で並列処理される。
//! 並列時は avifenc のスレッド数(-j)をコア数 ÷ 並列数に配分する。
//!
//! 終了コード: 0 = 全ファイル成功 / 1 = エラーあり / 2 = 目標スコア未達あり

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use avifq_core::pipeline::{self, Options, YuvMode};
use avifq_core::tools::Tools;
use clap::{Parser, ValueEnum};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum YuvArg {
    /// PNG → 444、JPEG → 420
    Auto,
    /// 4:2:0(クロマ間引き。写真向け)
    Y420,
    /// 4:4:4(クロマ維持。図版・スクリーンショット向け)
    Y444,
}

impl From<YuvArg> for YuvMode {
    fn from(v: YuvArg) -> Self {
        match v {
            YuvArg::Auto => YuvMode::Auto,
            YuvArg::Y420 => YuvMode::Y420,
            YuvArg::Y444 => YuvMode::Y444,
        }
    }
}

/// SSIMULACRA2 スコアを保証しつつ最小サイズの AVIF/WebP を生成する
#[derive(Parser)]
#[command(name = "avifq", version, about)]
struct Args {
    /// 入力画像(PNG / JPEG)。複数指定可
    #[arg(required = true)]
    inputs: Vec<PathBuf>,

    /// 目標 SSIMULACRA2 スコア(90+ ≒ ほぼ見分けがつかない)
    #[arg(short, long, default_value_t = 85.0)]
    target: f64,

    /// WebP lossless とのサイズ比較を行わず、常に AVIF を出力する
    #[arg(long)]
    no_webp: bool,

    /// avifenc に渡す YUV フォーマット
    #[arg(long, value_enum, default_value_t = YuvArg::Auto)]
    yuv: YuvArg,

    /// avifenc の speed(0-10、小さいほど高圧縮・低速)
    #[arg(long, default_value_t = 3)]
    speed: u8,

    /// 同時に処理するファイル数(0 = 自動: コア数の 1/4、最大 8)
    #[arg(short, long, default_value_t = 0)]
    jobs: usize,

    /// 品質探索の同時プローブ数(0 = 自動)。1 で逐次二分探索。
    /// 増やすと 1 ファイルの変換が速くなるが総 CPU 仕事量は増える
    #[arg(long, default_value_t = 0)]
    search_jobs: usize,

    /// 結果を JSON Lines で標準出力へ(AI・スクリプト向け)
    #[arg(long)]
    json: bool,

    /// 進捗ログを表示しない
    #[arg(short, long)]
    quiet: bool,
}

fn main() -> ExitCode {
    let args = Args::parse();

    let tools = match Tools::discover() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("エラー: {e}");
            return ExitCode::from(1);
        }
    };

    // 並列数の決定: 指定 0 は自動。ファイル数より多くは意味がない
    let jobs = if args.jobs == 0 {
        pipeline::auto_jobs()
    } else {
        args.jobs
    }
    .min(args.inputs.len().max(1));

    let opts = Options {
        target_score: args.target,
        webp_compare: !args.no_webp,
        yuv: args.yuv.into(),
        speed: args.speed,
        // 並列時はコア数を分け合う。単独実行なら avifenc に全コアを渡す
        encoder_threads: (jobs > 1).then(|| pipeline::encoder_threads_for(jobs)),
        search_parallel: (args.search_jobs > 0).then_some(args.search_jobs),
    };

    let had_error = AtomicBool::new(false);
    let target_missed = AtomicBool::new(false);

    // 1 ファイル分の処理。並列時はログに [ファイル名] プレフィックスを付ける
    let handle_one = |input: &PathBuf| {
        let prefix = (jobs > 1)
            .then(|| Path::new(input).file_name().map(|n| n.to_string_lossy().into_owned()))
            .flatten();
        let log = |msg: &str| {
            if !args.quiet {
                match &prefix {
                    Some(p) => eprintln!("[{p}] {msg}"),
                    None => eprintln!("{msg}"),
                }
            }
        };
        match pipeline::process_file(input, &tools, &opts, &log) {
            Ok(report) => {
                if !report.target_met {
                    target_missed.store(true, Ordering::Relaxed);
                }
                if args.json {
                    // JSON Lines: 1 ファイル 1 行。println! は行単位でアトミック
                    println!("{}", serde_json::to_string(&report).unwrap());
                }
            }
            Err(e) => {
                had_error.store(true, Ordering::Relaxed);
                eprintln!("エラー ({}): {e}", input.display());
                if args.json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "input": input,
                            "error": e.to_string(),
                        })
                    );
                }
            }
        }
    };

    if jobs <= 1 {
        args.inputs.iter().for_each(handle_one);
    } else {
        // ワークスチール式の簡易プール: 各ワーカーが次のインデックスを取り合う
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..jobs {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(input) = args.inputs.get(i) else {
                        break;
                    };
                    handle_one(input);
                });
            }
        });
    }

    if had_error.load(Ordering::Relaxed) {
        ExitCode::from(1)
    } else if target_missed.load(Ordering::Relaxed) {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    }
}

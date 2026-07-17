//! avifq: 品質スコア(SSIMULACRA2)を保証しつつ最小サイズの AVIF/WebP を生成する CLI。
//!
//! AI エージェントやスクリプトからの利用を想定し、`--json` で結果を
//! JSON Lines(1 ファイル 1 行)として標準出力へ書き出す。進捗ログは
//! 標準エラーに出すため、JSON とログが混ざることはない。
//!
//! 終了コード: 0 = 全ファイル成功 / 1 = エラーあり / 2 = 目標スコア未達あり

use std::path::PathBuf;
use std::process::ExitCode;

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

    let opts = Options {
        target_score: args.target,
        webp_compare: !args.no_webp,
        yuv: args.yuv.into(),
        speed: args.speed,
    };

    let quiet = args.quiet;
    let log = move |msg: &str| {
        if !quiet {
            eprintln!("{msg}");
        }
    };

    let mut had_error = false;
    let mut target_missed = false;

    for input in &args.inputs {
        match pipeline::process_file(input, &tools, &opts, &log) {
            Ok(report) => {
                if !report.target_met {
                    target_missed = true;
                }
                if args.json {
                    // JSON Lines: 1 ファイル 1 行。パース失敗はバグなので unwrap でよい。
                    println!("{}", serde_json::to_string(&report).unwrap());
                }
            }
            Err(e) => {
                had_error = true;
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
    }

    if had_error {
        ExitCode::from(1)
    } else if target_missed {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    }
}

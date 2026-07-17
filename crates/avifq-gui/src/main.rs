//! avifq-gui: ドラッグ&ドロップで AVIF/WebP 変換する GUI(Windows / macOS 対応)。
//!
//! 旧バージョンは Win32 API 直書きだったが、egui/eframe に置き換えて
//! クロスプラットフォーム化した。変換ロジックはすべて avifq-core にあり、
//! CLI(avifq)と完全に同じ挙動になる。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use avifq_core::pipeline::{self, Options, YuvMode};
use avifq_core::tools::Tools;
use eframe::egui;

const MAX_LOG_LINES: usize = 500;

fn main() -> eframe::Result {
    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([440.0, 540.0])
        .with_min_inner_size([360.0, 360.0])
        .with_icon(load_window_icon())
        .with_drag_and_drop(true);

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "avifq",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}

/// タスクバー・タイトルバー用のウィンドウアイコン
fn load_window_icon() -> egui::IconData {
    let png = include_bytes!("../assets/app_icon.png");
    match avifq_core::image::load_from_memory(png) {
        Ok(img) => {
            let rgba = img.to_rgba8();
            let (width, height) = (rgba.width(), rgba.height());
            egui::IconData {
                rgba: rgba.into_raw(),
                width,
                height,
            }
        }
        Err(_) => egui::IconData::default(),
    }
}

/// 日本語が豆腐にならないよう、OS 標準の CJK フォントを追加する
fn install_japanese_fonts(ctx: &egui::Context) {
    let candidates: &[&str] = if cfg!(windows) {
        &[
            "C:/Windows/Fonts/meiryo.ttc",
            "C:/Windows/Fonts/YuGothM.ttc",
            "C:/Windows/Fonts/msgothic.ttc",
        ]
    } else if cfg!(target_os = "macos") {
        &[
            "/System/Library/Fonts/ヒラギノ角ゴシック W4.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "/System/Library/Fonts/Supplemental/ヒラギノ角ゴ ProN W3.ttc",
        ]
    } else {
        &[
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        ]
    };

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "jp".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts
                    .families
                    .entry(family)
                    .or_default()
                    .push("jp".to_owned());
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
    // 見つからなければ英数字のみの標準フォントのまま(ログは読める)
}

/// 永続化する設定(eframe のストレージ経由で保存・復元)
#[derive(serde::Serialize, serde::Deserialize)]
struct Settings {
    target_score: f64,
    webp_compare: bool,
    always_on_top: bool,
    /// 同時に処理するファイル数(過去の設定に無い場合は自動値)
    #[serde(default = "pipeline::auto_jobs")]
    parallel_jobs: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            target_score: 85.0,
            webp_compare: true,
            always_on_top: false,
            parallel_jobs: pipeline::auto_jobs(),
        }
    }
}

/// ワーカーへ渡すジョブ(ドロップ時点の設定のスナップショットを持つ)
struct Job {
    path: PathBuf,
    options: Options,
    /// 並列時のログ用プレフィックス(ファイル名)
    label: Option<String>,
}

/// ジョブキュー + 稼働中ワーカー数(1 つのロックで一貫管理し競合を防ぐ)
#[derive(Default)]
struct QueueState {
    jobs: VecDeque<Job>,
    active_workers: usize,
}

/// ワーカーが必要とする共有物一式
struct WorkerCtx {
    queue: Mutex<QueueState>,
    logs: Arc<Mutex<Vec<String>>>,
    pending: Arc<AtomicUsize>,
    tools: Tools,
    egui_ctx: egui::Context,
}

struct App {
    settings: Settings,
    logs: Arc<Mutex<Vec<String>>>,
    /// キュー内 + 処理中のファイル数(0 なら待機中)
    pending: Arc<AtomicUsize>,
    /// ツール解決に成功した場合のみ Some(失敗時はログに理由を表示済み)
    worker_ctx: Option<Arc<WorkerCtx>>,
    applied_on_top: Option<bool>,
}

/// ワーカースレッド本体: キューが空になるまでジョブを取り続け、空になったら退出
fn worker_loop(ctx: Arc<WorkerCtx>) {
    loop {
        let job = {
            let mut st = ctx.queue.lock().unwrap();
            match st.jobs.pop_front() {
                Some(j) => j,
                None => {
                    st.active_workers -= 1;
                    return;
                }
            }
        };

        let log = |msg: &str| {
            let mut lines = ctx.logs.lock().unwrap();
            let line = match &job.label {
                Some(l) => format!("[{l}] {msg}"),
                None => msg.to_owned(),
            };
            lines.push(line);
            let len = lines.len();
            if len > MAX_LOG_LINES {
                lines.drain(0..len - MAX_LOG_LINES);
            }
            ctx.egui_ctx.request_repaint();
        };

        if let Err(e) = pipeline::process_file(&job.path, &ctx.tools, &job.options, &log) {
            log(&format!("エラー ({}): {e}", job.path.display()));
        }

        ctx.pending.fetch_sub(1, Ordering::Relaxed);
        ctx.egui_ctx.request_repaint();
    }
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_japanese_fonts(&cc.egui_ctx);

        let settings: Settings = cc
            .storage
            .and_then(|s| eframe::get_value(s, "settings"))
            .unwrap_or_default();

        let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let pending = Arc::new(AtomicUsize::new(0));
        let tools = Tools::discover().map_err(|e| e.to_string());

        // 起動時ログ(旧バージョンの Pipeline Ready 相当)
        {
            let mut lines = logs.lock().unwrap();
            match &tools {
                Ok(t) => {
                    lines.push("準備完了。ここに PNG / JPEG をドロップしてください。".into());
                    if let Some(v) = t.avifenc_version() {
                        lines.push(format!("avifenc: {v}"));
                    }
                }
                Err(e) => {
                    lines.push(format!("エラー: {e}"));
                    lines.push("外部ツールが見つかるまで変換できません。".into());
                }
            }
        }

        // ワーカー用の共有コンテキスト(ワーカー自体はジョブ投入時に必要数だけ起動)
        let worker_ctx = tools.as_ref().ok().map(|t| {
            Arc::new(WorkerCtx {
                queue: Mutex::new(QueueState::default()),
                logs: Arc::clone(&logs),
                pending: Arc::clone(&pending),
                tools: t.clone(),
                egui_ctx: cc.egui_ctx.clone(),
            })
        });

        Self {
            settings,
            logs,
            pending,
            worker_ctx,
            applied_on_top: None,
        }
    }

    fn current_options(&self, jobs: usize) -> Options {
        Options {
            target_score: self.settings.target_score,
            webp_compare: self.settings.webp_compare,
            yuv: YuvMode::Auto,
            // 並列時は avifenc のスレッド数をコア数 ÷ 並列数に配分
            encoder_threads: (jobs > 1).then(|| pipeline::encoder_threads_for(jobs)),
            ..Options::default()
        }
    }

    fn enqueue(&self, paths: impl IntoIterator<Item = PathBuf>) {
        let Some(ctx) = &self.worker_ctx else {
            return;
        };
        let target_workers = self.settings.parallel_jobs.max(1);
        let options = self.current_options(target_workers);

        let mut st = ctx.queue.lock().unwrap();
        for path in paths {
            let label =
                (target_workers > 1).then(|| path.file_name().map(|n| n.to_string_lossy().into_owned())).flatten();
            self.pending.fetch_add(1, Ordering::Relaxed);
            st.jobs.push_back(Job {
                path,
                options: options.clone(),
                label,
            });
        }

        // 不足分のワーカーを起動(ロック保持中に active を増やすため取り残しが起きない)
        let wanted = target_workers.min(st.active_workers + st.jobs.len());
        while st.active_workers < wanted {
            st.active_workers += 1;
            let ctx = Arc::clone(ctx);
            std::thread::spawn(move || worker_loop(ctx));
        }
    }
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "settings", &self.settings);
    }

    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        let full_rect = root.max_rect();

        // 「最前面に固定」の反映(変更時のみ)
        if self.applied_on_top != Some(self.settings.always_on_top) {
            let level = if self.settings.always_on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
            self.applied_on_top = Some(self.settings.always_on_top);
        }

        // ドロップされたファイルをキューへ
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            self.enqueue(dropped);
        }

        let busy = self.pending.load(Ordering::Relaxed);

        egui::Panel::top("settings").show(root, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("目標スコア");
                ui.add(
                    egui::Slider::new(&mut self.settings.target_score, 50.0..=100.0)
                        .fixed_decimals(1),
                );
            });
            ui.horizontal(|ui| {
                ui.label("同時処理数");
                ui.add(egui::Slider::new(&mut self.settings.parallel_jobs, 1..=16));
                if busy > 0 {
                    // 処理中の変更は次回投入分から反映される旨を示す
                    ui.label("(次のドロップから反映)");
                }
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.settings.webp_compare, "WebP lossless と比較");
                ui.checkbox(&mut self.settings.always_on_top, "最前面に固定");
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("ファイルを選択…").clicked() {
                    if let Some(paths) = rfd::FileDialog::new()
                        .add_filter("画像 (PNG / JPEG)", &["png", "jpg", "jpeg"])
                        .pick_files()
                    {
                        self.enqueue(paths);
                    }
                }
                if busy > 0 {
                    ui.spinner();
                    ui.label(format!("処理中… 残り {busy} 件"));
                }
            });
            ui.add_space(6.0);
        });

        egui::CentralPanel::default().show(root, |ui| {
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let lines = self.logs.lock().unwrap();
                    for line in lines.iter() {
                        ui.monospace(line);
                    }
                });
        });

        // ドラッグ中のオーバーレイ表示
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering {
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("drop_overlay"),
            ));
            let rect = full_rect;
            painter.rect_filled(rect, 0.0, egui::Color32::from_black_alpha(160));
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "ここにドロップして変換",
                egui::FontId::proportional(22.0),
                egui::Color32::WHITE,
            );
        }
    }
}

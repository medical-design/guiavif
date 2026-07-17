//! avifq-gui: ドラッグ&ドロップで AVIF/WebP 変換する GUI(Windows / macOS 対応)。
//!
//! 旧バージョンは Win32 API 直書きだったが、egui/eframe に置き換えて
//! クロスプラットフォーム化した。変換ロジックはすべて avifq-core にあり、
//! CLI(avifq)と完全に同じ挙動になる。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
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
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            target_score: 85.0,
            webp_compare: true,
            always_on_top: false,
        }
    }
}

/// ワーカーへ渡すジョブ(ドロップ時点の設定のスナップショットを持つ)
struct Job {
    path: PathBuf,
    options: Options,
}

struct App {
    settings: Settings,
    logs: Arc<Mutex<Vec<String>>>,
    /// キュー内 + 処理中のファイル数(0 なら待機中)
    pending: Arc<AtomicUsize>,
    job_tx: Sender<Job>,
    tools: Result<Tools, String>,
    applied_on_top: Option<bool>,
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

        // ワーカースレッド: ジョブを 1 件ずつ直列処理(旧版の無制限並列を廃止)
        let (job_tx, job_rx) = channel::<Job>();
        {
            let logs = Arc::clone(&logs);
            let pending = Arc::clone(&pending);
            let tools = tools.clone();
            let ctx = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                for job in job_rx {
                    if let Ok(tools) = &tools {
                        let log = |msg: &str| {
                            let mut lines = logs.lock().unwrap();
                            lines.push(msg.to_owned());
                            let len = lines.len();
                            if len > MAX_LOG_LINES {
                                lines.drain(0..len - MAX_LOG_LINES);
                            }
                            ctx.request_repaint();
                        };
                        if let Err(e) = pipeline::process_file(&job.path, tools, &job.options, &log)
                        {
                            log(&format!("エラー ({}): {e}", job.path.display()));
                        }
                    }
                    pending.fetch_sub(1, Ordering::Relaxed);
                    ctx.request_repaint();
                }
            });
        }

        Self {
            settings,
            logs,
            pending,
            job_tx,
            tools,
            applied_on_top: None,
        }
    }

    fn current_options(&self) -> Options {
        Options {
            target_score: self.settings.target_score,
            webp_compare: self.settings.webp_compare,
            yuv: YuvMode::Auto,
            ..Options::default()
        }
    }

    fn enqueue(&self, paths: impl IntoIterator<Item = PathBuf>) {
        if self.tools.is_err() {
            return;
        }
        let options = self.current_options();
        for path in paths {
            self.pending.fetch_add(1, Ordering::Relaxed);
            let _ = self.job_tx.send(Job {
                path,
                options: options.clone(),
            });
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

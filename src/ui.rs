use crate::backup::{format_bytes, run_backup, BackupEvent, BackupOptions};
use crate::catalog::{builtin_apps, fetch_artcraft_apps, CatalogLoadResult, CraftApp};
use crate::naming::{app_folder_name, zip_filename, BackupMode};
use crate::settings::Settings;
use chrono::Local;
use egui::{
    Align, Color32, CornerRadius, FontId, Frame, Layout, Margin, RichText, ScrollArea, Sense,
    Stroke, Vec2,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

const BG_BASE: Color32 = Color32::from_rgb(15, 18, 28);
const BG_PANEL: Color32 = Color32::from_rgb(23, 27, 40);
const BG_ROW_ALT: Color32 = Color32::from_rgb(27, 32, 47);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(42, 49, 71);
const ACCENT: Color32 = Color32::from_rgb(99, 102, 241);
const ACCENT_HOVER: Color32 = Color32::from_rgb(120, 124, 250);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(241, 245, 249);
const TEXT_MUTED: Color32 = Color32::from_rgb(148, 163, 184);
const GREEN: Color32 = Color32::from_rgb(52, 211, 153);
const AMBER: Color32 = Color32::from_rgb(251, 191, 36);
const RED: Color32 = Color32::from_rgb(248, 113, 113);

#[derive(Clone, Debug)]
enum AppBackupStatus {
    Idle,
    Queued,
    Working(String),
    Done {
        files: usize,
        note: Option<String>,
    },
    Failed(String),
}

struct RunningBackup {
    rx: Receiver<BackupEvent>,
    cancel: Arc<AtomicBool>,
    cancelling: bool,
    target_path: Option<PathBuf>,
    current_index: usize,
    total: usize,
    completed_count: usize,
    current_headline: String,
    current_detail: String,
}

#[derive(Clone, Debug)]
enum BannerState {
    None,
    Success {
        zip_path: PathBuf,
        zip_size_bytes: u64,
        succeeded: usize,
        failed: usize,
    },
    Cancelled,
    Error(String),
}

pub struct CraftBackupApp {
    settings: Settings,
    apps: Vec<CraftApp>,
    selected: HashMap<String, bool>,
    app_status: HashMap<String, AppBackupStatus>,
    catalog_loading: bool,
    catalog_rx: Option<Receiver<CatalogLoadResult>>,
    catalog_note: String,
    running: Option<RunningBackup>,
    banner: BannerState,
}

impl CraftBackupApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_theme(&cc.egui_ctx);

        let settings = Settings::load();
        let initial_apps = builtin_apps();
        let mut selected = HashMap::new();
        for app in &initial_apps {
            selected.insert(app.repo.clone(), true);
        }

        let mut this = Self {
            settings,
            apps: initial_apps,
            selected,
            app_status: HashMap::new(),
            catalog_loading: false,
            catalog_rx: None,
            catalog_note: "Checking GitHub for the latest ArtCraft apps...".into(),
            running: None,
            banner: BannerState::None,
        };
        this.start_catalog_refresh(&cc.egui_ctx);
        this
    }

    fn start_catalog_refresh(&mut self, ctx: &egui::Context) {
        if self.catalog_loading {
            return;
        }
        self.catalog_loading = true;
        self.catalog_note = "Refreshing list from ArtCraft & GitHub...".into();

        let (tx, rx) = mpsc::channel();
        self.catalog_rx = Some(rx);
        let ctx_clone = ctx.clone();

        std::thread::spawn(move || {
            let res = fetch_artcraft_apps();
            let _ = tx.send(res);
            ctx_clone.request_repaint();
        });
    }

    fn poll_catalog(&mut self) {
        let Some(rx) = &self.catalog_rx else {
            return;
        };
        if let Ok(result) = rx.try_recv() {
            self.catalog_loading = false;
            self.catalog_rx = None;
            self.catalog_note = result.source_note;

            let old_selected = std::mem::take(&mut self.selected);
            for app in &result.apps {
                let is_sel = old_selected.get(&app.repo).copied().unwrap_or(true);
                self.selected.insert(app.repo.clone(), is_sel);
            }
            self.apps = result.apps;
        }
    }

    fn start_backup(&mut self, ctx: &egui::Context) {
        if self.running.is_some() {
            return;
        }

        let chosen: Vec<CraftApp> = self
            .apps
            .iter()
            .filter(|a| self.selected.get(&a.repo).copied().unwrap_or(true))
            .cloned()
            .collect();

        if chosen.is_empty() {
            self.banner = BannerState::Error("Select at least one app to back up.".into());
            return;
        }

        self.settings.save();
        self.banner = BannerState::None;
        self.app_status.clear();
        for app in &chosen {
            self.app_status
                .insert(app.repo.clone(), AppBackupStatus::Queued);
        }

        let total = chosen.len();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let options = BackupOptions {
            mode: self.settings.mode,
            include_git: self.settings.include_git,
            output_dir: self.settings.output_dir.clone(),
        };
        let ctx_clone = ctx.clone();

        std::thread::spawn(move || {
            run_backup(chosen, options, cancel_worker, tx, move || {
                ctx_clone.request_repaint();
            });
        });

        self.running = Some(RunningBackup {
            rx,
            cancel,
            cancelling: false,
            target_path: None,
            current_index: 0,
            total,
            completed_count: 0,
            current_headline: "Starting backup...".into(),
            current_detail: String::new(),
        });
    }

    fn poll_backup(&mut self) {
        let mut finished_state: Option<BannerState> = None;

        if let Some(job) = &mut self.running {
            while let Ok(ev) = job.rx.try_recv() {
                match ev {
                    BackupEvent::Started { target_path, total } => {
                        job.target_path = Some(target_path);
                        job.total = total;
                    }
                    BackupEvent::AppStarted {
                        repo,
                        folder_name,
                        index,
                        total,
                    } => {
                        job.current_index = index + 1;
                        job.total = total;
                        job.current_headline =
                            format!("[{}/{}] {}", index + 1, total, folder_name);
                        job.current_detail = "Preparing...".into();
                        self.app_status.insert(
                            repo,
                            AppBackupStatus::Working("Preparing...".into()),
                        );
                    }
                    BackupEvent::AppProgress { repo, detail } => {
                        job.current_detail = detail.clone();
                        self.app_status
                            .insert(repo, AppBackupStatus::Working(detail));
                    }
                    BackupEvent::AppFinished {
                        repo,
                        files_written,
                        note,
                    } => {
                        job.completed_count += 1;
                        self.app_status.insert(
                            repo,
                            AppBackupStatus::Done {
                                files: files_written,
                                note,
                            },
                        );
                    }
                    BackupEvent::AppFailed { repo, error } => {
                        job.completed_count += 1;
                        self.app_status
                            .insert(repo, AppBackupStatus::Failed(error));
                    }
                    BackupEvent::Finished {
                        zip_path,
                        zip_size_bytes,
                        succeeded,
                        failed,
                    } => {
                        finished_state = Some(BannerState::Success {
                            zip_path,
                            zip_size_bytes,
                            succeeded,
                            failed,
                        });
                    }
                    BackupEvent::Cancelled => {
                        finished_state = Some(BannerState::Cancelled);
                    }
                    BackupEvent::FatalError(err) => {
                        finished_state = Some(BannerState::Error(err));
                    }
                }
            }
        }

        if let Some(state) = finished_state {
            self.running = None;
            self.banner = state;
        }
    }

    fn selected_count(&self) -> usize {
        self.apps
            .iter()
            .filter(|a| self.selected.get(&a.repo).copied().unwrap_or(true))
            .count()
    }
}

impl eframe::App for CraftBackupApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_catalog();
        self.poll_backup();

        let is_running = self.running.is_some();

        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG_BASE).inner_margin(Margin::same(20)))
            .show(ctx, |ui| {
                // Header
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("CraftBackup")
                                    .font(FontId::proportional(24.0))
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.add_space(6.0);
                            badge(
                                ui,
                                concat!("v", env!("CARGO_PKG_VERSION")),
                                Color32::from_rgb(40, 47, 74),
                                Color32::from_rgb(165, 180, 252),
                            );
                        });
                        ui.label(
                            RichText::new(
                                "Back up the source code of every ArtCraft app on GitHub into one .zip file",
                            )
                            .size(13.0)
                            .color(TEXT_MUTED),
                        );
                    });

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let refresh_btn = ui.add_enabled(
                            !self.catalog_loading && !is_running,
                            egui::Button::new(if self.catalog_loading {
                                "Refreshing..."
                            } else {
                                "Refresh Apps"
                            })
                            .min_size(Vec2::new(108.0, 30.0)),
                        );
                        if refresh_btn.clicked() {
                            self.start_catalog_refresh(ctx);
                        }
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(&self.catalog_note)
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    });
                });

                ui.add_space(14.0);

                // Backup options + single-click Backup button card
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());

                    // Option 1: Latest Release vs Latest Code (Main Branch)
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("Source:")
                                .strong()
                                .size(13.5)
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(6.0);

                        let mut mode_changed = false;
                        ui.add_enabled_ui(!is_running, |ui| {
                            if ui
                                .selectable_value(
                                    &mut self.settings.mode,
                                    BackupMode::LatestRelease,
                                    "Latest Release",
                                )
                                .changed()
                            {
                                mode_changed = true;
                            }
                            if ui
                                .selectable_value(
                                    &mut self.settings.mode,
                                    BackupMode::MainBranch,
                                    "Latest Code (Main Branch)",
                                )
                                .changed()
                            {
                                mode_changed = true;
                            }
                        });

                        if mode_changed {
                            self.settings.save();
                        }

                        ui.add_space(10.0);
                        let mode_hint = match self.settings.mode {
                            BackupMode::LatestRelease => {
                                "Folders include version number (e.g. PhotoCraft v0.23.1)"
                            }
                            BackupMode::MainBranch => {
                                "Folders use app name only (e.g. PhotoCraft)"
                            }
                        };
                        ui.label(RichText::new(mode_hint).size(12.0).color(TEXT_MUTED));
                    });

                    ui.add_space(8.0);

                    // Option 2: Include git information
                    ui.horizontal_wrapped(|ui| {
                        ui.add_enabled_ui(!is_running, |ui| {
                            if ui
                                .checkbox(
                                    &mut self.settings.include_git,
                                    RichText::new("Include git information (.git history, branches & tags)")
                                        .size(13.0)
                                        .color(TEXT_PRIMARY),
                                )
                                .changed()
                            {
                                self.settings.save();
                            }
                        });
                        if self.settings.include_git {
                            ui.label(
                                RichText::new("Full clones take longer and produce a larger .zip")
                                    .size(11.5)
                                    .color(AMBER),
                            );
                        }
                    });

                    ui.add_space(8.0);

                    // Output folder + exact filename preview
                    let today = Local::now().date_naive();
                    let preview_zip = zip_filename(today);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Save to:")
                                .strong()
                                .size(13.0)
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);

                        let full_preview = self.settings.output_dir.join(&preview_zip);
                        ui.add(
                            egui::Label::new(
                                RichText::new(full_preview.to_string_lossy().as_ref())
                                    .monospace()
                                    .size(12.0)
                                    .color(Color32::from_rgb(199, 210, 254)),
                            )
                            .truncate(),
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let pick_btn = ui.add_enabled(
                                !is_running,
                                egui::Button::new("Choose Folder...")
                                    .min_size(Vec2::new(112.0, 28.0)),
                            );
                            if pick_btn.clicked() {
                                if let Some(folder) = rfd::FileDialog::new()
                                    .set_directory(&self.settings.output_dir)
                                    .pick_folder()
                                {
                                    self.settings.output_dir = folder;
                                    self.settings.save();
                                }
                            }
                        });
                    });

                    ui.add_space(12.0);

                    // Primary Backup Button / Live Progress Bar
                    if let Some(job) = &mut self.running {
                        let frac = if job.total > 0 {
                            (job.completed_count as f32) / (job.total as f32)
                        } else {
                            0.0
                        };

                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(&job.current_headline)
                                        .strong()
                                        .size(13.5)
                                        .color(TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(&job.current_detail)
                                        .size(12.0)
                                        .color(TEXT_MUTED),
                                );
                            });

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let cancel_btn = ui.add_enabled(
                                    !job.cancelling,
                                    egui::Button::new(
                                        RichText::new(if job.cancelling {
                                            "Cancelling..."
                                        } else {
                                            "Cancel"
                                        })
                                        .color(TEXT_PRIMARY),
                                    )
                                    .fill(Color32::from_rgb(127, 29, 29))
                                    .min_size(Vec2::new(96.0, 32.0)),
                                );
                                if cancel_btn.clicked() {
                                    job.cancelling = true;
                                    job.cancel.store(true, Ordering::Relaxed);
                                }
                            });
                        });

                        ui.add_space(6.0);
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .desired_height(10.0)
                                .animate(true)
                                .fill(ACCENT),
                        );
                    } else {
                        let count = self.selected_count();
                        let label = if count == self.apps.len() {
                            format!("Backup All {} ArtCraft Apps", count)
                        } else {
                            format!("Backup {} Selected Apps", count)
                        };

                        let btn = egui::Button::new(
                            RichText::new(label)
                                .font(FontId::proportional(15.0))
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(if count > 0 {
                            ACCENT
                        } else {
                            Color32::from_rgb(55, 62, 84)
                        })
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(ui.available_width(), 40.0));

                        if ui.add_enabled(count > 0, btn).clicked() {
                            self.start_backup(ctx);
                        }
                    }
                });

                // Result Banner (Success / Cancelled / Error)
                match &self.banner {
                    BannerState::None => {}
                    BannerState::Success {
                        zip_path,
                        zip_size_bytes,
                        succeeded,
                        failed,
                    } => {
                        ui.add_space(10.0);
                        let zip_path_clone = zip_path.clone();
                        Frame::new()
                            .fill(Color32::from_rgb(17, 46, 37))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(34, 117, 87)))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        let summary = if *failed == 0 {
                                            format!(
                                                "Backup complete — {} apps saved ({})",
                                                succeeded,
                                                format_bytes(*zip_size_bytes)
                                            )
                                        } else {
                                            format!(
                                                "Backup finished — {} succeeded, {} failed ({})",
                                                succeeded,
                                                failed,
                                                format_bytes(*zip_size_bytes)
                                            )
                                        };
                                        ui.label(
                                            RichText::new(summary)
                                                .strong()
                                                .size(13.5)
                                                .color(GREEN),
                                        );
                                        ui.label(
                                            RichText::new(zip_path_clone.to_string_lossy().as_ref())
                                                .monospace()
                                                .size(11.5)
                                                .color(TEXT_PRIMARY),
                                        );
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui
                                            .button("Open Folder")
                                            .clicked()
                                        {
                                            if let Some(parent) = zip_path_clone.parent() {
                                                open_folder_in_os(parent);
                                            }
                                        }
                                    });
                                });
                            });
                    }
                    BannerState::Cancelled => {
                        ui.add_space(10.0);
                        Frame::new()
                            .fill(Color32::from_rgb(48, 39, 18))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(120, 92, 28)))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new("Backup cancelled. Partial archive removed.")
                                        .color(AMBER),
                                );
                            });
                    }
                    BannerState::Error(msg) => {
                        ui.add_space(10.0);
                        Frame::new()
                            .fill(Color32::from_rgb(56, 22, 26))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(138, 46, 54)))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(msg).color(RED));
                            });
                    }
                }

                ui.add_space(14.0);

                // Apps List Header
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("ArtCraft Apps on GitHub ({})", self.apps.len()))
                            .strong()
                            .size(14.5)
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(10.0);
                    ui.add_enabled_ui(!is_running, |ui| {
                        if ui.small_button("Select All").clicked() {
                            for app in &self.apps {
                                self.selected.insert(app.repo.clone(), true);
                            }
                        }
                        if ui.small_button("None").clicked() {
                            for app in &self.apps {
                                self.selected.insert(app.repo.clone(), false);
                            }
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new("Folder inside ZIP")
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    });
                });

                ui.add_space(6.0);

                // Scrollable Apps Table
                card_frame()
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let avail_h = ui.available_height().max(160.0);
                        ScrollArea::vertical()
                            .max_height(avail_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                for (idx, app) in self.apps.iter().enumerate() {
                                    let row_bg = if idx % 2 == 1 {
                                        BG_ROW_ALT
                                    } else {
                                        Color32::TRANSPARENT
                                    };

                                    Frame::new()
                                        .fill(row_bg)
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::symmetric(10, 8))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                // Selection checkbox
                                                let checked = self
                                                    .selected
                                                    .entry(app.repo.clone())
                                                    .or_insert(true);
                                                ui.add_enabled(
                                                    !is_running,
                                                    egui::Checkbox::without_text(checked),
                                                );

                                                // App brand color dot
                                                let (dot_rect, _) = ui.allocate_exact_size(
                                                    Vec2::new(10.0, 10.0),
                                                    Sense::hover(),
                                                );
                                                let dot_color = Color32::from_rgb(
                                                    app.color[0],
                                                    app.color[1],
                                                    app.color[2],
                                                );
                                                ui.painter().circle_filled(
                                                    dot_rect.center(),
                                                    5.0,
                                                    dot_color,
                                                );
                                                ui.add_space(4.0);

                                                // Name + tagline + repo link
                                                ui.vertical(|ui| {
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new(&app.name)
                                                                .strong()
                                                                .size(13.5)
                                                                .color(TEXT_PRIMARY),
                                                        );
                                                        ui.hyperlink_to(
                                                            RichText::new(&app.repo)
                                                                .size(11.5)
                                                                .color(Color32::from_rgb(
                                                                    129, 140, 248,
                                                                )),
                                                            app.github_url(),
                                                        );
                                                        if let Some(tag) = &app.latest_release {
                                                            badge(
                                                                ui,
                                                                tag,
                                                                Color32::from_rgb(33, 41, 66),
                                                                Color32::from_rgb(186, 198, 255),
                                                            );
                                                        }
                                                    });
                                                    if !app.tagline.is_empty() {
                                                        ui.label(
                                                            RichText::new(&app.tagline)
                                                                .size(11.5)
                                                                .color(TEXT_MUTED),
                                                        );
                                                    }
                                                });

                                                // Right-aligned folder preview & backup status
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        let folder_preview = app_folder_name(
                                                            &app.name,
                                                            &app.id,
                                                            self.settings.mode,
                                                            app.latest_release.as_deref(),
                                                        );

                                                        match self
                                                            .app_status
                                                            .get(&app.repo)
                                                            .unwrap_or(&AppBackupStatus::Idle)
                                                        {
                                                            AppBackupStatus::Idle => {
                                                                ui.label(
                                                                    RichText::new(format!(
                                                                        "{folder_preview}/"
                                                                    ))
                                                                    .monospace()
                                                                    .size(11.5)
                                                                    .color(TEXT_MUTED),
                                                                );
                                                            }
                                                            AppBackupStatus::Queued => {
                                                                badge(
                                                                    ui,
                                                                    "Queued",
                                                                    Color32::from_rgb(38, 43, 61),
                                                                    TEXT_MUTED,
                                                                );
                                                            }
                                                            AppBackupStatus::Working(detail) => {
                                                                ui.label(
                                                                    RichText::new(detail)
                                                                        .size(11.5)
                                                                        .color(Color32::from_rgb(
                                                                            165, 180, 252,
                                                                        )),
                                                                );
                                                            }
                                                            AppBackupStatus::Done {
                                                                files,
                                                                note,
                                                            } => {
                                                                let text = match note {
                                                                    Some(n) => format!(
                                                                        "Done ({files} files · {n})"
                                                                    ),
                                                                    None => format!(
                                                                        "Done ({files} files)"
                                                                    ),
                                                                };
                                                                badge(
                                                                    ui,
                                                                    &text,
                                                                    Color32::from_rgb(17, 52, 41),
                                                                    GREEN,
                                                                );
                                                            }
                                                            AppBackupStatus::Failed(err) => {
                                                                badge(
                                                                    ui,
                                                                    "Failed",
                                                                    Color32::from_rgb(66, 24, 29),
                                                                    RED,
                                                                )
                                                                .on_hover_text(err);
                                                            }
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                }
                            });
                    });
            });
    }
}

fn card_frame() -> Frame {
    Frame::new()
        .fill(BG_PANEL)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
}

fn badge(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32) -> egui::Response {
    Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).strong().color(fg));
        })
        .response
}

fn apply_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_BASE;
    visuals.panel_fill = BG_BASE;
    visuals.extreme_bg_color = Color32::from_rgb(12, 14, 22);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(34, 40, 60);
    visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(34, 40, 60);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(47, 55, 82);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(47, 55, 82);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT_HOVER);
    visuals.widgets.active.bg_fill = ACCENT;
    visuals.selection.bg_fill = ACCENT;
    visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
    ctx.set_visuals(visuals);
}

fn open_folder_in_os(dir: &Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer").arg(dir).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(dir).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
}

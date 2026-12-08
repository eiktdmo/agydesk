use crate::config::AppConfig;
use crate::duplicates::{find_duplicates_streaming, DupEvent, DuplicateGroup, DuplicateScanOptions};
use crate::search::{run_search_streaming, MatchKind, SearchEvent, SearchHit, SearchMode, SearchOptions};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Search,
    Duplicates,
    Settings,
}

pub struct AgyDeskApp {
    config: AppConfig,
    tab: Tab,
    query: String,
    search_mode: SearchMode,
    case_sensitive: bool,
    focus_search_next: bool,

    // Search state
    searching: bool,
    search_cancel: Arc<AtomicBool>,
    search_rx: Option<Receiver<SearchEvent>>,
    search_scanned: usize,
    hits: Vec<SearchHit>,
    search_page: usize,
    search_status: String,

    // Duplicates state
    scanning_dups: bool,
    dup_cancel: Arc<AtomicBool>,
    dup_rx: Option<Receiver<DupEvent>>,
    dup_groups: Vec<DuplicateGroup>,
    dup_page: usize,
    dup_status: String,
    bulk_delete_folder: String,
    dup_require_same_name: bool,

    // Folder picker
    folder_rx: Option<Receiver<String>>,

    // Settings UI buffers
    exclude_dirs_text: String,
    status_toast: String,
}

impl AgyDeskApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let config = AppConfig::load();
        apply_theme(&cc.egui_ctx, config.dark_mode);
        let exclude_dirs_text = config.exclude_dirs.join(", ");
        Self {
            config,
            tab: Tab::Search,
            query: String::new(),
            search_mode: SearchMode::Both,
            case_sensitive: false,
            focus_search_next: true,
            searching: false,
            search_cancel: Arc::new(AtomicBool::new(false)),
            search_rx: None,
            search_scanned: 0,
            hits: Vec::new(),
            search_page: 0,
            search_status: "Ready. Type a query and press Enter.".into(),
            scanning_dups: false,
            dup_cancel: Arc::new(AtomicBool::new(false)),
            dup_rx: None,
            dup_groups: Vec::new(),
            dup_page: 0,
            dup_status: "Click 'Scan Duplicates' to find identical files.".into(),
            bulk_delete_folder: String::new(),
            dup_require_same_name: true,
            folder_rx: None,
            exclude_dirs_text,
            status_toast: String::new(),
        }
    }

    fn trigger_search(&mut self, ctx: &egui::Context) {
        if self.query.trim().is_empty() {
            self.hits.clear();
            self.search_status = "Enter a search term.".into();
            return;
        }
        // Cancel any previous search
        self.search_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.search_cancel = cancel.clone();

        let opts = SearchOptions {
            root: PathBuf::from(&self.config.search_root),
            query: self.query.clone(),
            mode: self.search_mode,
            case_sensitive: self.case_sensitive,
            respect_gitignore: self.config.respect_gitignore,
            include_hidden: self.config.include_hidden,
            max_content_bytes: self.config.max_content_file_mb * 1024 * 1024,
            max_results: self.config.max_results,
            exclude_dirs: self.config.exclude_dirs.clone(),
        };
        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        self.hits.clear();
        self.search_page = 0;
        self.search_scanned = 0;
        self.searching = true;
        self.search_status = "Searching...".into();
        self.search_rx = Some(rx);

        std::thread::spawn(move || {
            run_search_streaming(&opts, cancel, tx);
            repaint_ctx.request_repaint();
        });
    }

    fn trigger_dup_scan(&mut self, ctx: &egui::Context) {
        self.dup_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.dup_cancel = cancel.clone();

        let opts = DuplicateScanOptions {
            root: PathBuf::from(&self.config.search_root),
            respect_gitignore: self.config.respect_gitignore,
            include_hidden: self.config.include_hidden,
            require_same_name: self.dup_require_same_name,
            exclude_dirs: self.config.exclude_dirs.clone(),
        };
        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        self.dup_groups.clear();
        self.dup_page = 0;
        self.scanning_dups = true;
        self.dup_status = "Stage 1/3: Indexing file sizes...".into();
        self.dup_rx = Some(rx);

        std::thread::spawn(move || {
            find_duplicates_streaming(&opts, cancel, tx);
            repaint_ctx.request_repaint();
        });
    }

    fn handle_hotkeys(&mut self, ctx: &egui::Context) {
        if shortcut_pressed(ctx, &self.config.hotkey_focus_search) {
            self.tab = Tab::Search;
            self.focus_search_next = true;
        } else if shortcut_pressed(ctx, &self.config.hotkey_tab_search) {
            self.tab = Tab::Search;
        } else if shortcut_pressed(ctx, &self.config.hotkey_tab_duplicates) {
            self.tab = Tab::Duplicates;
        } else if shortcut_pressed(ctx, &self.config.hotkey_tab_settings) {
            self.tab = Tab::Settings;
        }
    }

    fn poll_workers(&mut self, ctx: &egui::Context) {
        let mut finished = false;
        if let Some(rx) = &self.search_rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    SearchEvent::Hit(hit) => {
                        self.hits.push(hit);
                        self.search_status = format!(
                            "Searching... {} files scanned, {} match(es)",
                            self.search_scanned,
                            self.hits.len()
                        );
                    }
                    SearchEvent::Progress { scanned } => {
                        self.search_scanned = scanned;
                        self.search_status = format!(
                            "Searching... {} files scanned, {} match(es)",
                            self.search_scanned,
                            self.hits.len()
                        );
                    }
                    SearchEvent::Done {
                        scanned,
                        elapsed_ms,
                        cancelled,
                    } => {
                        self.search_scanned = scanned;
                        let tag = if cancelled { " (stopped)" } else { "" };
                        self.search_status = format!(
                            "Found {} result(s) across {} files in {} ms{}",
                            self.hits.len(),
                            scanned,
                            elapsed_ms,
                            tag
                        );
                        finished = true;
                    }
                }
            }
        }
        if finished {
            self.searching = false;
            self.search_rx = None;
        }
        let mut dup_finished = false;
        if let Some(rx) = &self.dup_rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    DupEvent::Progress(msg) => {
                        self.dup_status = msg;
                    }
                    DupEvent::Done {
                        groups,
                        elapsed_ms,
                        cancelled,
                    } => {
                        let total_wasted: u64 = groups.iter().map(|g| g.wasted_bytes()).sum();
                        let tag = if cancelled { " (stopped)" } else { "" };
                        self.dup_status = format!(
                            "Found {} duplicate group(s) ({} reclaimable) in {} ms{}",
                            groups.len(),
                            format_bytes(total_wasted),
                            elapsed_ms,
                            tag
                        );
                        self.dup_groups = groups;
                        dup_finished = true;
                    }
                }
            }
        }
        if dup_finished {
            self.scanning_dups = false;
            self.dup_rx = None;
        }
        if let Some(rx) = &self.folder_rx {
            if let Ok(dir) = rx.try_recv() {
                self.config.search_root = dir;
                self.config.save();
                self.folder_rx = None;
            }
        }
        if self.searching || self.scanning_dups || self.folder_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }

    fn spawn_folder_picker(&mut self, ctx: &egui::Context) {
        if self.folder_rx.is_some() {
            return;
        }
        let initial = self.config.search_root.clone();
        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        self.folder_rx = Some(rx);
        std::thread::spawn(move || {
            if let Some(dir) = pick_folder(&initial) {
                let _ = tx.send(dir);
                repaint_ctx.request_repaint();
            }
        });
    }

    fn trash_file(&mut self, path: &Path) -> bool {
        match trash::delete(path) {
            Ok(_) => {
                self.status_toast = format!("Moved to Trash: {}", path.display());
                true
            }
            Err(e) => {
                self.status_toast = format!("Trash failed: {e}");
                false
            }
        }
    }

    fn ui_search_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.label("Folder:");
            ui.add(
                egui::TextEdit::singleline(&mut self.config.search_root)
                    .desired_width(340.0)
                    .hint_text("/home/user"),
            );
            if ui.button("Browse...").clicked() {
                self.spawn_folder_picker(ctx);
            }
            if ui.button("Save Root").clicked() {
                self.config.save();
                self.status_toast = "Saved default search root.".into();
            }
        });

        ui.add_space(6.0);

        ui.horizontal(|ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .desired_width(320.0)
                    .hint_text("Search file names and contents..."),
            );
            if self.focus_search_next {
                resp.request_focus();
                self.focus_search_next = false;
            }
            let enter_pressed = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

            egui::ComboBox::from_id_salt("search_mode")
                .selected_text(match self.search_mode {
                    SearchMode::Both => "Name + Content",
                    SearchMode::NameOnly => "Name only",
                    SearchMode::ContentOnly => "Content only",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.search_mode, SearchMode::Both, "Name + Content");
                    ui.selectable_value(&mut self.search_mode, SearchMode::NameOnly, "Name only");
                    ui.selectable_value(&mut self.search_mode, SearchMode::ContentOnly, "Content only");
                });

            ui.checkbox(&mut self.case_sensitive, "Match case");

            if self.searching {
                if ui.button("Stop").clicked() {
                    self.search_cancel.store(true, Ordering::Relaxed);
                }
            } else if ui.button("Search").clicked() || enter_pressed {
                self.trigger_search(ctx);
            }
        });

        ui.add_space(4.0);
        ui.label(egui::RichText::new(&self.search_status).weak());
        ui.separator();

        const PAGE_SIZE: usize = 50;
        let total_pages = self.hits.len().div_ceil(PAGE_SIZE).max(1);
        if self.search_page >= total_pages {
            self.search_page = total_pages - 1;
        }
        if self.hits.len() > PAGE_SIZE {
            ui.horizontal(|ui| {
                if ui.add_enabled(self.search_page > 0, egui::Button::new("◀ Prev")).clicked() {
                    self.search_page -= 1;
                }
                ui.label(format!("Page {} / {}", self.search_page + 1, total_pages));
                if ui
                    .add_enabled(self.search_page + 1 < total_pages, egui::Button::new("Next ▶"))
                    .clicked()
                {
                    self.search_page += 1;
                }
            });
        }

        let start = self.search_page * PAGE_SIZE;
        let end = (start + PAGE_SIZE).min(self.hits.len());

        let mut trashed_idx: Option<usize> = None;
        egui::ScrollArea::vertical().id_salt("search_scroll").show(ui, |ui| {
            for idx in start..end {
                let hit = &self.hits[idx];
                card_frame(self.config.dark_mode).show(ui, |ui| {
                    let fname = hit
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| hit.path.display().to_string());
                    let parent = hit
                        .path
                        .parent()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default();

                    ui.horizontal_wrapped(|ui| {
                        let (badge, color) = match hit.match_kind {
                            MatchKind::Both => ("Name+Content", egui::Color32::from_rgb(0x3d, 0xae, 0xe9)),
                            MatchKind::Name => ("Name", egui::Color32::from_rgb(0x2e, 0xcc, 0x71)),
                            MatchKind::Content => ("Content", egui::Color32::from_rgb(0xf3, 0x9c, 0x12)),
                        };
                        pill_badge(ui, badge, color);
                        ui.strong(fname);
                        ui.label(
                            egui::RichText::new(format!(
                                "• {} • {}",
                                format_modified(hit.modified),
                                format_bytes(hit.size)
                            ))
                            .small()
                            .weak(),
                        );
                        if ui.small_button("Open").clicked() {
                            let _ = open::that(&hit.path);
                        }
                        if ui.small_button("Folder").clicked() {
                            if let Some(p) = hit.path.parent() {
                                let _ = open::that(p);
                            }
                        }
                        if ui.small_button("Copy").clicked() {
                            ui.ctx().copy_text(hit.path.display().to_string());
                            self.status_toast = "Copied path to clipboard.".into();
                        }
                        if ui
                            .small_button(egui::RichText::new("Trash").color(egui::Color32::from_rgb(0xe7, 0x4c, 0x3c)))
                            .clicked()
                        {
                            trashed_idx = Some(idx);
                        }
                    });
                    ui.label(egui::RichText::new(parent).small().weak());
                    if let (Some(ln), Some(snippet)) = (hit.line_number, &hit.snippet) {
                        ui.label(
                            egui::RichText::new(format!("Line {ln}: {snippet}"))
                                .monospace()
                                .small(),
                        );
                    }
                });
                ui.add_space(4.0);
            }
        });

        if let Some(idx) = trashed_idx {
            let path = self.hits[idx].path.clone();
            if self.trash_file(&path) {
                self.hits.remove(idx);
            }
        }
    }

    fn ui_duplicates_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.label("Folder:");
            ui.add(
                egui::TextEdit::singleline(&mut self.config.search_root)
                    .desired_width(340.0)
                    .hint_text("/home/user"),
            );
            if ui.button("Browse...").clicked() {
                self.spawn_folder_picker(ctx);
            }
            ui.checkbox(&mut self.dup_require_same_name, "Same filename only");
            if self.scanning_dups {
                if ui.button("Stop").clicked() {
                    self.dup_cancel.store(true, Ordering::Relaxed);
                }
            } else if ui.button("Scan Duplicates").clicked() {
                self.trigger_dup_scan(ctx);
            }
        });
        ui.add_space(4.0);
        ui.label(egui::RichText::new(&self.dup_status).weak());

        let mut to_trash: Vec<PathBuf> = Vec::new();

        // Bulk Delete by Common Folder bar
        if !self.dup_groups.is_empty() {
            let mut folder_counts: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            for group in &self.dup_groups {
                for f in &group.files {
                    if let Some(parent) = f.path.parent() {
                        *folder_counts
                            .entry(parent.display().to_string())
                            .or_insert(0) += 1;
                    }
                }
            }
            let mut top_folders: Vec<(String, usize)> = folder_counts.into_iter().collect();
            top_folders.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

            if self.bulk_delete_folder.is_empty() {
                if let Some((first, _)) = top_folders.first() {
                    self.bulk_delete_folder = first.clone();
                }
            }

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label("Bulk clean folder:");
                egui::ComboBox::from_id_salt("bulk_folder_combo")
                    .width(340.0)
                    .selected_text(if self.bulk_delete_folder.is_empty() {
                        "Select a folder..."
                    } else {
                        &self.bulk_delete_folder
                    })
                    .show_ui(ui, |ui| {
                        for (folder, count) in top_folders.iter().take(25) {
                            ui.selectable_value(
                                &mut self.bulk_delete_folder,
                                folder.clone(),
                                format!("{folder} ({count} files)"),
                            );
                        }
                    });

                let target = self.bulk_delete_folder.trim();
                let preview_count: usize = if target.is_empty() {
                    0
                } else {
                    self.dup_groups
                        .iter()
                        .map(|g| {
                            let in_folder = g
                                .files
                                .iter()
                                .filter(|f| f.path.starts_with(target))
                                .count();
                            // Always keep at least 1 copy overall
                            in_folder.min(g.files.len().saturating_sub(1))
                        })
                        .sum()
                };

                if ui
                    .add_enabled(
                        preview_count > 0,
                        egui::Button::new(
                            egui::RichText::new(format!(
                                "Trash {preview_count} Duplicate(s) in Folder"
                            ))
                            .color(egui::Color32::from_rgb(0xe7, 0x4c, 0x3c)),
                        ),
                    )
                    .clicked()
                {
                    for group in &self.dup_groups {
                        let mut matching: Vec<&PathBuf> = group
                            .files
                            .iter()
                            .filter(|f| f.path.starts_with(target))
                            .map(|f| &f.path)
                            .collect();
                        let max_removable = group.files.len().saturating_sub(1);
                        matching.truncate(max_removable);
                        for p in matching {
                            to_trash.push(p.clone());
                        }
                    }
                }
            });
        }

        ui.separator();

        const DUP_PAGE_SIZE: usize = 30;
        let total_pages = self.dup_groups.len().div_ceil(DUP_PAGE_SIZE).max(1);
        if self.dup_page >= total_pages {
            self.dup_page = total_pages - 1;
        }
        if self.dup_groups.len() > DUP_PAGE_SIZE {
            ui.horizontal(|ui| {
                if ui.add_enabled(self.dup_page > 0, egui::Button::new("◀ Prev")).clicked() {
                    self.dup_page -= 1;
                }
                ui.label(format!("Page {} / {}", self.dup_page + 1, total_pages));
                if ui
                    .add_enabled(self.dup_page + 1 < total_pages, egui::Button::new("Next ▶"))
                    .clicked()
                {
                    self.dup_page += 1;
                }
            });
        }

        let d_start = self.dup_page * DUP_PAGE_SIZE;
        let d_end = (d_start + DUP_PAGE_SIZE).min(self.dup_groups.len());

        egui::ScrollArea::vertical().id_salt("dup_scroll").show(ui, |ui| {
            for g_idx in d_start..d_end {
                let group = &self.dup_groups[g_idx];
                card_frame(self.config.dark_mode).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "Duplicate Group #{}  •  {} identical copies × {}  ({} reclaimable)",
                                g_idx + 1,
                                group.files.len(),
                                format_bytes(group.size),
                                format_bytes(group.wasted_bytes())
                            ))
                            .strong()
                            .color(egui::Color32::from_rgb(0x3d, 0xae, 0xe9)),
                        );
                        ui.label(
                            egui::RichText::new(format!("BLAKE3: {}", &group.hash[..12]))
                                .monospace()
                                .small()
                                .weak(),
                        );
                        if group.files.len() > 1
                            && ui
                                .small_button(
                                    egui::RichText::new("Keep Recommended & Trash Rest")
                                        .color(egui::Color32::from_rgb(0xe7, 0x4c, 0x3c)),
                                )
                                .clicked()
                        {
                            for f in group.files.iter().filter(|f| !f.recommended_keep) {
                                to_trash.push(f.path.clone());
                            }
                        }
                    });
                    ui.separator();

                    for (f_idx, file) in group.files.iter().enumerate() {
                        if f_idx > 0 {
                            ui.add_space(4.0);
                        }
                        let fname = file
                            .path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| file.path.display().to_string());
                        let parent = file
                            .path
                            .parent()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default();

                        ui.horizontal_wrapped(|ui| {
                            if file.recommended_keep {
                                pill_badge(ui, "KEEP", egui::Color32::from_rgb(0x2e, 0xcc, 0x71));
                            } else {
                                pill_badge(ui, "DELETE", egui::Color32::from_rgb(0xe7, 0x4c, 0x3c));
                            }
                            ui.strong(fname);
                            ui.label(
                                egui::RichText::new(format!(
                                    "• {} • {}",
                                    format_modified(file.modified),
                                    file.suggestion_reason
                                ))
                                .small()
                                .weak(),
                            );
                            if ui.small_button("Open").clicked() {
                                let _ = open::that(&file.path);
                            }
                            if ui.small_button("Folder").clicked() {
                                if let Some(p) = file.path.parent() {
                                    let _ = open::that(p);
                                }
                            }
                            if ui
                                .small_button(
                                    egui::RichText::new("Trash")
                                        .color(egui::Color32::from_rgb(0xe7, 0x4c, 0x3c)),
                                )
                                .clicked()
                            {
                                to_trash.push(file.path.clone());
                            }
                        });
                        ui.label(egui::RichText::new(format!("    {parent}")).small().weak());
                    }
                });
                ui.add_space(12.0);
            }
        });

        if !to_trash.is_empty() {
            let mut removed: Vec<PathBuf> = Vec::new();
            for p in to_trash {
                if self.trash_file(&p) {
                    removed.push(p);
                }
            }
            for group in &mut self.dup_groups {
                group.files.retain(|f| !removed.contains(&f.path));
            }
            self.dup_groups.retain(|g| g.files.len() > 1);
        }
    }

    fn ui_settings_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading("Appearance & Search");
            ui.add_space(4.0);

            if ui.checkbox(&mut self.config.dark_mode, "Dark mode").changed() {
                apply_theme(ctx, self.config.dark_mode);
                self.config.save();
            }
            if ui
                .checkbox(&mut self.config.respect_gitignore, "Respect .gitignore files")
                .changed()
            {
                self.config.save();
            }
            if ui
                .checkbox(&mut self.config.include_hidden, "Include hidden files & folders")
                .changed()
            {
                self.config.save();
            }

            ui.horizontal(|ui| {
                ui.label("Max file size for content search (MB):");
                if ui
                    .add(egui::DragValue::new(&mut self.config.max_content_file_mb).range(1..=200))
                    .changed()
                {
                    self.config.save();
                }
            });

            ui.horizontal(|ui| {
                ui.label("Max search results:");
                if ui
                    .add(egui::DragValue::new(&mut self.config.max_results).range(50..=5000))
                    .changed()
                {
                    self.config.save();
                }
            });

            ui.horizontal(|ui| {
                ui.label("Excluded folder names (comma-separated):");
                if ui
                    .add(egui::TextEdit::singleline(&mut self.exclude_dirs_text).desired_width(320.0))
                    .changed()
                {
                    self.config.exclude_dirs = self
                        .exclude_dirs_text
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    self.config.save();
                }
            });

            ui.add_space(12.0);
            ui.separator();
            ui.heading("Keyboard Shortcuts (Hotkeys)");
            ui.label(
                egui::RichText::new("Format: Ctrl+K, Alt+S, Ctrl+Shift+D, Ctrl+1, Ctrl+,")
                    .weak()
                    .small(),
            );
            ui.add_space(6.0);

            egui::Grid::new("hotkeys_grid").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                ui.label("Focus Search Bar:");
                if ui.text_edit_singleline(&mut self.config.hotkey_focus_search).changed() {
                    self.config.save();
                }
                ui.end_row();

                ui.label("Switch to Search Tab:");
                if ui.text_edit_singleline(&mut self.config.hotkey_tab_search).changed() {
                    self.config.save();
                }
                ui.end_row();

                ui.label("Switch to Duplicates Tab:");
                if ui.text_edit_singleline(&mut self.config.hotkey_tab_duplicates).changed() {
                    self.config.save();
                }
                ui.end_row();

                ui.label("Switch to Settings Tab:");
                if ui.text_edit_singleline(&mut self.config.hotkey_tab_settings).changed() {
                    self.config.save();
                }
                ui.end_row();
            });

            ui.add_space(12.0);
            if ui.button("Reset Settings & Hotkeys to Defaults").clicked() {
                self.config = AppConfig::default();
                self.exclude_dirs_text = self.config.exclude_dirs.join(", ");
                apply_theme(ctx, self.config.dark_mode);
                self.config.save();
                self.status_toast = "Settings reset to defaults.".into();
            }
        });
    }
}

impl eframe::App for AgyDeskApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_hotkeys(ctx);
        self.poll_workers(ctx);

        egui::TopBottomPanel::top("top_nav").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("AgyDesk");
                ui.separator();
                if ui.selectable_label(self.tab == Tab::Search, "Search").clicked() {
                    self.tab = Tab::Search;
                }
                if ui.selectable_label(self.tab == Tab::Duplicates, "Duplicates").clicked() {
                    self.tab = Tab::Duplicates;
                }
                if ui.selectable_label(self.tab == Tab::Settings, "Settings").clicked() {
                    self.tab = Tab::Settings;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let theme_label = if self.config.dark_mode { "Light" } else { "Dark" };
                    if ui.small_button(theme_label).clicked() {
                        self.config.dark_mode = !self.config.dark_mode;
                        apply_theme(ctx, self.config.dark_mode);
                        self.config.save();
                    }
                });
            });
        });

        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                let msg = if self.status_toast.is_empty() {
                    format!(
                        "Hotkeys: Focus ({}) | Search ({}) | Duplicates ({}) | Settings ({})",
                        self.config.hotkey_focus_search,
                        self.config.hotkey_tab_search,
                        self.config.hotkey_tab_duplicates,
                        self.config.hotkey_tab_settings
                    )
                } else {
                    self.status_toast.clone()
                };
                ui.label(egui::RichText::new(msg).small().weak());
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Search => self.ui_search_tab(ui, ctx),
            Tab::Duplicates => self.ui_duplicates_tab(ui, ctx),
            Tab::Settings => self.ui_settings_tab(ui, ctx),
        });
    }
}

fn apply_theme(ctx: &egui::Context, dark: bool) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.window_margin = egui::Margin::same(12);

    let mut visuals = if dark {
        let mut v = egui::Visuals::dark();
        // KDE Breeze Dark palette
        v.panel_fill = egui::Color32::from_rgb(0x1b, 0x1e, 0x20);
        v.window_fill = egui::Color32::from_rgb(0x23, 0x26, 0x29);
        v.extreme_bg_color = egui::Color32::from_rgb(0x14, 0x16, 0x18);
        v.faint_bg_color = egui::Color32::from_rgb(0x2a, 0x2e, 0x32);
        v.selection.bg_fill = egui::Color32::from_rgb(0x3d, 0xae, 0xe9); // Plasma Blue
        v.selection.stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0xef, 0xf0, 0xf1));
        v.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(0x23, 0x26, 0x29);
        v.widgets.noninteractive.fg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0xef, 0xf0, 0xf1));
        v.widgets.noninteractive.bg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x3b, 0x40, 0x45));
        v.widgets.inactive.bg_fill = egui::Color32::from_rgb(0x31, 0x36, 0x3b);
        v.widgets.inactive.fg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0xef, 0xf0, 0xf1));
        v.widgets.hovered.bg_fill = egui::Color32::from_rgb(0x3b, 0x42, 0x48);
        v.widgets.hovered.bg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x3d, 0xae, 0xe9));
        v.widgets.active.bg_fill = egui::Color32::from_rgb(0x3d, 0xae, 0xe9);
        v.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
        v
    } else {
        let mut v = egui::Visuals::light();
        // KDE Breeze Light palette
        v.panel_fill = egui::Color32::from_rgb(0xef, 0xf0, 0xf1);
        v.window_fill = egui::Color32::from_rgb(0xfc, 0xfc, 0xfc);
        v.extreme_bg_color = egui::Color32::WHITE;
        v.faint_bg_color = egui::Color32::from_rgb(0xe3, 0xe5, 0xe7);
        v.selection.bg_fill = egui::Color32::from_rgb(0x3d, 0xae, 0xe9);
        v.widgets.inactive.bg_fill = egui::Color32::from_rgb(0xe3, 0xe5, 0xe7);
        v.widgets.hovered.bg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x3d, 0xae, 0xe9));
        v
    };

    let rounding = egui::CornerRadius::same(6);
    visuals.widgets.noninteractive.corner_radius = rounding;
    visuals.widgets.inactive.corner_radius = rounding;
    visuals.widgets.hovered.corner_radius = rounding;
    visuals.widgets.active.corner_radius = rounding;

    style.visuals = visuals;
    ctx.set_style(style);
}

fn card_frame(dark: bool) -> egui::Frame {
    let (fill, stroke) = if dark {
        (
            egui::Color32::from_rgb(0x23, 0x26, 0x29),
            egui::Color32::from_rgb(0x3b, 0x40, 0x45),
        )
    } else {
        (
            egui::Color32::WHITE,
            egui::Color32::from_rgb(0xd0, 0xd4, 0xd8),
        )
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, stroke))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::same(10))
}

fn pill_badge(ui: &mut egui::Ui, text: &str, bg: egui::Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(text)
                    .color(egui::Color32::WHITE)
                    .strong()
                    .small(),
            );
        });
}

fn pick_folder(initial: &str) -> Option<String> {
    if let Ok(out) = std::process::Command::new("kdialog")
        .args(["--getexistingdirectory", initial])
        .output()
    {
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(p);
            }
        }
    }
    if let Ok(out) = std::process::Command::new("zenity")
        .args(["--file-selection", "--directory", "--filename", initial])
        .output()
    {
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(p);
            }
        }
    }
    None
}

fn format_modified(time: Option<SystemTime>) -> String {
    let Some(t) = time else {
        return "—".into();
    };
    let Ok(dur) = t.duration_since(UNIX_EPOCH) else {
        return "—".into();
    };
    let secs = dur.as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    // Howard Hinnant's civil-from-days algorithm
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02}")
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut i = 0;
    while val >= 1024.0 && i < UNITS.len() - 1 {
        val /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{val:.1} {}", UNITS[i])
    }
}

fn shortcut_pressed(ctx: &egui::Context, spec: &str) -> bool {
    let mut need_ctrl = false;
    let mut need_alt = false;
    let mut need_shift = false;
    let mut key: Option<egui::Key> = None;

    for part in spec.split('+').map(|s| s.trim()) {
        match part.to_lowercase().as_str() {
            "ctrl" | "control" => need_ctrl = true,
            "alt" => need_alt = true,
            "shift" => need_shift = true,
            "," | "comma" => key = Some(egui::Key::Comma),
            "1" => key = Some(egui::Key::Num1),
            "2" => key = Some(egui::Key::Num2),
            "3" => key = Some(egui::Key::Num3),
            other => {
                if other.len() == 1 {
                    let ch = other.chars().next().unwrap().to_ascii_uppercase();
                    key = egui::Key::from_name(&ch.to_string());
                }
            }
        }
    }

    let Some(k) = key else { return false };
    ctx.input(|i| {
        i.modifiers.ctrl == need_ctrl
            && i.modifiers.alt == need_alt
            && i.modifiers.shift == need_shift
            && i.key_pressed(k)
    })
}

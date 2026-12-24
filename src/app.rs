use crate::bloat::{scan_bloat_with_extensions, BloatReport, DirNode};
use crate::breeze_icons::{breeze_tool_btn, BreezeIcon};
use crate::config::AppConfig;
use crate::duplicates::{
    apply_smart_rules, export_cleanup_script, find_duplicates_streaming,
    is_protected_reference_path, replace_with_hardlink, DupEvent, DupKeepRule, DuplicateGroup,
    DuplicateScanOptions,
};
use crate::index::{FileIndex, IndexWatcher};
use crate::kde_theme::{apply_breeze_style, ThemeMode};
use crate::search::{run_search_streaming, MatchKind, SearchEvent, SearchHit, SearchMode, SearchOptions};
use eframe::egui;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Search,
    Duplicates,
    Bloat,
    SimilarImages,
    Settings,
    Manual,
    About,
}

pub struct AgyDeskApp {
    config: AppConfig,
    tab: Tab,
    query: String,
    search_mode: SearchMode,
    case_sensitive: bool,
    focus_search_next: bool,

    // Fast persistent index (DESK-1)
    file_index: Option<Arc<RwLock<FileIndex>>>,
    index_watcher: Option<IndexWatcher>,
    index_rx: Option<Receiver<FileIndex>>,
    indexing: bool,
    instant_index_search: bool,

    // Search state
    searching: bool,
    search_cancel: Arc<AtomicBool>,
    search_rx: Option<Receiver<SearchEvent>>,
    search_scanned: usize,
    hits: Vec<SearchHit>,
    search_page: usize,
    search_status: String,
    selected_hits: HashSet<PathBuf>,
    mass_ext: String,
    mass_find: String,
    mass_replace: String,
    mass_dest_folder: String,
    mass_dest_rx: Option<Receiver<String>>,
    confirm_mass_trash: bool,

    // Preview pane (DESK-5)
    show_preview: bool,
    preview_path: Option<PathBuf>,
    preview_text: String,
    preview_meta: String,

    // Duplicates state (DESK-2 / DESK-4)
    scanning_dups: bool,
    dup_cancel: Arc<AtomicBool>,
    dup_rx: Option<Receiver<DupEvent>>,
    dup_groups: Vec<DuplicateGroup>,
    dup_page: usize,
    dup_status: String,
    bulk_delete_folder: String,
    dup_require_same_name: bool,
    confirm_dup_trash_all: bool,
    dup_rule: DupKeepRule,
    protected_roots: Vec<PathBuf>,
    selected_dups: HashSet<PathBuf>,
    protect_folder_rx: Option<Receiver<String>>,
    export_script_rx: Option<Receiver<PathBuf>>,

    // Folder picker
    folder_rx: Option<Receiver<String>>,

    // Settings UI buffers
    exclude_dirs_text: String,
    bad_exts_text: String,
    status_toast: String,

    // Bloat & Similar Images (DESK-3 / DESK-4)
    bloat_report: Option<BloatReport>,
    bloat_rx: Option<Receiver<BloatReport>>,
    scanning_bloat: bool,
    bloat_show_treemap: bool,
    bloat_drill_path: Option<PathBuf>,
    selected_junk: HashSet<PathBuf>,
    sim_groups: Vec<crate::similar_images::SimilarImageGroup>,
    sim_rx: Option<Receiver<Vec<crate::similar_images::SimilarImageGroup>>>,
    scanning_sim: bool,
    sim_max_dist: u32,
}

impl AgyDeskApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_dir: Option<std::path::PathBuf>) -> Self {
        let mut config = AppConfig::load();
        if let Some(dir) = initial_dir.filter(|d| d.is_dir()) {
            config.search_root = dir.display().to_string();
        }
        let mode = config.resolved_theme_mode();
        config.set_theme_mode(mode);
        apply_breeze_style(&cc.egui_ctx, mode);

        let exclude_dirs_text = config.exclude_dirs.join(", ");
        let bad_exts_text = config.bad_extensions.join(", ");
        let mut app = Self {
            config,
            tab: Tab::Search,
            query: String::new(),
            search_mode: SearchMode::Both,
            case_sensitive: false,
            focus_search_next: true,
            file_index: None,
            index_watcher: None,
            index_rx: None,
            indexing: false,
            instant_index_search: true,
            searching: false,
            search_cancel: Arc::new(AtomicBool::new(false)),
            search_rx: None,
            search_scanned: 0,
            hits: Vec::new(),
            search_page: 0,
            search_status: "Ready. Type a query for instant index search or press Enter.".into(),
            selected_hits: HashSet::new(),
            mass_ext: String::new(),
            mass_find: String::new(),
            mass_replace: String::new(),
            mass_dest_folder: String::new(),
            mass_dest_rx: None,
            confirm_mass_trash: false,
            show_preview: false,
            preview_path: None,
            preview_text: String::new(),
            preview_meta: String::new(),
            scanning_dups: false,
            dup_cancel: Arc::new(AtomicBool::new(false)),
            dup_rx: None,
            dup_groups: Vec::new(),
            dup_page: 0,
            dup_status: "Click 'Scan Duplicates' to find identical files.".into(),
            bulk_delete_folder: String::new(),
            dup_require_same_name: false,
            confirm_dup_trash_all: false,
            dup_rule: DupKeepRule::Smart,
            protected_roots: Vec::new(),
            selected_dups: HashSet::new(),
            protect_folder_rx: None,
            export_script_rx: None,
            folder_rx: None,
            exclude_dirs_text,
            bad_exts_text,
            status_toast: String::new(),
            bloat_report: None,
            bloat_rx: None,
            scanning_bloat: false,
            bloat_show_treemap: true,
            bloat_drill_path: None,
            selected_junk: HashSet::new(),
            sim_groups: Vec::new(),
            sim_rx: None,
            scanning_sim: false,
            sim_max_dist: 8,
        };
        app.start_index_load(&cc.egui_ctx, false);
        app
    }

    fn start_index_load(&mut self, ctx: &egui::Context, force_rebuild: bool) {
        if self.indexing {
            return;
        }
        let root = PathBuf::from(&self.config.search_root);
        let respect = self.config.respect_gitignore;
        let hidden = self.config.include_hidden;
        let (tx, rx) = mpsc::channel();
        let c = ctx.clone();
        self.index_rx = Some(rx);
        self.indexing = true;
        std::thread::spawn(move || {
            let idx = if !force_rebuild {
                FileIndex::load_from_cache(&root).unwrap_or_else(|| {
                    let built = FileIndex::build(&root, respect, hidden);
                    let _ = built.save_to_cache();
                    built
                })
            } else {
                let built = FileIndex::build(&root, respect, hidden);
                let _ = built.save_to_cache();
                built
            };
            let _ = tx.send(idx);
            c.request_repaint();
        });
    }

    fn run_instant_index_query(&mut self) {
        let q = self.query.trim();
        if q.is_empty() {
            self.hits.clear();
            self.selected_hits.clear();
            self.search_status = "Enter a search term.".into();
            return;
        }
        let Some(idx_lock) = self.file_index.as_ref().map(Arc::clone) else {
            return;
        };
        let t0 = std::time::Instant::now();
        let mut first_path: Option<PathBuf> = None;
        if let Ok(guard) = idx_lock.read() {
            let entries = guard.search_entries(q, self.config.max_results);
            let elapsed_us = t0.elapsed().as_micros();
            self.hits = entries
                .into_iter()
                .map(|e| SearchHit {
                    path: PathBuf::from(e.path),
                    size: e.size,
                    modified: if e.mtime_secs > 0 {
                        Some(UNIX_EPOCH + Duration::from_secs(e.mtime_secs))
                    } else {
                        None
                    },
                    match_kind: MatchKind::Name,
                    line_number: None,
                    snippet: None,
                })
                .collect();
            self.search_page = 0;
            self.search_status = format!(
                "Instant index: {} hit(s) across {} entries in {:.2} ms",
                self.hits.len(),
                guard.len(),
                elapsed_us as f64 / 1000.0
            );
            first_path = self.hits.first().map(|h| h.path.clone());
        }
        if let Some(p) = first_path {
            self.set_preview_target(p);
        }
    }

    fn set_preview_target(&mut self, path: PathBuf) {
        if self.preview_path.as_ref() == Some(&path) {
            return;
        }
        self.preview_path = Some(path.clone());
        let meta_res = std::fs::symlink_metadata(&path);
        self.preview_meta = match meta_res {
            Ok(m) => {
                let kind = if m.is_dir() {
                    "Directory"
                } else if m.file_type().is_symlink() {
                    "Symlink"
                } else {
                    "File"
                };
                format!(
                    "{kind} • {} • Modified: {}\n{}",
                    format_bytes(m.len()),
                    format_modified(m.modified().ok()),
                    path.display()
                )
            }
            Err(e) => format!("{}\n({})", path.display(), e),
        };
        if path.is_file() {
            if let Ok(mut f) = std::fs::File::open(&path) {
                use std::io::Read;
                let mut buf = vec![0u8; 16 * 1024];
                if let Ok(n) = f.read(&mut buf) {
                    buf.truncate(n);
                    if buf[..n.min(512)].contains(&0) {
                        self.preview_text = format!("[Binary file — {} bytes read]", n);
                    } else {
                        self.preview_text = String::from_utf8_lossy(&buf).into_owned();
                    }
                    return;
                }
            }
        }
        self.preview_text.clear();
    }

    fn trigger_search(&mut self, ctx: &egui::Context) {
        if self.query.trim().is_empty() {
            self.hits.clear();
            self.selected_hits.clear();
            self.confirm_mass_trash = false;
            self.search_status = "Enter a search term.".into();
            return;
        }
        if self.search_mode == SearchMode::NameOnly && self.file_index.is_some() {
            self.run_instant_index_query();
            return;
        }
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
        self.selected_hits.clear();
        self.confirm_mass_trash = false;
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
        self.selected_dups.clear();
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
        if ctx.input(|i| (i.modifiers.command || i.modifiers.ctrl) && i.key_pressed(egui::Key::Q)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let text_focused = ctx.wants_keyboard_input();
        if shortcut_pressed(ctx, &self.config.hotkey_focus_search) {
            self.tab = Tab::Search;
            self.focus_search_next = true;
        } else if shortcut_pressed(ctx, &self.config.hotkey_tab_search) {
            self.tab = Tab::Search;
        } else if shortcut_pressed(ctx, &self.config.hotkey_tab_duplicates) {
            self.tab = Tab::Duplicates;
        } else if shortcut_pressed(ctx, &self.config.hotkey_tab_settings) {
            self.tab = Tab::Settings;
        } else if !text_focused && shortcut_pressed(ctx, &self.config.hotkey_toggle_preview) {
            self.show_preview = !self.show_preview;
        } else if !text_focused && shortcut_pressed(ctx, &self.config.hotkey_open_selected) {
            if let Some(ref p) = self.preview_path {
                let _ = open::that(p);
            }
        } else if !text_focused && shortcut_pressed(ctx, &self.config.hotkey_trash_selected) {
            if let Some(p) = self.preview_path.clone() {
                if self.trash_file(&p) {
                    self.hits.retain(|h| h.path != p);
                    self.preview_path = None;
                }
            }
        }
    }

    fn poll_workers(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.index_rx {
            if let Ok(idx) = rx.try_recv() {
                let count = idx.len();
                let shared = Arc::new(RwLock::new(idx));
                if let Some(mut w) = self.index_watcher.take() {
                    w.stop();
                }
                let watcher = IndexWatcher::start(
                    Arc::clone(&shared),
                    self.config.include_hidden,
                    FileIndex::cache_path(),
                );
                self.file_index = Some(shared);
                self.index_watcher = Some(watcher);
                self.indexing = false;
                self.index_rx = None;
                self.status_toast = format!("File index ready ({count} entries).");
            }
        }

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
                        mut groups,
                        elapsed_ms,
                        cancelled,
                    } => {
                        apply_smart_rules(&mut groups, self.dup_rule, &self.protected_roots);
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
                self.start_index_load(ctx, false);
            }
        }
        if let Some(rx) = &self.protect_folder_rx {
            if let Ok(dir) = rx.try_recv() {
                let p = PathBuf::from(dir);
                if !self.protected_roots.contains(&p) {
                    self.protected_roots.push(p);
                }
                apply_smart_rules(&mut self.dup_groups, self.dup_rule, &self.protected_roots);
                self.protect_folder_rx = None;
            } else if matches!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected)) {
                self.protect_folder_rx = None;
            }
        }
        if let Some(rx) = &self.export_script_rx {
            match rx.try_recv() {
                Ok(out_path) => {
                    let payload: Vec<Vec<PathBuf>> = self
                        .dup_groups
                        .iter()
                        .filter_map(|g| {
                            let keep = g.files.iter().find(|f| f.recommended_keep).or_else(|| g.files.first())?;
                            let mut ordered = vec![keep.path.clone()];
                            for f in &g.files {
                                if !f.recommended_keep && f.path != keep.path {
                                    ordered.push(f.path.clone());
                                }
                            }
                            Some(ordered)
                        })
                        .collect();
                    match export_cleanup_script(&payload, &out_path) {
                        Ok(_) => {
                            self.status_toast = format!("Exported cleanup script: {}", out_path.display());
                        }
                        Err(e) => {
                            self.status_toast = format!("Export failed: {e}");
                        }
                    }
                    self.export_script_rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.export_script_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.searching
            || self.scanning_dups
            || self.indexing
            || self.folder_rx.is_some()
            || self.protect_folder_rx.is_some()
            || self.export_script_rx.is_some()
        {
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

    fn target_hit_indices(&self) -> Vec<usize> {
        if self.selected_hits.is_empty() {
            (0..self.hits.len()).collect()
        } else {
            self.hits
                .iter()
                .enumerate()
                .filter_map(|(i, h)| self.selected_hits.contains(&h.path).then_some(i))
                .collect()
        }
    }

    fn mass_trash_hits(&mut self) {
        let indices = self.target_hit_indices();
        let mut trashed = 0usize;
        let mut failed = 0usize;
        let mut removed_paths = HashSet::new();
        for idx in indices {
            let path = self.hits[idx].path.clone();
            if trash::delete(&path).is_ok() {
                trashed += 1;
                self.selected_hits.remove(&path);
                removed_paths.insert(path);
            } else {
                failed += 1;
            }
        }
        if !removed_paths.is_empty() {
            self.hits.retain(|h| !removed_paths.contains(&h.path));
        }
        self.confirm_mass_trash = false;
        self.status_toast = if failed == 0 {
            format!("Moved {trashed} file(s) to Trash.")
        } else {
            format!("Moved {trashed} file(s) to Trash ({failed} failed).")
        };
    }

    fn mass_rename_extension(&mut self) {
        let ext = self.mass_ext.trim().trim_start_matches('.');
        let indices = self.target_hit_indices();
        let mut renamed = 0usize;
        let mut skipped = 0usize;
        let mut failed = 0usize;

        for idx in indices {
            let old_path = self.hits[idx].path.clone();
            let new_path = old_path.with_extension(ext);
            if new_path == old_path || new_path.exists() {
                skipped += 1;
                continue;
            }
            match std::fs::rename(&old_path, &new_path) {
                Ok(_) => {
                    if self.selected_hits.remove(&old_path) {
                        self.selected_hits.insert(new_path.clone());
                    }
                    self.hits[idx].path = new_path;
                    renamed += 1;
                }
                Err(_) => failed += 1,
            }
        }
        self.status_toast = format!(
            "Extension rename: {renamed} renamed, {skipped} skipped (unchanged/exists), {failed} failed."
        );
    }

    fn mass_find_replace_names(&mut self) {
        let find = self.mass_find.as_str();
        if find.is_empty() {
            self.status_toast = "Enter text to find in filenames.".into();
            return;
        }
        let replace = self.mass_replace.as_str();
        let indices = self.target_hit_indices();
        let mut renamed = 0usize;
        let mut skipped = 0usize;
        let mut failed = 0usize;

        for idx in indices {
            let old_path = self.hits[idx].path.clone();
            let Some(name) = old_path.file_name().map(|n| n.to_string_lossy().to_string()) else {
                skipped += 1;
                continue;
            };
            let new_name = name.replace(find, replace);
            if new_name == name || new_name.is_empty() {
                skipped += 1;
                continue;
            }
            let new_path = old_path.with_file_name(&new_name);
            if new_path.exists() {
                skipped += 1;
                continue;
            }
            match std::fs::rename(&old_path, &new_path) {
                Ok(_) => {
                    if self.selected_hits.remove(&old_path) {
                        self.selected_hits.insert(new_path.clone());
                    }
                    self.hits[idx].path = new_path;
                    renamed += 1;
                }
                Err(_) => failed += 1,
            }
        }
        self.status_toast = format!(
            "Filename replace: {renamed} renamed, {skipped} skipped, {failed} failed."
        );
    }

    fn mass_transfer_hits(&mut self, move_files: bool) {
        let dest_dir = PathBuf::from(self.mass_dest_folder.trim());
        if !dest_dir.is_dir() {
            self.status_toast = "Destination folder does not exist.".into();
            return;
        }
        let indices = self.target_hit_indices();
        let mut done = 0usize;
        let mut skipped = 0usize;
        let mut failed = 0usize;

        for idx in indices {
            let old_path = self.hits[idx].path.clone();
            let Some(fname) = old_path.file_name() else {
                skipped += 1;
                continue;
            };
            let new_path = dest_dir.join(fname);
            if new_path == old_path || new_path.exists() {
                skipped += 1;
                continue;
            }
            let res = if move_files {
                std::fs::rename(&old_path, &new_path)
            } else {
                std::fs::copy(&old_path, &new_path).map(|_| ())
            };
            match res {
                Ok(_) => {
                    if move_files {
                        if self.selected_hits.remove(&old_path) {
                            self.selected_hits.insert(new_path.clone());
                        }
                        self.hits[idx].path = new_path;
                    }
                    done += 1;
                }
                Err(_) => failed += 1,
            }
        }
        let verb = if move_files { "Moved" } else { "Copied" };
        self.status_toast = format!("{verb} {done} file(s), {skipped} skipped, {failed} failed.");
    }

    fn mass_copy_paths(&mut self, ctx: &egui::Context) {
        let indices = self.target_hit_indices();
        let paths: Vec<String> = indices
            .iter()
            .map(|&i| self.hits[i].path.display().to_string())
            .collect();
        let count = paths.len();
        ctx.copy_text(paths.join("\n"));
        self.status_toast = format!("Copied {count} path(s) to clipboard.");
    }

    fn ui_search_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.label("Folder:");
            ui.add(
                egui::TextEdit::singleline(&mut self.config.search_root)
                    .desired_width(300.0)
                    .hint_text("/home/user"),
            );
            if breeze_tool_btn(ui, BreezeIcon::FolderOpen, Some("Browse"), false, "Choose search root").clicked() {
                self.spawn_folder_picker(ctx);
            }
            if breeze_tool_btn(ui, BreezeIcon::Refresh, Some("Reindex"), false, "Rebuild persistent file index").clicked() {
                self.config.save();
                self.start_index_load(ctx, true);
            }
            if breeze_tool_btn(
                ui,
                BreezeIcon::Hidden,
                None,
                self.config.include_hidden,
                "Toggle hidden files",
            )
            .clicked()
            {
                self.config.include_hidden = !self.config.include_hidden;
                self.config.save();
                self.start_index_load(ctx, true);
            }
        });

        ui.add_space(6.0);

        ui.horizontal(|ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .desired_width(300.0)
                    .hint_text("Search file names (instant) and contents..."),
            );
            if self.focus_search_next {
                resp.request_focus();
                self.focus_search_next = false;
            }
            let enter_pressed = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if resp.changed() && self.instant_index_search && self.search_mode != SearchMode::ContentOnly {
                self.run_instant_index_query();
            }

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

            ui.checkbox(&mut self.instant_index_search, "Instant");
            ui.checkbox(&mut self.case_sensitive, "Case");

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

        if let Some(rx) = &self.mass_dest_rx {
            if let Ok(dir) = rx.try_recv() {
                self.mass_dest_folder = dir;
                self.mass_dest_rx = None;
            }
        }

        if !self.hits.is_empty() {
            let target_count = if self.selected_hits.is_empty() {
                self.hits.len()
            } else {
                self.selected_hits.len()
            };
            let scope_label = if self.selected_hits.is_empty() {
                format!("All {target_count} hit(s)")
            } else {
                format!("{target_count} selected")
            };

            egui::CollapsingHeader::new(format!("Mass Actions ({scope_label})"))
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui.small_button("Select Page").clicked() {
                            for h in &self.hits[start..end] {
                                self.selected_hits.insert(h.path.clone());
                            }
                            self.confirm_mass_trash = false;
                        }
                        if ui.small_button("Select All").clicked() {
                            for h in &self.hits {
                                self.selected_hits.insert(h.path.clone());
                            }
                            self.confirm_mass_trash = false;
                        }
                        if ui.small_button("Clear").clicked() {
                            self.selected_hits.clear();
                            self.confirm_mass_trash = false;
                        }
                        ui.separator();
                        if ui.small_button("Copy Paths").clicked() {
                            self.mass_copy_paths(ctx);
                        }
                        if self.confirm_mass_trash {
                            if ui
                                .small_button(
                                    egui::RichText::new(format!("Confirm Trash ({target_count})"))
                                        .color(egui::Color32::from_rgb(0xe7, 0x4c, 0x3c))
                                        .strong(),
                                )
                                .clicked()
                            {
                                self.mass_trash_hits();
                            }
                            if ui.small_button("Cancel").clicked() {
                                self.confirm_mass_trash = false;
                            }
                        } else if ui
                            .small_button(
                                egui::RichText::new(format!("Trash ({target_count})"))
                                    .color(egui::Color32::from_rgb(0xe7, 0x4c, 0x3c)),
                            )
                            .clicked()
                        {
                            self.confirm_mass_trash = true;
                        }
                    });

                    ui.horizontal_wrapped(|ui| {
                        ui.label("New Ext:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.mass_ext)
                                .hint_text("e.g. txt")
                                .desired_width(64.0),
                        );
                        if ui.small_button("Rename Ext").clicked() {
                            self.mass_rename_extension();
                        }
                        ui.separator();
                        ui.label("Find:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.mass_find)
                                .hint_text("substring")
                                .desired_width(90.0),
                        );
                        ui.label("Replace:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.mass_replace)
                                .hint_text("replacement")
                                .desired_width(90.0),
                        );
                        if ui.small_button("Rename").clicked() {
                            self.mass_find_replace_names();
                        }
                    });

                    ui.horizontal_wrapped(|ui| {
                        ui.label("Dest:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.mass_dest_folder)
                                .hint_text("Destination folder...")
                                .desired_width(240.0),
                        );
                        if ui.small_button("Browse").clicked() && self.mass_dest_rx.is_none() {
                            let initial = if self.mass_dest_folder.is_empty() {
                                self.config.search_root.clone()
                            } else {
                                self.mass_dest_folder.clone()
                            };
                            let (tx, rx) = mpsc::channel();
                            let repaint_ctx = ctx.clone();
                            self.mass_dest_rx = Some(rx);
                            std::thread::spawn(move || {
                                if let Some(dir) = pick_folder(&initial) {
                                    let _ = tx.send(dir);
                                    repaint_ctx.request_repaint();
                                }
                            });
                        }
                        if ui.small_button("Move").clicked() {
                            self.mass_transfer_hits(true);
                        }
                        if ui.small_button("Copy").clicked() {
                            self.mass_transfer_hits(false);
                        }
                    });
                });
            ui.separator();
        }

        let mut trashed_idx: Option<usize> = None;
        let mut clicked_preview: Option<PathBuf> = None;
        let start = self.search_page * PAGE_SIZE;
        let end = (start + PAGE_SIZE).min(self.hits.len());
        egui::ScrollArea::vertical().id_salt("search_scroll").show(ui, |ui| {
            for idx in start..end {
                let hit = &self.hits[idx];
                let card_resp = card_frame(self.config.dark_mode).show(ui, |ui| {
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

                    ui.horizontal(|ui| {
                        let mut checked = self.selected_hits.contains(&hit.path);
                        if ui.checkbox(&mut checked, "").changed() {
                            if checked {
                                self.selected_hits.insert(hit.path.clone());
                            } else {
                                self.selected_hits.remove(&hit.path);
                            }
                            self.confirm_mass_trash = false;
                        }
                        let (badge, color) = match hit.match_kind {
                            MatchKind::Both => ("Name+Content", egui::Color32::from_rgb(0x3d, 0xae, 0xe9)),
                            MatchKind::Name => ("Name", egui::Color32::from_rgb(0x2e, 0xcc, 0x71)),
                            MatchKind::Content => ("Content", egui::Color32::from_rgb(0xf3, 0x9c, 0x12)),
                        };
                        pill_badge(ui, badge, color);

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .small_button(
                                    egui::RichText::new("Trash")
                                        .color(egui::Color32::from_rgb(0xe7, 0x4c, 0x3c)),
                                )
                                .clicked()
                            {
                                trashed_idx = Some(idx);
                            }
                            if ui.small_button("Preview").clicked() {
                                clicked_preview = Some(hit.path.clone());
                                self.show_preview = true;
                            }
                            if ui.small_button("Folder").clicked() {
                                if let Some(p) = hit.path.parent() {
                                    let _ = open::that(p);
                                }
                            }
                            if ui.small_button("Open").clicked() {
                                let _ = open::that(&hit.path);
                            }

                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Label::new(
                                            egui::RichText::new(format!(
                                                "{fname}  • {} • {}",
                                                format_modified(hit.modified),
                                                format_bytes(hit.size)
                                            ))
                                            .strong(),
                                        )
                                        .truncate()
                                        .sense(egui::Sense::click()),
                                    )
                                    .clicked()
                                {
                                    clicked_preview = Some(hit.path.clone());
                                }
                            });
                        });
                    });
                    ui.add(
                        egui::Label::new(egui::RichText::new(parent).small().weak()).truncate(),
                    );
                    let snippet_text = if let (Some(ln), Some(snippet)) = (hit.line_number, &hit.snippet) {
                        format!("Line {ln}: {snippet}")
                    } else {
                        " ".to_string()
                    };
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(snippet_text).monospace().small(),
                        )
                        .truncate(),
                    );
                });
                if card_resp.response.clicked() {
                    clicked_preview = Some(hit.path.clone());
                }
                ui.add_space(4.0);
            }
        });

        if let Some(p) = clicked_preview {
            self.set_preview_target(p);
        }
        if let Some(idx) = trashed_idx {
            let path = self.hits[idx].path.clone();
            if self.trash_file(&path) {
                self.hits.remove(idx);
            }
        }
    }

    fn ui_duplicates_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Folder:");
            ui.add(
                egui::TextEdit::singleline(&mut self.config.search_root)
                    .desired_width(300.0)
                    .hint_text("/home/user"),
            );
            if breeze_tool_btn(ui, BreezeIcon::FolderOpen, Some("Browse"), false, "Pick folder").clicked() {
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
        ui.horizontal_wrapped(|ui| {
            ui.label("Auto-Select Rule:");
            let prev_rule = self.dup_rule;
            egui::ComboBox::from_id_salt("dup_rule_combo")
                .selected_text(self.dup_rule.label())
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.dup_rule, DupKeepRule::Smart, "Smart Recommended");
                    ui.selectable_value(&mut self.dup_rule, DupKeepRule::KeepNewest, "Keep Newest");
                    ui.selectable_value(&mut self.dup_rule, DupKeepRule::KeepOldest, "Keep Oldest");
                    ui.selectable_value(&mut self.dup_rule, DupKeepRule::KeepShortestPath, "Keep Shortest Path");
                });
            if prev_rule != self.dup_rule && !self.dup_groups.is_empty() {
                apply_smart_rules(&mut self.dup_groups, self.dup_rule, &self.protected_roots);
            }

            if ui.small_button("Protect Reference Folder...").clicked() && self.protect_folder_rx.is_none() {
                let initial = self.config.search_root.clone();
                let (tx, rx) = mpsc::channel();
                let c = ctx.clone();
                self.protect_folder_rx = Some(rx);
                std::thread::spawn(move || {
                    if let Some(dir) = pick_folder(&initial) {
                        let _ = tx.send(dir);
                        c.request_repaint();
                    }
                });
            }
            if !self.protected_roots.is_empty() && ui.small_button("Clear Protected").clicked() {
                self.protected_roots.clear();
                apply_smart_rules(&mut self.dup_groups, self.dup_rule, &self.protected_roots);
            }
        });

        if !self.protected_roots.is_empty() {
            let joined = self
                .protected_roots
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            ui.label(egui::RichText::new(format!("Protected reference folders: {joined}")).small().weak());
        }

        ui.label(egui::RichText::new(&self.dup_status).weak());

        let mut to_trash: Vec<PathBuf> = Vec::new();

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
                if ui.small_button("Select Recommended Deletions").clicked() {
                    self.selected_dups.clear();
                    for group in &self.dup_groups {
                        for f in &group.files {
                            if !f.recommended_keep && !is_protected_reference_path(&f.path, &self.protected_roots) {
                                self.selected_dups.insert(f.path.clone());
                            }
                        }
                    }
                    self.status_toast = format!("Selected {} recommended deletion(s).", self.selected_dups.len());
                }
                if ui
                    .add_enabled(
                        !self.selected_dups.is_empty(),
                        egui::Button::new(
                            egui::RichText::new(format!("Trash Selected ({})", self.selected_dups.len()))
                                .color(egui::Color32::from_rgb(0xe7, 0x4c, 0x3c)),
                        ),
                    )
                    .clicked()
                {
                    to_trash.extend(self.selected_dups.iter().cloned());
                    self.selected_dups.clear();
                }
                if ui.small_button("Replace with Hardlinks").clicked() {
                    let mut linked = 0usize;
                    let mut failed = 0usize;
                    for group in &self.dup_groups {
                        let Some(orig) = group.files.iter().find(|f| f.recommended_keep).or_else(|| group.files.first()) else {
                            continue;
                        };
                        for f in &group.files {
                            if f.path != orig.path
                                && !f.recommended_keep
                                && (self.selected_dups.is_empty() || self.selected_dups.contains(&f.path))
                                && !is_protected_reference_path(&f.path, &self.protected_roots)
                            {
                                match replace_with_hardlink(&orig.path, &f.path) {
                                    Ok(_) => linked += 1,
                                    Err(_) => failed += 1,
                                }
                            }
                        }
                    }
                    self.status_toast = format!("Hardlinked {linked} file(s) ({failed} failed).");
                }
                if ui.small_button("Export Cleanup Script").clicked() && self.export_script_rx.is_none() {
                    let (tx, rx) = mpsc::channel();
                    let c = ctx.clone();
                    self.export_script_rx = Some(rx);
                    std::thread::spawn(move || {
                        if let Some(p) = rfd::FileDialog::new()
                            .set_file_name("agydesk_cleanup.sh")
                            .save_file()
                        {
                            let _ = tx.send(p);
                            c.request_repaint();
                        }
                    });
                }

                let rec_count: usize = self
                    .dup_groups
                    .iter()
                    .map(|g| g.files.iter().filter(|f| !f.recommended_keep).count())
                    .sum();
                if rec_count > 0 {
                    ui.separator();
                    if self.confirm_dup_trash_all {
                        if ui
                            .small_button(
                                egui::RichText::new(format!("Confirm Trash All ({rec_count})"))
                                    .color(egui::Color32::from_rgb(0xe7, 0x4c, 0x3c))
                                    .strong(),
                            )
                            .clicked()
                        {
                            for group in &self.dup_groups {
                                for f in group.files.iter().filter(|f| !f.recommended_keep) {
                                    to_trash.push(f.path.clone());
                                }
                            }
                            self.confirm_dup_trash_all = false;
                        }
                        if ui.small_button("Cancel").clicked() {
                            self.confirm_dup_trash_all = false;
                        }
                    } else if ui
                        .small_button(
                            egui::RichText::new(format!("Trash All Recommended ({rec_count})"))
                                .color(egui::Color32::from_rgb(0xe7, 0x4c, 0x3c)),
                        )
                        .clicked()
                    {
                        self.confirm_dup_trash_all = true;
                    }
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.label("Bulk clean folder:");
                egui::ComboBox::from_id_salt("bulk_folder_combo")
                    .width(300.0)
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
                                .filter(|f| {
                                    f.path.starts_with(target)
                                        && !is_protected_reference_path(&f.path, &self.protected_roots)
                                })
                                .count();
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
                            .filter(|f| {
                                f.path.starts_with(target)
                                    && !is_protected_reference_path(&f.path, &self.protected_roots)
                            })
                            .filter(|f| !f.recommended_keep)
                            .map(|f| &f.path)
                            .collect();
                        let max_removable = group.files.len().saturating_sub(1);
                        if matching.len() > max_removable {
                            matching.drain(0..(matching.len() - max_removable));
                        }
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
        let mut clicked_preview: Option<PathBuf> = None;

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
                            egui::RichText::new(format!("BLAKE3: {}", &group.hash[..12.min(group.hash.len())]))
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

                        ui.horizontal(|ui| {
                            let mut checked = self.selected_dups.contains(&file.path);
                            if ui.checkbox(&mut checked, "").changed() {
                                if checked {
                                    self.selected_dups.insert(file.path.clone());
                                } else {
                                    self.selected_dups.remove(&file.path);
                                }
                            }
                            if file.recommended_keep {
                                pill_badge(ui, "KEEP", egui::Color32::from_rgb(0x2e, 0xcc, 0x71));
                            } else {
                                pill_badge(ui, "DELETE", egui::Color32::from_rgb(0xe7, 0x4c, 0x3c));
                            }

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui
                                    .small_button(
                                        egui::RichText::new("Trash")
                                            .color(egui::Color32::from_rgb(0xe7, 0x4c, 0x3c)),
                                    )
                                    .clicked()
                                {
                                    to_trash.push(file.path.clone());
                                }
                                if ui.small_button("Folder").clicked() {
                                    if let Some(p) = file.path.parent() {
                                        let _ = open::that(p);
                                    }
                                }
                                if ui.small_button("Open").clicked() {
                                    let _ = open::that(&file.path);
                                }

                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    if ui
                                        .add(
                                            egui::Label::new(
                                                egui::RichText::new(format!(
                                                    "{fname}  • {} • {}",
                                                    format_modified(file.modified),
                                                    file.suggestion_reason
                                                ))
                                                .strong(),
                                            )
                                            .truncate()
                                            .sense(egui::Sense::click()),
                                        )
                                        .clicked()
                                    {
                                        clicked_preview = Some(file.path.clone());
                                    }
                                });
                            });
                        });
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!("    {parent}")).small().weak(),
                            )
                            .truncate(),
                        );
                    }
                });
                ui.add_space(12.0);
            }
        });

        if let Some(p) = clicked_preview {
            self.set_preview_target(p);
        }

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

            let current_mode = self.config.resolved_theme_mode();
            let mut next_mode = current_mode;
            ui.horizontal(|ui| {
                ui.label("Theme:");
                egui::ComboBox::from_id_salt("theme_mode_combo")
                    .selected_text(match current_mode {
                        ThemeMode::SystemKde => "System (KDE Breeze)",
                        ThemeMode::Dark => "Breeze Dark",
                        ThemeMode::Light => "Breeze Light",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut next_mode, ThemeMode::SystemKde, "System (KDE Breeze)");
                        ui.selectable_value(&mut next_mode, ThemeMode::Dark, "Breeze Dark");
                        ui.selectable_value(&mut next_mode, ThemeMode::Light, "Breeze Light");
                    });
            });
            if next_mode != current_mode {
                self.config.set_theme_mode(next_mode);
                apply_breeze_style(ctx, next_mode);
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

            ui.horizontal(|ui| {
                ui.label("Junk file patterns (comma-separated):");
                if ui
                    .add(egui::TextEdit::singleline(&mut self.bad_exts_text).desired_width(320.0))
                    .changed()
                {
                    self.config.bad_extensions = self
                        .bad_exts_text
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
                egui::RichText::new("Format: Ctrl+K, Space, Enter, Delete, Ctrl+1, Ctrl+,")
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

                ui.label("Toggle Preview Pane:");
                if ui.text_edit_singleline(&mut self.config.hotkey_toggle_preview).changed() {
                    self.config.save();
                }
                ui.end_row();

                ui.label("Open Selected File:");
                if ui.text_edit_singleline(&mut self.config.hotkey_open_selected).changed() {
                    self.config.save();
                }
                ui.end_row();

                ui.label("Trash Selected File:");
                if ui.text_edit_singleline(&mut self.config.hotkey_trash_selected).changed() {
                    self.config.save();
                }
                ui.end_row();
            });

            ui.add_space(12.0);
            if ui.button("Reset Settings & Hotkeys to Defaults").clicked() {
                self.config = AppConfig::default();
                self.exclude_dirs_text = self.config.exclude_dirs.join(", ");
                self.bad_exts_text = self.config.bad_extensions.join(", ");
                let mode = self.config.resolved_theme_mode();
                self.config.set_theme_mode(mode);
                apply_breeze_style(ctx, mode);
                self.config.save();
                self.status_toast = "Settings reset to defaults.".into();
            }
        });
    }
}

impl eframe::App for AgyDeskApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_hotkeys(ctx);
        let scroll_zoom = ctx.input(|i| {
            if i.modifiers.command || i.modifiers.ctrl {
                i.raw_scroll_delta.y
            } else {
                0.0
            }
        });
        if scroll_zoom.abs() > 0.0 {
            let factor = if scroll_zoom > 0.0 { 1.1 } else { 1.0 / 1.1 };
            let next = (ctx.zoom_factor() * factor).clamp(0.6, 2.5);
            ctx.set_zoom_factor(next);
        }
        self.poll_workers(ctx);

        egui::TopBottomPanel::top("top_nav").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.heading("AgyDesk");
                ui.separator();
                if breeze_tool_btn(ui, BreezeIcon::Search, Some("Search"), self.tab == Tab::Search, "File & Content Search").clicked() {
                    self.tab = Tab::Search;
                }
                if breeze_tool_btn(ui, BreezeIcon::Compare, Some("Duplicates"), self.tab == Tab::Duplicates, "Find Duplicate Files").clicked() {
                    self.tab = Tab::Duplicates;
                }
                if breeze_tool_btn(ui, BreezeIcon::Sizes, Some("Disk Bloat"), self.tab == Tab::Bloat, "Visual Treemap & Smart Junk").clicked() {
                    self.tab = Tab::Bloat;
                }
                if breeze_tool_btn(ui, BreezeIcon::ViewGrid, Some("Similar Images"), self.tab == Tab::SimilarImages, "Find Similar Images").clicked() {
                    self.tab = Tab::SimilarImages;
                }
                if breeze_tool_btn(ui, BreezeIcon::Settings, Some("Settings"), self.tab == Tab::Settings, "Settings & Hotkeys").clicked() {
                    self.tab = Tab::Settings;
                }
                if breeze_tool_btn(ui, BreezeIcon::Info, Some("Manual"), self.tab == Tab::Manual, "User Manual").clicked() {
                    self.tab = Tab::Manual;
                }
                if ui.selectable_label(self.tab == Tab::About, "About").clicked() {
                    self.tab = Tab::About;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let theme_icon = if self.config.dark_mode { BreezeIcon::Sun } else { BreezeIcon::Moon };
                    if breeze_tool_btn(ui, theme_icon, None, false, "Toggle Dark/Light Theme").clicked() {
                        let next = if self.config.dark_mode { ThemeMode::Light } else { ThemeMode::Dark };
                        self.config.set_theme_mode(next);
                        apply_breeze_style(ctx, next);
                        self.config.save();
                    }
                    if breeze_tool_btn(ui, BreezeIcon::Preview, Some("Preview"), self.show_preview, "Toggle Preview Pane (Space)").clicked() {
                        self.show_preview = !self.show_preview;
                    }
                });
            });
        });

        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                let msg = if self.status_toast.is_empty() {
                    format!(
                        "Hotkeys: Focus ({}) | Preview ({}) | Open ({}) | Trash ({}) | Settings ({})",
                        self.config.hotkey_focus_search,
                        self.config.hotkey_toggle_preview,
                        self.config.hotkey_open_selected,
                        self.config.hotkey_trash_selected,
                        self.config.hotkey_tab_settings
                    )
                } else {
                    self.status_toast.clone()
                };
                ui.label(egui::RichText::new(msg).small().weak());
            });
        });

        if self.show_preview {
            egui::SidePanel::right("preview_pane")
                .resizable(true)
                .default_width(300.0)
                .min_width(220.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.strong("Instant Preview");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Close").clicked() {
                                self.show_preview = false;
                            }
                        });
                    });
                    ui.separator();
                    if self.preview_path.is_none() {
                        ui.label(egui::RichText::new("Select a file to preview metadata and contents.").weak());
                    } else {
                        ui.label(egui::RichText::new(&self.preview_meta).small());
                        ui.separator();
                        egui::ScrollArea::vertical().id_salt("preview_scroll").show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.preview_text.as_str())
                                    .font(egui::TextStyle::Monospace)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                    }
                });
        }

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Search => self.ui_search_tab(ui, ctx),
            Tab::Duplicates => self.ui_duplicates_tab(ui, ctx),
            Tab::Bloat => self.ui_bloat_tab(ui, ctx),
            Tab::SimilarImages => self.ui_similar_images_tab(ui, ctx),
            Tab::Settings => self.ui_settings_tab(ui, ctx),
            Tab::Manual => self.ui_manual_tab(ui),
            Tab::About => self.ui_about_tab(ui),
        });
    }
}

impl AgyDeskApp {
    fn ui_bloat_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if let Some(rx) = &self.bloat_rx {
            if let Ok(rep) = rx.try_recv() {
                self.bloat_drill_path = Some(rep.tree.path.clone());
                self.bloat_report = Some(rep);
                self.selected_junk.clear();
                self.scanning_bloat = false;
                self.bloat_rx = None;
            }
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !self.scanning_bloat,
                    egui::Button::new(if self.scanning_bloat { "Scanning..." } else { "Scan Disk Bloat" }),
                )
                .clicked()
            {
                let root = PathBuf::from(&self.config.search_root);
                let bad_exts = self.config.bad_extensions.clone();
                let (tx, rx) = std::sync::mpsc::channel();
                self.bloat_rx = Some(rx);
                self.scanning_bloat = true;
                let c = ctx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(scan_bloat_with_extensions(&root, 50, &bad_exts));
                    c.request_repaint();
                });
            }
            if breeze_tool_btn(
                ui,
                BreezeIcon::ViewDetails,
                Some(if self.bloat_show_treemap { "Treemap + Junk" } else { "Lists Only" }),
                self.bloat_show_treemap,
                "Toggle visual treemap",
            )
            .clicked()
            {
                self.bloat_show_treemap = !self.bloat_show_treemap;
            }
            ui.label(egui::RichText::new(format!("Root: {}", self.config.search_root)).weak());
        });
        ui.separator();

        let Some(rep) = self.bloat_report.clone() else {
            ui.label(egui::RichText::new("Click 'Scan Disk Bloat' to map disk usage and find junk files.").weak());
            return;
        };

        if self.bloat_show_treemap {
            let current_path = self
                .bloat_drill_path
                .clone()
                .unwrap_or_else(|| rep.tree.path.clone());
            let node = find_dir_node(&rep.tree, &current_path).unwrap_or(&rep.tree);
            ui.horizontal_wrapped(|ui| {
                if breeze_tool_btn(ui, BreezeIcon::Back, Some("Root"), false, "Reset to scan root").clicked() {
                    self.bloat_drill_path = Some(rep.tree.path.clone());
                }
                if node.path != rep.tree.path {
                    if let Some(parent) = node.path.parent() {
                        if breeze_tool_btn(ui, BreezeIcon::Up, Some("Up"), false, "Parent folder").clicked() {
                            self.bloat_drill_path = Some(parent.to_path_buf());
                        }
                    }
                }
                ui.strong(format!("{} ({})", node.path.display(), format_bytes(node.size)));
            });

            let avail = ui.available_size();
            let map_h = (avail.y * 0.42).clamp(150.0, 260.0);
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(avail.x.max(200.0), map_h), egui::Sense::click());
            let items: Vec<(usize, u64)> = node
                .children
                .iter()
                .enumerate()
                .filter(|(_, c)| c.size > 0)
                .map(|(i, c)| (i, c.size))
                .collect();
            let tiles = squarify_layout(&items, rect);
            let palette = [
                egui::Color32::from_rgb(0x3d, 0xae, 0xe9),
                egui::Color32::from_rgb(0x2e, 0xcc, 0x71),
                egui::Color32::from_rgb(0x9b, 0x59, 0xb6),
                egui::Color32::from_rgb(0xf3, 0x9c, 0x12),
                egui::Color32::from_rgb(0x1a, 0xbc, 0x9c),
                egui::Color32::from_rgb(0xe6, 0x7e, 0x22),
                egui::Color32::from_rgb(0x29, 0x80, 0xb9),
            ];
            let pointer_pos = ui.input(|i| i.pointer.hover_pos());
            let mut hovered_tip: Option<String> = None;
            let mut clicked_node: Option<(PathBuf, bool)> = None;

            for (idx, trect) in &tiles {
                let child = &node.children[*idx];
                let base_color = palette[*idx % palette.len()];
                let is_hov = pointer_pos.map(|p| trect.contains(p)).unwrap_or(false);
                let fill = if is_hov { base_color.linear_multiply(1.18) } else { base_color };
                ui.painter().rect_filled(*trect, egui::CornerRadius::same(2), fill);
                ui.painter().rect_stroke(
                    *trect,
                    egui::CornerRadius::same(2),
                    egui::Stroke::new(1.0_f32, egui::Color32::from_gray(28)),
                    egui::StrokeKind::Inside,
                );
                if trect.width() > 54.0 && trect.height() > 22.0 {
                    let lbl = format!("{}\n{}", child.name, format_bytes(child.size));
                    ui.painter().text(
                        trect.left_top() + egui::vec2(4.0, 3.0),
                        egui::Align2::LEFT_TOP,
                        lbl,
                        egui::FontId::proportional(11.0),
                        egui::Color32::WHITE,
                    );
                }
                if is_hov {
                    let pct = if node.size > 0 {
                        (child.size as f64 / node.size as f64) * 100.0
                    } else {
                        0.0
                    };
                    hovered_tip = Some(format!("{} — {} ({:.1}%)", child.path.display(), format_bytes(child.size), pct));
                    if resp.clicked() {
                        clicked_node = Some((child.path.clone(), child.is_dir));
                    }
                }
            }
            if let Some(tip) = hovered_tip {
                resp.on_hover_text(tip);
            }
            if let Some((path, is_dir)) = clicked_node {
                if is_dir {
                    self.bloat_drill_path = Some(path);
                } else {
                    self.set_preview_target(path);
                }
            }
            ui.separator();
        }

        let total_junk = rep.empty_dirs.len()
            + rep.zero_byte_files.len()
            + rep.broken_symlinks.len()
            + rep.bad_extensions.len();

        ui.horizontal_wrapped(|ui| {
            if ui.small_button(format!("Select All Junk ({total_junk})")).clicked() {
                self.selected_junk.clear();
                self.selected_junk.extend(rep.empty_dirs.iter().cloned());
                self.selected_junk.extend(rep.zero_byte_files.iter().cloned());
                self.selected_junk.extend(rep.broken_symlinks.iter().cloned());
                self.selected_junk.extend(rep.bad_extensions.iter().cloned());
            }
            if breeze_tool_btn(
                ui,
                BreezeIcon::Clean,
                Some(&format!("Trash Selected Junk ({})", self.selected_junk.len())),
                false,
                "Move selected junk items to Trash",
            )
            .clicked()
                && !self.selected_junk.is_empty()
            {
                let items: Vec<PathBuf> = self.selected_junk.drain().collect();
                let mut trashed = 0usize;
                for p in &items {
                    if trash::delete(p).is_ok() {
                        trashed += 1;
                    }
                }
                if let Some(ref mut r) = self.bloat_report {
                    let set: HashSet<PathBuf> = items.into_iter().collect();
                    r.empty_dirs.retain(|p| !set.contains(p));
                    r.zero_byte_files.retain(|p| !set.contains(p));
                    r.broken_symlinks.retain(|p| !set.contains(p));
                    r.bad_extensions.retain(|p| !set.contains(p));
                }
                self.status_toast = format!("Moved {trashed} junk item(s) to Trash.");
            }
        });

        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading(format!("Largest Files ({})", rep.largest_files.len()));
            for (path, size) in &rep.largest_files {
                ui.horizontal(|ui| {
                    ui.monospace(format!("{:>9.2} MB", *size as f64 / (1024.0 * 1024.0)));
                    ui.label(path.display().to_string());
                });
            }
            self.ui_junk_section(ui, "Empty Directories", &rep.empty_dirs);
            self.ui_junk_section(ui, "Zero-Byte Files", &rep.zero_byte_files);
            self.ui_junk_section(ui, "Broken Symlinks", &rep.broken_symlinks);
            self.ui_junk_section(ui, "Junk Extensions (.tmp/.bak/~)", &rep.bad_extensions);
        });
    }

    fn ui_junk_section(&mut self, ui: &mut egui::Ui, title: &str, items: &[PathBuf]) {
        ui.separator();
        ui.heading(format!("{title} ({})", items.len()));
        for p in items.iter().take(100) {
            let mut checked = self.selected_junk.contains(p);
            if ui.checkbox(&mut checked, p.display().to_string()).changed() {
                if checked {
                    self.selected_junk.insert(p.clone());
                } else {
                    self.selected_junk.remove(p);
                }
            }
        }
    }

    fn ui_similar_images_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if let Some(rx) = &self.sim_rx {
            if let Ok(groups) = rx.try_recv() {
                self.sim_groups = groups;
                self.scanning_sim = false;
                self.sim_rx = None;
            }
        }
        ui.horizontal(|ui| {
            ui.label("Max Hamming Distance:");
            ui.add(egui::Slider::new(&mut self.sim_max_dist, 0..=16));
            if ui
                .add_enabled(
                    !self.scanning_sim,
                    egui::Button::new(if self.scanning_sim { "Scanning..." } else { "Scan Similar Images" }),
                )
                .clicked()
            {
                let root = PathBuf::from(&self.config.search_root);
                let dist = self.sim_max_dist;
                let (tx, rx) = std::sync::mpsc::channel();
                self.sim_rx = Some(rx);
                self.scanning_sim = true;
                let c = ctx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(crate::similar_images::find_similar_images(&root, dist));
                    c.request_repaint();
                });
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().show(ui, |ui| {
            for (idx, grp) in self.sim_groups.iter().enumerate() {
                ui.strong(format!("Group {} ({} images)", idx + 1, grp.files.len()));
                for p in &grp.files {
                    ui.label(format!("  {}", p.display()));
                }
            }
        });
    }

    fn ui_manual_tab(&self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading("AgyDesk User Manual");
            ui.add_space(6.0);

            card_frame(self.config.dark_mode).show(ui, |ui| {
                ui.strong("1. Instant Search & Content Scan");
                ui.label("• Persistent binary index provides <20 ms as-you-type filename matches.");
                ui.label("• Mode: Name+Content searches filenames and file contents; Name Only or Content Only narrows the scan.");
            });
            ui.add_space(6.0);

            card_frame(self.config.dark_mode).show(ui, |ui| {
                ui.strong("2. Duplicates & Smart Rules");
                ui.label("• Uses persistent BLAKE3 partial+full hash cache so unchanged files skip disk re-reads.");
                ui.label("• Smart Auto-Select supports Keep Newest, Keep Oldest, Keep Shortest Path, and Protected Reference Folders.");
                ui.label("• Replace duplicates with hardlinks or export an rmlint-style shell cleanup script.");
            });
            ui.add_space(6.0);

            card_frame(self.config.dark_mode).show(ui, |ui| {
                ui.strong("3. Visual Disk Bloat Map & Smart Junk");
                ui.label("• Interactive squarified treemap with click-to-drill-down and breadcrumbs.");
                ui.label("• Collects empty folders, zero-byte files, broken symlinks, and configurable junk extensions.");
            });
            ui.add_space(6.0);

            card_frame(self.config.dark_mode).show(ui, |ui| {
                ui.strong("4. Shortcuts & Preview");
                ui.label(format!("• Focus Search: {}", self.config.hotkey_focus_search));
                ui.label(format!("• Toggle Preview: {}", self.config.hotkey_toggle_preview));
                ui.label(format!(
                    "• Open / Trash Selected: {} / {}",
                    self.config.hotkey_open_selected, self.config.hotkey_trash_selected
                ));
            });
        });
    }

    fn ui_about_tab(&self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading(format!("AgyDesk v{}", env!("CARGO_PKG_VERSION")));
            ui.label(egui::RichText::new("Fast desktop file search & duplicate finder").weak());
            ui.add_space(8.0);

            card_frame(self.config.dark_mode).show(ui, |ui| {
                ui.strong("Overview");
                ui.label("AgyDesk is a lightweight desktop utility styled after KDE Breeze.");
                ui.label("It combines incremental file indexing, content search, BLAKE3 duplicate detection, and visual disk bloat mapping.");
            });
        });
    }
}

fn find_dir_node<'a>(node: &'a DirNode, target: &Path) -> Option<&'a DirNode> {
    if node.path == target {
        return Some(node);
    }
    for c in &node.children {
        if target.starts_with(&c.path) {
            if let Some(found) = find_dir_node(c, target) {
                return Some(found);
            }
        }
    }
    None
}

fn squarify_layout(items: &[(usize, u64)], rect: egui::Rect) -> Vec<(usize, egui::Rect)> {
    let total: u64 = items.iter().map(|(_, s)| *s).sum();
    if total == 0 || rect.width() <= 2.0 || rect.height() <= 2.0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(items.len());
    let mut cur = rect;
    let mut i = 0;
    while i < items.len() && cur.width() > 2.0 && cur.height() > 2.0 {
        let rem_total: u64 = items[i..].iter().map(|(_, s)| *s).sum();
        if rem_total == 0 {
            break;
        }
        let horizontal = cur.width() >= cur.height();
        let side = if horizontal { cur.height() } else { cur.width() };
        let area = (cur.width() * cur.height()) as f64;
        let mut row: Vec<(usize, u64)> = Vec::new();
        let mut row_sum: u64 = 0;
        let mut best_ratio = f64::INFINITY;

        while i < items.len() {
            let candidate = items[i];
            let next_sum = row_sum + candidate.1;
            let row_area = area * (next_sum as f64 / rem_total as f64);
            let row_thick = (row_area / side as f64).max(1.0);
            let mut worst = 0.0f64;
            for &(_, s) in row.iter().chain(std::iter::once(&candidate)) {
                let item_area = area * (s as f64 / rem_total as f64);
                let item_len = (item_area / row_thick).max(1.0);
                let r = (row_thick / item_len).max(item_len / row_thick);
                if r > worst {
                    worst = r;
                }
            }
            if !row.is_empty() && worst > best_ratio {
                break;
            }
            best_ratio = worst;
            row.push(candidate);
            row_sum = next_sum;
            i += 1;
        }

        let frac = (row_sum as f32 / rem_total as f32).clamp(0.0, 1.0);
        if horizontal {
            let strip_w = cur.width() * frac;
            let mut y = cur.min.y;
            for (idx, s) in &row {
                let h = if row_sum > 0 {
                    cur.height() * (*s as f32 / row_sum as f32)
                } else {
                    0.0
                };
                out.push((*idx, egui::Rect::from_min_size(egui::pos2(cur.min.x, y), egui::vec2(strip_w, h))));
                y += h;
            }
            cur.min.x += strip_w;
        } else {
            let strip_h = cur.height() * frac;
            let mut x = cur.min.x;
            for (idx, s) in &row {
                let w = if row_sum > 0 {
                    cur.width() * (*s as f32 / row_sum as f32)
                } else {
                    0.0
                };
                out.push((*idx, egui::Rect::from_min_size(egui::pos2(x, cur.min.y), egui::vec2(w, strip_h))));
                x += w;
            }
            cur.min.y += strip_h;
        }
    }
    out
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
        .stroke(egui::Stroke::new(1.0_f32, stroke))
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
    let mut dialog = rfd::FileDialog::new();
    let p = std::path::Path::new(initial);
    if p.is_dir() {
        dialog = dialog.set_directory(p);
    }
    dialog
        .pick_folder()
        .map(|path| path.to_string_lossy().to_string())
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
            "space" => key = Some(egui::Key::Space),
            "enter" | "return" => key = Some(egui::Key::Enter),
            "del" | "delete" => key = Some(egui::Key::Delete),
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
        i.modifiers.command == need_ctrl
            && i.modifiers.alt == need_alt
            && i.modifiers.shift == need_shift
            && i.key_pressed(k)
    })
}

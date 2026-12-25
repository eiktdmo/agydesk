#[cfg(feature = "egui-ui")]
mod app;
mod bloat;
#[cfg(feature = "egui-ui")]
mod breeze_icons;
mod config;
mod duplicates;
mod index;
#[cfg(feature = "egui-ui")]
mod kde_theme;
mod search;
mod similar_images;
mod worker;

#[cfg(feature = "egui-ui")]
use app::AgyDeskApp;
#[cfg(feature = "egui-ui")]
use eframe::egui;

#[cfg(feature = "egui-ui")]
fn load_icon() -> Option<egui::IconData> {
    let bytes = include_bytes!("../assets/icon-64.png");
    let img = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

fn run_cli_if_requested() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        return None;
    }
    match args[1].as_str() {
        "--worker" => Some(worker::run_worker_stdio()),
        "--cli-index-search" => {
            let root = args.get(2).cloned().unwrap_or_else(|| ".".into());
            let query = args.get(3).cloned().unwrap_or_default();
            let include_hidden = args.iter().any(|a| a == "--hidden");
            let respect_gitignore = !args.iter().any(|a| a == "--no-gitignore");
            let limit = args
                .windows(2)
                .find(|w| w[0] == "--limit" || w[0] == "--max")
                .and_then(|w| w[1].parse().ok())
                .unwrap_or(200usize);
            let root_path = std::path::PathBuf::from(&root);
            let idx = index::FileIndex::load_from_cache(&root_path).unwrap_or_else(|| {
                let built = index::FileIndex::build(&root_path, respect_gitignore, include_hidden);
                let _ = built.save_to_cache();
                built
            });
            let hits = idx.search_entries(&query, limit);
            let out: Vec<_> = hits
                .into_iter()
                .map(|e| {
                    serde_json::json!({
                        "path": e.path,
                        "size": e.size,
                        "mtime_secs": e.mtime_secs,
                        "is_dir": e.is_dir,
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string(&out).unwrap_or_else(|_| "[]".into())
            );
            Some(0)
        }
        "--cli-search" => {
            let root = args.get(2).cloned().unwrap_or_else(|| ".".into());
            let query = args.get(3).cloned().unwrap_or_default();
            let mut mode = search::SearchMode::Both;
            let mut case_sensitive = false;
            let mut include_hidden = false;
            let mut respect_gitignore = true;
            let mut max_results = 500usize;
            let mut i = 4;
            while i < args.len() {
                match args[i].as_str() {
                    "--mode" => {
                        if let Some(m) = args.get(i + 1) {
                            mode = match m.as_str() {
                                "name" => search::SearchMode::NameOnly,
                                "content" => search::SearchMode::ContentOnly,
                                _ => search::SearchMode::Both,
                            };
                            i += 1;
                        }
                    }
                    "--case" => case_sensitive = true,
                    "--hidden" => include_hidden = true,
                    "--no-gitignore" => respect_gitignore = false,
                    "--max" => {
                        if let Some(n) = args.get(i + 1).and_then(|s| s.parse().ok()) {
                            max_results = n;
                            i += 1;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            let hits = search::run_search(&search::SearchOptions {
                root: std::path::PathBuf::from(root),
                query,
                mode,
                case_sensitive,
                respect_gitignore,
                include_hidden,
                max_content_bytes: 2 * 1024 * 1024,
                max_results,
                exclude_dirs: vec![".git".into(), "node_modules".into(), "target".into()],
            });
            let out: Vec<_> = hits
                .into_iter()
                .map(|h| {
                    serde_json::json!({
                        "path": h.path.display().to_string(),
                        "size": h.size,
                        "match_kind": format!("{:?}", h.match_kind),
                        "line_num": h.line_number,
                        "snippet": h.snippet,
                    })
                })
                .collect();
            println!("{}", serde_json::to_string(&out).unwrap_or_else(|_| "[]".into()));
            Some(0)
        }
        "--cli-duplicates" => {
            let root = args.get(2).cloned().unwrap_or_else(|| ".".into());
            let same_name = args.iter().any(|a| a == "--same-name");
            let include_hidden = args.iter().any(|a| a == "--hidden");
            let groups = duplicates::find_duplicates(&duplicates::DuplicateScanOptions {
                root: std::path::PathBuf::from(root),
                include_hidden,
                respect_gitignore: true,
                exclude_dirs: vec![".git".into(), "node_modules".into(), "target".into()],
                require_same_name: same_name,
            });
            let out: Vec<_> = groups
                .into_iter()
                .map(|g| {
                    serde_json::json!({
                        "size": g.size,
                        "hash": g.hash,
                        "files": g.files.into_iter().map(|p| p.path.display().to_string()).collect::<Vec<_>>(),
                    })
                })
                .collect();
            println!("{}", serde_json::to_string(&out).unwrap_or_else(|_| "[]".into()));
            Some(0)
        }
        "--cli-bloat" => {
            let root = args.get(2).cloned().unwrap_or_else(|| ".".into());
            let top_n = args
                .windows(2)
                .find(|w| w[0] == "--top")
                .and_then(|w| w[1].parse().ok())
                .unwrap_or(50usize);
            let rep = bloat::scan_bloat(std::path::Path::new(&root), top_n);
            let out = worker::bloat_report_to_json(&rep);
            println!("{}", out);
            Some(0)
        }
        "--cli-similar-images" => {
            let root = args.get(2).cloned().unwrap_or_else(|| ".".into());
            let dist = args
                .windows(2)
                .find(|w| w[0] == "--dist")
                .and_then(|w| w[1].parse().ok())
                .unwrap_or(8u32);
            let groups = similar_images::find_similar_images(std::path::Path::new(&root), dist);
            let out: Vec<_> = groups
                .into_iter()
                .map(|g| {
                    serde_json::json!({
                        "files": g.files.into_iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                    })
                })
                .collect();
            println!("{}", serde_json::to_string(&out).unwrap_or_else(|_| "[]".into()));
            Some(0)
        }
        _ => None,
    }
}

#[cfg(not(feature = "egui-ui"))]
fn main() {
    if let Some(code) = run_cli_if_requested() {
        std::process::exit(code);
    }
    eprintln!(
        "agydesk worker binary built without legacy egui UI. Launch the native Qt6 UI via ~/.local/bin/agydesk (or rebuild with --features egui-ui)."
    );
    std::process::exit(1);
}

#[cfg(feature = "egui-ui")]
fn main() -> eframe::Result<()> {
    if let Some(code) = run_cli_if_requested() {
        std::process::exit(code);
    }
    let launcher_mode = std::env::args().any(|a| a == "--launcher");
    let mut viewport = egui::ViewportBuilder::default()
        .with_app_id("agydesk")
        .with_inner_size(if launcher_mode { [680.0, 420.0] } else { [920.0, 620.0] })
        .with_min_inner_size([520.0, 320.0])
        .with_decorations(!launcher_mode)
        .with_title("AgyDesk — Fast File Search & Duplicate Finder");

    if let Some(icon) = load_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let mut initial_dir: Option<std::path::PathBuf> = None;
    let mut args_iter = std::env::args().skip(1);
    while let Some(arg) = args_iter.next() {
        if arg == "--tab" || arg == "--query" {
            let _ = args_iter.next();
            continue;
        }
        if arg.starts_with("--tab=") || arg.starts_with("--query=") || arg.starts_with('-') {
            continue;
        }
        if initial_dir.is_none() && std::path::Path::new(&arg).is_dir() {
            initial_dir = Some(std::path::PathBuf::from(arg));
        }
    }
    eframe::run_native(
        "AgyDesk",
        options,
        Box::new(move |cc| {
            kde_theme::install_system_fonts(&cc.egui_ctx);
            Ok(Box::new(AgyDeskApp::new(cc, initial_dir)))
        }),
    )
}

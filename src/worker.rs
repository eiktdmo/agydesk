use crate::bloat::{self, BloatReport};
use crate::config::default_bad_extensions;
use crate::duplicates::{
    self, apply_smart_rules, find_duplicates_with_cache, is_protected_reference_path, DupEvent,
    DupKeepRule, DuplicateScanOptions, HashCache,
};
use crate::index::{FileIndex, IndexWatcher};
use crate::search::{self, SearchMode, SearchOptions};
use crate::similar_images;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, UNIX_EPOCH};

pub fn bloat_report_to_json(rep: &BloatReport) -> Value {
    json!({
        "largest_files": rep.largest_files.iter().map(|(p, s)| json!([p.display().to_string(), s])).collect::<Vec<_>>(),
        "empty_dirs": rep.empty_dirs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "broken_symlinks": rep.broken_symlinks.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "zero_byte_files": rep.zero_byte_files.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "bad_extensions": rep.bad_extensions.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "tree": rep.tree,
    })
}

struct WorkerState {
    index: Option<Arc<RwLock<FileIndex>>>,
    watcher: Option<IndexWatcher>,
    index_root: Option<PathBuf>,
    cancel_flag: Arc<AtomicBool>,
    refresh_cancel: Arc<AtomicBool>,
}

impl WorkerState {
    fn new() -> Self {
        Self {
            index: None,
            watcher: None,
            index_root: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            refresh_cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    fn ensure_index(
        &mut self,
        root: &Path,
        respect_gitignore: bool,
        include_hidden: bool,
        force_rebuild: bool,
        cache_override: Option<PathBuf>,
    ) -> (Arc<RwLock<FileIndex>>, bool, usize, u128) {
        let t0 = Instant::now();
        if !force_rebuild {
            if let (Some(existing_root), Some(idx)) = (&self.index_root, &self.index) {
                if existing_root == root {
                    let count = idx.read().map(|g| g.len()).unwrap_or(0);
                    return (Arc::clone(idx), true, count, t0.elapsed().as_millis());
                }
            }
        }

        self.refresh_cancel.store(true, Ordering::Relaxed);
        self.refresh_cancel = Arc::new(AtomicBool::new(false));

        if let Some(mut w) = self.watcher.take() {
            w.stop();
        }

        let cache_file = cache_override.or_else(|| FileIndex::cache_path_for_root(root));
        let (idx, from_cache) = if !force_rebuild {
            let loaded = cache_file
                .as_ref()
                .and_then(|cp| FileIndex::load_from_path(cp, root))
                .or_else(|| FileIndex::load_from_cache(root));
            if let Some(loaded) = loaded {
                (loaded, true)
            } else {
                let built = FileIndex::build(root, respect_gitignore, include_hidden);
                if let Some(ref cp) = cache_file {
                    let _ = built.save_to_path(cp);
                }
                (built, false)
            }
        } else {
            let built = FileIndex::build(root, respect_gitignore, include_hidden);
            if let Some(ref cp) = cache_file {
                let _ = built.save_to_path(cp);
            }
            (built, false)
        };

        let count = idx.len();
        let shared = Arc::new(RwLock::new(idx));
        let watcher = IndexWatcher::start(Arc::clone(&shared), include_hidden, cache_file.clone());
        self.index = Some(Arc::clone(&shared));
        self.watcher = Some(watcher);
        self.index_root = Some(root.to_path_buf());

        if from_cache {
            let shared_bg = Arc::clone(&shared);
            let root_bg = root.to_path_buf();
            let cache_bg = cache_file;
            let cancel_bg = Arc::clone(&self.refresh_cancel);
            std::thread::spawn(move || {
                if let Some(rebuilt) = FileIndex::build_cancellable(
                    &root_bg,
                    respect_gitignore,
                    include_hidden,
                    &cancel_bg,
                ) {
                    if !cancel_bg.load(Ordering::Relaxed) {
                        let changed = if let Ok(mut guard) = shared_bg.write() {
                            if guard.entries != rebuilt.entries {
                                *guard = rebuilt;
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if changed {
                            if let Some(ref cp) = cache_bg {
                                if let Ok(guard) = shared_bg.read() {
                                    let _ = guard.save_to_path(cp);
                                }
                            }
                        }
                    }
                }
            });
        }

        (shared, from_cache, count, t0.elapsed().as_millis())
    }
}

fn write_json(out: &Arc<Mutex<io::BufWriter<io::Stdout>>>, val: &Value) {
    if let Ok(mut w) = out.lock() {
        let _ = writeln!(w, "{val}");
        let _ = w.flush();
    }
}

pub fn run_worker_stdio() -> i32 {
    let stdin = io::stdin();
    let out = Arc::new(Mutex::new(io::BufWriter::new(io::stdout())));
    let mut state = WorkerState::new();

    for line in stdin.lock().lines() {
        let Ok(raw) = line else { break };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                write_json(&out, &json!({"id": Value::Null, "ok": false, "error": format!("Invalid JSON: {e}")}));
                continue;
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        if method == "cancel" {
            state.cancel_flag.store(true, Ordering::Relaxed);
            write_json(&out, &json!({"id": id, "ok": true, "result": {"cancelled": true}}));
            continue;
        }
        if method == "shutdown" {
            state.cancel_flag.store(true, Ordering::Relaxed);
            state.refresh_cancel.store(true, Ordering::Relaxed);
            if let Some(mut w) = state.watcher.take() {
                w.stop();
            }
            write_json(&out, &json!({"id": id, "ok": true, "result": {"shutdown": true}}));
            break;
        }

        if method == "duplicates" {
            state.cancel_flag.store(false, Ordering::Relaxed);
            let out_bg = Arc::clone(&out);
            let cancel_bg = Arc::clone(&state.cancel_flag);
            let method_owned = method.to_string();
            std::thread::spawn(move || {
                let mut tmp_state = WorkerState {
                    index: None,
                    watcher: None,
                    index_root: None,
                    cancel_flag: cancel_bg,
                    refresh_cancel: Arc::new(AtomicBool::new(false)),
                };
                let resp = match handle_method(&mut tmp_state, &method_owned, &params) {
                    Ok(result) => json!({"id": id, "ok": true, "result": result}),
                    Err(err) => json!({"id": id, "ok": false, "error": err}),
                };
                write_json(&out_bg, &resp);
            });
            continue;
        }

        let resp = match handle_method(&mut state, method, &params) {
            Ok(result) => json!({"id": id, "ok": true, "result": result}),
            Err(err) => json!({"id": id, "ok": false, "error": err}),
        };
        write_json(&out, &resp);
    }

    state.refresh_cancel.store(true, Ordering::Relaxed);
    if let Some(mut w) = state.watcher.take() {
        w.stop();
    }
    0
}

fn handle_method(state: &mut WorkerState, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "ping" => Ok(json!({"pong": true})),
        "index_ensure" => {
            let root = PathBuf::from(params.get("root").and_then(|v| v.as_str()).unwrap_or("."));
            let include_hidden = params.get("include_hidden").and_then(|v| v.as_bool()).unwrap_or(false);
            let respect_gitignore = params.get("respect_gitignore").and_then(|v| v.as_bool()).unwrap_or(true);
            let force_rebuild = params.get("force_rebuild").and_then(|v| v.as_bool()).unwrap_or(false);
            let cache_override = params.get("cache_path").and_then(|v| v.as_str()).map(PathBuf::from);
            let (_shared, from_cache, count, elapsed_ms) =
                state.ensure_index(&root, respect_gitignore, include_hidden, force_rebuild, cache_override);
            Ok(json!({
                "count": count,
                "from_cache": from_cache,
                "elapsed_ms": elapsed_ms,
            }))
        }
        "index_search" => {
            let root = PathBuf::from(params.get("root").and_then(|v| v.as_str()).unwrap_or("."));
            let query = params.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(5000) as usize;
            let include_hidden = params.get("include_hidden").and_then(|v| v.as_bool()).unwrap_or(false);
            let respect_gitignore = params.get("respect_gitignore").and_then(|v| v.as_bool()).unwrap_or(true);
            let cache_override = params.get("cache_path").and_then(|v| v.as_str()).map(PathBuf::from);

            let (shared, _from_cache, indexed_count, _build_ms) =
                state.ensure_index(&root, respect_gitignore, include_hidden, false, cache_override);

            let t0 = Instant::now();
            let hits = shared
                .read()
                .map_err(|_| "Index lock poisoned".to_string())?
                .search_entries(query, limit);
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

            let items: Vec<Value> = hits
                .into_iter()
                .map(|e| {
                    let name = Path::new(&e.path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&e.path)
                        .to_string();
                    json!({
                        "path": e.path,
                        "name": name,
                        "size": e.size,
                        "mtime_secs": e.mtime_secs,
                        "is_dir": e.is_dir,
                        "match_kind": "Index",
                    })
                })
                .collect();

            Ok(json!({
                "hits": items,
                "elapsed_ms": elapsed_ms,
                "indexed_count": indexed_count,
            }))
        }
        "search" => {
            let root = PathBuf::from(params.get("root").and_then(|v| v.as_str()).unwrap_or("."));
            let query = params.get("query").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let mode = match params.get("mode").and_then(|v| v.as_str()).unwrap_or("both") {
                "name" => SearchMode::NameOnly,
                "content" => SearchMode::ContentOnly,
                _ => SearchMode::Both,
            };
            let case_sensitive = params.get("case_sensitive").and_then(|v| v.as_bool()).unwrap_or(false);
            let include_hidden = params.get("include_hidden").and_then(|v| v.as_bool()).unwrap_or(false);
            let respect_gitignore = params.get("respect_gitignore").and_then(|v| v.as_bool()).unwrap_or(true);
            let max_results = params.get("max_results").and_then(|v| v.as_u64()).unwrap_or(500) as usize;
            let exclude_dirs: Vec<String> = params
                .get("excluded_dirs")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .filter(|v: &Vec<String>| !v.is_empty())
                .unwrap_or_else(|| vec![".git".into(), "node_modules".into(), "target".into()]);

            let hits = search::run_search(&SearchOptions {
                root,
                query,
                mode,
                case_sensitive,
                respect_gitignore,
                include_hidden,
                max_content_bytes: 2 * 1024 * 1024,
                max_results,
                exclude_dirs,
            });
            let out: Vec<Value> = hits
                .into_iter()
                .map(|h| {
                    json!({
                        "path": h.path.display().to_string(),
                        "size": h.size,
                        "match_kind": format!("{:?}", h.match_kind),
                        "line_num": h.line_number,
                        "snippet": h.snippet,
                    })
                })
                .collect();
            Ok(Value::Array(out))
        }
        "duplicates" => {
            let root = PathBuf::from(params.get("root").and_then(|v| v.as_str()).unwrap_or("."));
            let same_name = params.get("same_name").and_then(|v| v.as_bool()).unwrap_or(false);
            let include_hidden = params.get("include_hidden").and_then(|v| v.as_bool()).unwrap_or(false);
            let respect_gitignore = params.get("respect_gitignore").and_then(|v| v.as_bool()).unwrap_or(true);
            let rule = params
                .get("rule")
                .and_then(|v| v.as_str())
                .map(DupKeepRule::from_str)
                .unwrap_or(DupKeepRule::Smart);
            let protected_roots: Vec<PathBuf> = params
                .get("protected_roots")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(PathBuf::from))
                        .collect()
                })
                .unwrap_or_default();

            let exclude_dirs: Vec<String> = params
                .get("excluded_dirs")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .filter(|v: &Vec<String>| !v.is_empty())
                .unwrap_or_else(|| vec![".git".into(), "node_modules".into(), "target".into()]);

            let opts = DuplicateScanOptions {
                root,
                include_hidden,
                respect_gitignore,
                exclude_dirs,
                require_same_name: same_name,
            };

            let mut cache = HashCache::load_from_disk();
            let (tx, rx) = std::sync::mpsc::channel();
            state.cancel_flag.store(false, Ordering::Relaxed);
            let stats = find_duplicates_with_cache(&opts, &mut cache, Arc::clone(&state.cancel_flag), tx);
            let _ = cache.save_to_disk();

            let mut groups = Vec::new();
            for ev in rx {
                if let DupEvent::Done { groups: g, .. } = ev {
                    groups = g;
                }
            }
            apply_smart_rules(&mut groups, rule, &protected_roots);

            let out_groups: Vec<Value> = groups
                .into_iter()
                .map(|g| {
                    let files_detail: Vec<Value> = g
                        .files
                        .iter()
                        .map(|f| {
                            let mtime_secs = f
                                .modified
                                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                .map(|d| d.as_secs())
                                .unwrap_or(0);
                            json!({
                                "path": f.path.display().to_string(),
                                "mtime_secs": mtime_secs,
                                "recommended_keep": f.recommended_keep,
                                "suggestion_reason": f.suggestion_reason,
                                "protected": is_protected_reference_path(&f.path, &protected_roots),
                            })
                        })
                        .collect();
                    let files_paths: Vec<String> = g.files.iter().map(|f| f.path.display().to_string()).collect();
                    json!({
                        "size": g.size,
                        "hash": g.hash,
                        "files": files_paths,
                        "entries": files_detail,
                    })
                })
                .collect();

            Ok(json!({
                "groups": out_groups,
                "stats": {
                    "groups_found": stats.groups_found,
                    "partial_hashed_from_disk": stats.partial_hashed_from_disk,
                    "full_hashed_from_disk": stats.full_hashed_from_disk,
                    "cache_hits": stats.cache_hits,
                    "cache_entries": cache.len(),
                }
            }))
        }
        "bloat" => {
            let root = PathBuf::from(params.get("root").and_then(|v| v.as_str()).unwrap_or("."));
            let top_n = params.get("top").and_then(|v| v.as_u64()).unwrap_or(50) as usize;
            let bad_exts: Vec<String> = params
                .get("bad_extensions")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect()
                })
                .filter(|v: &Vec<String>| !v.is_empty())
                .unwrap_or_else(default_bad_extensions);
            let rep = bloat::scan_bloat_with_extensions(&root, top_n, &bad_exts);
            Ok(bloat_report_to_json(&rep))
        }
        "similar_images" => {
            let root = PathBuf::from(params.get("root").and_then(|v| v.as_str()).unwrap_or("."));
            let dist = params.get("dist").and_then(|v| v.as_u64()).unwrap_or(8) as u32;
            let groups = similar_images::find_similar_images(&root, dist);
            let out: Vec<Value> = groups
                .into_iter()
                .map(|g| {
                    json!({
                        "files": g.files.into_iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                    })
                })
                .collect();
            Ok(Value::Array(out))
        }
        "replace_hardlink" => {
            let orig = params.get("original").and_then(|v| v.as_str()).ok_or("Missing original")?;
            let dup = params.get("duplicate").and_then(|v| v.as_str()).ok_or("Missing duplicate")?;
            duplicates::replace_with_hardlink(Path::new(orig), Path::new(dup))
                .map_err(|e| e.to_string())?;
            Ok(json!({"replaced": true}))
        }
        "export_cleanup_script" => {
            let out_path = params.get("out_path").and_then(|v| v.as_str()).ok_or("Missing out_path")?;
            let raw_groups = params
                .get("groups")
                .and_then(|v| v.as_array())
                .ok_or("Missing groups")?;
            let groups: Vec<Vec<PathBuf>> = raw_groups
                .iter()
                .filter_map(|g| g.as_array())
                .map(|arr| arr.iter().filter_map(|s| s.as_str().map(PathBuf::from)).collect())
                .collect();
            duplicates::export_cleanup_script(&groups, Path::new(out_path))
                .map_err(|e| e.to_string())?;
            Ok(json!({"exported": out_path}))
        }
        other => Err(format!("Unknown method: {other}")),
    }
}

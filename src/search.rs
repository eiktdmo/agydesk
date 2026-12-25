use ignore::WalkBuilder;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    Both,
    NameOnly,
    ContentOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    Name,
    Content,
    Both,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SearchHit {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub match_kind: MatchKind,
    pub line_number: Option<usize>,
    pub snippet: Option<String>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum SearchEvent {
    Hit(SearchHit),
    Progress { scanned: usize },
    Done {
        scanned: usize,
        elapsed_ms: u128,
        cancelled: bool,
    },
}

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub root: PathBuf,
    pub query: String,
    pub mode: SearchMode,
    pub case_sensitive: bool,
    pub respect_gitignore: bool,
    pub include_hidden: bool,
    pub max_content_bytes: u64,
    pub max_results: usize,
    pub exclude_dirs: Vec<String>,
}

pub fn run_search_streaming(
    opts: &SearchOptions,
    cancel: Arc<AtomicBool>,
    tx: Sender<SearchEvent>,
) {
    let start = Instant::now();
    let query = opts.query.trim();
    if query.is_empty() || !opts.root.exists() {
        let _ = tx.send(SearchEvent::Done {
            scanned: 0,
            elapsed_ms: 0,
            cancelled: false,
        });
        return;
    }

    let needle = Arc::new(if opts.case_sensitive {
        query.to_string()
    } else {
        query.to_lowercase()
    });

    let mut builder = WalkBuilder::new(&opts.root);
    builder
        .hidden(!opts.include_hidden)
        .git_ignore(opts.respect_gitignore)
        .git_global(opts.respect_gitignore)
        .git_exclude(opts.respect_gitignore)
        .max_depth(Some(64));

    let excludes = opts.exclude_dirs.clone();
    builder.filter_entry(move |entry| {
        if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
            if let Some(name) = entry.file_name().to_str() {
                if excludes.iter().any(|ex| ex == name) {
                    return false;
                }
            }
        }
        true
    });

    let scanned = Arc::new(AtomicUsize::new(0));
    let found = Arc::new(AtomicUsize::new(0));
    let mode = opts.mode;
    let case_sensitive = opts.case_sensitive;
    let max_content_bytes = opts.max_content_bytes;
    let max_results = opts.max_results;

    builder.build_parallel().run(|| {
        let needle = Arc::clone(&needle);
        let scanned = Arc::clone(&scanned);
        let found = Arc::clone(&found);
        let cancel = Arc::clone(&cancel);
        let tx = tx.clone();

        Box::new(move |res| {
            if cancel.load(Ordering::Relaxed) || found.load(Ordering::Relaxed) >= max_results {
                return ignore::WalkState::Quit;
            }
            let Ok(entry) = res else {
                return ignore::WalkState::Continue;
            };
            if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                return ignore::WalkState::Continue;
            }

            let s = scanned.fetch_add(1, Ordering::Relaxed) + 1;
            if s % 500 == 0 {
                let _ = tx.send(SearchEvent::Progress { scanned: s });
            }

            let path = entry.path();
            let meta = entry.metadata().ok();
            let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let modified = meta.and_then(|m| m.modified().ok());

            let name_match = if mode != SearchMode::ContentOnly {
                let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if case_sensitive {
                    file_name.contains(needle.as_str())
                } else {
                    file_name.to_lowercase().contains(needle.as_str())
                }
            } else {
                false
            };

            let content_match = if mode != SearchMode::NameOnly
                && size > 0
                && size <= max_content_bytes
                && !is_binary_extension(path)
            {
                search_file_content(path, needle.as_str(), case_sensitive)
            } else {
                None
            };

            let match_kind = match (name_match, content_match.is_some()) {
                (true, true) => Some(MatchKind::Both),
                (true, false) => Some(MatchKind::Name),
                (false, true) => Some(MatchKind::Content),
                (false, false) => None,
            };

            if let Some(kind) = match_kind {
                if found.fetch_add(1, Ordering::Relaxed) >= max_results {
                    return ignore::WalkState::Quit;
                }
                let (line_number, snippet) = match content_match {
                    Some((ln, sn)) => (Some(ln), Some(sn)),
                    None => (None, None),
                };
                let _ = tx.send(SearchEvent::Hit(SearchHit {
                    path: path.to_path_buf(),
                    size,
                    modified,
                    match_kind: kind,
                    line_number,
                    snippet,
                }));
            }

            ignore::WalkState::Continue
        })
    });

    let _ = tx.send(SearchEvent::Done {
        scanned: scanned.load(Ordering::Relaxed),
        elapsed_ms: start.elapsed().as_millis(),
        cancelled: cancel.load(Ordering::Relaxed),
    });
}

pub fn run_search(opts: &SearchOptions) -> Vec<SearchHit> {
    let (tx, rx) = std::sync::mpsc::channel();
    run_search_streaming(opts, Arc::new(AtomicBool::new(false)), tx);
    let mut hits = Vec::new();
    for ev in rx {
        if let SearchEvent::Hit(h) = ev {
            hits.push(h);
        }
    }
    hits
}

fn is_binary_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "bmp"
            | "ico"
            | "mp4"
            | "mkv"
            | "avi"
            | "mov"
            | "webm"
            | "mp3"
            | "wav"
            | "flac"
            | "ogg"
            | "zip"
            | "tar"
            | "gz"
            | "bz2"
            | "xz"
            | "7z"
            | "rar"
            | "zst"
            | "so"
            | "o"
            | "a"
            | "bin"
            | "exe"
            | "dll"
            | "dylib"
            | "wasm"
            | "pyc"
            | "class"
            | "jar"
            | "db"
            | "sqlite"
            | "sqlite3"
            | "iso"
            | "appimage"
            | "ttf"
            | "otf"
            | "woff"
            | "woff2"
            | "pdf"
    )
}

fn search_file_content(path: &Path, needle: &str, case_sensitive: bool) -> Option<(usize, String)> {
    let bytes = fs::read(path).ok()?;
    let check_len = bytes.len().min(4096);
    if bytes[..check_len].contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    for (idx, line) in text.lines().enumerate() {
        let matched = if case_sensitive {
            line.contains(needle)
        } else {
            line.to_lowercase().contains(needle)
        };
        if matched {
            let trimmed = line.trim();
            let snippet = if trimmed.chars().count() > 140 {
                format!("{}...", trimmed.chars().take(140).collect::<String>())
            } else {
                trimmed.to_string()
            };
            return Some((idx + 1, snippet));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn finds_by_name_and_content() {
        let dir = std::env::temp_dir().join(format!("glint_search_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("alpha_notes.txt"), "hello world\nquantum mechanics\n").unwrap();
        fs::write(dir.join("beta.txt"), "nothing here\n").unwrap();

        let opts = SearchOptions {
            root: dir.clone(),
            query: "quantum".into(),
            mode: SearchMode::Both,
            case_sensitive: false,
            respect_gitignore: false,
            include_hidden: false,
            max_content_bytes: 1024 * 1024,
            max_results: 50,
            exclude_dirs: vec![],
        };
        let hits = run_search(&opts);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].match_kind, MatchKind::Content);
        assert_eq!(hits[0].line_number, Some(2));

        let _ = fs::remove_dir_all(&dir);
    }
}

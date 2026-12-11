use ignore::WalkBuilder;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

#[derive(Debug, Clone)]
pub struct DuplicateFile {
    pub path: PathBuf,
    pub modified: Option<SystemTime>,
    pub recommended_keep: bool,
    pub suggestion_reason: String,
}

#[derive(Debug, Clone)]
pub struct DuplicateGroup {
    pub hash: String,
    pub size: u64,
    pub files: Vec<DuplicateFile>,
}

impl DuplicateGroup {
    pub fn wasted_bytes(&self) -> u64 {
        self.size
            .saturating_mul(self.files.len().saturating_sub(1) as u64)
    }
}

#[derive(Debug, Clone)]
pub enum DupEvent {
    Progress(String),
    Done {
        groups: Vec<DuplicateGroup>,
        elapsed_ms: u128,
        cancelled: bool,
    },
}

#[derive(Debug, Clone)]
pub struct DuplicateScanOptions {
    pub root: PathBuf,
    pub respect_gitignore: bool,
    pub include_hidden: bool,
    pub require_same_name: bool,
    pub exclude_dirs: Vec<String>,
}

pub fn find_duplicates_streaming(
    opts: &DuplicateScanOptions,
    cancel: Arc<AtomicBool>,
    tx: Sender<DupEvent>,
) {
    let start = Instant::now();
    if !opts.root.exists() {
        let _ = tx.send(DupEvent::Done {
            groups: Vec::new(),
            elapsed_ms: 0,
            cancelled: false,
        });
        return;
    }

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

    // Stage 1: Multi-threaded directory walk grouped by exact file size (skipping hardlinks)
    let by_size: Arc<Mutex<HashMap<u64, Vec<(PathBuf, Option<SystemTime>)>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    #[cfg(unix)]
    let seen_inodes: Arc<Mutex<HashSet<(u64, u64)>>> = Arc::new(Mutex::new(HashSet::new()));
    let scanned = Arc::new(AtomicUsize::new(0));

    builder.build_parallel().run(|| {
        let by_size = Arc::clone(&by_size);
        #[cfg(unix)]
        let seen_inodes = Arc::clone(&seen_inodes);
        let scanned = Arc::clone(&scanned);
        let cancel = Arc::clone(&cancel);
        let tx = tx.clone();

        Box::new(move |res| {
            if cancel.load(Ordering::Relaxed) {
                return ignore::WalkState::Quit;
            }
            let Ok(entry) = res else {
                return ignore::WalkState::Continue;
            };
            if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                return ignore::WalkState::Continue;
            }
            let count = scanned.fetch_add(1, Ordering::Relaxed) + 1;
            if count % 1000 == 0 {
                let _ = tx.send(DupEvent::Progress(format!(
                    "Stage 1/3: Scanning files ({count} files indexed)..."
                )));
            }
            let Ok(meta) = entry.metadata() else {
                return ignore::WalkState::Continue;
            };
            let size = meta.len();
            if size == 0 {
                return ignore::WalkState::Continue;
            }
            #[cfg(unix)]
            {
                let inode_key = (meta.dev(), meta.ino());
                if let Ok(mut seen) = seen_inodes.lock() {
                    if !seen.insert(inode_key) {
                        return ignore::WalkState::Continue;
                    }
                }
            }
            let modified = meta.modified().ok();
            if let Ok(mut map) = by_size.lock() {
                map.entry(size)
                    .or_default()
                    .push((entry.into_path(), modified));
            }
            ignore::WalkState::Continue
        })
    });

    if cancel.load(Ordering::Relaxed) {
        let _ = tx.send(DupEvent::Done {
            groups: Vec::new(),
            elapsed_ms: start.elapsed().as_millis(),
            cancelled: true,
        });
        return;
    }

    let size_candidates: Vec<(u64, Vec<(PathBuf, Option<SystemTime>)>)> = {
        let mut map = by_size.lock().unwrap();
        map.drain().filter(|(_, v)| v.len() > 1).collect()
    };

    let _ = tx.send(DupEvent::Progress(format!(
        "Stage 2/3: Fast head+tail hashing {} size groups...",
        size_candidates.len()
    )));

    // Stage 2: Fast head (4KB) + tail (4KB) BLAKE3 hash in parallel
    let partial_candidates: Vec<(u64, Vec<(PathBuf, Option<SystemTime>)>)> = size_candidates
        .into_par_iter()
        .flat_map(|(size, files)| {
            if cancel.load(Ordering::Relaxed) {
                return Vec::new();
            }
            let mut by_partial: HashMap<[u8; 32], Vec<(PathBuf, Option<SystemTime>)>> =
                HashMap::new();
            for (p, m) in files {
                if cancel.load(Ordering::Relaxed) {
                    return Vec::new();
                }
                if let Some(h) = hash_head_tail(&p, size) {
                    by_partial.entry(h).or_default().push((p, m));
                }
            }
            by_partial
                .into_values()
                .filter(|g| g.len() > 1)
                .map(|g| (size, g))
                .collect::<Vec<_>>()
        })
        .collect();

    if cancel.load(Ordering::Relaxed) {
        let _ = tx.send(DupEvent::Done {
            groups: Vec::new(),
            elapsed_ms: start.elapsed().as_millis(),
            cancelled: true,
        });
        return;
    }

    let _ = tx.send(DupEvent::Progress(format!(
        "Stage 3/3: Verifying {} candidate groups with full BLAKE3...",
        partial_candidates.len()
    )));

    // Stage 3: Full BLAKE3 verification in parallel
    let require_same_name = opts.require_same_name;
    let mut groups: Vec<DuplicateGroup> = partial_candidates
        .into_par_iter()
        .flat_map(|(size, files)| {
            if cancel.load(Ordering::Relaxed) {
                return Vec::new();
            }
            let mut by_full: HashMap<String, Vec<(PathBuf, Option<SystemTime>)>> = HashMap::new();
            for (p, m) in files {
                if cancel.load(Ordering::Relaxed) {
                    return Vec::new();
                }
                if let Some(h) = hash_full(&p) {
                    let key = if require_same_name {
                        let fname = p
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        format!("{h}::{fname}")
                    } else {
                        h
                    };
                    by_full.entry(key).or_default().push((p, m));
                }
            }
            by_full
                .into_iter()
                .filter(|(_, g)| g.len() > 1)
                .map(|(key, raw_files)| {
                    let hash = key.split("::").next().unwrap_or(&key).to_string();
                    DuplicateGroup {
                        hash,
                        size,
                        files: rank_and_suggest(raw_files),
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect();

    groups.sort_by(|a, b| b.wasted_bytes().cmp(&a.wasted_bytes()));
    let _ = tx.send(DupEvent::Done {
        groups,
        elapsed_ms: start.elapsed().as_millis(),
        cancelled: cancel.load(Ordering::Relaxed),
    });
}

/// Scores each duplicate file so the cleanest/newest copy is marked KEEP
/// and copies in Downloads/tmp/backup or with "(1)"/"copy" names are marked DELETE.
fn rank_and_suggest(mut raw: Vec<(PathBuf, Option<SystemTime>)>) -> Vec<DuplicateFile> {
    raw.sort_by(|(pa, ma), (pb, mb)| {
        let sa = keep_score(pa);
        let sb = keep_score(pb);
        sb.cmp(&sa)
            .then_with(|| mb.cmp(ma))
            .then_with(|| pa.as_os_str().len().cmp(&pb.as_os_str().len()))
    });

    raw.into_iter()
        .enumerate()
        .map(|(idx, (path, modified))| {
            let recommended_keep = idx == 0;
            let suggestion_reason = if recommended_keep {
                "Best copy (cleanest path / newest)".to_string()
            } else {
                delete_reason(&path)
            };
            DuplicateFile {
                path,
                modified,
                recommended_keep,
                suggestion_reason,
            }
        })
        .collect()
}

fn keep_score(path: &Path) -> i32 {
    let lower = path.to_string_lossy().to_lowercase();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    let mut score = 100;
    if lower.contains("/downloads/") {
        score -= 40;
    }
    if lower.contains("/tmp/") || lower.contains("/temp/") || lower.contains("/trash/") {
        score -= 50;
    }
    if lower.contains("backup") || lower.contains("old") || lower.contains("archive") {
        score -= 20;
    }
    if name.contains("copy") || name.contains("(1)") || name.contains("(2)") || name.contains("_copy") {
        score -= 35;
    }
    score
}

fn delete_reason(path: &Path) -> String {
    let lower = path.to_string_lossy().to_lowercase();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    if lower.contains("/downloads/") {
        "Duplicate in Downloads".into()
    } else if name.contains("copy") || name.contains("(1)") || name.contains("(2)") {
        "Looks like a renamed copy".into()
    } else if lower.contains("backup") || lower.contains("old") {
        "Backup / older copy".into()
    } else {
        "Older or deeper duplicate".into()
    }
}

#[cfg(test)]
pub fn find_duplicates(opts: &DuplicateScanOptions) -> Vec<DuplicateGroup> {
    let (tx, rx) = std::sync::mpsc::channel();
    find_duplicates_streaming(opts, Arc::new(AtomicBool::new(false)), tx);
    for ev in rx {
        if let DupEvent::Done { groups, .. } = ev {
            return groups;
        }
    }
    Vec::new()
}

fn hash_head_tail(path: &Path, size: u64) -> Option<[u8; 32]> {
    let mut f = File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 4096];
    let n = f.read(&mut buf).ok()?;
    hasher.update(&buf[..n]);
    if size > 8192 {
        if f.seek(SeekFrom::End(-4096)).is_ok() {
            if let Ok(n2) = f.read(&mut buf) {
                hasher.update(&buf[..n2]);
            }
        }
    }
    Some(*hasher.finalize().as_bytes())
}

fn hash_full(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(hasher.finalize().to_hex().to_string())
}

/// Returns `true` if `candidate` is equal to or inside any of `reference_roots`,
/// ensuring protected reference/master folders are never auto-deleted.
pub fn is_protected_reference_path(candidate: &Path, reference_roots: &[PathBuf]) -> bool {
    if reference_roots.is_empty() {
        return false;
    }
    let cand = std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    reference_roots.iter().any(|root| {
        let r = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        cand == r || cand.starts_with(&r)
    })
}

/// In-memory and JSON-serializable cache mapping `(path, len, mtime_secs)` to `hash_hex`.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct HashCache {
    entries: HashMap<String, String>,
}

impl HashCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn make_key(path: &Path, len: u64, mtime_secs: u64) -> String {
        format!("{}\0{}\0{}", path.display(), len, mtime_secs)
    }

    pub fn get(&self, path: &Path, len: u64, mtime_secs: u64) -> Option<&str> {
        let key = Self::make_key(path, len, mtime_secs);
        self.entries.get(&key).map(|s| s.as_str())
    }

    pub fn get_or_insert<F>(
        &mut self,
        path: &Path,
        len: u64,
        mtime_secs: u64,
        compute: F,
    ) -> Option<String>
    where
        F: FnOnce() -> Option<String>,
    {
        let key = Self::make_key(path, len, mtime_secs);
        if let Some(existing) = self.entries.get(&key) {
            return Some(existing.clone());
        }
        let computed = compute()?;
        self.entries.insert(key, computed.clone());
        Some(computed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn detects_exact_duplicates() {
        let dir = std::env::temp_dir().join(format!("glint_dup_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("report.txt"), b"identical content 12345").unwrap();
        fs::write(dir.join("report (1).txt"), b"identical content 12345").unwrap();
        fs::write(dir.join("other.txt"), b"different content 12345").unwrap();

        let opts = DuplicateScanOptions {
            root: dir.clone(),
            respect_gitignore: false,
            include_hidden: false,
            require_same_name: false,
            exclude_dirs: vec![],
        };
        let groups = find_duplicates(&opts);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files.len(), 2);
        assert!(groups[0].files[0].recommended_keep);
        assert!(groups[0].files[0].path.ends_with("report.txt"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn protected_reference_path_matches_root_and_descendants_only() {
        let roots = vec![PathBuf::from("/archive/master")];
        assert!(is_protected_reference_path(
            Path::new("/archive/master"),
            &roots
        ));
        assert!(is_protected_reference_path(
            Path::new("/archive/master/sub/photo.jpg"),
            &roots
        ));
        assert!(!is_protected_reference_path(
            Path::new("/archive/master_copy/photo.jpg"),
            &roots
        ));
        assert!(!is_protected_reference_path(
            Path::new("/archive/other/photo.jpg"),
            &roots
        ));
        assert!(!is_protected_reference_path(
            Path::new("/archive/master/photo.jpg"),
            &[]
        ));
    }

    #[test]
    fn hash_cache_get_or_insert_and_json_roundtrip() {
        let mut cache = HashCache::new();
        assert!(cache.is_empty());

        let path = Path::new("/tmp/sample.bin");
        let mut calls = 0usize;
        let h1 = cache
            .get_or_insert(path, 128, 1700000000, || {
                calls += 1;
                Some("deadbeef".to_string())
            })
            .unwrap();
        assert_eq!(h1, "deadbeef");
        assert_eq!(calls, 1);
        assert_eq!(cache.len(), 1);

        // Second lookup with same (path, len, mtime) hits cache without calling compute.
        let h2 = cache
            .get_or_insert(path, 128, 1700000000, || {
                calls += 1;
                Some("should_not_run".to_string())
            })
            .unwrap();
        assert_eq!(h2, "deadbeef");
        assert_eq!(calls, 1);

        // Different mtime misses cache.
        let h3 = cache
            .get_or_insert(path, 128, 1700000001, || {
                calls += 1;
                Some("cafebabe".to_string())
            })
            .unwrap();
        assert_eq!(h3, "cafebabe");
        assert_eq!(calls, 2);

        // JSON round-trip preserves cached entries.
        let json = serde_json::to_string(&cache).unwrap();
        let restored: HashCache = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.get(path, 128, 1700000000), Some("deadbeef"));
        assert_eq!(restored.get(path, 128, 1700000001), Some("cafebabe"));
    }
}

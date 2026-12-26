use ignore::WalkBuilder;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, UNIX_EPOCH};

const MAGIC: &[u8; 8] = b"AGYIDX01";
const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    pub path: String,
    pub name_lower: String,
    pub size: u64,
    pub mtime_secs: u64,
    pub is_dir: bool,
}

impl IndexEntry {
    pub fn from_path(path: &Path) -> Option<Self> {
        let s = path.to_str()?.to_owned();
        let name_lower = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&s)
            .to_lowercase();
        let meta = fs::symlink_metadata(path).ok();
        let (size, mtime_secs, is_dir) = match meta {
            Some(m) => {
                let mt = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                (if m.is_dir() { 0 } else { m.len() }, mt, m.is_dir())
            }
            None => (0, 0, false),
        };
        Some(Self {
            path: s,
            name_lower,
            size,
            mtime_secs,
            is_dir,
        })
    }
}

#[cfg(test)]
impl IndexEntry {
    pub fn simple(path: impl Into<String>, size: u64, mtime_secs: u64, is_dir: bool) -> Self {
        let path = path.into();
        let name_lower = Path::new(&path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&path)
            .to_lowercase();
        Self {
            path,
            name_lower,
            size,
            mtime_secs,
            is_dir,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FileIndex {
    pub root: PathBuf,
    pub entries: Vec<IndexEntry>,
    path_to_idx: HashMap<String, usize>,
}

impl FileIndex {
    pub fn new(root: PathBuf, entries: Vec<IndexEntry>) -> Self {
        let mut path_to_idx = HashMap::with_capacity(entries.len());
        for (i, e) in entries.iter().enumerate() {
            path_to_idx.insert(e.path.clone(), i);
        }
        Self {
            root,
            entries,
            path_to_idx,
        }
    }

    pub fn cache_path() -> Option<PathBuf> {
        let dirs = directories::ProjectDirs::from("", "", "agydesk")?;
        Some(dirs.cache_dir().join("file_index.bin"))
    }

    pub fn cache_path_for_root(root: &Path) -> Option<PathBuf> {
        let dirs = directories::ProjectDirs::from("", "", "agydesk")?;
        let norm = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let hash = blake3::hash(norm.to_string_lossy().as_bytes());
        let hex = hash.to_hex();
        let short = &hex[..16];
        Some(dirs.cache_dir().join(format!("file_index_{short}.bin")))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn build(root: &Path, respect_gitignore: bool, include_hidden: bool) -> Self {
        let never = AtomicBool::new(false);
        Self::build_cancellable(root, respect_gitignore, include_hidden, &never)
            .expect("non-cancelled build always returns Some")
    }

    pub fn build_cancellable(
        root: &Path,
        respect_gitignore: bool,
        include_hidden: bool,
        cancel: &AtomicBool,
    ) -> Option<Self> {
        let mut entries = Vec::new();
        let walker = WalkBuilder::new(root)
            .hidden(!include_hidden)
            .git_ignore(respect_gitignore)
            .git_global(respect_gitignore)
            .git_exclude(respect_gitignore)
            .build();
        for (seen, entry) in walker.flatten().enumerate() {
            if seen % 256 == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let path = entry.path();
            if path == root {
                continue;
            }
            let Some(s) = path.to_str() else { continue };
            let name_lower = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(s)
                .to_lowercase();
            let is_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
            let (size, mtime_secs) = match entry.metadata() {
                Ok(m) => {
                    let mt = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    (if is_dir { 0 } else { m.len() }, mt)
                }
                Err(_) => (0, 0),
            };
            entries.push(IndexEntry {
                path: s.to_owned(),
                name_lower,
                size,
                mtime_secs,
                is_dir,
            });
        }
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        Some(Self::new(root.to_path_buf(), entries))
    }

    pub fn save_to_cache(&self) -> std::io::Result<()> {
        let Some(cache) = Self::cache_path_for_root(&self.root) else {
            return Ok(());
        };
        self.save_to_path(&cache)
    }

    pub fn save_to_path(&self, cache: &Path) -> std::io::Result<()> {
        if let Some(parent) = cache.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = cache.with_extension(format!("bin.tmp.{}", std::process::id()));
        {
            let mut w = BufWriter::new(File::create(&tmp)?);
            w.write_all(MAGIC)?;
            w.write_all(&FORMAT_VERSION.to_le_bytes())?;
            let root_bytes = self.root.to_string_lossy();
            write_str(&mut w, &root_bytes)?;
            w.write_all(&(self.entries.len() as u64).to_le_bytes())?;
            for e in &self.entries {
                write_str(&mut w, &e.path)?;
                write_str(&mut w, &e.name_lower)?;
                w.write_all(&e.size.to_le_bytes())?;
                w.write_all(&e.mtime_secs.to_le_bytes())?;
                w.write_all(&[u8::from(e.is_dir)])?;
            }
            w.flush()?;
        }
        fs::rename(&tmp, cache)?;
        Ok(())
    }

    pub fn load_from_cache(expected_root: &Path) -> Option<Self> {
        if let Some(per_root) = Self::cache_path_for_root(expected_root) {
            if let Some(idx) = Self::load_from_path(&per_root, expected_root) {
                return Some(idx);
            }
        }
        let legacy = Self::cache_path()?;
        Self::load_from_path(&legacy, expected_root)
    }

    pub fn load_from_path(cache: &Path, expected_root: &Path) -> Option<Self> {
        let f = File::open(cache).ok()?;
        let mut r = BufReader::new(f);
        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).ok()?;
        if &magic != MAGIC {
            return None;
        }
        let mut ver_buf = [0u8; 4];
        r.read_exact(&mut ver_buf).ok()?;
        if u32::from_le_bytes(ver_buf) != FORMAT_VERSION {
            return None;
        }
        let root_str = read_str(&mut r)?;
        if Path::new(&root_str) != expected_root {
            return None;
        }
        let mut count_buf = [0u8; 8];
        r.read_exact(&mut count_buf).ok()?;
        let count = u64::from_le_bytes(count_buf) as usize;
        let mut entries = Vec::with_capacity(count.min(1_000_000));
        for _ in 0..count {
            let path = read_str(&mut r)?;
            let name_lower = read_str(&mut r)?;
            let mut u64_buf = [0u8; 8];
            r.read_exact(&mut u64_buf).ok()?;
            let size = u64::from_le_bytes(u64_buf);
            r.read_exact(&mut u64_buf).ok()?;
            let mtime_secs = u64::from_le_bytes(u64_buf);
            let mut flag = [0u8; 1];
            r.read_exact(&mut flag).ok()?;
            entries.push(IndexEntry {
                path,
                name_lower,
                size,
                mtime_secs,
                is_dir: flag[0] != 0,
            });
        }
        Some(Self::new(expected_root.to_path_buf(), entries))
    }

    pub fn upsert_path(&mut self, path: &Path) {
        if path == self.root || !path.starts_with(&self.root) {
            return;
        }
        let Some(entry) = IndexEntry::from_path(path) else {
            return;
        };
        if let Some(&idx) = self.path_to_idx.get(&entry.path) {
            self.entries[idx] = entry;
        } else {
            let idx = self.entries.len();
            self.path_to_idx.insert(entry.path.clone(), idx);
            self.entries.push(entry);
        }
    }

    pub fn remove_path(&mut self, path: &Path) {
        let Some(key) = path.to_str() else { return };
        let prefix_slash = format!("{key}/");
        let prefix_back = format!("{key}\\");
        let to_remove: Vec<String> = self
            .entries
            .iter()
            .filter(|e| {
                e.path == key
                    || e.path.starts_with(&prefix_slash)
                    || e.path.starts_with(&prefix_back)
            })
            .map(|e| e.path.clone())
            .collect();
        for p in to_remove {
            if let Some(idx) = self.path_to_idx.remove(&p) {
                let last_idx = self.entries.len() - 1;
                self.entries.swap_remove(idx);
                if idx < last_idx {
                    let moved_path = self.entries[idx].path.clone();
                    self.path_to_idx.insert(moved_path, idx);
                }
            }
        }
    }

    fn wildcard_match(pat: &str, text: &str) -> bool {
        let p: Vec<char> = pat.chars().collect();
        let t: Vec<char> = text.chars().collect();
        let (mut pi, mut ti) = (0, 0);
        let (mut star, mut match_ti) = (None, 0);
        while ti < t.len() {
            if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
                pi += 1;
                ti += 1;
            } else if pi < p.len() && p[pi] == '*' {
                star = Some(pi);
                match_ti = ti;
                pi += 1;
            } else if let Some(s) = star {
                pi = s + 1;
                match_ti += 1;
                ti = match_ti;
            } else {
                return false;
            }
        }
        while pi < p.len() && p[pi] == '*' {
            pi += 1;
        }
        pi == p.len()
    }

    pub fn search_entries(&self, query: &str, limit: usize) -> Vec<IndexEntry> {
        let q = query.trim().to_lowercase();
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let tokens: Vec<&str> = q.split_whitespace().collect();
        if tokens.len() > 1 || tokens.iter().any(|t| t.starts_with("ext:") || t.contains('*') || t.contains('?')) {
            let mut exts: Vec<String> = Vec::new();
            let mut terms: Vec<&str> = Vec::new();
            for tok in tokens {
                if let Some(rest) = tok.strip_prefix("ext:") {
                    for ext in rest.split(',').map(|s| s.trim().trim_start_matches('.')).filter(|s| !s.is_empty()) {
                        exts.push(format!(".{ext}"));
                    }
                } else {
                    terms.push(tok);
                }
            }
            let mut out = Vec::new();
            for e in &self.entries {
                if !exts.is_empty() && !exts.iter().any(|ext| e.name_lower.ends_with(ext)) {
                    continue;
                }
                let ok = terms.iter().all(|t| {
                    if t.contains('*') || t.contains('?') {
                        Self::wildcard_match(t, &e.name_lower)
                    } else if t.contains('/') || t.contains('\\') {
                        e.path.to_lowercase().contains(t)
                    } else {
                        e.name_lower.contains(t)
                    }
                });
                if ok {
                    out.push(e.clone());
                    if out.len() >= limit {
                        break;
                    }
                }
            }
            return out;
        }

        let path_mode = q.contains('/') || q.contains('\\');
        let mut prefix_hits = Vec::new();
        let mut contains_hits = Vec::new();

        for e in &self.entries {
            if path_mode {
                if e.path.to_lowercase().contains(&q) {
                    contains_hits.push(e.clone());
                    if contains_hits.len() >= limit {
                        break;
                    }
                }
            } else if e.name_lower.starts_with(&q) {
                prefix_hits.push(e.clone());
                if prefix_hits.len() >= limit {
                    break;
                }
            } else if e.name_lower.contains(&q) && prefix_hits.len() + contains_hits.len() < limit {
                contains_hits.push(e.clone());
            }
        }

        if prefix_hits.len() >= limit {
            prefix_hits.truncate(limit);
            return prefix_hits;
        }
        let rem = limit - prefix_hits.len();
        prefix_hits.extend(contains_hits.into_iter().take(rem));
        prefix_hits
    }
}

#[cfg(test)]
impl FileIndex {
    pub fn search_instant(&self, query: &str, limit: usize) -> Vec<String> {
        self.search_entries(query, limit)
            .into_iter()
            .map(|e| e.path)
            .collect()
    }
}

fn write_str<W: Write>(w: &mut W, s: &str) -> std::io::Result<()> {
    let bytes = s.as_bytes();
    w.write_all(&(bytes.len() as u32).to_le_bytes())?;
    w.write_all(bytes)
}

fn read_str<R: Read>(r: &mut R) -> Option<String> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).ok()?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > 64 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

pub struct IndexWatcher {
    stop: Arc<AtomicBool>,
    _watcher: Option<RecommendedWatcher>,
    handle: Option<JoinHandle<()>>,
}

impl IndexWatcher {
    pub fn start(
        index: Arc<RwLock<FileIndex>>,
        include_hidden: bool,
        cache_path: Option<PathBuf>,
    ) -> Self {
        let root = {
            let guard = index.read().unwrap();
            guard.root.clone()
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let (tx, rx) = mpsc::channel::<notify::Result<Event>>();

        let watcher = if root.exists() {
            let mut w = notify::recommended_watcher(move |res| {
                let _ = tx.send(res);
            })
            .ok();
            if let Some(ref mut watcher_inner) = w {
                let _ = watcher_inner.watch(&root, RecursiveMode::Recursive);
            }
            w
        } else {
            None
        };

        let handle = std::thread::spawn(move || {
            let mut dirty = false;
            let mut last_event = Instant::now();
            while !stop_thread.load(Ordering::Relaxed) {
                match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(Ok(ev)) => {
                        let is_remove = matches!(ev.kind, EventKind::Remove(_));
                        let mut changed = false;
                        if let Ok(mut guard) = index.write() {
                            for p in ev.paths {
                                if !include_hidden {
                                    let rel = p.strip_prefix(&root).unwrap_or(&p);
                                    let has_hidden = rel.components().any(|c| {
                                        c.as_os_str()
                                            .to_str()
                                            .map(|n| n.starts_with('.') && n != "." && n != "..")
                                            .unwrap_or(false)
                                    });
                                    if has_hidden {
                                        continue;
                                    }
                                }
                                if is_remove || !p.exists() {
                                    guard.remove_path(&p);
                                } else {
                                    guard.upsert_path(&p);
                                }
                                changed = true;
                            }
                        }
                        if changed {
                            dirty = true;
                            last_event = Instant::now();
                        }
                    }
                    Ok(Err(_)) => {}
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if dirty && last_event.elapsed() >= Duration::from_millis(500) {
                            if let Some(ref cp) = cache_path {
                                if let Ok(guard) = index.read() {
                                    let _ = guard.save_to_path(cp);
                                }
                            }
                            dirty = false;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            if dirty {
                if let Some(ref cp) = cache_path {
                    if let Ok(guard) = index.read() {
                        let _ = guard.save_to_path(cp);
                    }
                }
            }
        });

        Self {
            stop,
            _watcher: watcher,
            handle: Some(handle),
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self._watcher = None;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for IndexWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_instant_filename_search() {
        let idx = FileIndex::new(
            PathBuf::from("/tmp"),
            vec![
                IndexEntry::simple("/tmp/alpha_report.tex", 10, 100, false),
                IndexEntry::simple("/tmp/beta_notes.md", 20, 100, false),
                IndexEntry::simple("/tmp/gamma_report.pdf", 30, 100, false),
            ],
        );
        let hits = idx.search_instant("report", 10);
        assert_eq!(hits.len(), 2);
        assert!(hits[0].contains("alpha_report.tex"));
    }

    #[test]
    fn test_binary_persistence_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("agydesk_idx_bin_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let bin = tmp.join("file_index.bin");

        let idx = FileIndex::new(
            tmp.clone(),
            vec![
                IndexEntry::simple(tmp.join("report.md").to_string_lossy().to_string(), 512, 1700000001, false),
                IndexEntry::simple(tmp.join("subdir").to_string_lossy().to_string(), 0, 1700000002, true),
            ],
        );
        idx.save_to_path(&bin).unwrap();
        let loaded = FileIndex::load_from_path(&bin, &tmp).expect("should load binary index");
        assert_eq!(loaded.entries, idx.entries);
        assert!(FileIndex::load_from_path(&bin, Path::new("/nonexistent_other_root")).is_none());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_search_latency_under_20ms_on_10k_entries() {
        let entries: Vec<IndexEntry> = (0..12_000)
            .map(|i| {
                let name = if i == 9876 {
                    format!("/data/projects/alpha_{i}/target_quantum_report.pdf")
                } else {
                    format!("/data/projects/mod_{}/file_item_{i}.txt", i % 50)
                };
                IndexEntry::simple(name, 1024 + i as u64, 1700000000, false)
            })
            .collect();
        let idx = FileIndex::new(PathBuf::from("/data"), entries);
        let start = Instant::now();
        let hits = idx.search_entries("quantum_report", 200);
        let elapsed = start.elapsed();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].path.contains("target_quantum_report.pdf"));
        let limit_ms = if cfg!(debug_assertions) { 100 } else { 20 };
        assert!(
            elapsed < Duration::from_millis(limit_ms),
            "Expected <{limit_ms}ms search latency on 12k entries, got {:?}",
            elapsed
        );
    }

    #[test]
    fn test_incremental_upsert_and_remove() {
        let tmp = std::env::temp_dir().join(format!("agydesk_idx_inc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let f1 = tmp.join("one.txt");
        let f2 = tmp.join("two.txt");
        fs::write(&f1, b"hello").unwrap();
        fs::write(&f2, b"world").unwrap();

        let mut idx = FileIndex::build(&tmp, false, false);
        assert_eq!(idx.len(), 2);

        let f3 = tmp.join("three.txt");
        fs::write(&f3, b"new file").unwrap();
        idx.upsert_path(&f3);
        assert_eq!(idx.len(), 3);
        assert_eq!(idx.search_instant("three", 10).len(), 1);

        idx.remove_path(&f1);
        assert_eq!(idx.len(), 2);
        assert!(idx.search_instant("one", 10).is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
mod index_regression_tests {
    use super::*;

    #[test]
    fn test_index_multi_token_ext_wildcard_and_dir_remove() {
        let tmp = std::env::temp_dir().join(format!("agydesk_idx_reg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("sub")).unwrap();
        std::fs::write(tmp.join("2025_invoice.pdf"), b"pdf").unwrap();
        std::fs::write(tmp.join("sub/script.py"), b"py").unwrap();

        let mut idx = FileIndex::build(&tmp, true, false);
        assert_eq!(idx.search_entries("invoice 2025", 10).len(), 1);
        assert_eq!(idx.search_entries("ext:py", 10).len(), 1);
        assert_eq!(idx.search_entries("*.pdf", 10).len(), 1);

        idx.remove_path(&tmp.join("sub"));
        assert_eq!(idx.search_entries("ext:py", 10).len(), 0);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_per_root_cache_paths_are_distinct() {
        let p1 = FileIndex::cache_path_for_root(Path::new("/tmp/agy_root_alpha")).unwrap();
        let p2 = FileIndex::cache_path_for_root(Path::new("/tmp/agy_root_beta")).unwrap();
        assert_ne!(p1, p2);
        let name1 = p1.file_name().unwrap().to_string_lossy();
        let name2 = p2.file_name().unwrap().to_string_lossy();
        assert!(name1.starts_with("file_index_") && name1.ends_with(".bin"));
        assert!(name2.starts_with("file_index_") && name2.ends_with(".bin"));
    }

    #[test]
    fn test_build_cancellable_stops_when_cancelled() {
        let tmp = std::env::temp_dir().join(format!("agydesk_idx_cancel_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        fs::write(tmp.join("a.txt"), b"x").unwrap();
        let cancel = AtomicBool::new(true);
        assert!(FileIndex::build_cancellable(&tmp, false, false, &cancel).is_none());
        let _ = fs::remove_dir_all(&tmp);
    }
}

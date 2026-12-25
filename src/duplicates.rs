use ignore::WalkBuilder;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DupKeepRule {
    Smart,
    KeepNewest,
    KeepOldest,
    KeepShortestPath,
}

impl DupKeepRule {
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "newest" | "keep_newest" | "keep newest" => Self::KeepNewest,
            "oldest" | "keep_oldest" | "keep oldest" => Self::KeepOldest,
            "shortest" | "shortest_path" | "keep_shortest_path" | "keep shortest path" => {
                Self::KeepShortestPath
            }
            _ => Self::Smart,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Smart => "Smart Recommended",
            Self::KeepNewest => "Keep Newest",
            Self::KeepOldest => "Keep Oldest",
            Self::KeepShortestPath => "Keep Shortest Path",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DupScanStats {
    pub groups_found: usize,
    pub partial_hashed_from_disk: usize,
    pub full_hashed_from_disk: usize,
    pub cache_hits: usize,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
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
    let mut cache = HashCache::load_from_disk();
    let _stats = find_duplicates_with_cache(opts, &mut cache, cancel, tx);
    if !cache.is_empty() {
        let _ = cache.save_to_disk();
    }
}

pub fn find_duplicates_with_cache(
    opts: &DuplicateScanOptions,
    cache: &mut HashCache,
    cancel: Arc<AtomicBool>,
    tx: Sender<DupEvent>,
) -> DupScanStats {
    let start = Instant::now();
    let mut stats = DupScanStats::default();
    if !opts.root.exists() {
        let _ = tx.send(DupEvent::Done {
            groups: Vec::new(),
            elapsed_ms: 0,
            cancelled: false,
        });
        return stats;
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
        return stats;
    }

    let size_candidates: Vec<(u64, Vec<(PathBuf, Option<SystemTime>)>)> = {
        let mut map = by_size.lock().unwrap();
        map.drain().filter(|(_, v)| v.len() > 1).collect()
    };

    let _ = tx.send(DupEvent::Progress(format!(
        "Stage 2/3: Fast head+tail hashing {} size groups...",
        size_candidates.len()
    )));

    // Stage 2: Fast head (4KB) + tail (4KB) BLAKE3 hash using persistent HashCache
    let mut to_partial_hash: Vec<(PathBuf, u64, u64, Option<SystemTime>)> = Vec::new();
    let mut cached_partials: Vec<(PathBuf, u64, u64, Option<SystemTime>, [u8; 32])> = Vec::new();

    for (size, files) in size_candidates {
        for (p, m) in files {
            let mtime_secs = system_time_secs(m);
            if let Some(h) = cache.get_partial(&p, size, mtime_secs) {
                stats.cache_hits += 1;
                cached_partials.push((p, size, mtime_secs, m, h));
            } else {
                to_partial_hash.push((p, size, mtime_secs, m));
            }
        }
    }

    let computed_partials: Vec<(PathBuf, u64, u64, Option<SystemTime>, [u8; 32])> = to_partial_hash
        .into_par_iter()
        .filter_map(|(p, size, mtime_secs, m)| {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            hash_head_tail(&p, size).map(|h| (p, size, mtime_secs, m, h))
        })
        .collect();

    stats.partial_hashed_from_disk = computed_partials.len();
    for (p, size, mtime_secs, _, h) in &computed_partials {
        cache.insert_partial(p, *size, *mtime_secs, *h);
    }

    let mut by_size_and_partial: HashMap<(u64, [u8; 32]), Vec<(PathBuf, u64, Option<SystemTime>, [u8; 32])>> =
        HashMap::new();
    for (p, size, mtime_secs, m, h) in cached_partials.into_iter().chain(computed_partials) {
        by_size_and_partial
            .entry((size, h))
            .or_default()
            .push((p, mtime_secs, m, h));
    }

    let partial_candidates: Vec<(u64, Vec<(PathBuf, u64, Option<SystemTime>, [u8; 32])>)> =
        by_size_and_partial
            .into_iter()
            .filter(|(_, g)| g.len() > 1)
            .map(|((size, _), g)| (size, g))
            .collect();

    if cancel.load(Ordering::Relaxed) {
        let _ = tx.send(DupEvent::Done {
            groups: Vec::new(),
            elapsed_ms: start.elapsed().as_millis(),
            cancelled: true,
        });
        return stats;
    }

    let _ = tx.send(DupEvent::Progress(format!(
        "Stage 3/3: Verifying {} candidate groups with full BLAKE3...",
        partial_candidates.len()
    )));

    // Stage 3: Full BLAKE3 verification in parallel (skipping disk reads on cache hit)
    let mut to_full_hash: Vec<(PathBuf, u64, u64, Option<SystemTime>, [u8; 32])> = Vec::new();
    let mut cached_full: Vec<(PathBuf, u64, Option<SystemTime>, String)> = Vec::new();

    for (size, files) in partial_candidates {
        for (p, mtime_secs, m, partial_h) in files {
            if let Some(full_hex) = cache.get_full(&p, size, mtime_secs) {
                stats.cache_hits += 1;
                cached_full.push((p, size, m, full_hex.to_string()));
            } else {
                to_full_hash.push((p, size, mtime_secs, m, partial_h));
            }
        }
    }

    let computed_full: Vec<(PathBuf, u64, u64, Option<SystemTime>, [u8; 32], String)> = to_full_hash
        .into_par_iter()
        .filter_map(|(p, size, mtime_secs, m, partial_h)| {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            hash_full(&p).map(|full_hex| (p, size, mtime_secs, m, partial_h, full_hex))
        })
        .collect();

    stats.full_hashed_from_disk = computed_full.len();
    for (p, size, mtime_secs, _, partial_h, full_hex) in &computed_full {
        cache.insert_full(p, *size, *mtime_secs, *partial_h, full_hex.clone());
    }

    let require_same_name = opts.require_same_name;
    let mut by_full: HashMap<(u64, String), Vec<(PathBuf, Option<SystemTime>)>> = HashMap::new();
    for (p, size, m, full_hex) in cached_full.into_iter().chain(
        computed_full
            .into_iter()
            .map(|(p, size, _, m, _, full_hex)| (p, size, m, full_hex)),
    ) {
        let key = if require_same_name {
            let fname = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            format!("{full_hex}::{fname}")
        } else {
            full_hex
        };
        by_full.entry((size, key)).or_default().push((p, m));
    }

    let mut groups: Vec<DuplicateGroup> = by_full
        .into_iter()
        .filter(|(_, g)| g.len() > 1)
        .map(|((size, key), raw_files)| {
            let hash = key.split("::").next().unwrap_or(&key).to_string();
            DuplicateGroup {
                hash,
                size,
                files: rank_and_suggest(raw_files),
            }
        })
        .collect();

    groups.sort_by(|a, b| b.wasted_bytes().cmp(&a.wasted_bytes()));
    stats.groups_found = groups.len();
    let _ = tx.send(DupEvent::Done {
        groups,
        elapsed_ms: start.elapsed().as_millis(),
        cancelled: cancel.load(Ordering::Relaxed),
    });
    stats
}

fn system_time_secs(t: Option<SystemTime>) -> u64 {
    t.and_then(|st| st.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn apply_smart_rules(
    groups: &mut [DuplicateGroup],
    rule: DupKeepRule,
    protected_roots: &[PathBuf],
) {
    for group in groups {
        if group.files.is_empty() {
            continue;
        }
        let mut raw: Vec<(PathBuf, Option<SystemTime>)> = group
            .files
            .iter()
            .map(|f| (f.path.clone(), f.modified))
            .collect();

        raw.sort_by(|(pa, ma), (pb, mb)| {
            let prot_a = is_protected_reference_path(pa, protected_roots);
            let prot_b = is_protected_reference_path(pb, protected_roots);
            prot_b.cmp(&prot_a).then_with(|| match rule {
                DupKeepRule::Smart => keep_score(pb)
                    .cmp(&keep_score(pa))
                    .then_with(|| mb.cmp(ma))
                    .then_with(|| pa.as_os_str().len().cmp(&pb.as_os_str().len())),
                DupKeepRule::KeepNewest => mb
                    .cmp(ma)
                    .then_with(|| pa.as_os_str().len().cmp(&pb.as_os_str().len())),
                DupKeepRule::KeepOldest => ma
                    .cmp(mb)
                    .then_with(|| pa.as_os_str().len().cmp(&pb.as_os_str().len())),
                DupKeepRule::KeepShortestPath => pa
                    .as_os_str()
                    .len()
                    .cmp(&pb.as_os_str().len())
                    .then_with(|| mb.cmp(ma)),
            })
        });

        let any_protected = raw
            .iter()
            .any(|(p, _)| is_protected_reference_path(p, protected_roots));

        group.files = raw
            .into_iter()
            .enumerate()
            .map(|(idx, (path, modified))| {
                let is_prot = is_protected_reference_path(&path, protected_roots);
                let recommended_keep = if any_protected { is_prot } else { idx == 0 };
                let suggestion_reason = if is_prot {
                    "Protected reference folder".to_string()
                } else if recommended_keep {
                    format!("KEEP ({})", rule.label())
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
            .collect();
    }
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

fn is_old_token(lower_norm: &str, name: &str) -> bool {
    lower_norm.contains("/old/")
        || lower_norm.contains("_old")
        || lower_norm.contains("-old")
        || lower_norm.contains(".old")
        || name.starts_with("old_")
        || name.starts_with("old-")
}

fn keep_score(path: &Path) -> i32 {
    let lower = path.to_string_lossy().to_lowercase().replace('\\', "/");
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
    if lower.contains("backup") || is_old_token(&lower, &name) || lower.contains("archive") {
        score -= 20;
    }
    if name.contains("copy") || name.contains("(1)") || name.contains("(2)") || name.contains("_copy") {
        score -= 35;
    }
    score
}

fn delete_reason(path: &Path) -> String {
    let lower = path.to_string_lossy().to_lowercase().replace('\\', "/");
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    if lower.contains("/downloads/") {
        "Duplicate in Downloads".into()
    } else if name.contains("copy") || name.contains("(1)") || name.contains("(2)") {
        "Looks like a renamed copy".into()
    } else if lower.contains("backup") || is_old_token(&lower, &name) {
        "Backup / older copy".into()
    } else {
        "Older or deeper duplicate".into()
    }
}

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

fn read_exact_or_eof(f: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match f.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

fn hash_head_tail(path: &Path, size: u64) -> Option<[u8; 32]> {
    let mut f = File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 4096];
    let n = read_exact_or_eof(&mut f, &mut buf).ok()?;
    hasher.update(&buf[..n]);
    if size > 4096 {
        f.seek(SeekFrom::Start(size.saturating_sub(4096))).ok()?;
        let n2 = read_exact_or_eof(&mut f, &mut buf).ok()?;
        hasher.update(&buf[..n2]);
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

fn encode_hex(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = (bytes[i * 2] as char).to_digit(16)? as u8;
        let lo = (bytes[i * 2 + 1] as char).to_digit(16)? as u8;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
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

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HashCacheEntry {
    pub partial_hash: String,
    pub full_hash: Option<String>,
}

/// In-memory and JSON-serializable cache mapping `(path, len, mtime_secs)`
/// to `(partial_hash_hex, Option<full_hash_hex>)`.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct HashCache {
    entries: HashMap<String, HashCacheEntry>,
}

impl HashCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cache_path() -> Option<PathBuf> {
        let dirs = directories::ProjectDirs::from("", "", "agydesk")?;
        Some(dirs.cache_dir().join("blake3_cache.json"))
    }

    pub fn load_from_disk() -> Self {
        Self::cache_path()
            .map(|p| Self::load_from_path(&p))
            .unwrap_or_default()
    }

    pub fn load_from_path(path: &Path) -> Self {
        if let Ok(text) = fs::read_to_string(path) {
            if let Ok(cache) = serde_json::from_str::<Self>(&text) {
                return cache;
            }
        }
        Self::new()
    }

    pub fn save_to_disk(&self) -> std::io::Result<()> {
        let Some(path) = Self::cache_path() else {
            return Ok(());
        };
        self.save_to_path(&path)
    }

    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        let json = serde_json::to_string(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        fs::write(&tmp, json)?;
        fs::rename(&tmp, path)?;
        Ok(())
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

    pub fn get_partial(&self, path: &Path, len: u64, mtime_secs: u64) -> Option<[u8; 32]> {
        let key = Self::make_key(path, len, mtime_secs);
        self.entries
            .get(&key)
            .and_then(|e| decode_hex_32(&e.partial_hash))
    }

    pub fn get_full(&self, path: &Path, len: u64, mtime_secs: u64) -> Option<&str> {
        let key = Self::make_key(path, len, mtime_secs);
        self.entries
            .get(&key)
            .and_then(|e| e.full_hash.as_deref())
    }

    pub fn insert_partial(&mut self, path: &Path, len: u64, mtime_secs: u64, partial: [u8; 32]) {
        let key = Self::make_key(path, len, mtime_secs);
        let hex = encode_hex(&partial);
        self.entries
            .entry(key)
            .and_modify(|e| e.partial_hash = hex.clone())
            .or_insert(HashCacheEntry {
                partial_hash: hex,
                full_hash: None,
            });
    }

    pub fn insert_full(
        &mut self,
        path: &Path,
        len: u64,
        mtime_secs: u64,
        partial: [u8; 32],
        full: String,
    ) {
        let key = Self::make_key(path, len, mtime_secs);
        let p_hex = encode_hex(&partial);
        self.entries.insert(
            key,
            HashCacheEntry {
                partial_hash: p_hex,
                full_hash: Some(full),
            },
        );
    }
}

#[cfg(test)]
impl HashCache {
    pub fn get(&self, path: &Path, len: u64, mtime_secs: u64) -> Option<&str> {
        let key = Self::make_key(path, len, mtime_secs);
        self.entries
            .get(&key)
            .map(|e| e.full_hash.as_deref().unwrap_or(e.partial_hash.as_str()))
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
            return Some(
                existing
                    .full_hash
                    .clone()
                    .unwrap_or_else(|| existing.partial_hash.clone()),
            );
        }
        let computed = compute()?;
        self.entries.insert(
            key,
            HashCacheEntry {
                partial_hash: computed.clone(),
                full_hash: Some(computed.clone()),
            },
        );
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

    #[test]
    fn second_scan_with_cache_performs_zero_disk_rehashes() {
        let dir = std::env::temp_dir().join(format!("agydesk_cache_rehash_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cache_file = dir.join("blake3_cache.json");
        let sub = dir.join("data");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("dup1.bin"), vec![42u8; 16384]).unwrap();
        fs::write(sub.join("dup2.bin"), vec![42u8; 16384]).unwrap();
        fs::write(sub.join("uniq1.bin"), vec![7u8; 8192]).unwrap();
        fs::write(sub.join("uniq2.bin"), vec![8u8; 8192]).unwrap();

        let opts = DuplicateScanOptions {
            root: sub.clone(),
            respect_gitignore: false,
            include_hidden: false,
            require_same_name: false,
            exclude_dirs: vec![],
        };

        let mut cache = HashCache::new();
        let (tx1, rx1) = std::sync::mpsc::channel();
        let stats1 = find_duplicates_with_cache(&opts, &mut cache, Arc::new(AtomicBool::new(false)), tx1);
        assert_eq!(stats1.groups_found, 1);
        assert!(stats1.partial_hashed_from_disk >= 2);
        assert!(stats1.full_hashed_from_disk >= 2);
        cache.save_to_path(&cache_file).unwrap();
        drop(rx1);

        let mut reloaded = HashCache::load_from_path(&cache_file);
        let (tx2, rx2) = std::sync::mpsc::channel();
        let stats2 = find_duplicates_with_cache(&opts, &mut reloaded, Arc::new(AtomicBool::new(false)), tx2);
        assert_eq!(stats2.groups_found, 1);
        assert_eq!(stats2.partial_hashed_from_disk, 0, "expected 0 partial disk reads on repeat scan");
        assert_eq!(stats2.full_hashed_from_disk, 0, "expected 0 full disk reads on repeat scan");
        assert!(stats2.cache_hits >= 4);
        let mut found_done = false;
        for ev in rx2 {
            if let DupEvent::Done { groups, .. } = ev {
                assert_eq!(groups.len(), 1);
                assert_eq!(groups[0].files.len(), 2);
                found_done = true;
            }
        }
        assert!(found_done);

        let _ = fs::remove_dir_all(&dir);
    }
}

/// Safely replace `duplicate` with a hardlink to `original` using a temporary link + rename.
pub fn replace_with_hardlink(original: &std::path::Path, duplicate: &std::path::Path) -> std::io::Result<()> {
    if original == duplicate {
        return Ok(());
    }
    let meta_orig = std::fs::symlink_metadata(original)?;
    if meta_orig.file_type().is_symlink() || !meta_orig.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to hardlink from symlink or non-file source",
        ));
    }
    let meta_dup = std::fs::symlink_metadata(duplicate)?;
    if meta_dup.file_type().is_symlink() || !meta_dup.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to replace symlink or non-file with hardlink",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta_orig.dev() == meta_dup.dev() && meta_orig.ino() == meta_dup.ino() {
            return Ok(());
        }
    }
    if meta_orig.len() != meta_dup.len() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Refusing to hardlink: file sizes differ",
        ));
    }
    let hash_orig = hash_full(original).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::Other, "Failed to hash original file")
    })?;
    let hash_dup = hash_full(duplicate).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::Other, "Failed to hash duplicate file")
    })?;
    if hash_orig != hash_dup {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Refusing to hardlink: file contents differ",
        ));
    }
    let parent = duplicate.parent().unwrap_or_else(|| std::path::Path::new("."));
    let tmp = parent.join(format!(
        ".agydesk_hl_{}_{}",
        std::process::id(),
        duplicate.file_name().and_then(|n| n.to_str()).unwrap_or("tmp")
    ));
    let _ = std::fs::remove_file(&tmp);
    std::fs::hard_link(original, &tmp)?;
    if let Err(e) = std::fs::rename(&tmp, duplicate) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod hardlink_tests {
    use super::*;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn test_replace_with_hardlink() {
        let tmp = std::env::temp_dir().join("agydesk_hl_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let orig = tmp.join("a.txt");
        let dup = tmp.join("b.txt");
        fs::write(&orig, b"hello world").unwrap();
        fs::write(&dup, b"hello world").unwrap();

        replace_with_hardlink(&orig, &dup).unwrap();
        #[cfg(unix)]
        {
            assert_eq!(fs::metadata(&orig).unwrap().ino(), fs::metadata(&dup).unwrap().ino());
        }
        assert_eq!(fs::read(&dup).unwrap(), b"hello world");
        let _ = fs::remove_dir_all(&tmp);
    }
}

/// Export an rmlint-style dry-run cleanup shell script for duplicate groups (U4).
pub fn export_cleanup_script(groups: &[Vec<std::path::PathBuf>], out_path: &std::path::Path) -> std::io::Result<()> {
    let mut lines = vec![
        "#!/usr/bin/env bash".to_string(),
        "set -euo pipefail".to_string(),
        "# Generated by AgyDesk — review before running!".to_string(),
        String::new(),
    ];
    for grp in groups {
        if grp.len() < 2 {
            continue;
        }
        let keep_esc = grp[0].to_string_lossy().replace('\'', "'\\''");
        let keep_comment = grp[0].display().to_string().replace(['\r', '\n'], " ");
        lines.push(format!("# KEEP: {}", keep_comment));
        for dup in &grp[1..] {
            let escaped = dup.to_string_lossy().replace('\'', "'\\''");
            lines.push(format!("cmp -s -- '{}' '{}' && rm -v -- '{}'", keep_esc, escaped, escaped));
        }
        lines.push(String::new());
    }
    std::fs::write(out_path, lines.join("\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(out_path, std::fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

#[cfg(test)]
mod dup_regression_tests {
    use super::*;

    #[test]
    fn test_keep_score_does_not_penalize_folder_word() {
        assert_eq!(keep_score(Path::new("/home/user/folder/report.pdf")), 100);
        assert!(keep_score(Path::new("/home/user/old/report.pdf")) < 100);
    }

    #[test]
    fn test_replace_with_hardlink_idempotent_no_orphan() {
        let tmp = std::env::temp_dir().join(format!("agydesk_hl_idem_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let a = tmp.join("a.txt");
        let b = tmp.join("b.txt");
        std::fs::write(&a, b"same").unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        replace_with_hardlink(&a, &b).unwrap();
        let orphans: Vec<_> = std::fs::read_dir(&tmp)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".agydesk_hl_"))
            .collect();
        assert!(orphans.is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

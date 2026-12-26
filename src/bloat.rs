use crate::config::default_bad_extensions;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirNode {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub is_dir: bool,
    pub children: Vec<DirNode>,
}

#[derive(Debug, Clone)]
pub struct BloatReport {
    pub largest_files: Vec<(PathBuf, u64)>,
    pub empty_dirs: Vec<PathBuf>,
    pub broken_symlinks: Vec<PathBuf>,
    pub zero_byte_files: Vec<PathBuf>,
    pub bad_extensions: Vec<PathBuf>,
    pub tree: DirNode,
}

pub fn matches_bad_pattern(path: &Path, patterns: &[String]) -> bool {
    let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = fname.to_lowercase();
    patterns.iter().any(|pat| {
        let p = pat.trim().to_lowercase();
        !p.is_empty() && lower.ends_with(&p)
    })
}

pub fn scan_bloat(root: &Path, top_n: usize) -> BloatReport {
    let defaults = default_bad_extensions();
    scan_bloat_with_extensions(root, top_n, &defaults)
}

pub fn scan_bloat_with_extensions(
    root: &Path,
    top_n: usize,
    bad_patterns: &[String],
) -> BloatReport {
    let mut top_heap: BinaryHeap<Reverse<(u64, PathBuf)>> = BinaryHeap::new();
    let mut empty_dirs: Vec<PathBuf> = Vec::new();
    let mut broken_symlinks: Vec<PathBuf> = Vec::new();
    let mut zero_byte_files: Vec<PathBuf> = Vec::new();
    let mut bad_extensions: Vec<PathBuf> = Vec::new();
    #[cfg(unix)]
    let root_dev = fs::metadata(root).ok().map(|m| m.dev());
    #[cfg(not(unix))]
    let root_dev: Option<u64> = None;
    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();

    let tree = build_dir_tree(
        root,
        root,
        0,
        root_dev,
        top_n,
        bad_patterns,
        &mut top_heap,
        &mut seen_inodes,
        &mut empty_dirs,
        &mut broken_symlinks,
        &mut zero_byte_files,
        &mut bad_extensions,
    );

    let mut files: Vec<(PathBuf, u64)> = top_heap
        .into_iter()
        .map(|Reverse((sz, p))| (p, sz))
        .collect();
    files.sort_by(|a, b| b.1.cmp(&a.1));
    empty_dirs.sort();
    broken_symlinks.sort();
    zero_byte_files.sort();
    bad_extensions.sort();

    BloatReport {
        largest_files: files,
        empty_dirs,
        broken_symlinks,
        zero_byte_files,
        bad_extensions,
        tree,
    }
}

fn is_protected_zero_byte_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    matches!(
        name,
        "__init__.py"
            | ".gitkeep"
            | ".keep"
            | ".placeholder"
            | ".nomedia"
            | "py.typed"
            | ".stfolder"
            | "CACHEDIR.TAG"
            | ".lock"
            | "lock"
            | ".nobackup"
            | ".env"
    )
}

fn is_protected_junk_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    matches!(
        name,
        ".git"
            | ".hg"
            | ".svn"
            | ".venv"
            | "venv"
            | ".config"
            | ".local"
            | ".mozilla"
            | ".cache"
            | "node_modules"
            | "target"
            | "__pycache__"
    )
}

fn is_runtime_lock_symlink(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name == "lock"
        || name.starts_with(".#")
        || name == "SingletonLock"
        || name == "SingletonCookie"
        || name == "SingletonSocket"
}

#[allow(clippy::too_many_arguments)]
fn build_dir_tree(
    dir: &Path,
    root: &Path,
    depth: usize,
    root_dev: Option<u64>,
    top_n: usize,
    bad_patterns: &[String],
    top_heap: &mut BinaryHeap<Reverse<(u64, PathBuf)>>,
    seen_inodes: &mut HashSet<(u64, u64)>,
    empty_dirs: &mut Vec<PathBuf>,
    broken_symlinks: &mut Vec<PathBuf>,
    zero_byte_files: &mut Vec<PathBuf>,
    bad_extensions: &mut Vec<PathBuf>,
) -> DirNode {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| dir.display().to_string());

    #[cfg(unix)]
    if dir != root {
        let s = dir.to_string_lossy();
        if s == "/proc" || s == "/sys" || s == "/dev" || s == "/run" {
            return DirNode {
                name,
                path: dir.to_path_buf(),
                size: 0,
                is_dir: true,
                children: Vec::new(),
            };
        }
        if let Some(rdev) = root_dev {
            if let Ok(m) = fs::symlink_metadata(dir) {
                if m.dev() != rdev {
                    return DirNode {
                        name,
                        path: dir.to_path_buf(),
                        size: 0,
                        is_dir: true,
                        children: Vec::new(),
                    };
                }
            }
        }
    }

    let Ok(rd) = fs::read_dir(dir) else {
        return DirNode {
            name,
            path: dir.to_path_buf(),
            size: 0,
            is_dir: true,
            children: Vec::new(),
        };
    };

    let mut total_size: u64 = 0;
    let mut children: Vec<DirNode> = Vec::new();
    let mut entry_count: usize = 0;

    let skip_junk_here = dir != root && is_protected_junk_dir(dir);
    for entry in rd.flatten() {
        entry_count += 1;
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            if !skip_junk_here && !is_runtime_lock_symlink(&path) {
                if let Err(e) = fs::metadata(&path) {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        broken_symlinks.push(path);
                    }
                }
            }
            continue;
        }
        if ft.is_file() {
            let meta = entry.metadata().ok();
            let sz = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            #[cfg(unix)]
            let is_new_inode = meta
                .as_ref()
                .map(|m| seen_inodes.insert((m.dev(), m.ino())))
                .unwrap_or(true);
            #[cfg(not(unix))]
            let is_new_inode = true;
            if is_new_inode {
                total_size = total_size.saturating_add(sz);
            }
            if top_n > 0 && is_new_inode {
                top_heap.push(Reverse((sz, path.clone())));
                if top_heap.len() > top_n {
                    top_heap.pop();
                }
            }
            if !skip_junk_here && sz == 0 && !is_protected_zero_byte_file(&path) {
                zero_byte_files.push(path.clone());
            }
            if !skip_junk_here && matches_bad_pattern(&path, bad_patterns) {
                bad_extensions.push(path.clone());
            }
            if sz > 0 && is_new_inode {
                let fname = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                children.push(DirNode {
                    name: fname,
                    path,
                    size: sz,
                    is_dir: false,
                    children: Vec::new(),
                });
            }
        } else if ft.is_dir() && depth < 32 {
            let sub = build_dir_tree(
                &path,
                root,
                depth + 1,
                root_dev,
                top_n,
                bad_patterns,
                top_heap,
                seen_inodes,
                empty_dirs,
                broken_symlinks,
                zero_byte_files,
                bad_extensions,
            );
            total_size = total_size.saturating_add(sub.size);
            children.push(sub);
        }
    }

    if !skip_junk_here && entry_count == 0 && dir != root {
        empty_dirs.push(dir.to_path_buf());
    }

    children.sort_by(|a, b| b.size.cmp(&a.size));
    if children.len() > 64 {
        let rest_size: u64 = children[63..].iter().map(|c| c.size).sum();
        children.truncate(63);
        if rest_size > 0 {
            children.push(DirNode {
                name: "(other smaller items)".into(),
                path: PathBuf::new(),
                size: rest_size,
                is_dir: false,
                children: Vec::new(),
            });
        }
    }

    DirNode {
        name,
        path: dir.to_path_buf(),
        size: total_size,
        is_dir: true,
        children,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_scan_bloat_finds_empty_dir_and_largest_file() {
        let tmp = std::env::temp_dir().join("agydesk_bloat_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("empty_sub")).unwrap();
        fs::write(tmp.join("big.bin"), vec![1u8; 2048]).unwrap();
        fs::write(tmp.join("small.bin"), vec![1u8; 16]).unwrap();

        let rep = scan_bloat(&tmp, 5);
        assert_eq!(rep.largest_files[0].1, 2048);
        assert!(rep.empty_dirs.iter().any(|p| p.ends_with("empty_sub")));
        assert_eq!(rep.tree.size, 2064);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_scan_bloat_junk_categories_and_hierarchy() {
        let tmp = std::env::temp_dir().join(format!("agydesk_junk_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("sub")).unwrap();
        fs::create_dir_all(tmp.join("vacant")).unwrap();
        fs::write(tmp.join("zero.txt"), b"").unwrap();
        fs::write(tmp.join("sub/draft.tmp"), b"temp").unwrap();
        fs::write(tmp.join("sub/notes.txt~"), b"tilde").unwrap();
        fs::write(tmp.join("sub/keep.rs"), vec![9u8; 500]).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.join("missing_target"), tmp.join("dangling.lnk")).unwrap();
        }

        let rep = scan_bloat(&tmp, 20);
        assert!(rep.empty_dirs.iter().any(|p| p.ends_with("vacant")));
        assert!(rep.zero_byte_files.iter().any(|p| p.ends_with("zero.txt")));
        assert!(rep.bad_extensions.iter().any(|p| p.ends_with("draft.tmp")));
        assert!(rep.bad_extensions.iter().any(|p| p.ends_with("notes.txt~")));
        #[cfg(unix)]
        assert!(rep.broken_symlinks.iter().any(|p| p.ends_with("dangling.lnk")));
        assert_eq!(rep.tree.size, 509);
        assert!(rep.tree.children.iter().any(|c| c.name == "sub" && c.size == 509));

        let _ = fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
mod bloat_regression_tests {
    use super::*;

    #[test]
    fn test_bloat_protects_init_py_and_gitkeep() {
        let tmp = std::env::temp_dir().join(format!("agydesk_bloat_prot_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("__init__.py"), b"").unwrap();
        std::fs::write(tmp.join(".gitkeep"), b"").unwrap();
        std::fs::write(tmp.join("empty.txt"), b"").unwrap();
        let rep = scan_bloat(&tmp, 10);
        assert!(!rep.zero_byte_files.iter().any(|p| p.ends_with("__init__.py")));
        assert!(!rep.zero_byte_files.iter().any(|p| p.ends_with(".gitkeep")));
        assert!(rep.zero_byte_files.iter().any(|p| p.ends_with("empty.txt")));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

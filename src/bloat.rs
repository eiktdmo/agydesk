use crate::config::default_bad_extensions;
use serde::{Deserialize, Serialize};
use std::fs;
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
    let mut files: Vec<(PathBuf, u64)> = Vec::new();
    let mut empty_dirs: Vec<PathBuf> = Vec::new();
    let mut broken_symlinks: Vec<PathBuf> = Vec::new();
    let mut zero_byte_files: Vec<PathBuf> = Vec::new();
    let mut bad_extensions: Vec<PathBuf> = Vec::new();

    let tree = build_dir_tree(
        root,
        root,
        0,
        bad_patterns,
        &mut files,
        &mut empty_dirs,
        &mut broken_symlinks,
        &mut zero_byte_files,
        &mut bad_extensions,
    );

    files.sort_by(|a, b| b.1.cmp(&a.1));
    files.truncate(top_n);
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

#[allow(clippy::too_many_arguments)]
fn build_dir_tree(
    dir: &Path,
    root: &Path,
    depth: usize,
    bad_patterns: &[String],
    files: &mut Vec<(PathBuf, u64)>,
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

    for entry in rd.flatten() {
        entry_count += 1;
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            if !path.exists() {
                broken_symlinks.push(path);
            }
            continue;
        }
        if ft.is_file() {
            let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
            total_size = total_size.saturating_add(sz);
            files.push((path.clone(), sz));
            if sz == 0 {
                zero_byte_files.push(path.clone());
            }
            if matches_bad_pattern(&path, bad_patterns) {
                bad_extensions.push(path.clone());
            }
            if sz > 0 {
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
                bad_patterns,
                files,
                empty_dirs,
                broken_symlinks,
                zero_byte_files,
                bad_extensions,
            );
            total_size = total_size.saturating_add(sub.size);
            children.push(sub);
        }
    }

    if entry_count == 0 && dir != root {
        empty_dirs.push(dir.to_path_buf());
    }

    children.sort_by(|a, b| b.size.cmp(&a.size));
    if children.len() > 64 {
        let rest_size: u64 = children[63..].iter().map(|c| c.size).sum();
        children.truncate(63);
        if rest_size > 0 {
            children.push(DirNode {
                name: "(other smaller items)".into(),
                path: dir.to_path_buf(),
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

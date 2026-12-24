use image::imageops::FilterType;
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct SimilarImageGroup {
    pub files: Vec<PathBuf>,
}

pub fn compute_dhash(path: &Path) -> Option<u64> {
    let img = image::open(path).ok()?.grayscale();
    let small = img.resize_exact(9, 8, FilterType::Triangle).to_luma8();
    let mut hash: u64 = 0;
    let mut bit = 0;
    for y in 0..8 {
        for x in 0..8 {
            let left = small.get_pixel(x, y)[0];
            let right = small.get_pixel(x + 1, y)[0];
            if left > right {
                hash |= 1u64 << bit;
            }
            bit += 1;
        }
    }
    Some(hash)
}

pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

pub fn find_similar_images(root: &Path, max_distance: u32) -> Vec<SimilarImageGroup> {
    let exts = ["png", "jpg", "jpeg", "webp", "bmp", "gif"];
    let paths: Vec<PathBuf> = WalkDir::new(root)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| exts.contains(&s.to_lowercase().as_str()))
                .unwrap_or(false)
        })
        .map(|e| e.into_path())
        .collect();

    let hashed: Vec<(PathBuf, u64)> = paths
        .par_iter()
        .filter_map(|p| compute_dhash(p).map(|h| (p.clone(), h)))
        .collect();

    let mut used = vec![false; hashed.len()];
    let mut groups = Vec::new();
    for i in 0..hashed.len() {
        if used[i] {
            continue;
        }
        let mut grp = vec![hashed[i].0.clone()];
        used[i] = true;
        for j in (i + 1)..hashed.len() {
            if !used[j] && hamming_distance(hashed[i].1, hashed[j].1) <= max_distance {
                used[j] = true;
                grp.push(hashed[j].0.clone());
            }
        }
        if grp.len() > 1 {
            groups.push(SimilarImageGroup { files: grp });
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hamming_distance() {
        assert_eq!(hamming_distance(0b1010, 0b1010), 0);
        assert_eq!(hamming_distance(0b1010, 0b1001), 2);
    }

    #[test]
    fn test_compute_dhash_supports_jpeg() {
        let tmp = std::env::temp_dir().join(format!("agydesk_dhash_{}.jpg", std::process::id()));
        let img = image::RgbImage::new(16, 16);
        img.save(&tmp).unwrap();
        assert!(compute_dhash(&tmp).is_some());
        let _ = std::fs::remove_file(&tmp);
    }
}

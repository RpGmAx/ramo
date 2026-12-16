use std::collections::HashSet;
use std::path::Path;

/// Disk space a folder holds: allocated blocks rather than file lengths, each hard-linked
/// file once, symlinks not followed. Unreadable entries count as nothing.
pub fn folder_size(path: &Path) -> u64 {
    let mut seen = HashSet::new();
    let mut total = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            }
            total += allocated(&meta, &mut seen);
        }
    }
    total
}

#[cfg(unix)]
fn allocated(meta: &std::fs::Metadata, seen: &mut HashSet<(u64, u64)>) -> u64 {
    use std::os::unix::fs::MetadataExt;
    if meta.nlink() > 1 && !meta.is_dir() && !seen.insert((meta.dev(), meta.ino())) {
        return 0;
    }
    meta.blocks() * 512
}

#[cfg(not(unix))]
fn allocated(meta: &std::fs::Metadata, _seen: &mut HashSet<(u64, u64)>) -> u64 {
    meta.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_nested_files_once_and_skips_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a/b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("big"), vec![1u8; 100_000]).unwrap();
        let alone = folder_size(dir.path());
        assert!(alone >= 100_000, "{alone}");

        #[cfg(unix)]
        {
            std::fs::hard_link(nested.join("big"), dir.path().join("link")).unwrap();
            std::os::unix::fs::symlink(&nested, dir.path().join("sym")).unwrap();
            assert_eq!(folder_size(dir.path()), alone);
        }
    }

    #[test]
    fn missing_folder_is_empty() {
        assert_eq!(folder_size(Path::new("/nonexistent/ramo")), 0);
    }
}

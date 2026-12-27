//! Local-only fallback for daemons without `purrdl.removeTask`.
use serde_json::Value;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Validate every path before removing the record. Never recursively delete a torrent
/// directory: old daemons may report only its name, not which files belong to it.
pub fn local_download_paths(status: &Value) -> Result<Vec<PathBuf>, String> {
    let dir = Path::new(status["dir"].as_str().unwrap_or_default());
    if !dir.is_absolute() || dir.parent().is_none() {
        return Err("无法确认任务保存目录，已取消删除".into());
    }
    let files = status["files"]
        .as_array()
        .ok_or("任务缺少文件清单，已取消删除")?;
    let root = match dir.canonicalize() {
        Ok(root) => root,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("无法访问保存目录 {}: {e}", dir.display())),
    };
    let mut paths = Vec::new();
    for file in files {
        // Unselected torrent entries can name pre-existing data unrelated to this task.
        if file["selected"] == false || file["selected"] == "false" {
            continue;
        }
        let raw = Path::new(file["path"].as_str().unwrap_or_default());
        let relative = if raw.is_absolute() {
            raw.strip_prefix(dir)
                .map_err(|_| format!("文件不在任务保存目录内: {}", raw.display()))?
        } else {
            raw
        };
        let Some(filename) = relative.file_name() else {
            return Err(format!("无效的任务文件路径: {}", raw.display()));
        };
        if relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return Err(format!("拒绝删除不安全的文件路径: {}", raw.display()));
        }
        let path = root.join(relative);
        // The final file might not exist yet, but its .purrdl sidecar can. Resolve
        // the parent to catch symlinks or junctions leading out of the download dir.
        let parent = match path.parent().unwrap().canonicalize() {
            Ok(parent) => parent,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("无法确认文件路径 {}: {e}", path.display())),
        };
        if !parent.starts_with(&root) {
            return Err(format!("文件不在任务保存目录内: {}", raw.display()));
        }
        let target = parent.join(filename);
        if target.is_dir() {
            return Err(format!(
                "缺少目录内的文件清单，拒绝递归删除: {}",
                target.display()
            ));
        }
        paths.push(target.with_added_extension("purrdl"));
        paths.push(target);
    }
    Ok(paths)
}

pub async fn delete_local_files(paths: &[PathBuf]) -> Result<(), String> {
    for path in paths {
        let mut result = std::fs::remove_file(path);
        // Cancelled workers on Windows may still hold the file open briefly.
        if matches!(&result, Err(e) if e.kind() == ErrorKind::PermissionDenied) {
            tokio::time::sleep(Duration::from_millis(200)).await;
            result = std::fs::remove_file(path);
        }
        if let Err(e) = result
            && e.kind() != ErrorKind::NotFound
        {
            return Err(format!("任务已移除，但无法删除 {}: {e}", path.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn deletes_only_listed_files_and_appended_temp_names() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir(dir.join("nested")).unwrap();
        for name in ["a.bin", "a.bin.purrdl", "nested/b.bin.purrdl", "a.purrdl"] {
            std::fs::write(dir.join(name), b"data").unwrap();
        }
        let paths = local_download_paths(&json!({"dir": dir, "files": [
            {"path": dir.join("a.bin")}, {"path": "nested/b.bin"},
            {"path": "a.purrdl", "selected": "false"}
        ]}))
        .unwrap();
        delete_local_files(&paths).await.unwrap();
        assert!(!dir.join("a.bin").exists());
        assert!(!dir.join("a.bin.purrdl").exists());
        assert!(!dir.join("nested/b.bin.purrdl").exists());
        assert!(dir.join("a.purrdl").exists());
        assert!(dir.join("nested").is_dir());
    }

    #[test]
    fn rejects_traversal_unrelated_absolute_paths_and_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("downloads");
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        for path in [
            PathBuf::new(),
            "../secret".into(),
            tmp.path().join("secret"),
            dir.join("nested"),
        ] {
            assert!(local_download_paths(&json!({"dir": dir, "files": [{"path": path}]})).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_parent_outside_download_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("downloads");
        std::fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(tmp.path(), dir.join("outside")).unwrap();
        assert!(
            local_download_paths(&json!({"dir": dir, "files": [{"path": "outside/file"}]}))
                .is_err()
        );
    }
}

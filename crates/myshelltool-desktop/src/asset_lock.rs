//! One process-independent write lock for native asset and sync transactions.
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::ErrorKind,
    path::Path,
};

pub fn lock_profile_assets(root: &Path) -> Result<File, String> {
    lock_profile_file(root, "connection-assets.lock", "原生资产")
}

pub fn lock_profile_file(root: &Path, lock_name: &str, label: &str) -> Result<File, String> {
    verify_directory(root)?;
    fs::create_dir_all(root).map_err(|_| format!("无法创建{label}目录。"))?;
    verify_directory(root)?;
    let lock_path = root.join(lock_name);
    verify_path(&lock_path, false)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(|_| format!("无法打开{label}锁。"))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(format!("另一个原生窗口正在保存{label}，请重试。")),
        Err(TryLockError::Error(_)) => Err(format!("无法锁定{label}。")),
    }
}

pub fn verify_directory(directory: &Path) -> Result<(), String> {
    if let Some(parent) = directory.parent() {
        verify_path(parent, true)?;
    }
    verify_path(directory, true)
}

pub fn verify_path(path: &Path, directory: bool) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta)
            if !is_reparse_point(&meta)
                && (if directory {
                    meta.is_dir()
                } else {
                    meta.is_file()
                }) =>
        {
            Ok(())
        }
        Ok(_) => Err("原生资产路径指向链接或不支持的文件类型。".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(_) => Err("无法检查原生资产路径。".into()),
    }
}

#[cfg(windows)]
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

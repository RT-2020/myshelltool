use std::{
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

use tokio::fs;

use super::{
    DirectoryListing, EntryKind, FileEntry, FileError, directory, io_error, other, read_preview,
};

pub async fn list_local(path: Option<&Path>) -> Result<DirectoryListing, FileError> {
    let home;
    let path = match path {
        Some(path) => path,
        None => {
            home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| other("无法确定本机用户主目录，请指定本机路径。"))?;
            &home
        }
    };
    read_directory(canonical_local(path).await?).await
}

#[cfg(all(feature = "desktop", windows))]
pub(crate) async fn list_default_local() -> Result<DirectoryListing, FileError> {
    let path = tokio::task::spawn_blocking(desktop_directory)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| other("无法打开 Windows 的桌面文件夹，请手动选择本机目录。"))?;
    list_local(Some(&path)).await
}

#[cfg(all(feature = "desktop", not(windows)))]
pub(crate) async fn list_default_local() -> Result<DirectoryListing, FileError> {
    list_local(None).await
}

#[cfg(all(feature = "desktop", windows))]
fn desktop_directory() -> Option<PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, ptr};
    use windows_sys::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_Desktop, SHGetKnownFolderPath},
    };

    // Windows resolves the current user's Desktop location, including folder redirection.
    let mut path = ptr::null_mut();
    let status = unsafe { SHGetKnownFolderPath(&FOLDERID_Desktop, 0, ptr::null_mut(), &mut path) };
    let folder = if status >= 0 && !path.is_null() {
        // The successful call supplies a NUL-terminated UTF-16 string owned by the COM allocator.
        let length = (0..)
            .take_while(|&offset| unsafe { *path.add(offset) != 0 })
            .count();
        let units = unsafe { std::slice::from_raw_parts(path, length) };
        Some(PathBuf::from(OsString::from_wide(units)))
    } else {
        None
    };
    unsafe { CoTaskMemFree(path.cast()) };
    folder
}

pub async fn list_local_below(root: &Path, path: &Path) -> Result<DirectoryListing, FileError> {
    let root = canonical_local(root).await?;
    let path = canonical_local(path).await?;
    if !path.starts_with(&root) {
        return Err(other("本机路径在所选目录之外。"));
    }
    read_directory(path).await
}

async fn read_directory(path: PathBuf) -> Result<DirectoryListing, FileError> {
    let mut handle = fs::read_dir(&path)
        .await
        .map_err(|error| io_error("读取本机目录", error))?;
    let mut entries = Vec::new();
    while let Some(item) = handle
        .next_entry()
        .await
        .map_err(|error| io_error("读取本机目录项", error))?
    {
        let metadata = item
            .metadata()
            .await
            .map_err(|error| io_error("核对本机目录项", error))?;
        entries.push(entry(&item.path(), &metadata)?);
    }
    Ok(directory(path_text(&path)?, entries))
}

pub async fn stat_local(path: &Path) -> Result<Option<FileEntry>, FileError> {
    let path = local_destination(path).await?;
    match fs::symlink_metadata(&path).await {
        Ok(metadata) => Ok(Some(entry(&path, &metadata)?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error("核对本机文件状态", error)),
    }
}

pub async fn read_local(path: &Path, limit: usize) -> Result<Vec<u8>, FileError> {
    let mut file = local_input(path).await?;
    read_preview(&mut file, limit).await
}

pub async fn create_local_dir(path: &Path) -> Result<(), FileError> {
    let path = local_destination(path).await?;
    fs::create_dir(path)
        .await
        .map_err(|error| match error.kind() {
            ErrorKind::AlreadyExists => FileError::Conflict,
            _ => io_error("创建本机目录", error),
        })
}

pub fn join_local_path(directory: &Path, filename: &str) -> Result<PathBuf, FileError> {
    let mut components = Path::new(filename).components();
    if !matches!((components.next(), components.next()), (Some(Component::Normal(name)), None) if name == filename)
    {
        return Err(other("本机文件名必须是单一路径组件。"));
    }
    validate_name(filename)?;
    Ok(directory.join(filename))
}

pub(super) async fn local_input(path: &Path) -> Result<fs::File, FileError> {
    let path = local_destination(path).await?;
    let metadata = fs::symlink_metadata(&path)
        .await
        .map_err(|error| io_error("核对本机文件状态", error))?;
    if local_kind(&metadata) != EntryKind::File {
        return Err(other("本机文件不是普通文件。"));
    }
    let resolved = canonical_local(&path).await?;
    if resolved.components().count() != path.components().count()
        || !super::transfer_targets::local_targets_overlap(&resolved, &path)
    {
        return Err(FileError::Conflict);
    }
    let path = resolved;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options
        .open(&path)
        .await
        .map_err(|error| io_error("打开本机文件", error))?;
    let current = file
        .metadata()
        .await
        .map_err(|error| io_error("核对本机文件类型", error))?;
    if local_kind(&current) != EntryKind::File {
        return Err(other("本机文件不是普通文件。"));
    }
    #[cfg(windows)]
    checked_handle_path(&file, &path)?;
    Ok(file)
}

#[cfg(windows)]
fn checked_handle_path(file: &fs::File, expected: &Path) -> Result<(), FileError> {
    use std::os::windows::{ffi::OsStringExt as _, io::AsRawHandle as _};
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut path = vec![0u16; 32_768];
    let count = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            0,
        )
    } as usize;
    if count == 0 || count >= path.len() {
        return Err(other("无法核对已打开的本机文件路径。"));
    }
    let opened = PathBuf::from(std::ffi::OsString::from_wide(&path[..count]));
    if opened.components().count() != expected.components().count()
        || !super::transfer_targets::local_targets_overlap(&opened, expected)
    {
        return Err(FileError::Conflict);
    }
    Ok(())
}

#[cfg(windows)]
pub(super) async fn file_identity(file: &fs::File) -> Result<(u64, u64), FileError> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut data = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut data) } == 0
        || data.dwFileAttributes & 0x410 != 0
    {
        return Err(FileError::Conflict);
    }
    Ok((
        u64::from(data.dwVolumeSerialNumber),
        (u64::from(data.nFileIndexHigh) << 32) | u64::from(data.nFileIndexLow),
    ))
}

#[cfg(unix)]
pub(super) async fn file_identity(file: &fs::File) -> Result<(u64, u64), FileError> {
    use std::os::unix::fs::MetadataExt as _;
    let data = file
        .metadata()
        .await
        .map_err(|error| io_error("读取本机文件身份", error))?;
    Ok((data.dev(), data.ino()))
}

pub(super) async fn local_destination(path: &Path) -> Result<PathBuf, FileError> {
    checked_absolute(path)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| other("本机文件名无效。"))?;
    let parent = path
        .parent()
        .ok_or_else(|| other("请指定有效的保存目录。"))?;
    join_local_path(&canonical_local(parent).await?, name)
}

pub(super) async fn canonical_local(path: &Path) -> Result<PathBuf, FileError> {
    checked_absolute(path)?;
    let resolved = fs::canonicalize(path)
        .await
        .map_err(|error| io_error("解析本机路径", error))?;
    checked_absolute(&resolved)?;
    Ok(resolved)
}

fn checked_absolute(path: &Path) -> Result<(), FileError> {
    if !path.is_absolute() {
        return Err(other("请指定本机绝对路径。"));
    }
    let mut components = path.components();
    #[cfg(windows)]
    let share_root = match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_) => false,
            std::path::Prefix::UNC(server, share)
            | std::path::Prefix::VerbatimUNC(server, share) => {
                let server = server.to_str().ok_or_else(|| other("网络共享名称无效。"))?;
                let share = share.to_str().ok_or_else(|| other("网络共享名称无效。"))?;
                validate_name(server)?;
                validate_name(share)?;
                if share.ends_with('$') {
                    return Err(other("本机文件面板不访问 Windows 管理或隐藏共享。"));
                }
                true
            }
            _ => return Err(other("本机文件面板只支持磁盘和明确的网络共享路径。")),
        },
        _ => return Err(other("本机文件面板需要绝对路径。")),
    };
    #[cfg(not(windows))]
    let share_root = false;
    if !matches!(components.next(), Some(Component::RootDir)) {
        return Err(other("本机路径无效。"));
    }
    let mut first = true;
    for component in components {
        let Component::Normal(name) = component else {
            return Err(other("本机路径包含无法安全解析的组件。"));
        };
        let name = name
            .to_str()
            .ok_or_else(|| other("本机路径含无法表示的字符。"))?;
        validate_name(name)?;
        if first && protected_root(name) {
            return Err(other("不允许访问本机系统目录。"));
        }
        first = false;
    }
    if first && !share_root {
        return Err(other("请在磁盘上选择一个本机目录。"));
    }
    Ok(())
}

#[cfg(windows)]
fn protected_root(name: &str) -> bool {
    [
        "windows",
        "program files",
        "program files (x86)",
        "programdata",
        "$recycle.bin",
        "system volume information",
    ]
    .iter()
    .any(|root| name.eq_ignore_ascii_case(root))
}

#[cfg(not(windows))]
fn protected_root(name: &str) -> bool {
    matches!(
        name,
        "etc"
            | "usr"
            | "var"
            | "boot"
            | "sys"
            | "proc"
            | "dev"
            | "root"
            | "sbin"
            | "bin"
            | "lib"
            | "lib64"
    )
}

fn validate_name(name: &str) -> Result<(), FileError> {
    if name.contains('\0') {
        return Err(other("本机文件名含无效字符。"));
    }
    #[cfg(windows)]
    {
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        let numbered_device = stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|end| {
                matches!(
                    end,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
        if name.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*'])
            || name.ends_with([' ', '.'])
            || name.chars().any(char::is_control)
            || matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || numbered_device
        {
            return Err(other("本机文件名含 Windows 保留字符或设备名。"));
        }
    }
    Ok(())
}

pub(super) fn local_kind(metadata: &std::fs::Metadata) -> EntryKind {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return EntryKind::Symlink;
        }
    }
    let file_type = metadata.file_type();
    if file_type.is_dir() {
        EntryKind::Directory
    } else if file_type.is_file() {
        EntryKind::File
    } else if file_type.is_symlink() {
        EntryKind::Symlink
    } else {
        EntryKind::Other
    }
}

pub(super) fn entry(path: &Path, metadata: &std::fs::Metadata) -> Result<FileEntry, FileError> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| other("本机文件名无法表示。"))?;
    Ok(FileEntry {
        name: name.to_owned(),
        path: path_text(path)?,
        size: metadata.len(),
        size_reported: true,
        kind: local_kind(metadata),
        permissions: None,
        modified: metadata.modified().ok().and_then(|time| {
            time.duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|duration| duration.as_secs())
        }),
    })
}

pub(super) fn path_text(path: &Path) -> Result<String, FileError> {
    let text = path.to_str().ok_or_else(|| other("本机路径无法表示。"))?;
    #[cfg(windows)]
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        match prefix.kind() {
            std::path::Prefix::VerbatimUNC(_, _) => {
                let inner = text
                    .get(8..)
                    .ok_or_else(|| other("网络共享路径无法表示。"))?;
                return Ok(format!(r"\\{inner}"));
            }
            std::path::Prefix::VerbatimDisk(_) => {
                return text
                    .get(4..)
                    .map(str::to_owned)
                    .ok_or_else(|| other("本机路径无法表示。"));
            }
            _ => {}
        }
    }
    Ok(text.to_owned())
}

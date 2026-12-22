//! Independent native installation identity and a shared convention with the NSIS installer.

use std::{
    fs::{File, OpenOptions},
    path::Path,
};

use myshelltool_desktop::asset_lock::{verify_directory, verify_path};

const LEASE: &str = "workbench-lifecycle.lock";

pub fn exclusive_workbench_lease(root: &Path) -> Result<File, String> {
    verify_directory(root)?;
    std::fs::create_dir_all(root).map_err(|_| "无法创建原生客户端数据目录。")?;
    verify_directory(root)?;
    let path = root.join(LEASE);
    verify_path(&path, false)?;
    let mut options = OpenOptions::new();
    options.write(true).read(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options
        .open(path)
        .map_err(|_| "已有原生客户端或安装程序正在使用常用配置。请使用现有原生窗口。")?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        let metadata = file.metadata().map_err(|_| "无法核对原生工作台锁。")?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("原生工作台锁指向不可使用的文件类型。".into());
        }
    }
    #[cfg(not(windows))]
    file.try_lock()
        .map_err(|_| "已有原生客户端正在使用常用配置。")?;
    Ok(file)
}

#[cfg(feature = "update")]
pub fn is_managed_install() -> bool {
    #[cfg(windows)]
    {
        windows::matches_current_executable()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(all(windows, feature = "update"))]
mod windows {
    use super::*;
    use std::{os::windows::ffi::OsStrExt, path::PathBuf};
    use windows_sys::Win32::{
        Foundation::ERROR_SUCCESS,
        System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW},
    };

    const KEY: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\myshelltool-native-install-v1";
    const APP_EXE: &str = "myshelltool-desktop.exe";

    fn registry_string(name: &str) -> Option<String> {
        let utf16 = |value: &str| value.encode_utf16().chain([0]).collect::<Vec<_>>();
        let key = utf16(KEY);
        let name = utf16(name);
        let mut output = [0u16; 1024];
        let mut size = (output.len() * std::mem::size_of::<u16>()) as u32;
        // This call reads the current user's native installation marker only.
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                output.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if result != ERROR_SUCCESS || size < 2 || !size.is_multiple_of(2) {
            return None;
        }
        let value = output.get(..size as usize / 2)?.strip_suffix(&[0])?;
        if value.contains(&0) {
            return None;
        }
        String::from_utf16(value).ok()
    }

    pub(super) fn matches_current_executable() -> bool {
        if registry_string("NativeInstallProtocol").as_deref() != Some("1")
            || registry_string("DisplayVersion").as_deref() != Some(env!("CARGO_PKG_VERSION"))
        {
            return false;
        }
        let Some(root) = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map(|path| path.join("Programs").join("myshelltool-native-managed"))
        else {
            return false;
        };
        let revision = root.join(format!("v{}", env!("CARGO_PKG_VERSION")));
        let expected = revision.join(APP_EXE);
        let Some(record) = registry_string("NativeExecutable").map(PathBuf::from) else {
            return false;
        };
        let Ok(running) = std::env::current_exe() else {
            return false;
        };
        if verify_directory(&root).is_err()
            || verify_directory(&revision).is_err()
            || verify_path(&expected, false).is_err()
        {
            return false;
        }
        let canonical_match = |path: &Path| -> Option<bool> {
            let path = std::fs::canonicalize(path).ok()?;
            let expected = std::fs::canonicalize(&expected).ok()?;
            Some(
                path.as_os_str()
                    .encode_wide()
                    .eq(expected.as_os_str().encode_wide()),
            )
        };
        record.is_absolute()
            && canonical_match(&record) == Some(true)
            && canonical_match(&running) == Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_profile_lease_refuses_a_second_handle_and_recovers_after_drop() {
        let root = std::env::temp_dir().join(format!(
            "myshelltool-lease-test-{:032x}",
            rand::random::<u128>()
        ));
        let first = exclusive_workbench_lease(&root).unwrap();
        assert!(exclusive_workbench_lease(&root).is_err());
        drop(first);
        drop(exclusive_workbench_lease(&root).unwrap());
        std::fs::remove_file(root.join(LEASE)).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

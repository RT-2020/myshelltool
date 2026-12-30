//! Independent native installation identity and a shared convention with the NSIS installer.

use std::{
    fs::{File, OpenOptions},
    path::Path,
};

use myshelltool_desktop::asset_lock::{verify_directory, verify_path};
#[cfg(feature = "update")]
use myshelltool_desktop::update::InstallationStatus;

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
pub fn status() -> InstallationStatus {
    #[cfg(windows)]
    {
        windows::status()
    }
    #[cfg(not(windows))]
    {
        InstallationStatus::Portable
    }
}

#[cfg(all(windows, feature = "update"))]
mod windows {
    use super::*;
    use std::path::PathBuf;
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

    pub(super) fn status() -> InstallationStatus {
        let Some(root) = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map(|path| path.join("Programs").join("myshelltool-native-managed"))
        else {
            return InstallationStatus::Portable;
        };
        let Ok(running) = std::env::current_exe() else {
            return InstallationStatus::Portable;
        };
        check(&root, &running, env!("CARGO_PKG_VERSION"), registry_string)
    }

    fn check(
        root: &Path,
        running: &Path,
        version: &str,
        registry: impl Fn(&str) -> Option<String>,
    ) -> InstallationStatus {
        let revision = root.join(format!("v{version}"));
        let expected = revision.join(APP_EXE);
        let canonical_match = |path: &Path, expected: &Path| {
            path.is_absolute()
                && std::fs::canonicalize(path)
                    .ok()
                    .zip(std::fs::canonicalize(expected).ok())
                    .is_some_and(|(path, expected)| path.as_os_str() == expected.as_os_str())
        };
        if !canonical_match(running, &expected) {
            return InstallationStatus::Portable;
        }
        if verify_directory(root).is_err()
            || verify_directory(&revision).is_err()
            || verify_path(&expected, false).is_err()
            || registry("NativeInstallProtocol").as_deref() != Some("1")
            || registry("DisplayVersion").as_deref() != Some(version)
            || !registry("InstallLocation")
                .is_some_and(|path| canonical_match(Path::new(&path), root))
            || !registry("NativeExecutable")
                .is_some_and(|path| canonical_match(Path::new(&path), &expected))
        {
            return InstallationStatus::RegistrationMismatch;
        }
        InstallationStatus::Managed
    }

    #[cfg(test)]
    #[test]
    #[ignore = "requires a real installation of this build on the release verification runner"]
    fn release_runner_recognizes_the_registered_executable() {
        let root = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
            .join("Programs")
            .join("myshelltool-native-managed");
        let version = env!("CARGO_PKG_VERSION");
        let installed = root.join(format!("v{version}")).join(APP_EXE);
        assert_eq!(
            check(&root, &installed, version, registry_string),
            InstallationStatus::Managed,
        );
        let output = std::process::Command::new(installed)
            .arg("--version")
            .output()
            .expect("start installed application");
        assert!(output.status.success());
        assert_eq!(
            std::str::from_utf8(&output.stdout).unwrap().trim(),
            format!("myshelltool-desktop {version}"),
        );
    }

    #[cfg(test)]
    #[test]
    fn stale_registration_is_distinct_from_portable_and_does_not_enable_updates() {
        let fixture = std::env::temp_dir().join(format!(
            "myshelltool-install-status-{:032x}",
            rand::random::<u128>()
        ));
        let root = fixture.join("managed");
        let revision = root.join("v1.0.9");
        let installed = revision.join(APP_EXE);
        let portable = fixture.join(APP_EXE);
        std::fs::create_dir_all(&revision).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let root = self.0.join("managed");
                let revision = root.join("v1.0.9");
                let _ = std::fs::remove_file(revision.join(APP_EXE));
                let _ = std::fs::remove_file(self.0.join(APP_EXE));
                let _ = std::fs::remove_dir(revision);
                let _ = std::fs::remove_dir(root);
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        let _cleanup = Cleanup(fixture);
        std::fs::write(&installed, b"installed test file").unwrap();
        std::fs::write(&portable, b"portable test file").unwrap();
        let registry = |name: &str, version: &str| match name {
            "NativeInstallProtocol" => Some("1".into()),
            "DisplayVersion" => Some(version.into()),
            "InstallLocation" => Some(root.to_str().unwrap().into()),
            "NativeExecutable" => Some(
                root.join(format!("v{version}"))
                    .join(APP_EXE)
                    .into_os_string()
                    .into_string()
                    .unwrap(),
            ),
            _ => None,
        };
        assert_eq!(
            check(&root, &installed, "1.0.9", |name| registry(name, "1.0.7")),
            InstallationStatus::RegistrationMismatch
        );
        assert_eq!(
            check(&root, &installed, "1.0.9", |_| None),
            InstallationStatus::RegistrationMismatch
        );
        assert_eq!(
            check(&root, &portable, "1.0.9", |name| registry(name, "1.0.9")),
            InstallationStatus::Portable
        );
        assert_eq!(
            check(&root, &installed, "1.0.9", |name| registry(name, "1.0.9")),
            InstallationStatus::Managed
        );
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

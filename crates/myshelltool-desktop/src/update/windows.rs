use std::{
    ffi::c_void,
    fs::OpenOptions,
    io::{self, Read},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
    process::{Child, Command},
};

use semver::Version;
use sha2::{Digest, Sha256};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_VER_GET_NEUTRAL, GetFileVersionInfoExW, GetFileVersionInfoSizeExW,
    VS_FFI_SIGNATURE, VS_FIXEDFILEINFO, VerQueryValueW,
};

use super::{Release, UpdateError};

const PRODUCT: &str = "myshelltool Native Preview";
const INTERNAL_NAME: &str = "myshelltool-native-windows-x86_64-setup";
const ORIGINAL_NAME: &str = "myshelltool-native-setup.exe";
const MAX_VERSION_RESOURCE: u32 = 128 * 1024;

pub(super) fn inspect(path: &Path, version: &Version) -> Result<(), UpdateError> {
    let path = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let mut legacy_handle = 0;
    // The API reads only the selected executable's language-neutral version resources.
    let bytes = unsafe {
        GetFileVersionInfoSizeExW(FILE_VER_GET_NEUTRAL, path.as_ptr(), &mut legacy_handle)
    };
    if bytes == 0 || bytes > MAX_VERSION_RESOURCE {
        return Err(UpdateError::Installer);
    }
    let mut data = vec![0_u8; bytes as usize];
    if unsafe {
        GetFileVersionInfoExW(
            FILE_VER_GET_NEUTRAL,
            path.as_ptr(),
            0,
            bytes,
            data.as_mut_ptr().cast(),
        )
    } == 0
    {
        return Err(UpdateError::Installer);
    }
    let root = query(&data, "\\", core::mem::size_of::<VS_FIXEDFILEINFO>(), false)?;
    let fixed = unsafe { core::ptr::read_unaligned(root.as_ptr().cast::<VS_FIXEDFILEINFO>()) };
    if fixed.dwSignature != VS_FFI_SIGNATURE as u32
        || u64::from(fixed.dwFileVersionMS >> 16) != version.major
        || u64::from(fixed.dwFileVersionMS & 0xffff) != version.minor
        || u64::from(fixed.dwFileVersionLS >> 16) != version.patch
        || fixed.dwFileVersionLS & 0xffff != 0
    {
        return Err(UpdateError::Installer);
    }
    let translations = query(&data, "\\VarFileInfo\\Translation", 4, false)?;
    if translations.len() % 4 != 0 {
        return Err(UpdateError::Installer);
    }
    // Accept only a translation containing all three identity fields, with exact values.
    let native = translations.as_chunks::<4>().0.iter().any(|entry| {
        let language = u16::from_le_bytes([entry[0], entry[1]]);
        let codepage = u16::from_le_bytes([entry[2], entry[3]]);
        [
            ("ProductName", PRODUCT),
            ("InternalName", INTERNAL_NAME),
            ("OriginalFilename", ORIGINAL_NAME),
        ]
        .into_iter()
        .all(|(name, expected)| {
            let key = format!("\\StringFileInfo\\{language:04x}{codepage:04x}\\{name}");
            resource_string_matches(&data, &key, expected)
        })
    });
    if native {
        Ok(())
    } else {
        Err(UpdateError::Installer)
    }
}

fn query<'a>(
    data: &'a [u8],
    key: &str,
    minimum: usize,
    utf16: bool,
) -> Result<&'a [u8], UpdateError> {
    let key = key.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let mut value: *mut c_void = core::ptr::null_mut();
    let mut length = 0;
    // The Windows API returns a pointer into the supplied resource buffer. We validate the
    // returned range before reading from the original slice and use an unaligned fixed-record read.
    if unsafe { VerQueryValueW(data.as_ptr().cast(), key.as_ptr(), &mut value, &mut length) } == 0 {
        return Err(UpdateError::Installer);
    }
    let length = usize::try_from(length)
        .ok()
        .and_then(|length| length.checked_mul(if utf16 { 2 } else { 1 }))
        .filter(|length| *length >= minimum)
        .ok_or(UpdateError::Installer)?;
    let offset = value
        .addr()
        .checked_sub(data.as_ptr().addr())
        .ok_or(UpdateError::Installer)?;
    let end = offset.checked_add(length).ok_or(UpdateError::Installer)?;
    data.get(offset..end).ok_or(UpdateError::Installer)
}

fn resource_string_matches(data: &[u8], key: &str, expected: &str) -> bool {
    let Ok(data) = query(data, key, 2, true) else {
        return false;
    };
    let encoded = data
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes);
    encoded.eq(expected.encode_utf16().chain(Some(0)))
}

pub(super) fn launch(path: &Path, stage: &Path, release: &Release) -> Result<Child, UpdateError> {
    if !stage.is_absolute() {
        return Err(UpdateError::Storage);
    }
    let stage_handle = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(stage)
        .map_err(|_| UpdateError::Storage)?;
    let stage_data = stage_handle.metadata().map_err(|_| UpdateError::Storage)?;
    if !stage_data.is_dir() || stage_data.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(UpdateError::Storage);
    }
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| UpdateError::Storage)?;
    let metadata = file.metadata().map_err(|_| UpdateError::Storage)?;
    if !metadata.is_file()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || metadata.len() != release.bytes()
    {
        return Err(UpdateError::Installer);
    }
    let mut stream = (&file).take(release.bytes() + 1);
    let mut hasher = Sha256::new();
    let size = io::copy(&mut stream, &mut hasher).map_err(|_| UpdateError::Storage)?;
    let digest: [u8; 32] = hasher.finalize().into();
    if size != release.bytes() || digest != release.digest() {
        return Err(UpdateError::Digest);
    }
    inspect(path, release.version())?;
    // The authenticated installer is launched directly and receives no shell commands, paths
    // controlled by a response, credentials, or silent-install options.
    let child = Command::new(path)
        .current_dir(stage)
        .spawn()
        .map_err(|_| UpdateError::Launch)?;
    drop(file);
    drop(stage_handle);
    Ok(child)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an explicit offline PE fixture built for this version"]
    fn offline_pe_fixture_has_the_native_installer_identity() {
        let fixture = std::env::var_os("MYSHELLTOOL_TEST_NATIVE_INSTALLER")
            .expect("set the path to the generated PE fixture");
        let path = Path::new(&fixture);
        assert!(path.is_absolute());
        let version =
            super::super::protocol::parse_stable_version(super::super::APP_VERSION).unwrap();
        assert_eq!(inspect(path, &version), Ok(()));
        let other = Version::new(
            version.major,
            version.minor,
            (version.patch + 1).min(u64::from(u16::MAX)),
        );
        if other != version {
            assert_eq!(inspect(path, &other), Err(UpdateError::Installer));
        }
    }
}

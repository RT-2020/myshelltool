use std::path::{Path, PathBuf};

use myshelltool_core::{
    AuthMethod, ConnectionAsset, ConnectionAssetStore, ConnectionStatus,
    load_connection_asset_store, save_connection_asset_store,
};
use myshelltool_desktop::asset_lock::{lock_profile_assets, verify_directory, verify_path};
use myshelltool_desktop::auth::IdentityStore;

pub const UNGROUPED: &str = "未分组";
const ASSETS_FILE: &str = "connection-assets.json";
#[cfg(test)]
const STORE_LOCK: &str = "connection-assets.lock";

pub fn valid_profile(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub struct AssetBook {
    directory: Result<PathBuf, String>,
    entries: ConnectionAssetStore,
    load_error: Option<String>,
}

impl AssetBook {
    pub fn open(profile: Option<&str>) -> Self {
        Self::open_directory(Self::profile_directory(profile))
    }

    pub fn profile_directory(profile: Option<&str>) -> Result<PathBuf, String> {
        match profile {
            Some(name) if valid_profile(name) => Ok(std::env::temp_dir()
                .join("myshelltool-native-tests")
                .join(format!("profile-{name}"))),
            Some(_) => Err("无效的隔离测试名称。".into()),
            None => std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|path| path.join("myshelltool-native"))
                .ok_or_else(|| "无法定位原生客户端本地资产目录。".into()),
        }
    }

    fn open_directory(directory: Result<PathBuf, String>) -> Self {
        let load = directory
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|directory| read_store(directory));
        let (entries, load_error) = match load {
            Ok(entries) => (entries, None),
            Err(error) => (
                ConnectionAssetStore {
                    assets: Vec::new(),
                    groups: Vec::new(),
                },
                Some(error),
            ),
        };
        Self {
            directory,
            entries,
            load_error,
        }
    }

    pub fn entries(&self) -> &ConnectionAssetStore {
        &self.entries
    }

    pub fn reload(&self) -> Result<ConnectionAssetStore, String> {
        read_store(self.data_directory()?)
    }

    pub fn refresh(&mut self) -> Result<bool, String> {
        let store = match self.reload() {
            Ok(store) => store,
            Err(error) => {
                self.load_error = Some(error.clone());
                return Err(error);
            }
        };
        let changed = self.entries != store || self.load_error.is_some();
        self.entries = store;
        self.load_error = None;
        Ok(changed)
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn data_directory(&self) -> Result<&Path, &str> {
        let directory = self.directory.as_deref().map_err(String::as_str)?;
        verify_directory(directory).map_err(|_| "原生数据目录无法安全访问。")?;
        Ok(directory)
    }

    pub fn change(
        &mut self,
        change: impl FnOnce(&mut ConnectionAssetStore) -> Result<(), String>,
    ) -> Result<(), String> {
        self.transaction(|path, mut next| {
            change(&mut next)?;
            save_connection_asset_store(path, &next)
                .map_err(|_| "无法保存原生资产。原文件已保留。".to_owned())?;
            Ok(next)
        })
    }

    pub fn save_asset(
        &mut self,
        identity: &IdentityStore,
        asset: ConnectionAsset,
        edit: myshelltool_core::asset_edit::AssetEdit,
    ) -> Result<(), String> {
        self.transaction(|path, _| {
            validate_existing_credentials(identity, edit.previous.as_ref())?;
            let secrets = identity.secret_store_for_asset_edit()?;
            myshelltool_core::asset_edit::save(path, &secrets, asset, edit)
        })
    }

    pub fn delete_asset(
        &mut self,
        identity: &IdentityStore,
        previous: &ConnectionAsset,
    ) -> Result<(), String> {
        self.transaction(|path, _| {
            validate_existing_credentials(identity, Some(previous))?;
            let secrets = identity.secret_store_for_asset_edit()?;
            myshelltool_core::asset_edit::delete(path, &secrets, &previous.id, previous)
        })
    }

    fn transaction(
        &mut self,
        change: impl FnOnce(&Path, ConnectionAssetStore) -> Result<ConnectionAssetStore, String>,
    ) -> Result<(), String> {
        if let Some(error) = &self.load_error {
            return Err(error.clone());
        }
        let directory = self.data_directory()?.to_path_buf();
        let _lock = lock_profile_assets(&directory)?;
        let existing = read_store(&directory)?;
        if existing != self.entries {
            self.entries = existing;
            return Err("资产已在另一个原生窗口更新，请核对后重试。".into());
        }
        self.entries = change(&directory.join(ASSETS_FILE), existing)?;
        Ok(())
    }
}

fn read_store(directory: &Path) -> Result<ConnectionAssetStore, String> {
    verify_directory(directory)?;
    let path = directory.join(ASSETS_FILE);
    verify_path(&path, false)?;
    let store = load_connection_asset_store(path)
        .map_err(|_| "无法读取原生资产。原文件已保留，资产写入已暂停。".to_owned())?;
    if store.assets.iter().any(|asset| {
        [
            (&asset.credential_id, "password"),
            (&asset.passphrase_credential_id, "passphrase"),
            (&asset.private_key_credential_id, "private_key"),
        ]
        .into_iter()
        .any(|(reference, kind)| {
            reference
                .as_ref()
                .is_some_and(|reference| reference != &format!("{}:{kind}", asset.id))
        })
    }) {
        return Err("原生资产凭据引用不属于对应资产，资产写入已暂停。".into());
    }
    Ok(store)
}

pub fn read_profile_assets(directory: &Path) -> Result<ConnectionAssetStore, String> {
    read_store(directory)
}

fn validate_existing_credentials(
    identity: &IdentityStore,
    previous: Option<&ConnectionAsset>,
) -> Result<(), String> {
    if let Some(previous) = previous {
        for id in [
            &previous.credential_id,
            &previous.passphrase_credential_id,
            &previous.private_key_credential_id,
        ]
        .into_iter()
        .flatten()
        {
            identity.credential_exists(id)?;
        }
    }
    Ok(())
}

pub fn asset_metadata(
    id: String,
    name: String,
    host: String,
    port: u16,
    username: String,
    group: String,
) -> ConnectionAsset {
    ConnectionAsset {
        id,
        name,
        host,
        port,
        username,
        group,
        tags: Vec::new(),
        auth_method: AuthMethod::Password,
        status: ConnectionStatus::Idle,
        last_connected: String::new(),
        private_key_path: None,
        credential_id: None,
        passphrase_credential_id: None,
        private_key_credential_id: None,
        jump_host: None,
        connect_timeout_secs: None,
        keepalive_interval_secs: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use myshelltool_core::{
        dissolve_asset_group, remove_connection_asset, rename_asset_group, upsert_connection_asset,
    };
    use std::fs;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!(
                "myshelltool-native-asset-test-{:032x}",
                rand::random::<u128>()
            )))
        }

        fn open(&self) -> AssetBook {
            AssetBook::open_directory(Ok(self.0.clone()))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn persists_asset_and_group_changes_without_credentials() {
        let scratch = Scratch::new();
        let mut book = scratch.open();
        assert!(!scratch.0.exists());
        let asset = asset_metadata(
            "asset-1".into(),
            "fixture".into(),
            "example.test".into(),
            22,
            "user".into(),
            "Old/Child".into(),
        );
        book.change(|store| upsert_connection_asset(store, asset))
            .unwrap();
        book.change(|store| rename_asset_group(store, "Old", "New"))
            .unwrap();
        let mut book = scratch.open();
        let asset = &book.entries().assets[0];
        assert_eq!(asset.group, "New/Child");
        assert!(asset.credential_id.is_none());
        book.change(|store| dissolve_asset_group(store, "New"))
            .unwrap();
        assert_eq!(book.entries().assets[0].group, UNGROUPED);
        book.change(|store| remove_connection_asset(store, "asset-1"))
            .unwrap();
        assert!(scratch.open().entries().assets.is_empty());
    }

    #[test]
    fn corrupt_store_blocks_writes_and_preserves_original_bytes() {
        let scratch = Scratch::new();
        fs::create_dir(&scratch.0).unwrap();
        let path = scratch.0.join(ASSETS_FILE);
        fs::write(&path, b"{").unwrap();
        let mut book = scratch.open();
        assert!(book.load_error().is_some());
        assert!(
            book.change(|_| unreachable!("corrupt state must not permit writes"))
                .is_err()
        );
        assert_eq!(fs::read(path).unwrap(), b"{");
        assert!(!scratch.0.join(STORE_LOCK).exists());
    }

    #[test]
    fn stale_window_refreshes_and_declines_to_overwrite() {
        use myshelltool_core::ensure_asset_group;

        let scratch = Scratch::new();
        let mut first = scratch.open();
        let mut other = scratch.open();
        first
            .change(|store| ensure_asset_group(store, "Original"))
            .unwrap();
        assert!(
            other
                .change(|store| ensure_asset_group(store, "Second"))
                .is_err()
        );
        assert_eq!(other.entries().groups, ["Original"]);
        other
            .change(|store| ensure_asset_group(store, "Second"))
            .unwrap();
        assert_eq!(scratch.open().entries().groups, ["Original", "Second"]);
    }
}

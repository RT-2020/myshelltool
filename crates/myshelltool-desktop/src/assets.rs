use std::path::{Path, PathBuf};

use myshelltool_core::{
    AuthMethod, ConnectionAsset, ConnectionAssetStore, ConnectionStatus,
    load_connection_asset_store, save_connection_asset_store,
};
use myshelltool_desktop::asset_lock::{lock_profile_assets, verify_directory, verify_path};
use myshelltool_desktop::auth::IdentityStore;
use crate::jump_settings::{self, JumpRole, JumpSettings};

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
    jump_settings: Result<JumpSettings, String>,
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
            None => std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|path| path.join("com.redtei.myshelltool"))
                .ok_or_else(|| "无法定位客户端本地资产目录。".into()),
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
        let jump_settings = directory.as_ref().map_err(Clone::clone)
            .and_then(|root| jump_settings::load(root));
        Self {
            directory,
            entries,
            load_error,
            jump_settings,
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
        let settings = self.data_directory().map_err(str::to_owned).and_then(jump_settings::load);
        let changed = self.entries != store || self.load_error.is_some() || self.jump_settings != settings;
        self.jump_settings = settings;
        self.entries = store;
        self.load_error = None;
        Ok(changed)
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn jump_settings(&self) -> Result<&JumpSettings, &str> {
        self.jump_settings.as_ref().map_err(String::as_str)
    }

    pub fn change_jump_settings(
        &mut self,
        change: impl FnOnce(&ConnectionAssetStore, &mut JumpSettings) -> Result<(), String>,
    ) -> Result<(), String> {
        let expected = self.jump_settings()?.clone();
        let mut updated = expected.clone();
        self.transaction(|path, existing| {
            let root = path.parent().ok_or("无法定位跳板设置目录。")?;
            if jump_settings::load(root)? != expected {
                return Err("跳板设置已变化，请重新打开后核对。".into());
            }
            change(&existing, &mut updated)?;
            jump_settings::save(root, &updated)?;
            Ok(existing)
        })?;
        self.jump_settings = Ok(updated);
        Ok(())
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

    pub fn change_with_jump_settings(
        &mut self,
        change: impl FnOnce(&mut ConnectionAssetStore, &JumpSettings) -> Result<(), String>,
    ) -> Result<(), String> {
        let expected = self.jump_settings()?.clone();
        self.transaction(|path, mut next| {
            let settings = jump_settings::load(path.parent().ok_or("无法定位跳板设置目录。")?)?;
            if settings != expected {
                return Err("跳板设置已变化，请重新核对。".into());
            }
            change(&mut next, &settings)?;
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
        units: &str,
        password: &str,
        as_jump_only: bool,
        verify_jump_settings: bool,
    ) -> Result<(), String> {
        let mut saved_settings = None;
        let expected_settings = (as_jump_only || verify_jump_settings)
            .then(|| self.jump_settings().cloned()).transpose()?;
        self.transaction(|path, existing| {
            validate_existing_credentials(identity, edit.previous.as_ref())?;
            let secrets = identity.secret_store_for_asset_edit()?;
            let root = path.parent().ok_or("无法定位跳板设置目录。")?;
            if let Some(expected) = &expected_settings {
                if jump_settings::load(root)? != *expected {
                    return Err("跳板设置已变化，请重新核对。".into());
                }
            }
            if as_jump_only && let Some(expected) = &expected_settings {
                if existing.assets.iter().any(|item| item.id.eq_ignore_ascii_case(&asset.id)) {
                    return Err("跳板资产标识已存在，请重试。".into());
                }
                let mut next = expected.clone();
                next.set_role(&asset, Some(JumpRole::JumpOnly));
                jump_settings::save(root, &next)?;
                saved_settings = Some(next);
            }
            let result = myshelltool_desktop::auth::ServiceCredential::edit(
                identity,
                edit.previous.clone().as_ref(),
                Some(&asset),
                units,
                password,
                || myshelltool_core::asset_edit::save(path, &secrets, asset.clone(), edit),
            );
            if result.is_err() && as_jump_only && let Some(expected) = &expected_settings {
                // A stale intent cannot match another asset and is never used for routing.
                if jump_settings::save(root, expected).is_ok() {
                    saved_settings = None;
                }
            }
            result
        })?;
        if let Some(settings) = saved_settings {
            self.jump_settings = Ok(settings);
        }
        Ok(())
    }

    pub fn delete_asset(
        &mut self,
        identity: &IdentityStore,
        previous: &ConnectionAsset,
    ) -> Result<(), String> {
        let expected_settings = self.jump_settings()?.clone();
        self.transaction(|path, _| {
            let settings = jump_settings::load(path.parent().ok_or("无法定位跳板设置目录。")?)?;
            if settings != expected_settings {
                return Err("跳板设置已变化，请重新核对。".into());
            }
            validate_existing_credentials(identity, Some(previous))?;
            let secrets = identity.secret_store_for_asset_edit()?;
            myshelltool_desktop::auth::ServiceCredential::edit(
                identity,
                Some(previous),
                None,
                "",
                "",
                || myshelltool_core::asset_edit::delete(path, &secrets, &previous.id, previous),
            )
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

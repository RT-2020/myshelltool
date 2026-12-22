//! Non-secret tunnel templates scoped to a native profile and saved asset.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

use crate::asset_lock::{lock_profile_file, verify_directory, verify_path};
use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "tunnel-templates.json";
const LOCK_NAME: &str = "tunnel-templates.lock";
const MAX_BYTES: u64 = 64 * 1024;
const MAX_ASSETS: usize = 256;
const MAX_TEMPLATES_PER_ASSET: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelKind {
    Local,
    Dynamic,
    Remote,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TunnelTemplate {
    pub id: String,
    pub name: String,
    pub kind: TunnelKind,
    pub asset_id: String,
    pub target_host: String,
    pub target_port: u16,
    pub listen_port: u16,
    pub auto_start: bool,
}

impl TunnelTemplate {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.id)
            || !valid_id(&self.asset_id)
            || self.name.trim().is_empty()
            || self.name.len() > 120
            || self.name.chars().any(char::is_control)
            || (self.kind != TunnelKind::Dynamic && self.target_host.trim().is_empty())
            || self.target_host.len() > 253
            || self.target_host.chars().any(char::is_control)
            || (self.kind != TunnelKind::Dynamic && self.target_port == 0)
        {
            return Err("隧道模板字段无效。".into());
        }
        if self.kind == TunnelKind::Remote && self.target_host != "127.0.0.1" {
            return Err("远程转发模板仅支持本机回环目标。".into());
        }
        if self.kind == TunnelKind::Local
            && crate::auth::endpoint(&self.target_host, self.target_port).is_err()
        {
            return Err("本地转发模板的目标主机或端口无效。".into());
        }
        if self.kind == TunnelKind::Dynamic && !self.target_host.is_empty() {
            return Err("动态转发模板不包含目标主机。".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TemplateFile {
    #[serde(default)]
    assets: BTreeMap<String, Vec<TunnelTemplate>>,
}

impl TemplateFile {
    fn validate(&self) -> Result<(), String> {
        if self.assets.len() > MAX_ASSETS {
            return Err("隧道模板资产数量超出限制。原文件已保留。".into());
        }
        for (asset_id, templates) in &self.assets {
            if !valid_id(asset_id) || templates.len() > MAX_TEMPLATES_PER_ASSET {
                return Err("隧道模板记录超出限制。原文件已保留。".into());
            }
            let mut ids = std::collections::HashSet::new();
            for template in templates {
                template.validate()?;
                if template.asset_id != *asset_id || !ids.insert(&template.id) {
                    return Err("隧道模板资产绑定或标识重复。原文件已保留。".into());
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct TunnelTemplateStore {
    root: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TunnelBinding {
    pub asset_id: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub jump_host: Option<String>,
}

impl TunnelTemplateStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn for_asset(&self, asset_id: &str) -> Result<Vec<TunnelTemplate>, String> {
        if !valid_id(asset_id) {
            return Err("隧道模板资产标识无效。".into());
        }
        let data = read_file(&self.root)?;
        Ok(data.assets.get(asset_id).cloned().unwrap_or_default())
    }

    pub fn verify_binding(&self, expected: &TunnelBinding) -> Result<(), String> {
        if !valid_id(&expected.asset_id) || expected.port == 0 || expected.username.is_empty() {
            return Err("当前连接资产标识无效。".into());
        }
        verify_directory(&self.root)?;
        let asset_path = self.root.join("connection-assets.json");
        verify_path(&asset_path, false)?;
        let store = myshelltool_core::load_connection_asset_store(&asset_path)
            .map_err(|_| "无法读取原生连接资产。原文件已保留，隧道模板未启用。".to_owned())?;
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
            return Err("原生资产凭据引用无效，隧道模板未启用。".into());
        }
        let mut matching = store
            .assets
            .iter()
            .filter(|asset| asset.id == expected.asset_id);
        let asset = matching.next().ok_or("当前连接资产已删除。")?;
        if matching.next().is_some()
            || asset.host != expected.host
            || asset.port != expected.port
            || asset.username != expected.username
            || asset.jump_host != expected.jump_host
        {
            return Err("当前连接资产的主机、账号或跳板配置已改变，请重新连接并核对模板。".into());
        }
        Ok(())
    }

    pub fn save(&self, template: TunnelTemplate) -> Result<(), String> {
        template.validate()?;
        let _lock = lock_profile_file(&self.root, LOCK_NAME, "隧道模板")?;
        let mut data = read_file(&self.root)?;
        let templates = data.assets.entry(template.asset_id.clone()).or_default();
        if let Some(existing) = templates.iter_mut().find(|item| item.id == template.id) {
            *existing = template;
        } else {
            if templates.len() >= MAX_TEMPLATES_PER_ASSET {
                return Err("单个资产最多保存 32 个隧道模板。".into());
            }
            templates.push(template);
        }
        data.validate()?;
        write_file(&self.root, &data)
    }

    pub fn set_auto_start(&self, asset_id: &str, id: &str, enabled: bool) -> Result<(), String> {
        if !valid_id(asset_id) || !valid_id(id) {
            return Err("隧道模板标识无效。".into());
        }
        let _lock = lock_profile_file(&self.root, LOCK_NAME, "隧道模板")?;
        let mut data = read_file(&self.root)?;
        let template = data
            .assets
            .get_mut(asset_id)
            .and_then(|items| items.iter_mut().find(|item| item.id == id))
            .ok_or("找不到隧道模板。")?;
        template.auto_start = enabled;
        data.validate()?;
        write_file(&self.root, &data)
    }

    pub fn remove(&self, asset_id: &str, id: &str) -> Result<(), String> {
        if !valid_id(asset_id) || !valid_id(id) {
            return Err("隧道模板标识无效。".into());
        }
        let _lock = lock_profile_file(&self.root, LOCK_NAME, "隧道模板")?;
        let mut data = read_file(&self.root)?;
        if let Some(items) = data.assets.get_mut(asset_id) {
            items.retain(|item| item.id != id);
            if items.is_empty() {
                data.assets.remove(asset_id);
            }
        }
        data.validate()?;
        write_file(&self.root, &data)
    }
}

fn valid_id(value: &str) -> bool {
    (1..=80).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn read_file(root: &Path) -> Result<TemplateFile, String> {
    verify_directory(root)?;
    let path = root.join(FILE_NAME);
    verify_path(&path, false)?;
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(TemplateFile::default()),
        Err(_) => return Err("无法读取隧道模板。原文件已保留。".into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "无法读取隧道模板。原文件已保留。")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("隧道模板文件超出大小限制。原文件已保留。".into());
    }
    let data: TemplateFile = serde_json::from_slice(&bytes)
        .map_err(|_| "隧道模板无法解析。原文件已保留。".to_owned())?;
    data.validate()?;
    Ok(data)
}

fn write_file(root: &Path, data: &TemplateFile) -> Result<(), String> {
    let bytes = serde_json::to_vec(data).map_err(|_| "无法序列化隧道模板。")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("隧道模板文件超出大小限制。原文件已保留。".into());
    }
    myshelltool_core::write_atomic(root.join(FILE_NAME), bytes)
        .map_err(|_| "无法保存隧道模板。原文件已保留。".into())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::*;

    struct Profile(PathBuf);

    impl Profile {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "myshelltool-{name}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn store(&self) -> TunnelTemplateStore {
            TunnelTemplateStore::new(&self.0)
        }
    }

    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn template(asset_id: &str, id: &str) -> TunnelTemplate {
        TunnelTemplate {
            id: id.into(),
            name: "local db".into(),
            kind: TunnelKind::Local,
            asset_id: asset_id.into(),
            target_host: "127.0.0.1".into(),
            target_port: 5432,
            listen_port: 0,
            auto_start: false,
        }
    }

    #[test]
    fn templates_round_trip_by_asset_without_credentials_or_session_ids() {
        let profile = Profile::new("tunnel-profile-roundtrip");
        let store = profile.store();
        let mut value = template("asset-1", "db");
        value.auto_start = true;
        store.save(value.clone()).unwrap();
        assert_eq!(store.for_asset("asset-1").unwrap(), [value]);
        assert!(store.for_asset("asset-2").unwrap().is_empty());
        let json = fs::read_to_string(profile.0.join(FILE_NAME)).unwrap();
        assert!(!json.contains("password"));
        assert!(!json.contains("credential"));
        assert!(!json.contains("session_id"));
        assert!(store.set_auto_start("asset-1", "db", false).is_ok());
        assert!(!store.for_asset("asset-1").unwrap()[0].auto_start);
    }

    #[test]
    fn corrupt_or_oversized_file_is_preserved_and_cannot_be_replaced() {
        let profile = Profile::new("tunnel-profile-corrupt");
        let path = profile.0.join(FILE_NAME);
        fs::write(&path, b"{").unwrap();
        assert!(profile.store().save(template("asset-1", "db")).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{");
        fs::write(&path, vec![b'x'; MAX_BYTES as usize + 1]).unwrap();
        assert!(profile.store().save(template("asset-1", "db")).is_err());
        assert_eq!(fs::metadata(path).unwrap().len(), MAX_BYTES + 1);
    }

    #[test]
    fn a_concurrent_profile_writer_is_rejected() {
        let profile = Profile::new("tunnel-profile-lock");
        let _held = lock_profile_file(&profile.0, LOCK_NAME, "隧道模板").unwrap();
        assert!(profile.store().save(template("asset-1", "db")).is_err());
        assert!(!profile.0.join(FILE_NAME).exists());
    }

    #[test]
    fn limits_templates_and_rejects_secret_or_mismatched_bindings() {
        let mut bad = template("asset-1", "db");
        bad.name = "\npassword=synthetic".into();
        assert!(bad.validate().is_err());
        bad = template("asset-2", "db");
        let mut data = TemplateFile::default();
        data.assets.insert("asset-1".into(), vec![bad]);
        assert!(data.validate().is_err());
        bad = template("asset-1", "remote");
        bad.kind = TunnelKind::Remote;
        bad.target_host = "0.0.0.0".into();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn changed_or_removed_assets_cannot_reuse_a_template_binding() {
        let profile = Profile::new("tunnel-profile-binding");
        let mut asset = myshelltool_core::ConnectionAsset {
            id: "asset-1".into(),
            name: "synthetic".into(),
            host: "127.0.0.1".into(),
            port: 22,
            username: "tester".into(),
            group: String::new(),
            tags: Vec::new(),
            auth_method: myshelltool_core::AuthMethod::Password,
            status: myshelltool_core::ConnectionStatus::Idle,
            last_connected: String::new(),
            private_key_path: None,
            credential_id: None,
            passphrase_credential_id: None,
            private_key_credential_id: None,
            jump_host: None,
            connect_timeout_secs: None,
            keepalive_interval_secs: None,
        };
        let asset_path = profile.0.join("connection-assets.json");
        let store = myshelltool_core::ConnectionAssetStore {
            assets: vec![asset.clone()],
            groups: Vec::new(),
        };
        myshelltool_core::save_connection_asset_store(&asset_path, &store).unwrap();
        let templates = profile.store();
        let binding = TunnelBinding {
            asset_id: "asset-1".into(),
            host: "127.0.0.1".into(),
            port: 22,
            username: "tester".into(),
            jump_host: None,
        };
        templates.verify_binding(&binding).unwrap();
        asset.host = "127.0.0.2".into();
        myshelltool_core::save_connection_asset_store(
            &asset_path,
            &myshelltool_core::ConnectionAssetStore {
                assets: vec![asset],
                groups: Vec::new(),
            },
        )
        .unwrap();
        assert!(templates.verify_binding(&binding).is_err());
        myshelltool_core::save_connection_asset_store(
            &asset_path,
            &myshelltool_core::ConnectionAssetStore {
                assets: Vec::new(),
                groups: Vec::new(),
            },
        )
        .unwrap();
        assert!(templates.verify_binding(&binding).is_err());
    }
}

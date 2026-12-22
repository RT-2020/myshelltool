//! 恢复预检与补偿。旧凭据只保留 SecretStore 的原始密文字节，绝不把解密值写入临时文件。
use super::*;
use crate::{
    secret_store::sanitize_credential_id, validate_connection_asset, write_atomic, SecretStore,
};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

fn references(assets: &ConnectionAssetStore) -> Result<BTreeSet<&str>, String> {
    let mut names = HashSet::new();
    let mut ids = BTreeSet::new();
    let mut paths = HashSet::new();
    for asset in &assets.assets {
        validate_connection_asset(asset)?;
        if !names.insert(&asset.id) {
            return Err("备份中有重复的连接标识".into());
        }
        for (id, kind) in [
            (&asset.credential_id, "password"),
            (&asset.passphrase_credential_id, "passphrase"),
            (&asset.private_key_credential_id, "private_key"),
        ] {
            let Some(id) = id.as_deref() else { continue };
            // 兼容历史上复用引用的资产。只允许资产用途，不能覆盖应用级凭据。
            if !id
                .rsplit_once(':')
                .is_some_and(|(owner, k)| !owner.trim().is_empty() && k == kind)
            {
                return Err("资产凭据引用格式不受支持，请检查备份来源".into());
            }
            let file = sanitize_credential_id(id)?.to_lowercase();
            if [
                "github-pat.cred",
                "sync-recovery-password.cred",
                "sync-session-key.cred",
            ]
            .contains(&file.as_str())
            {
                return Err("备份包含非资产凭据，已停止同步".into());
            }
            if ids.insert(id) && !paths.insert(file) {
                return Err("有多个凭据指向同一文件，已停止同步".into());
            }
        }
    }
    Ok(ids)
}

pub fn validate_vault(vault: &SyncVaultData) -> Result<(), String> {
    if vault.version != 1 {
        return Err("备份中的资产格式版本不受支持".into());
    }
    let mut needed = references(&vault.assets_store)?;
    for item in &vault.credentials {
        if item.secret.trim().is_empty() || !needed.remove(item.id.as_str()) {
            return Err("备份中有空白、重复或未关联的凭据，已停止恢复".into());
        }
    }
    if !vault.credentials.is_empty() && !needed.is_empty() {
        return Err("备份凭据不完整，已保留本机数据".into());
    }
    Ok(())
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) if !bytes.is_empty() => Ok(Some(bytes)),
        Ok(_) => Err("本地文件为空，请先检查资产和凭据".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err("无法读取原有资产或凭据，已停止同步".into()),
    }
}

/// 不将密码散列存到状态文件。凭据采用本地已加密文件的指纹，重加密也会保守判为变动。
pub fn local_fingerprint(
    assets: &ConnectionAssetStore,
    store: &SecretStore,
) -> Result<String, String> {
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(assets).map_err(|_| "无法序列化本机资产")?);
    for id in references(assets)? {
        match read_optional(&store.path_for(id)?)? {
            None => hash.update([0]),
            Some(bytes) => {
                hash.update([1]);
                hash.update(Sha256::digest(&bytes));
            }
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

struct Original {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl Original {
    fn capture(path: PathBuf) -> Result<Self, String> {
        Ok(Self {
            bytes: read_optional(&path)?,
            path,
        })
    }
    fn rollback(&self) -> Result<(), String> {
        match &self.bytes {
            Some(original) => write_atomic(&self.path, original),
            None => match fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                Err(_) => Err("无法移除本轮新增的文件".into()),
            },
        }
    }
}

/// 调用方持有写锁。finish 以原子写入同步状态作为最后一步，失败时回滚此前实际完成的写入。
pub fn restore_vault(
    path: &Path,
    store: &SecretStore,
    vault: &SyncVaultData,
    finish: impl FnOnce(String) -> Result<(), String>,
) -> Result<(), String> {
    validate_vault(vault)?;
    let mut originals = Vec::new();
    for item in &vault.credentials {
        originals.push(Original::capture(store.path_for(&item.id)?)?);
    }
    originals.push(Original::capture(path.to_owned())?);
    let mut applied = 0;
    let result = (|| {
        for item in &vault.credentials {
            store
                .save(&item.id, &item.secret)
                .map_err(|_| "凭据写入失败")?;
            applied += 1;
        }
        crate::save_connection_asset_store(path, &vault.assets_store)
            .map_err(|_| "资产写入失败")?;
        applied += 1;
        finish(local_fingerprint(&vault.assets_store, store)?)
    })();
    if let Err(error) = result {
        let failed = originals[..applied]
            .iter()
            .rev()
            .filter(|o| o.rollback().is_err())
            .count();
        return if failed == 0 {
            Err(format!("{error}，已保留原资产和凭据，请解决写入问题后重试"))
        } else {
            Err(format!("{error}，已写入 {applied} 个文件，其中 {failed} 个未能回滚。请暂停编辑和推送，修复目录权限后从原备份重新恢复"))
        };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PlaintextCodec, SecretCodec};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FailSecond(AtomicUsize);
    impl SecretCodec for FailSecond {
        fn encrypt(&self, value: &[u8]) -> Result<Vec<u8>, String> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 1 {
                Err("injected".into())
            } else {
                Ok(value.to_vec())
            }
        }
        fn decrypt(&self, value: &[u8]) -> Result<Vec<u8>, String> {
            Ok(value.to_vec())
        }
    }
    fn fixture() -> SyncVaultData {
        let mut asset = crate::asset_store::sample_assets().remove(0);
        asset.credential_id = Some("test:password".into());
        asset.passphrase_credential_id = Some("test:passphrase".into());
        asset.private_key_credential_id = None;
        let credentials = ["test:password", "test:passphrase"]
            .into_iter()
            .map(|id| SyncCredentialItem {
                id: id.into(),
                secret: rand::random::<u64>().to_string(),
            })
            .collect();
        SyncVaultData::new(
            ConnectionAssetStore {
                assets: vec![asset],
                groups: vec!["empty".into()],
            },
            credentials,
        )
    }

    #[test]
    fn invalid_credentials_are_rejected_before_writing() {
        let mut v = fixture();
        assert!(validate_vault(&v).is_ok());
        v.credentials.pop();
        assert!(validate_vault(&v).is_err());
        v.credentials.push(v.credentials[0].clone());
        assert!(validate_vault(&v).is_err());
        let mut v = fixture();
        v.assets_store.assets[0].credential_id = Some("github-pat".into());
        v.credentials[0].id = "github-pat".into();
        assert!(validate_vault(&v).is_err());
    }

    #[test]
    fn reject_reserved_alias_duplicate_id_and_unknown_schema() {
        let mut v = fixture();
        v.assets_store.assets[0].credential_id = Some("sync-recovery-:password".into());
        v.credentials[0].id = "sync-recovery-:password".into();
        assert!(validate_vault(&v).is_err());
        let mut v = fixture();
        v.assets_store.assets.push(v.assets_store.assets[0].clone());
        assert!(validate_vault(&v).is_err());
        let mut v = fixture();
        v.version = 2;
        assert!(validate_vault(&v).is_err());
    }

    #[test]
    fn malformed_asset_does_not_touch_secrets() {
        let root = std::env::temp_dir().join(format!("mst-preflight-{}", rand::random::<u128>()));
        let store = SecretStore::new(&root, Box::new(PlaintextCodec));
        let mut v = fixture();
        v.assets_store.assets[0].port = 0;
        assert!(
            restore_vault(&root.join("assets.json"), &store, &v, |_| panic!(
                "no commit"
            ))
            .is_err()
        );
        assert!(!root.exists());
    }

    #[test]
    fn failure_in_second_credential_or_state_restores_previous_files() {
        let root = std::env::temp_dir().join(format!("mst-restore-{}", rand::random::<u128>()));
        fs::create_dir(&root).unwrap();
        let path = root.join("assets.json");
        let v = fixture();
        let normal = SecretStore::new(&root, Box::new(PlaintextCodec));
        let broken = SecretStore::new(&root, Box::new(FailSecond(AtomicUsize::new(0))));
        let first = &v.credentials[0].id;
        let second = &v.credentials[1].id;
        let original = rand::random::<u64>().to_string();
        normal.save(first, &original).unwrap();
        fs::write(&path, b"original").unwrap();
        let before = local_fingerprint(&v.assets_store, &normal).unwrap();
        for s in [&broken, &normal] {
            assert!(restore_vault(&path, s, &v, |_| Err("state".into())).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"original");
            assert_eq!(before, local_fingerprint(&v.assets_store, &normal).unwrap());
            assert!(normal.read(second).unwrap().is_none());
        }
        restore_vault(&path, &normal, &v, |h| {
            assert_ne!(before, h);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            crate::load_connection_asset_store(&path).unwrap(),
            v.assets_store
        );
        assert!(normal.read(second).unwrap().unwrap() == v.credentials[1].secret);
        fs::remove_dir_all(&root).unwrap();
    }
}

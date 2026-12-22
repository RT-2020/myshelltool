//! 资产和关联凭据在调用方的同一把本机写锁内提交。资产文件最后替换，
//! 此前任一步失败时恢复凭据原始密文。凭据值只用于本次调用，不进入资产序列化。
use crate::{
    load_connection_asset_store, remove_connection_asset, save_connection_asset_store,
    secret_store::sanitize_credential_id, upsert_connection_asset, ConnectionAsset,
    ConnectionAssetStore, SecretStore,
};
use serde::Deserialize;
use std::path::Path;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialChanges {
    pub password: Option<String>,
    pub passphrase: Option<String>,
    pub private_key: Option<String>,
    pub clear_password: bool,
    pub clear_passphrase: bool,
    pub clear_private_key: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetEdit {
    pub previous: Option<ConnectionAsset>,
    pub credentials: CredentialChanges,
}

const STALE: &str = "连接已被其他操作修改、删除或占用，请刷新资产后重试";

fn verify_previous(
    store: &ConnectionAssetStore,
    id: &str,
    expected: Option<&ConnectionAsset>,
) -> Result<(), String> {
    let mut matches = store.assets.iter().filter(|a| a.id == id);
    if matches.next() != expected || matches.next().is_some() {
        return Err(STALE.into());
    }
    Ok(())
}

struct Change {
    id: String,
    value: Option<String>,
}

/// 文件名的清洗规则沿用 SecretStore。历史资产可能复用同一引用，或清洗后指向同一文件。
fn shared(store: &ConnectionAssetStore, owner: &str, id: &str) -> Result<bool, String> {
    let file = sanitize_credential_id(id)?.to_lowercase();
    for other in store.assets.iter().filter(|a| a.id != owner) {
        for reference in [
            &other.credential_id,
            &other.passphrase_credential_id,
            &other.private_key_credential_id,
        ]
        .into_iter()
        .flatten()
        {
            if sanitize_credential_id(reference)?.to_lowercase() == file {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn commit(
    path: &Path,
    secrets: &SecretStore,
    store: ConnectionAssetStore,
    changes: Vec<Change>,
) -> Result<ConnectionAssetStore, String> {
    let ids: Vec<_> = changes.iter().map(|c| c.id.as_str()).collect();
    secrets.with_rollback(&ids, || {
        for change in &changes {
            match &change.value {
                Some(value) => secrets
                    .save(&change.id, value)
                    .map_err(|_| "无法保存连接凭据")?,
                None => {
                    secrets.delete(&change.id)?;
                }
            }
        }
        save_connection_asset_store(path, &store).map_err(|_| "资产文件写入失败")?;
        Ok(store)
    })
}

pub fn save(
    path: &Path,
    secrets: &SecretStore,
    mut asset: ConnectionAsset,
    edit: AssetEdit,
) -> Result<ConnectionAssetStore, String> {
    let mut store = load_connection_asset_store(path)?;
    let old = edit.previous.as_ref();
    verify_previous(&store, &asset.id, old)?;
    let c = edit.credentials;
    let mut changes = Vec::new();
    for (kind, target, original, value, clear) in [
        (
            "password",
            &mut asset.credential_id,
            old.and_then(|a| a.credential_id.as_ref()),
            c.password,
            c.clear_password,
        ),
        (
            "passphrase",
            &mut asset.passphrase_credential_id,
            old.and_then(|a| a.passphrase_credential_id.as_ref()),
            c.passphrase,
            c.clear_passphrase,
        ),
        (
            "private_key",
            &mut asset.private_key_credential_id,
            old.and_then(|a| a.private_key_credential_id.as_ref()),
            c.private_key,
            c.clear_private_key,
        ),
    ] {
        let value = value.filter(|s| !s.is_empty());
        *target = original.cloned();
        if value.is_none() && !clear {
            continue;
        }
        let id = format!("{}:{kind}", asset.id);
        if value.is_some() {
            if shared(&store, &asset.id, &id)?
                || (original != Some(&id) && secrets.get_status(&id)?.exists)
            {
                return Err("目标凭据已被占用，已停止保存，请核对连接名称和凭据".into());
            }
            *target = Some(id.clone());
        } else {
            *target = None;
            if original != Some(&id) || shared(&store, &asset.id, &id)? {
                continue;
            }
        }
        changes.push(Change { id, value });
    }
    upsert_connection_asset(&mut store, asset)?;
    commit(path, secrets, store, changes)
}

pub fn delete(
    path: &Path,
    secrets: &SecretStore,
    id: &str,
    previous: &ConnectionAsset,
) -> Result<ConnectionAssetStore, String> {
    let mut store = load_connection_asset_store(path)?;
    verify_previous(&store, id, Some(previous))?;
    remove_connection_asset(&mut store, id)?;
    let mut changes = Vec::new();
    for (kind, reference) in [
        ("password", &previous.credential_id),
        ("passphrase", &previous.passphrase_credential_id),
        ("private_key", &previous.private_key_credential_id),
    ] {
        let key = format!("{id}:{kind}");
        if reference.as_ref() == Some(&key) && !shared(&store, id, &key)? {
            changes.push(Change {
                id: key,
                value: None,
            });
        }
    }
    commit(path, secrets, store, changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PlaintextCodec;

    fn edit(previous: Option<ConnectionAsset>) -> AssetEdit {
        AssetEdit {
            previous,
            credentials: CredentialChanges {
                password: Some(rand::random::<u128>().to_string()),
                ..Default::default()
            },
        }
    }

    #[test]
    fn stale_creates_edits_and_deletes_preserve_the_winning_record() {
        let dir = std::env::temp_dir().join(format!("mst-edit-{}", rand::random::<u128>()));
        let path = dir.join("assets.json");
        let secrets = SecretStore::new(dir.join("credentials"), Box::new(PlaintextCodec));
        let asset = crate::asset_store::sample_assets().remove(0);
        let first = save(&path, &secrets, asset, edit(None))
            .unwrap()
            .assets
            .remove(0);
        let mut winner = first.clone();
        winner.name.push_str("-changed");
        let current = save(&path, &secrets, winner, edit(Some(first.clone()))).unwrap();
        let snapshot = crate::sync::local_fingerprint(&current, &secrets).unwrap();
        assert!(save(&path, &secrets, first.clone(), edit(None)).is_err());
        assert!(save(&path, &secrets, first.clone(), edit(Some(first.clone()))).is_err());
        assert!(delete(&path, &secrets, &first.id, &first).is_err());
        assert_eq!(load_connection_asset_store(&path).unwrap(), current);
        assert_eq!(
            crate::sync::local_fingerprint(&current, &secrets).unwrap(),
            snapshot
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shared_or_colliding_credential_files_survive_edits_and_deletion() {
        for alias in ["first:password", "f.irst:password"] {
            let dir = std::env::temp_dir().join(format!("mst-shared-{}", rand::random::<u128>()));
            let path = dir.join("assets.json");
            let secrets = SecretStore::new(dir.join("credentials"), Box::new(PlaintextCodec));
            let mut asset = crate::asset_store::sample_assets().remove(0);
            asset.id = "first".into();
            let mut initial = save(&path, &secrets, asset, edit(None)).unwrap();
            let first = initial.assets[0].clone();
            let mut other = first.clone();
            other.id = "second".into();
            other.credential_id = Some(alias.into());
            initial.assets.push(other.clone());
            save_connection_asset_store(&path, &initial).unwrap();
            let original = secrets.read(alias).unwrap().unwrap();
            assert!(save(&path, &secrets, first.clone(), edit(Some(first.clone()))).is_err());
            let kept = delete(&path, &secrets, &first.id, &first).unwrap();
            assert_eq!(kept.assets, vec![other]);
            assert!(secrets.read(alias).unwrap().as_ref() == Some(&original));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use myshelltool_core::{ConnectionAsset, ConnectionAssetStore, jump_chain::jump_host_of};
use myshelltool_desktop::auth::{AcceptedHostKey, IdentityStore};
use sha2::{Digest, Sha256};

use super::{Target, asset_tree, jump};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct SavedMcpIdentity([u8; 32]);

impl SavedMcpIdentity {
    pub(super) fn capture(store: &ConnectionAssetStore, asset: &ConnectionAsset) -> Option<Self> {
        if myshelltool_desktop::gateway_asset::is_gateway_asset(asset)
            || &store.assets[asset_tree::unique_asset_index(store, &asset.id)?] != asset
        {
            return None;
        }
        let target = Target::from_asset(asset);
        let route = match jump_host_of(asset) {
            Some(first) => jump::scoped_route(&store.assets, first, &target).ok()?,
            None => Vec::new(),
        };
        let identities = std::iter::once(asset)
            .chain(route)
            .map(|hop| {
                asset_tree::unique_asset_index(store, &hop.id)?;
                Some((
                    &hop.id,
                    (&hop.host, hop.port, &hop.username, &hop.jump_host),
                    (
                        &hop.auth_method,
                        &hop.credential_id,
                        &hop.private_key_path,
                        &hop.private_key_credential_id,
                        &hop.passphrase_credential_id,
                    ),
                    hop.tags
                        .iter()
                        .filter(|tag| myshelltool_desktop::gateway_asset::is_gateway_tag(tag))
                        .collect::<Vec<_>>(),
                ))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self(digest(&identities)?))
    }
}

#[derive(Clone)]
pub(super) struct HostTrustProof {
    pub(super) identity: Option<IdentityStore>,
    pub(super) endpoint: String,
    pub(super) require_persisted: bool,
}

#[derive(Clone)]
pub(super) struct McpAssetProof {
    profile: PathBuf,
    revision: [u8; 32],
    generation: u64,
    asset_generation: Arc<AtomicU64>,
    host_generation: u64,
    host_generation_ref: Arc<AtomicU64>,
    host_trust: HostTrustProof,
    revoked: Arc<AtomicBool>,
    pub(super) host_key: AcceptedHostKey,
}

impl McpAssetProof {
    pub(super) fn new(
        profile: PathBuf,
        store: &ConnectionAssetStore,
        host_key: AcceptedHostKey,
        asset_generation: Arc<AtomicU64>,
        host_generation_ref: Arc<AtomicU64>,
        host_trust: HostTrustProof,
    ) -> Option<Self> {
        Some(Self {
            profile,
            revision: digest(store)?,
            generation: asset_generation.load(Ordering::Acquire),
            asset_generation,
            host_generation: host_generation_ref.load(Ordering::Acquire),
            host_generation_ref,
            host_trust,
            revoked: Arc::new(AtomicBool::new(false)),
            host_key,
        })
    }

    pub(super) fn matches(&self, store: &ConnectionAssetStore) -> bool {
        !self.is_revoked() && digest(store) == Some(self.revision)
    }

    pub(super) fn is_current(&self) -> bool {
        if self.is_revoked() {
            return false;
        }
        let current = crate::assets::read_profile_assets(&self.profile).is_ok_and(|store| {
            self.matches(&store)
                && (!self.host_trust.require_persisted
                    || self.host_trust.identity.as_ref().is_some_and(|identity| {
                        identity.trusted_hosts().is_ok_and(|hosts| {
                            hosts.iter().any(|host| {
                                host.endpoint == self.host_trust.endpoint
                                    && host.key == self.host_key
                            })
                        })
                    }))
        });
        if !current {
            self.revoke();
        }
        current
    }

    pub(super) fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
    }

    pub(super) fn is_revoked(&self) -> bool {
        self.revoked.load(Ordering::Acquire)
            || self.asset_generation.load(Ordering::Acquire) != self.generation
            || self.host_generation_ref.load(Ordering::Acquire) != self.host_generation
    }
}

fn digest<T: serde::Serialize>(value: &T) -> Option<[u8; 32]> {
    let bytes = serde_json::to_vec(value).ok()?;
    Some(Sha256::digest(bytes).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{AssetBook, asset_metadata};

    #[test]
    fn mcp_identity_uses_unique_saved_id_and_full_route_but_excludes_presentation() {
        let mut asset = asset_metadata(
            "mcp-a".into(),
            "测试连接".into(),
            "a.invalid".into(),
            22,
            "a".into(),
            "甲".into(),
        );
        asset.jump_host = Some("relay.invalid".into());
        let hop = asset_metadata(
            "mcp-hop".into(),
            "测试跳板".into(),
            "relay.invalid".into(),
            22,
            "b".into(),
            "乙".into(),
        );
        let mut book = ConnectionAssetStore {
            assets: vec![asset, hop],
            groups: vec![],
        };
        let original = SavedMcpIdentity::capture(&book, &book.assets[0]).unwrap();

        book.assets[0].name = "已更名".into();
        book.assets[0].group = "合成资产组".into();
        book.assets[0].tags.push("合成标签".into());
        assert!(SavedMcpIdentity::capture(&book, &book.assets[0]).is_some_and(|id| id == original));
        book.assets[1].username = "different-user".into();
        assert!(SavedMcpIdentity::capture(&book, &book.assets[0]).is_some_and(|id| id != original));
        book.assets.push(book.assets[1].clone());
        assert!(SavedMcpIdentity::capture(&book, &book.assets[0]).is_none());
        book.assets.truncate(2);
        book.assets.push(book.assets[0].clone());
        assert!(SavedMcpIdentity::capture(&book, &book.assets[0]).is_none());
    }

    #[test]
    fn mcp_proof_revokes_if_the_saved_catalogue_changes_and_cannot_revive() {
        let profile = format!("mcp-asset-proof-{:032x}", rand::random::<u128>());
        let directory = AssetBook::profile_directory(Some(&profile)).unwrap();
        assert!(!directory.exists());
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                assert!(
                    self.0
                        .starts_with(std::env::temp_dir().join("myshelltool-native-tests"))
                );
                if self.0.exists() {
                    std::fs::remove_dir_all(&self.0).unwrap();
                }
            }
        }
        let _scratch = Scratch(directory.clone());
        let mut one = AssetBook::open(Some(&profile));
        one.change(|store| {
            store.assets.push(asset_metadata(
                "mock".into(),
                "测试目标".into(),
                "mock.invalid".into(),
                22,
                "tester".into(),
                "原组".into(),
            ));
            Ok(())
        })
        .unwrap();
        let initial = one.entries().clone();
        let asset_generation = Arc::new(AtomicU64::new(0));
        let host_generation = Arc::new(AtomicU64::new(0));
        let host_key = AcceptedHostKey {
            algorithm: "ssh-ed25519".into(),
            fingerprint: "synthetic-loopback".into(),
        };
        let proof = McpAssetProof::new(
            directory.clone(),
            &initial,
            host_key.clone(),
            asset_generation.clone(),
            host_generation.clone(),
            HostTrustProof {
                identity: None,
                endpoint: "127.0.0.1:22".into(),
                require_persisted: false,
            },
        )
        .unwrap();
        assert!(proof.is_current());
        let mut two = AssetBook::open(Some(&profile));
        two.change(|store| {
            store.assets[0].group = "新组".into();
            Ok(())
        })
        .unwrap();
        assert!(!proof.is_current());
        two.change(|store| {
            *store = initial.clone();
            Ok(())
        })
        .unwrap();
        assert!(!proof.is_current());
        assert!(!proof.matches(&initial));
        let another_window = McpAssetProof::new(
            directory,
            &initial,
            host_key,
            asset_generation.clone(),
            host_generation.clone(),
            HostTrustProof {
                identity: None,
                endpoint: "127.0.0.1:22".into(),
                require_persisted: false,
            },
        )
        .unwrap();
        assert!(another_window.is_current());
        // A credential-only save can publish a revision with identical asset JSON.
        asset_generation.fetch_add(1, Ordering::AcqRel);
        assert!(!another_window.is_current());

        let host_generation = Arc::new(AtomicU64::new(0));
        let host_proof = McpAssetProof::new(
            _scratch.0.clone(),
            &initial,
            AcceptedHostKey {
                algorithm: "ssh-ed25519".into(),
                fingerprint: "synthetic-host-key".into(),
            },
            Arc::new(AtomicU64::new(0)),
            host_generation.clone(),
            HostTrustProof {
                identity: None,
                endpoint: "127.0.0.1:22".into(),
                require_persisted: false,
            },
        )
        .unwrap();
        assert!(host_proof.is_current());
        host_generation.fetch_add(1, Ordering::AcqRel);
        assert!(!host_proof.is_current());
    }

    #[test]
    fn mcp_proof_rejects_an_external_known_host_replacement_at_commit_time() {
        let profile = format!("mcp-host-proof-{:032x}", rand::random::<u128>());
        let directory = AssetBook::profile_directory(Some(&profile)).unwrap();
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                if self.0.exists() {
                    std::fs::remove_dir_all(&self.0).unwrap();
                }
            }
        }
        let _scratch = Scratch(directory.clone());
        let mut book = AssetBook::open(Some(&profile));
        book.change(|store| {
            store.assets.push(asset_metadata(
                "saved-host".into(),
                "合成主机".into(),
                "mock.invalid".into(),
                22,
                "tester".into(),
                String::new(),
            ));
            Ok(())
        })
        .unwrap();
        let identity = IdentityStore::new(directory.clone()).unwrap();
        let original = AcceptedHostKey {
            algorithm: "ssh-ed25519".into(),
            fingerprint: format!("SHA256:{}", "A".repeat(43)),
        };
        std::fs::write(
            directory.join("known-hosts.json"),
            serde_json::to_vec(&serde_json::json!({
                "mock.invalid:22": {
                    "algorithm": original.algorithm.clone(),
                    "fingerprint": original.fingerprint.clone(),
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let proof = McpAssetProof::new(
            directory.clone(),
            book.entries(),
            original.clone(),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            HostTrustProof {
                identity: Some(identity.clone()),
                endpoint: "mock.invalid:22".into(),
                require_persisted: true,
            },
        )
        .unwrap();
        assert!(proof.is_current());
        identity
            .forget_host("mock.invalid:22", &original.fingerprint)
            .unwrap();
        assert!(!proof.is_current());
    }
}

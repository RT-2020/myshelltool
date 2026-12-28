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

impl super::Workbench {
    pub(super) fn mcp_targets(
        &self,
        cx: &gpui_kit::Context<Self>,
    ) -> Vec<myshelltool_desktop::mcp_panel::AgentTarget> {
        use myshelltool_desktop::{
            mcp::McpScopeAsset,
            mcp_panel::{AgentTarget, McpAssetMetadata},
        };
        use std::rc::Rc;
        if self.asset_book.load_error().is_some() {
            return vec![];
        }
        let (Ok(identity), Ok(profile)) = (&self.identity_store, self.asset_book.data_directory())
        else {
            return vec![];
        };
        let Ok(hosts) = identity.trusted_hosts() else {
            return vec![];
        };
        let store = self.asset_book.entries();
        let revision = digest(store);
        let entries = Rc::new(store.clone());
        store
            .assets
            .iter()
            .filter_map(|asset| {
                let saved = SavedMcpIdentity::capture(store, asset)?;
                let target = Target::from_asset(asset);
                if !self.allow_remote
                    && (self.fixture_target().as_ref() != Some(&target)
                        || jump_host_of(asset).is_some())
                {
                    return None;
                }
                let mut trusted = vec![];
                let route = match jump_host_of(asset) {
                    Some(first) => jump::scoped_route(&store.assets, first, &target).ok()?,
                    None => vec![],
                };
                for item in std::iter::once(asset).chain(route) {
                    let mut peer = Target::from_asset(item);
                    peer.host = jump::normalized_host(&peer.host);
                    let endpoint = peer.endpoint();
                    let key = hosts
                        .iter()
                        .find(|host| host.endpoint == endpoint)?
                        .key
                        .clone();
                    trusted.push((endpoint, key));
                }
                let key = trusted.first()?.1.clone();
                if !self.allow_remote && self.fixture.as_ref()?.fingerprint() != key.fingerprint {
                    return None;
                }
                let proof = trusted
                    .iter()
                    .map(|(endpoint, key)| (endpoint, &key.algorithm, &key.fingerprint))
                    .collect::<Vec<_>>();
                let identity_hash = format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&(saved.0, proof)).ok()?)
                );
                let owner = cx.weak_entity();
                let asset_id = asset.id.clone();
                let source = asset.clone();
                let expected = key.clone();
                let gui = Rc::new(move |cx: &gpui_kit::App| {
                    let owner = owner.upgrade()?;
                    let view = owner.read(cx);
                    view.sessions.iter().find_map(|tab| {
                        let transport = tab.transport.as_ref()?;
                        (tab.asset_id.as_ref() == Some(&asset_id)
                            && tab.mcp_identity.as_ref() == Some(&saved)
                            && tab.target == Target::from_asset(&source)
                            && matches!(tab.state, super::SessionState::Connected)
                            && transport.is_active()
                            && transport.accepted_host_key().as_ref() == Some(&expected))
                        .then(|| transport.diagnostic_client())
                    })
                });
                // Bind the connection to the reviewed immutable catalog. Reopening the
                // file to choose credentials after approval could select a newer route.
                jump::noninteractive_authentication(asset).ok()?;
                jump::configured_route(&store.assets, asset, &target).ok()?;
                let entry = asset.clone();
                let endpoint = target.clone();
                let catalog = entries.clone();
                let identities = identity.clone();
                let background = Some(Rc::new(move || {
                    use myshelltool_desktop::transport::{NetworkSettings, RemoteForwardConfig};
                    Ok(RemoteForwardConfig {
                        host: endpoint.host.clone(),
                        port: endpoint.port,
                        username: endpoint.username.clone(),
                        identities: identities.clone(),
                        expected_host_key: key.clone(),
                        settings: NetworkSettings::from_asset(&entry),
                        authentication: jump::noninteractive_authentication(&entry)?,
                        jumps: jump::configured_route(&catalog.assets, &entry, &endpoint)?,
                    })
                })
                    as Rc<
                        dyn Fn() -> Result<
                            myshelltool_desktop::transport::RemoteForwardConfig,
                            String,
                        >,
                    >);
                let service_credential =
                    myshelltool_desktop::auth::ServiceCredential::for_asset(identity, asset);
                let profile = profile.to_path_buf();
                let identity = identity.clone();
                let asset_generation = self.desktop.mcp_asset_generation.clone();
                let host_generation = self.desktop.mcp_host_generation.clone();
                let version = (
                    asset_generation.load(Ordering::Acquire),
                    host_generation.load(Ordering::Acquire),
                );
                let expected_revision = revision?;
                let scope_asset =
                    McpScopeAsset::from_asset(asset).with_validation(Arc::new(move || {
                        version
                            == (
                                asset_generation.load(Ordering::Acquire),
                                host_generation.load(Ordering::Acquire),
                            )
                            && crate::assets::read_profile_assets(&profile)
                                .is_ok_and(|store| digest(&store) == Some(expected_revision))
                            && identity.trusted_hosts().is_ok_and(|hosts| {
                                trusted.iter().all(|(address, key)| {
                                    hosts
                                        .iter()
                                        .any(|host| host.endpoint == *address && host.key == *key)
                                })
                            })
                    }));
                Some(AgentTarget {
                    identity: identity_hash,
                    service_credential,
                    scope_asset,
                    metadata: McpAssetMetadata {
                        name: asset.name.clone(),
                        group: asset.group.clone(),
                        tags: asset.tags.clone(),
                    },
                    host: target.host,
                    port: target.port,
                    username: target.username,
                    gui,
                    background,
                })
            })
            .collect()
    }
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

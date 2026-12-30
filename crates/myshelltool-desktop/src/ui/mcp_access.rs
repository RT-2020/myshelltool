use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use myshelltool_core::{ConnectionAsset, ConnectionAssetStore, jump_chain::jump_host_of};
use myshelltool_desktop::{
    auth::{AcceptedHostKey, IdentityStore, TrustedHost},
    mcp_panel::{AgentTarget, McpPolicyCatalog},
};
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
        for hop in &route {
            asset_tree::unique_asset_index(store, &hop.id)?;
        }
        Self::from_route(asset, &route)
    }

    fn from_route(asset: &ConnectionAsset, route: &[&ConnectionAsset]) -> Option<Self> {
        let identities = std::iter::once(asset)
            .chain(route.iter().copied())
            .map(|hop| {
                (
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
                )
            })
            .collect::<Vec<_>>();
        Some(Self(digest(&identities)?))
    }

    // Keep the byte representation used by existing agentAccess entries.
    fn grant_identity(&self, trusted: &[(String, AcceptedHostKey)]) -> Option<String> {
        let proof = trusted
            .iter()
            .map(|(endpoint, key)| (endpoint, &key.algorithm, &key.fingerprint))
            .collect::<Vec<_>>();
        Some(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(self.0, proof)).ok()?)
        ))
    }
}

type CatalogCheck = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Default)]
pub(super) struct McpDirectory {
    pub(super) catalog: McpPolicyCatalog,
    pub(super) targets: Vec<AgentTarget>,
    pub(super) session_identity: Option<(String, CatalogCheck)>,
}

struct DirectoryIndex<'a> {
    ids: HashMap<&'a str, usize>,
    pins: HashMap<&'a str, &'a AcceptedHostKey>,
}

impl<'a> DirectoryIndex<'a> {
    fn new(store: &'a ConnectionAssetStore, hosts: &'a [TrustedHost]) -> Self {
        let mut ids = HashMap::new();
        for asset in &store.assets {
            *ids.entry(asset.id.as_str()).or_default() += 1;
        }
        Self {
            ids,
            pins: hosts
                .iter()
                .map(|host| (host.endpoint.as_str(), &host.key))
                .collect(),
        }
    }

    fn verify(
        &self,
        asset: &ConnectionAsset,
        route: &[&ConnectionAsset],
    ) -> Result<Vec<(String, AcceptedHostKey)>, &'static str> {
        std::iter::once(asset)
            .chain(route.iter().copied())
            .enumerate()
            .map(|(i, peer)| {
                if self.ids.get(peer.id.as_str()) != Some(&1) {
                    return Err("资产或跳板标识重复");
                }
                let mut target = Target::from_asset(peer);
                target.host = jump::normalized_host(&target.host);
                let endpoint = target.endpoint();
                let key = self.pins.get(endpoint.as_str()).ok_or(if i == 0 {
                    "待核实主机指纹"
                } else {
                    "待核实跳板指纹"
                })?;
                Ok((endpoint, (*key).clone()))
            })
            .collect()
    }
}

fn matches_session_keys(session: &super::Session, trusted: &[(String, AcceptedHostKey)]) -> bool {
    let Some(((_, key), jumps)) = trusted.split_first() else {
        return false;
    };
    session.transport.as_ref().is_some_and(|transport| {
        transport.is_active()
            && transport.accepted_host_key().as_ref() == Some(key)
            && (jumps.is_empty()
                || session
                    .reconnect_evidence
                    .as_ref()
                    .is_some_and(|proof| proof.matches_jump_keys(jumps)))
    })
}

#[derive(Clone)]
pub(super) struct HostTrustProof {
    pub(super) identity: Option<IdentityStore>,
    pub(super) endpoint: String,
    pub(super) require_persisted: bool,
}

#[derive(Clone)]
pub(super) struct McpAssetProof {
    pub(super) catalog_check: Option<CatalogCheck>,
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
            catalog_check: None,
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
        let current = if let Some(check) = &self.catalog_check {
            check()
        } else {
            crate::assets::read_profile_assets(&self.profile).is_ok_and(|store| {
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
            })
        };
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
    pub(super) fn mcp_directory(
        &self,
        store: &ConnectionAssetStore,
        cx: &gpui_kit::Context<Self>,
    ) -> McpDirectory {
        use myshelltool_desktop::{mcp::McpScopeAsset, mcp_panel::McpAssetMetadata};
        use std::rc::Rc;

        let (Ok(identity), Ok(profile), Some(revision)) = (
            &self.identity_store,
            self.asset_book.data_directory(),
            digest(store),
        ) else {
            return McpDirectory::default();
        };
        let Ok(hosts) = identity.trusted_hosts() else {
            return McpDirectory::default();
        };
        // The same immutable snapshot backs the tree, pending save and every
        // agent binding. A stale snapshot cannot revive on a subsequent read.
        let check: CatalogCheck = {
            let identity = identity.clone();
            let profile = profile.to_path_buf();
            let pins = hosts.clone();
            let assets = self.desktop.mcp_asset_generation.clone();
            let trust = self.desktop.mcp_host_generation.clone();
            let generation = (
                assets.load(Ordering::Acquire),
                trust.load(Ordering::Acquire),
            );
            let revoked = AtomicBool::new(false);
            Arc::new(move || {
                if revoked.load(Ordering::Acquire) {
                    return false;
                }
                if generation
                    != (
                        assets.load(Ordering::Acquire),
                        trust.load(Ordering::Acquire),
                    )
                    || !crate::assets::read_profile_assets(&profile)
                        .is_ok_and(|values| digest(&values) == Some(revision))
                    || !identity
                        .trusted_hosts()
                        .is_ok_and(|current| current == pins)
                {
                    revoked.store(true, Ordering::Release);
                    return false;
                }
                !revoked.load(Ordering::Acquire)
            })
        };
        let mut directory = McpDirectory {
            catalog: McpPolicyCatalog::from_store(store),
            ..Default::default()
        };
        directory.catalog.set_validation(check.clone());
        let index = DirectoryIndex::new(store, &hosts);
        let entries = Rc::new(store.clone());
        let active = self.sessions.iter().find(|tab| {
            Some(tab.id) == self.active_id && matches!(tab.state, super::SessionState::Connected)
        });
        let fixture = (!self.allow_remote)
            .then(|| self.fixture_target())
            .flatten();
        for asset in &store.assets {
            if myshelltool_desktop::gateway_asset::is_gateway_asset(asset) {
                continue;
            }
            let target = Target::from_asset(asset);
            let mut verified = None;
            let result = (|| -> Result<AgentTarget, &'static str> {
                let route = match jump_host_of(asset) {
                    Some(first) => jump::scoped_route(&store.assets, first, &target)
                        .map_err(|_| "跳板链不可用")?,
                    None => vec![],
                };
                let trusted = index.verify(asset, &route)?;
                let key = trusted[0].1.clone();
                if !self.allow_remote
                    && (fixture.as_ref() != Some(&target)
                        || !route.is_empty()
                        || self
                            .fixture
                            .as_ref()
                            .is_none_or(|test| test.fingerprint() != key.fingerprint))
                {
                    return Err("隔离配置只允许本机回环服务");
                }
                let saved =
                    SavedMcpIdentity::from_route(asset, &route).ok_or("无法核实连接身份")?;
                let identity_hash = saved.grant_identity(&trusted).ok_or("无法核实连接身份")?;
                verified = Some(identity_hash.clone());
                if active.is_some_and(|tab| {
                    tab.asset_id.as_ref() == Some(&asset.id)
                        && tab.target == target
                        && tab.mcp_identity.as_ref() == Some(&saved)
                        && matches_session_keys(tab, &trusted)
                }) {
                    directory.session_identity = Some((identity_hash.clone(), check.clone()));
                }
                jump::noninteractive_authentication(asset).map_err(|_| "缺少非交互登录配置")?;
                for hop in route {
                    jump::noninteractive_authentication(hop)
                        .map_err(|_| "跳板缺少非交互登录配置")?;
                }
                let owner = cx.weak_entity();
                let asset_id = asset.id.clone();
                let expected = target.clone();
                let connected = Rc::new(move |cx: &gpui_kit::App| {
                    let owner = owner.upgrade()?;
                    let view = owner.read(cx);
                    view.sessions.iter().find_map(|tab| {
                        (tab.asset_id.as_ref() == Some(&asset_id)
                            && tab.mcp_identity.as_ref() == Some(&saved)
                            && tab.target == expected
                            && matches!(tab.state, super::SessionState::Connected)
                            && matches_session_keys(tab, &trusted))
                        .then(|| {
                            tab.transport
                                .as_ref()
                                .map(|client| (client.diagnostic_client(), client.file_client()))
                        })
                        .flatten()
                    })
                });
                let files = connected.clone();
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
                Ok(AgentTarget {
                    scope_asset: McpScopeAsset::from_asset(asset)
                        .with_identity(identity_hash.clone())
                        .with_validation(check.clone()),
                    identity: identity_hash,
                    service_credential: myshelltool_desktop::auth::ServiceCredential::for_asset(
                        identity, asset,
                    ),
                    metadata: McpAssetMetadata {
                        name: asset.name.clone(),
                        group: asset.group.clone(),
                        tags: asset.tags.clone(),
                    },
                    host: target.host,
                    port: target.port,
                    username: target.username,
                    gui: Rc::new(move |cx| connected(cx).map(|pair| pair.0)),
                    files: Rc::new(move |cx| files(cx).map(|pair| pair.1)),
                    background,
                })
            })();
            directory.catalog.set_asset_context(
                &asset.id,
                self.jump_only(asset),
                verified,
                result.as_ref().err().map(|s| s.to_string()),
            );
            if let Ok(target) = result {
                directory.targets.push(target);
            }
        }
        directory
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{AssetBook, asset_metadata};

    #[test]
    fn catalog_grant_matches_legacy_identity_and_requires_every_hop_pin() {
        let mut target = asset_metadata(
            "asset".into(),
            "回归".into(),
            "db.invalid".into(),
            22,
            "demo".into(),
            "生产".into(),
        );
        target.jump_host = Some("jump.invalid".into());
        let hop = asset_metadata(
            "hop".into(),
            "入口".into(),
            "jump.invalid".into(),
            22,
            "demo".into(),
            "接入".into(),
        );
        let store = ConnectionAssetStore {
            assets: vec![target, hop],
            groups: vec![],
        };
        let (target, hop) = (&store.assets[0], &store.assets[1]);
        let mut pins = [target, hop].map(|peer| TrustedHost {
            endpoint: Target::from_asset(peer).endpoint(),
            key: AcceptedHostKey {
                algorithm: "ssh-ed25519".into(),
                fingerprint: peer.id.clone(),
            },
        });
        let index = DirectoryIndex::new(&store, &pins);
        let route = [hop];
        let trusted = index.verify(target, &route).unwrap();
        let proof = trusted
            .iter()
            .map(|(endpoint, key)| (endpoint, &key.algorithm, &key.fingerprint))
            .collect::<Vec<_>>();
        let old = SavedMcpIdentity::capture(&store, target).unwrap().0;
        let legacy = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(old, proof)).unwrap())
        );
        let saved = SavedMcpIdentity::from_route(target, &route).unwrap();
        assert_eq!(saved.grant_identity(&trusted).unwrap(), legacy);
        assert!(
            DirectoryIndex::new(&store, &pins[..1])
                .verify(target, &route)
                .is_err()
        );
        pins[1].key.fingerprint = "rotated".into();
        let changed = DirectoryIndex::new(&store, &pins)
            .verify(target, &route)
            .unwrap();
        assert_ne!(saved.grant_identity(&changed).unwrap(), legacy);
    }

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
        let generation = Arc::new(AtomicU64::new(0));
        let identity = IdentityStore::new(directory.clone())
            .unwrap()
            .with_trust_generation(generation.clone());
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
        assert!(
            !identity
                .forget_host("unknown.invalid:22", &original.fingerprint)
                .unwrap()
        );
        assert_eq!(generation.load(Ordering::Acquire), 0);
        identity
            .forget_host("mock.invalid:22", &original.fingerprint)
            .unwrap();
        assert_eq!(generation.load(Ordering::Acquire), 1);
        assert!(!proof.is_current());
    }
}

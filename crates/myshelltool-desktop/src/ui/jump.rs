use myshelltool_core::{
    AuthMethod as AssetAuth, ConnectionAsset,
    jump_chain::{jump_host_of, parse_jump_host, resolve_jump_chain},
};
use myshelltool_desktop::auth::{
    AcceptedHostKey, AuthMethod, Authentication, IdentityStore, PrivateKeySource, SecretSource,
};
use myshelltool_desktop::transport::{JumpHost, NetworkSettings, RemoteForwardConfig};
use std::{collections::{HashMap, HashSet, VecDeque}, path::Path, rc::Rc};

use super::Target;

pub(super) fn reference(asset: &ConnectionAsset) -> String {
    format!("{}:{}", asset.host, asset.port)
}

// Walk configured edges, including those in a chain that cannot currently connect.
pub(super) fn dependents<'a>(
    assets: &'a [ConnectionAsset],
    hop: &ConnectionAsset,
) -> Vec<&'a ConnectionAsset> {
    Dependencies::new(assets).for_entry(hop)
}

pub(super) struct Dependencies<'a>(HashMap<(String, u16), Vec<&'a ConnectionAsset>>);

impl<'a> Dependencies<'a> {
    pub fn new(assets: &'a [ConnectionAsset]) -> Self {
        let mut edges = HashMap::<_, Vec<_>>::new();
        for asset in assets {
            if let Some((host, port)) = jump_host_of(asset).and_then(|value| parse_jump_host(value).ok()) {
                edges.entry((normalized_host(&host), port)).or_default().push(asset);
            }
        }
        Self(edges)
    }

    pub fn for_entry(&self, hop: &ConnectionAsset) -> Vec<&'a ConnectionAsset> {
        let mut pending = VecDeque::from([(normalized_host(&hop.host), hop.port)]);
        let mut visited = HashSet::new();
        let mut ids = HashSet::from([hop.id.as_str()]);
        let mut result = Vec::new();
        while let Some(next) = pending.pop_front() {
            if !visited.insert(next.clone()) { continue; }
            for &asset in self.0.get(&next).into_iter().flatten() {
                if !ids.insert(&asset.id) { continue; }
                pending.push_back((normalized_host(&asset.host), asset.port));
                result.push(asset);
            }
        }
        result
    }
}

pub(super) fn checked_choice(
    assets: &[ConnectionAsset],
    target: &ConnectionAsset,
    entry: &crate::jump_settings::EntryIdentity,
) -> Result<String, String> {
    let hop = entry.resolve(assets).ok_or("所选跳板的身份已变化，请重新选择。")?;
    let value = reference(hop);
    let mut proposed = target.clone();
    proposed.jump_host = Some(value.clone());
    validate_jump_setting(assets, &proposed)?;
    let chain = scoped_route(assets, &value, &Target::from_asset(target))?;
    if chain.last().is_none_or(|resolved| resolved.id != hop.id) {
        return Err("跳板引用无法唯一匹配所选入口。".into());
    }
    Ok(value)
}

pub(super) fn path_label(
    assets: &[ConnectionAsset],
    target: &ConnectionAsset,
) -> Result<String, String> {
    let mut steps = vec!["本机".to_owned()];
    steps.extend(preview_hops(assets, target)?.into_iter().map(|hop| {
        format!("{}（{}）", hop.name, Target::from_asset(hop).title())
    }));
    steps.push(Target::from_asset(target).title());
    Ok(steps.join(" → "))
}

pub(super) fn preview_hops<'a>(
    assets: &'a [ConnectionAsset],
    target: &ConnectionAsset,
) -> Result<Vec<&'a ConnectionAsset>, String> {
    jump_host_of(target).map_or_else(
        || Ok(Vec::new()),
        |value| scoped_route(assets, value, &Target::from_asset(target)),
    )
}

pub(super) fn normalized_host(host: &str) -> String {
    host.parse::<std::net::IpAddr>()
        .map_or_else(|_| host.to_ascii_lowercase(), |ip| ip.to_string())
}

pub(super) fn ordered_assets<'a>(
    assets: &'a [ConnectionAsset],
    first_jump: &str,
    target: &Target,
) -> Result<Vec<&'a ConnectionAsset>, String> {
    let resolved = resolve_jump_chain(assets, first_jump, &target.host, target.port)?;
    for hop in &resolved {
        let host = normalized_host(&hop.host);
        if target.port == hop.port && normalized_host(&target.host) == host {
            return Err("跳板链指回目标主机，请检查跳板设置。".into());
        }
        if assets
            .iter()
            .filter(|candidate| {
                candidate.port == hop.port && normalized_host(&candidate.host) == host
            })
            .count()
            != 1
        {
            return Err("同一跳板地址存在多个资产，请先移除歧义。".into());
        }
    }
    Ok(resolved)
}

pub(super) fn validate_jump_setting(
    assets: &[ConnectionAsset],
    asset: &ConnectionAsset,
) -> Result<(), String> {
    let Some(first_jump) = jump_host_of(asset) else {
        return Ok(());
    };
    let (host, port) = parse_jump_host(first_jump)?;
    if host.is_empty()
        || host.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        || host.contains([',', ':', '\\', '[', ']'])
        || port == 0
    {
        return Err("请输入跳板的主机名或 IPv4 地址，可选端口。".into());
    }
    scoped_route(assets, first_jump, &Target::from_asset(asset)).map(|_| ())
}

pub(super) fn scoped_route<'a>(
    assets: &'a [ConnectionAsset],
    first_jump: &str,
    target: &Target,
) -> Result<Vec<&'a ConnectionAsset>, String> {
    let hops = ordered_assets(assets, first_jump, target)?;
    #[cfg(all(feature = "gateway", windows))]
    for (index, hop) in hops.iter().enumerate() {
        use myshelltool_desktop::gateway_panel::verify_jump_target;
        verify_jump_target(hop, &target.host, target.port)?;
        if let Some(next) = hops.get(index + 1) {
            verify_jump_target(hop, &next.host, next.port)?;
        }
    }
    #[cfg(not(all(feature = "gateway", windows)))]
    if hops
        .iter()
        .any(|hop| myshelltool_desktop::gateway_asset::is_gateway_asset(hop))
    {
        return Err("当前构建无法核对原生网关目标范围，连接未开始。".into());
    }
    Ok(hops)
}

pub(super) fn noninteractive_authentication(
    asset: &ConnectionAsset,
) -> Result<Authentication, String> {
    let mut authentication = Authentication {
        method: AuthMethod::Password,
        password: None,
        private_key: None,
        passphrase: None,
        keyboard_fallback: false,
    };
    match asset.auth_method {
        AssetAuth::Password => {
            authentication.password = Some(SecretSource::Stored(
                asset
                    .credential_id
                    .clone()
                    .ok_or("资产未保存可复用的密码凭据。")?,
            ));
        }
        AssetAuth::PrivateKey => {
            authentication.method = AuthMethod::PrivateKey;
            authentication.password = asset.credential_id.clone().map(SecretSource::Stored);
            authentication.private_key = asset
                .private_key_credential_id
                .clone()
                .map(PrivateKeySource::Stored)
                .or_else(|| {
                    asset
                        .private_key_path
                        .as_ref()
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_absolute())
                        .map(PrivateKeySource::File)
                });
            if authentication.private_key.is_none() {
                return Err("资产未设置可复用的私钥。".into());
            }
            authentication.passphrase = asset
                .passphrase_credential_id
                .clone()
                .map(SecretSource::Stored);
        }
        AssetAuth::Agent => authentication.method = AuthMethod::Agent,
        AssetAuth::Token => return Err("交互认证不可作为后台或跳板凭据。".into()),
    }
    Ok(authentication)
}

pub(super) fn configured_route(
    assets: &[ConnectionAsset],
    asset: &ConnectionAsset,
    target: &Target,
) -> Result<Vec<JumpHost>, String> {
    let Some(first_jump) = jump_host_of(asset) else {
        return Ok(Vec::new());
    };
    scoped_route(assets, first_jump, target)?
        .into_iter()
        .map(|asset| {
            Ok(JumpHost {
                host: asset.host.clone(),
                port: asset.port,
                username: asset.username.clone(),
                authentication: noninteractive_authentication(asset)?,
                connect_timeout_secs: asset.connect_timeout_secs,
                keepalive_interval_secs: asset.keepalive_interval_secs,
            })
        })
        .collect()
}

pub(super) fn remote_forward_provider(
    asset_id: Option<&str>,
    target: Target,
    key: Option<AcceptedHostKey>,
    identities: Option<IdentityStore>,
    profile: Option<&Path>,
) -> Option<Rc<dyn Fn() -> Result<RemoteForwardConfig, String>>> {
    let asset_id = asset_id?.to_owned();
    let key = key?;
    let identities = identities?;
    let profile = profile?.to_path_buf();
    let resolve =
        move || -> Result<RemoteForwardConfig, String> {
            let entries = crate::assets::read_profile_assets(&profile)?;
            let asset = entries
                .assets
                .iter()
                .find(|asset| asset.id == asset_id)
                .ok_or("找不到当前连接资产。")?;
            if Target::from_asset(asset) != target {
                return Err("连接资产端点已改变，请先重新连接。".into());
            }
            if !identities.trusted_hosts()?.into_iter().any(|host| {
                host.endpoint.eq_ignore_ascii_case(&target.endpoint()) && host.key == key
            }) {
                return Err("当前会话的可信主机记录已改变，请先重新连接。".into());
            }
            Ok(RemoteForwardConfig {
                host: target.host.clone(),
                port: target.port,
                username: target.username.clone(),
                identities: identities.clone(),
                expected_host_key: key.clone(),
                settings: NetworkSettings::from_asset(asset),
                authentication: noninteractive_authentication(asset)?,
                jumps: configured_route(&entries.assets, asset, &target)?,
            })
        };
    resolve().ok()?;
    Some(Rc::new(resolve))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::asset_metadata;

    fn sample(id: &str, host: &str, jump: Option<&str>) -> ConnectionAsset {
        let mut asset = asset_metadata(
            id.into(),
            id.into(),
            host.into(),
            22,
            "tester".into(),
            String::new(),
        );
        asset.jump_host = jump.map(str::to_owned);
        asset
    }

    #[test]
    fn rejects_a_jump_with_two_accounts_on_one_endpoint() {
        let target = sample("target", "dest.example", Some("jump.example"));
        let jump = sample("jump", "jump.example", None);
        let mut duplicate = sample("other", "JUMP.example", None);
        duplicate.username = "other".into();
        assert!(validate_jump_setting(&[jump, duplicate], &target).is_err());
    }

    #[test]
    fn password_for_unattended_use_requires_a_stored_reference() {
        let mut asset = sample("target", "dest.example", None);
        assert!(noninteractive_authentication(&asset).is_err());
        asset.credential_id = Some("target:password".into());
        assert!(noninteractive_authentication(&asset).is_ok());
    }

    #[test]
    fn private_key_authentication_preserves_saved_second_factor_for_manual_retry() {
        let mut asset = sample("target", "dest.example", None);
        asset.auth_method = AssetAuth::PrivateKey;
        asset.private_key_credential_id = Some("target:private_key".into());
        asset.passphrase_credential_id = Some("target:passphrase".into());
        asset.credential_id = Some("target:password".into());

        let authentication = noninteractive_authentication(&asset).unwrap();
        assert!(matches!(
            authentication.password,
            Some(SecretSource::Stored(ref id)) if id == "target:password"
        ));
        assert!(matches!(
            authentication.private_key,
            Some(PrivateKeySource::Stored(ref id)) if id == "target:private_key"
        ));
        assert!(matches!(
            authentication.passphrase,
            Some(SecretSource::Stored(ref id)) if id == "target:passphrase"
        ));
    }

    #[cfg(all(feature = "gateway", windows))]
    #[test]
    fn gateway_asset_is_resolved_only_for_an_explicit_allowed_destination() {
        let gateway_id = "gateway-synthetic";
        let target = sample("target", "192.0.2.10", Some("relay.example:2222"));
        let mut gateway = sample(gateway_id, "relay.example", None);
        gateway.port = 2222;
        gateway.username = "gateway".into();
        gateway.auth_method = AssetAuth::PrivateKey;
        gateway.private_key_credential_id = Some(format!("{gateway_id}:private_key"));
        gateway.tags = vec!["gateway".into(), "gateway-allow:192.0.2.10/32:22".into()];
        let assets = [gateway.clone()];
        let parsed = Target::from_asset(&target);
        validate_jump_setting(&assets, &target).unwrap();
        let hops = configured_route(&assets, &target, &parsed).unwrap();
        let [hop] = hops.as_slice() else {
            panic!("expected the selected gateway hop")
        };
        assert_eq!(
            (hop.host.as_str(), hop.port, hop.username.as_str()),
            ("relay.example", 2222, "gateway")
        );
        assert_eq!(hop.authentication.method, AuthMethod::PrivateKey);
        assert!(!hop.authentication.keyboard_fallback);
        assert!(matches!(&hop.authentication.private_key,
            Some(PrivateKeySource::Stored(id)) if id == &format!("{gateway_id}:private_key")));
        let mut unselected = target.clone();
        unselected.jump_host = None;
        assert!(
            configured_route(&assets, &unselected, &parsed)
                .unwrap()
                .is_empty()
        );
        for host in ["192.0.2.11", "destination.example"] {
            let denied = sample("denied", host, target.jump_host.as_deref());
            assert!(configured_route(&assets, &denied, &Target::from_asset(&denied)).is_err());
        }
        let mut wrong_port = target.clone();
        wrong_port.port = 222;
        assert!(configured_route(&assets, &wrong_port, &Target::from_asset(&wrong_port)).is_err());
        let mut another_hop = sample("middle", "192.0.2.11", None);
        another_hop.credential_id = Some("middle:password".into());
        gateway.jump_host = Some(another_hop.host.clone());
        assert!(configured_route(&[gateway.clone(), another_hop], &target, &parsed).is_err());
        gateway.tags = vec!["gateway".into()];
        assert!(configured_route(&[gateway], &target, &parsed).is_err());
    }
}

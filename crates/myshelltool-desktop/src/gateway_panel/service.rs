use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};

use myshelltool_core::{
    AuthMethod, ConnectionAsset, ConnectionStatus,
    asset_edit::{self, AssetEdit, CredentialChanges},
    load_connection_asset_store,
};
use myshelltool_gateway::{
    config::{
        self, GatewayBundle, GatewayRuntimeConfig, GatewayServerConfig, HostKeyPin, MountConfig,
        PortSpec, TargetRule, VpsEndpoint,
    },
    keys,
};
use russh::keys::{
    key::parse_public_key,
    ssh_key::{HashAlg, PublicKey},
};
use zeroize::Zeroizing;

use crate::{
    asset_lock::lock_profile_assets,
    auth::{AcceptedHostKey, IdentityStore, endpoint, verify_directory, verify_entry},
    gateway_asset::{GATEWAY_TAG, SCOPE_PREFIX, is_gateway_asset},
    gateway_cli::profile::{
        ImportedBundle, SecretSetup, configure_prepared, move_without_replace, read_bundle_file,
        restricted_targets, validate_local_path,
    },
};

pub(super) const PROFILE_DIRECTORY: &str = "offline-gateway";
pub(super) const DEFAULT_RELAY_PORT: &str = "22222";
pub(super) const DEFAULT_MOUNT_PORT: &str = "2222";
const LISTEN_PORT: u16 = 22222;

pub(super) struct Setup(SecretSetup);

impl Setup {
    pub(super) fn parse(
        host: &str,
        relay: &str,
        mount: &str,
        targets: &str,
    ) -> Result<Self, String> {
        if host.trim().is_empty() {
            return Err("请填写 relay 主机名或 IPv4 地址，不含协议和端口。".into());
        }
        if targets.len() > 4096 {
            return Err("允许目标内容过长。".into());
        }
        let rules: Vec<OsString> = targets
            .split(|c: char| c == ',' || c == '，' || c.is_whitespace())
            .filter(|item| !item.is_empty())
            .map(OsString::from)
            .collect();
        let setup = SecretSetup::parse(
            OsStr::new(host.trim()),
            OsStr::new(relay.trim()),
            OsStr::new(mount.trim()),
            &rules,
        )?;
        validate_relay(&setup.host, setup.vps_port, setup.mount_port)?;
        Ok(Self(setup))
    }
}

fn valid_relay_host(host: &str) -> bool {
    // Native ProxyJump accepts only a hostname or IPv4 as the jump identifier.
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn validate_relay(host: &str, relay: u16, mount: u16) -> Result<(), String> {
    if !valid_relay_host(host) || relay == 0 || mount == 0 || relay == mount {
        return Err("请输入 relay 主机名或 IPv4 地址，并使用两个不同的非零端口。".into());
    }
    Ok(())
}

fn public_key(line: &str) -> Result<PublicKey, String> {
    let line = line.trim();
    if line.len() > 16 * 1024 || line.contains(['\r', '\n']) {
        return Err("请输入单行 OpenSSH 主机公钥。".into());
    }
    let key = keys::parse_public_key_line(line).map_err(|_| "OpenSSH 主机公钥无效。")?;
    // The relay pin must represent a plain SSH host key and survive native parsing.
    let hex = keys::public_key_hex(&key);
    let decoded = pin_key(&HostKeyPin {
        key_type: key.algorithm().as_str().into(),
        key_hex: hex,
    })?;
    Ok(decoded)
}

fn pin_key(pin: &HostKeyPin) -> Result<PublicKey, String> {
    let bytes = pin.key_hex.as_bytes();
    let invalid = || "relay 主机公钥无法校验。".to_owned();
    let (pairs, tail) = bytes.as_chunks::<2>();
    if bytes.len() > 32 * 1024 || !tail.is_empty() {
        return Err(invalid());
    }
    let hex_digit = |b| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let bytes = pairs
        .iter()
        .map(|pair| Some((hex_digit(pair[0])? << 4) | hex_digit(pair[1])?))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(invalid)?;
    let key = parse_public_key(&bytes).map_err(|_| invalid())?;
    if key.algorithm().as_str() != pin.key_type || keys::public_key_hex(&key) != pin.key_hex {
        return Err(invalid());
    }
    Ok(key)
}

pub(super) fn identity(key: &PublicKey) -> AcceptedHostKey {
    AcceptedHostKey {
        algorithm: key.algorithm().as_str().into(),
        fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
    }
}

fn rules_for(values: &[String]) -> Result<Vec<TargetRule>, String> {
    restricted_targets(values.iter().map(String::as_str))
}

fn display_rules(rules: &[TargetRule]) -> Vec<String> {
    rules
        .iter()
        .filter_map(|rule| {
            let PortSpec::Exact(port) = rule.port else {
                return None;
            };
            Some(format!("{}:{port}", rule.net.trunc()))
        })
        .collect()
}

pub(super) struct Overview {
    pub(super) relay: String,
    pub(super) relay_key: AcceptedHostKey,
    pub(super) relay_username: String,
    pub(super) gateway: String,
    pub(super) gateway_key: AcceptedHostKey,
    pub(super) bind: String,
    pub(super) targets: Vec<String>,
}

impl Overview {
    fn from_runtime(
        runtime: &GatewayRuntimeConfig,
        gateway_key: AcceptedHostKey,
    ) -> Result<Self, String> {
        validate_relay(
            &runtime.vps_host,
            runtime.vps_port,
            runtime.mount.remote_port,
        )?;
        let valid_user = !runtime.vps_username.is_empty()
            && runtime.vps_username.len() <= 64
            && runtime
                .vps_username
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'));
        let bind = runtime.mount.bind_addr.as_str();
        if !valid_user || (bind != "localhost" && bind.parse::<std::net::IpAddr>().is_err()) {
            return Err("挂载账号或监听地址无效。".into());
        }
        Ok(Self {
            relay: endpoint(&runtime.vps_host, runtime.vps_port)?,
            relay_key: identity(&pin_key(&runtime.host_key_pin)?),
            relay_username: runtime.vps_username.clone(),
            gateway: endpoint(&runtime.vps_host, runtime.mount.remote_port)?,
            gateway_key,
            bind: endpoint(bind, runtime.mount.remote_port)?,
            targets: display_rules(&rules_for(&runtime.allowed_targets)?),
        })
    }
}

pub(super) struct JumpDraft {
    host: String,
    port: u16,
    key: AcceptedHostKey,
    private_key: Zeroizing<String>,
    targets: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum AssetResult {
    Created,
    Reused,
}

impl JumpDraft {
    pub(super) fn set_operator_host(&mut self, host: &str) -> Result<(), String> {
        if !valid_relay_host(host) {
            return Err("请输入运维电脑使用的主机名或 IPv4 地址。".into());
        }
        self.host = host.to_ascii_lowercase();
        Ok(())
    }

    pub(super) fn endpoint(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    fn new(
        runtime: &GatewayRuntimeConfig,
        key: AcceptedHostKey,
        private_key: Zeroizing<String>,
    ) -> Result<Self, String> {
        Ok(Self {
            host: runtime.vps_host.to_ascii_lowercase(),
            port: runtime.mount.remote_port,
            key,
            private_key,
            targets: display_rules(&rules_for(&runtime.allowed_targets)?),
        })
    }

    pub(super) fn remember(&self, root: &Path) -> Result<(), String> {
        IdentityStore::new(root.to_path_buf())?.verify_host(
            &endpoint(&self.host, self.port)?,
            &self.key,
            true,
        )
    }

    pub(super) fn forget(&self, root: &Path) -> Result<bool, String> {
        IdentityStore::new(root.to_path_buf())?
            .forget_host(&endpoint(&self.host, self.port)?, &self.key.fingerprint)
    }

    fn matches_existing(
        &self,
        asset: &ConnectionAsset,
        identities: &IdentityStore,
    ) -> Result<bool, String> {
        let Some(id) = &asset.private_key_credential_id else {
            return Ok(false);
        };
        if asset.username != "gateway"
            || asset.auth_method != AuthMethod::PrivateKey
            || asset.jump_host.is_some()
            || asset.credential_id.is_some()
            || asset.passphrase_credential_id.is_some()
            || asset.private_key_path.is_some()
            || !asset.tags.iter().any(|tag| tag == GATEWAY_TAG)
        {
            return Ok(false);
        }
        let mut scope: Vec<_> = asset
            .tags
            .iter()
            .filter_map(|tag| tag.strip_prefix(SCOPE_PREFIX))
            .collect();
        let mut expected: Vec<_> = self.targets.iter().map(String::as_str).collect();
        scope.sort_unstable();
        expected.sort_unstable();
        if scope != expected {
            return Ok(false);
        }
        let Some(existing) = identities.read_protected(id)? else {
            return Ok(false);
        };
        let decode = |pem: &str| {
            keys::decode_private_key(pem, None)
                .map_err(|_| "无法核对跳板资产的托管密钥，原资产未修改。".to_owned())
        };
        Ok(decode(&existing)?.public_key().key_data()
            == decode(&self.private_key)?.public_key().key_data())
    }

    pub(super) fn save_asset(
        &self,
        root: &Path,
        reuse_matching: bool,
    ) -> Result<(AssetResult, String), String> {
        let identities = IdentityStore::new(root.to_path_buf())?;
        let destination = endpoint(&self.host, self.port)?;
        require_pin(&identities, &destination, &self.key)?;
        let _lock = lock_profile_assets(root)?;
        let path = root.join("connection-assets.json");
        verify_entry(&path, false)?;
        let entries =
            load_connection_asset_store(&path).map_err(|_| "无法读取原生资产，现有资产已保留。")?;
        let mut ids = HashSet::new();
        let mut existing = None;
        for asset in &entries.assets {
            if !ids.insert(asset.id.to_ascii_lowercase())
                || [
                    (&asset.credential_id, "password"),
                    (&asset.passphrase_credential_id, "passphrase"),
                    (&asset.private_key_credential_id, "private_key"),
                ]
                .into_iter()
                .any(|(id, kind)| {
                    id.as_ref()
                        .is_some_and(|id| *id != format!("{}:{kind}", asset.id))
                })
            {
                return Err("原生资产标识或凭据引用有歧义，现有资产已保留。".into());
            }
            if endpoint(&asset.host, asset.port)? == destination
                && existing.replace(asset).is_some()
            {
                return Err("同一地址与端口有多份资产，请先核对，原资产未修改。".into());
            }
        }
        if let Some(asset) = existing {
            if reuse_matching && self.matches_existing(asset, &identities)? {
                require_pin(&identities, &destination, &self.key)?;
                return Ok((AssetResult::Reused, asset.id.clone()));
            }
            return Err("已有同地址与端口的资产，无法直接沿用。请核对账号、密钥和允许的目标，向导不会覆盖。".into());
        }
        require_pin(&identities, &destination, &self.key)?;
        let id = format!("gateway-{:032x}", rand::random::<u128>());
        if ids.contains(&id) {
            return Err("网关资产标识已存在，请重试。".into());
        }
        let asset = ConnectionAsset {
            id: id.clone(),
            name: format!("网关 {}", self.host),
            host: self.host.clone(),
            port: self.port,
            username: "gateway".into(),
            auth_method: AuthMethod::PrivateKey,
            private_key_path: None,
            group: String::new(),
            tags: std::iter::once(GATEWAY_TAG.into())
                .chain(
                    self.targets
                        .iter()
                        .map(|rule| format!("{SCOPE_PREFIX}{rule}")),
                )
                .collect(),
            status: ConnectionStatus::Idle,
            last_connected: String::new(),
            credential_id: None,
            passphrase_credential_id: None,
            private_key_credential_id: None,
            jump_host: None,
            connect_timeout_secs: Some(15),
            keepalive_interval_secs: None,
        };
        let secrets = identities.secret_store_for_asset_edit()?;
        asset_edit::save(
            &path,
            &secrets,
            asset,
            AssetEdit {
                previous: None,
                credentials: CredentialChanges {
                    private_key: Some(self.private_key.to_string()),
                    ..Default::default()
                },
            },
        )
        .map(|_| (AssetResult::Created, id))
        .map_err(|_| "无法安全保存网关资产或托管私钥，现有资产已保留。".into())
    }
}

fn require_pin(store: &IdentityStore, endpoint: &str, key: &AcceptedHostKey) -> Result<(), String> {
    match store.find_host(endpoint)? {
        Some(existing) if &existing == key => Ok(()),
        Some(_) => Err("本机已保存不同的网关指纹，未写入资产。".into()),
        None => Err("请先单独核对并保存本机网关信任，再添加资产。".into()),
    }
}

/// An explicitly selected native ProxyJump must name the exact address and port
/// it will request on this hop. The gateway server independently enforces the rules.
pub fn verify_jump_target(asset: &ConnectionAsset, host: &str, port: u16) -> Result<(), String> {
    if !is_gateway_asset(asset) {
        return Ok(());
    }
    let ip = host
        .parse()
        .map_err(|_| "网关跳板目标须使用明确的 IP 地址。")?;
    let rules = gateway_rules(asset)?;
    if !rules.iter().any(|rule| rule.allows(ip, port)) {
        return Err("下一跳地址或端口不在网关允许的范围内，连接未开始。".into());
    }
    Ok(())
}

fn gateway_rules(asset: &ConnectionAsset) -> Result<Vec<TargetRule>, String> {
    let rules: Vec<_> = asset
        .tags
        .iter()
        .filter_map(|tag| tag.strip_prefix(SCOPE_PREFIX))
        .collect();
    restricted_targets(rules.into_iter())
}

pub fn gateway_scope(asset: &ConnectionAsset) -> Result<(), String> {
    gateway_rules(asset).map(|_| ())
}

pub fn review_legacy_gateway_scope(
    asset: &mut ConnectionAsset,
    identities: &IdentityStore,
    fingerprint: &str,
    authorized_public_key: &str,
    targets: &str,
) -> Result<(), String> {
    if asset.username != "gateway" || asset.auth_method != AuthMethod::PrivateKey
        || !asset.tags.iter().any(|tag| tag == GATEWAY_TAG)
        || asset.tags.iter().any(|tag| tag.starts_with(SCOPE_PREFIX))
        || asset.private_key_path.is_some() || asset.credential_id.is_some()
        || asset.passphrase_credential_id.is_some() || asset.jump_host.is_some()
    {
        return Err("只能为缺少范围的专用网关补录，没有改动原记录。".into());
    }
    let end = endpoint(&asset.host, asset.port)?;
    let fingerprint = fingerprint.trim();
    if fingerprint.is_empty()
        || !identities.trusted_hosts()?.iter().any(|pin| pin.endpoint == end && pin.key.fingerprint == fingerprint)
    {
        return Err("管理员提供的网关指纹与本机已信任的入口不符。".into());
    }
    let id = asset.private_key_credential_id.as_ref().ok_or("原入口缺少托管私钥。")?;
    if id != &format!("{}:private_key", asset.id) {
        return Err("托管私钥的引用与原入口不符。".into());
    }
    let private = identities.read_protected(id)?.ok_or("原入口的托管私钥不可用。")?;
    let actual = keys::decode_private_key(&private, None).map_err(|_| "无法核对托管私钥的公开身份。")?;
    let expected = public_key(authorized_public_key.trim())?;
    if actual.public_key().key_data() != expected.key_data() {
        return Err("管理员提供的授权公钥与原入口不符。".into());
    }
    if targets.len() > 4096 {
        return Err("允许目标内容过长。".into());
    }
    let values: Vec<_> = targets.split(|c: char| c == ',' || c == '，' || c.is_whitespace())
        .filter(|value| !value.is_empty()).collect();
    let rules = restricted_targets(values.into_iter())?;
    asset.tags.extend(display_rules(&rules).into_iter().map(|rule| format!("{SCOPE_PREFIX}{rule}")));
    Ok(())
}

/// The key authorized on the relay must survive form corrections and retries.
/// Only its public half may be passed to Docker.
pub(super) struct Deployment {
    host: String,
    port: u16,
    private: Zeroizing<String>,
    public: String,
}

impl Deployment {
    pub(super) fn matches(&self, host: &str, port: &str) -> bool {
        self.host.eq_ignore_ascii_case(host.trim()) && port.trim().parse() == Ok(self.port)
    }

    pub(super) fn new(host: &str, port: &str, mount: &str) -> Result<Self, String> {
        let host = host.trim();
        let port = port
            .trim()
            .parse()
            .map_err(|_| "请填写有效的 relay SSH 端口。")?;
        validate_relay(
            host,
            port,
            mount.trim().parse().map_err(|_| "请填写有效的挂载端口。")?,
        )?;
        let (private, public) = generated()?;
        Ok(Self {
            host: host.to_owned(),
            port,
            private,
            public,
        })
    }

    pub(super) fn command(&self) -> String {
        // Linux Docker, the image and host-key volume follow docker/relay/entrypoint.sh.
        // No form text is interpolated. A name conflict must leave the old relay intact.
        format!(
            "docker run -d --name myshelltool-relay --network host --restart=always -v /data/myshelltool-relay:/etc/ssh/hostkeys -e PORT={} -e AUTHORIZED_KEYS='{}' ghcr.io/rt-2020/myshelltool-relay:0.21.5",
            self.port, self.public
        )
    }
}

pub(super) const READ_RELAY_KEY: &str =
    "docker exec myshelltool-relay cat /etc/ssh/hostkeys/ssh_host_ed25519_key.pub";

pub(super) struct Export {
    pub(super) overview: Overview,
    pub(super) jump: JumpDraft,
    pub(super) output: PathBuf,
    pub(super) public_output: Option<PathBuf>,
    mount_public: String,
    encrypted: String,
}

impl Export {
    pub(super) fn prepare(
        setup: Setup,
        relay_line: &str,
        output: PathBuf,
        password: &str,
        deployment: Option<&Deployment>,
    ) -> Result<Self, String> {
        let relay = public_key(relay_line)?;
        validate_new_file(&output)?;
        let public_output = deployment
            .is_none()
            .then(|| output.with_extension("mount.pub"));
        if let Some(public_output) = &public_output {
            if public_output == &output {
                return Err("加密包和挂载公钥必须使用不同文件名。".into());
            }
            validate_new_file(public_output)?;
        }
        let (host_key, host_public) = generated()?;
        let (mount_key, mount_public) = match deployment {
            Some(d) if d.host.eq_ignore_ascii_case(&setup.0.host) && d.port == setup.0.vps_port => {
                (d.private.clone(), d.public.clone())
            }
            Some(_) => {
                return Err(
                    "relay 地址或控制端口已变更。请重新复制部署命令并核对对应的主机公钥。".into(),
                );
            }
            None => generated()?,
        };
        let (client_key, client_public) = generated()?;
        let setup = setup.0;
        let bundle = ImportedBundle(GatewayBundle {
            version: config::BUNDLE_VERSION,
            vps: VpsEndpoint {
                host: setup.host,
                port: setup.vps_port,
                username: "mount".into(),
                private_key: mount_key.to_string(),
                passphrase: None,
                host_key_pin: HostKeyPin {
                    key_type: relay.algorithm().as_str().into(),
                    key_hex: keys::public_key_hex(&relay),
                },
            },
            mount: MountConfig {
                bind_addr: "0.0.0.0".into(),
                remote_port: setup.mount_port,
            },
            gateway: GatewayServerConfig {
                listen_port: LISTEN_PORT,
                authorized_key: client_public,
                allowed_targets: setup.targets,
            },
            host_key_private: host_key.to_string(),
        });
        let runtime = bundle.0.to_runtime();
        let key = identity(&public_key(&host_public)?);
        let overview = Overview::from_runtime(&runtime, key.clone())?;
        let jump = JumpDraft::new(&runtime, key, client_key)?;
        let encrypted =
            config::export_bundle(&bundle.0, password).map_err(|_| "无法加密新的网关引导包。")?;
        Ok(Self {
            overview,
            jump,
            output,
            public_output,
            mount_public,
            encrypted,
        })
    }

    /// Package just the jump-host material of an existing password-based relay.
    /// The operator's client key and the relay secret stay outside the bundle.
    pub(super) fn from_secret(
        setup: Setup,
        relay_secret: Zeroizing<String>,
        output: PathBuf,
        password: &str,
    ) -> Result<Self, String> {
        if relay_secret.as_str() == password {
            return Err("请为加密包单独设置口令，不能与 relay 口令相同。".into());
        }
        validate_new_file(&output)?;
        let (secret, host_private, client_public) = Secret::derive(setup, relay_secret)?;
        let runtime = secret.runtime;
        let (mount_private, _) = keys::derive_ed25519(&secret.password, keys::LABEL_MOUNT)
            .map_err(|_| "无法生成跳板机配置，请核对 relay 口令。")?;
        let bundle = ImportedBundle(GatewayBundle {
            version: config::BUNDLE_VERSION,
            vps: VpsEndpoint {
                host: runtime.vps_host,
                port: runtime.vps_port,
                username: runtime.vps_username,
                private_key: mount_private,
                passphrase: None,
                host_key_pin: runtime.host_key_pin,
            },
            mount: runtime.mount,
            gateway: GatewayServerConfig {
                listen_port: runtime.listen_port,
                authorized_key: client_public,
                allowed_targets: runtime.allowed_targets,
            },
            host_key_private: host_private.to_string(),
        });
        let encrypted =
            config::export_bundle(&bundle.0, password).map_err(|_| "无法加密跳板机配置。")?;
        Ok(Self {
            overview: secret.overview,
            jump: secret.jump,
            output,
            public_output: None,
            mount_public: String::new(),
            encrypted,
        })
    }

    pub(super) fn write_bundle(&self) -> Result<(), String> {
        write_new_file(&self.output, self.encrypted.as_bytes())
    }

    pub(super) fn write_public_key(&self) -> Result<(), String> {
        write_new_file(
            self.public_output
                .as_deref()
                .ok_or("本次部署无需另存挂载公钥。")?,
            format!("{}\n", self.mount_public).as_bytes(),
        )
    }
}

fn generated() -> Result<(Zeroizing<String>, String), String> {
    let (private, public) = keys::generate_ed25519().map_err(|_| "无法生成网关密钥。")?;
    Ok((Zeroizing::new(private), public))
}

pub(super) struct Secret {
    pub(super) overview: Overview,
    pub(super) jump: JumpDraft,
    runtime: GatewayRuntimeConfig,
    password: Zeroizing<String>,
}

impl Secret {
    pub(super) fn prepare(setup: Setup, password: Zeroizing<String>) -> Result<Self, String> {
        Self::derive(setup, password).map(|(secret, _, _)| secret)
    }

    // Use the same identities for the preview and bundle without running Argon2
    // twice for each role. Manual setup discards the extra material immediately.
    fn derive(
        setup: Setup,
        password: Zeroizing<String>,
    ) -> Result<(Self, Zeroizing<String>, String), String> {
        validate_new_password(&password, "relay 口令")?;
        let setup = setup.0;
        let runtime = GatewayRuntimeConfig::from_secret(
            &setup.host,
            setup.vps_port,
            setup.mount_port,
            &password,
            setup.targets,
        )
        .map_err(|_| "无法派生网关配置。请核对口令与目标范围。")?;
        let (client_key, client_public) = keys::derive_ed25519(&password, keys::LABEL_CLIENT)
            .map_err(|_| "无法派生网关客户端密钥。")?;
        let client_key = Zeroizing::new(client_key);
        let (host_private, host_public) =
            keys::derive_ed25519(&password, keys::LABEL_GATEWAY_HOSTKEY)
                .map_err(|_| "无法派生网关主机密钥。")?;
        let host_private = Zeroizing::new(host_private);
        let key = identity(&public_key(&host_public)?);
        let secret = Self {
            overview: Overview::from_runtime(&runtime, key.clone())?,
            jump: JumpDraft::new(&runtime, key, client_key)?,
            runtime,
            password,
        };
        Ok((secret, host_private, client_public))
    }

    pub(super) fn commit(&self, root: &Path) -> Result<(), String> {
        configure_prepared(
            &configuration_destination(root)?,
            &self.runtime,
            &self.password,
        )
    }
}

pub(super) fn validate_new_password(password: &str, label: &str) -> Result<(), String> {
    if !(16..=256).contains(&password.len())
        || password.trim() != password
        || password.chars().any(char::is_control)
    {
        return Err(format!(
            "{label}应为 16 到 256 字节，首尾不能含空格，不能包含控制字符。"
        ));
    }
    Ok(())
}

pub(super) struct Import {
    pub(super) overview: Overview,
    pub(super) source: PathBuf,
    bundle: ImportedBundle,
}

impl Import {
    pub(super) fn prepare(path: &Path, password: &str) -> Result<Self, String> {
        let bundle = ImportedBundle::parse(&read_bundle_file(path)?, password)?;
        let runtime = bundle.0.to_runtime();
        let key = keys::decode_private_key(&bundle.0.host_key_private, None)
            .map_err(|_| "引导包中的网关主机密钥无效。")?;
        let overview = Overview::from_runtime(&runtime, identity(key.public_key()))?;
        // Check every credential and public key before showing the confirmation.
        keys::decode_private_key(
            &bundle.0.vps.private_key,
            bundle.0.vps.passphrase.as_deref(),
        )
        .map_err(|_| "引导包中的挂载密钥无法校验。")?;
        public_key(&runtime.authorized_key)?;
        Ok(Self {
            overview,
            source: path.to_path_buf(),
            bundle,
        })
    }

    pub(super) fn commit(&self, root: &Path) -> Result<(), String> {
        self.bundle.commit(&configuration_destination(root)?)
    }
}

fn configuration_destination(root: &Path) -> Result<PathBuf, String> {
    validate_local_path(root)?;
    verify_directory(root)?;
    fs::create_dir_all(root).map_err(|_| "无法创建原生数据目录。")?;
    verify_directory(root)?;
    Ok(root.join(PROFILE_DIRECTORY))
}

fn validate_new_file(path: &Path) -> Result<&Path, String> {
    validate_local_path(path)?;
    let parent = path.parent().ok_or("文件路径缺少父目录。")?;
    verify_directory(parent)?;
    if !verify_entry(parent, true)? {
        return Err("请选择已存在的本机目录。".into());
    }
    if verify_entry(path, false)? {
        return Err("目标文件已存在，向导不会覆盖。".into());
    }
    Ok(parent)
}

fn write_new_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = validate_new_file(path)?;
    let temporary = parent.join(format!(
        ".myshelltool-gateway-{:032x}.tmp",
        rand::random::<u128>()
    ));
    let mut file = File::create_new(&temporary).map_err(|_| "无法创建隔离暂存文件。")?;
    let result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = result
        .map_err(|_| "无法完整写入网关文件。".to_owned())
        .and_then(|()| {
            validate_new_file(path)?;
            if !move_without_replace(&temporary, path) {
                return Err("无法保存网关文件，现有文件未替换。".into());
            }
            Ok(())
        });
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests;

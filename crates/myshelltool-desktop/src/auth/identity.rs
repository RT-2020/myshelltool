use std::{
    collections::BTreeMap,
    fs::{self, Metadata, OpenOptions},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use myshelltool_core::{SecretCodec, SecretStore, write_atomic};
use serde::{
    Deserialize, Serialize,
    de::{self, MapAccess, Visitor},
};
use zeroize::Zeroizing;

use super::{AcceptedHostKey, dpapi::DpapiCodec};

const TRUST_FILE: &str = "known-hosts.json";
const TRUST_LOCK: &str = "known-hosts.lock";
const CREDENTIALS_DIR: &str = "credentials";
const DPAPI_HEADER: &[u8] = b"DPAPI1";
const MAX_TRUST_BYTES: u64 = 1024 * 1024;
const MAX_CREDENTIAL_BYTES: u64 = 1024 * 1024;

#[derive(Clone)]
pub struct IdentityStore(Arc<PathBuf>);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrustedHost {
    pub endpoint: String,
    pub key: AcceptedHostKey,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    algorithm: String,
    fingerprint: String,
}

struct Pins(BTreeMap<String, Pin>);

impl<'de> Deserialize<'de> for Pins {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DistinctEndpoints;
        impl<'de> Visitor<'de> for DistinctEndpoints {
            type Value = Pins;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("each SSH endpoint exactly once")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Pins, M::Error> {
                let mut pins = BTreeMap::new();
                while let Some((endpoint, key)) = map.next_entry::<String, Pin>()? {
                    if pins.insert(endpoint, key).is_some() {
                        return Err(de::Error::custom("duplicate SSH endpoint"));
                    }
                }
                Ok(Pins(pins))
            }
        }
        deserializer.deserialize_map(DistinctEndpoints)
    }
}

impl IdentityStore {
    /// Callers supply the same isolated directory used for the native asset book.
    /// Opening the store does not create files or touch the existing desktop client's data.
    pub fn new(directory: PathBuf) -> Result<Self, String> {
        if !directory.is_absolute() {
            return Err("原生认证配置必须位于本机绝对路径。".into());
        }
        verify_directory(&directory)?;
        Ok(Self(Arc::new(directory)))
    }

    /// Reuse core's asset transaction for password, passphrase and managed-key writes.
    /// Authentication deliberately uses its strict reader below.
    pub fn secret_store_for_asset_edit(&self) -> Result<SecretStore, String> {
        let directory = self.credential_directory()?;
        Ok(SecretStore::new(directory, Box::new(DpapiCodec)))
    }

    pub fn credential_exists(&self, id: &str) -> Result<bool, String> {
        Ok(self.read_protected(id)?.is_some())
    }

    pub(crate) fn read_protected(&self, id: &str) -> Result<Option<Zeroizing<String>>, String> {
        let path = self.credential_directory()?.join(credential_name(id)?);
        read_dpapi_credential(&path, MAX_CREDENTIAL_BYTES)
    }

    fn credential_directory(&self) -> Result<PathBuf, String> {
        let directory = self.0.join(CREDENTIALS_DIR);
        verify_directory(&directory)?;
        Ok(directory)
    }

    pub fn trusted_hosts(&self) -> Result<Vec<TrustedHost>, String> {
        Ok(self
            .read_pins()?
            .into_iter()
            .map(|(endpoint, pin)| TrustedHost {
                endpoint,
                key: pin.into_key(),
            })
            .collect())
    }

    pub fn forget_host(&self, endpoint: &str, expected_fingerprint: &str) -> Result<bool, String> {
        self.mutate_pins(|pins| {
            let Some(current) = pins.get(endpoint) else {
                return Ok((false, false));
            };
            if current.fingerprint != expected_fingerprint {
                return Err("保存的主机身份已改变，请刷新后重试。".into());
            }
            pins.remove(endpoint);
            Ok((true, true))
        })
    }

    pub(crate) fn find_host(&self, endpoint: &str) -> Result<Option<AcceptedHostKey>, String> {
        Ok(self.read_pins()?.remove(endpoint).map(Pin::into_key))
    }

    pub(crate) fn verify_host(
        &self,
        endpoint: &str,
        key: &AcceptedHostKey,
        remember: bool,
    ) -> Result<(), String> {
        if remember {
            self.mutate_pins(|pins| match pins.get(endpoint) {
                Some(pin) if pin.matches(key) => Ok(((), false)),
                Some(_) => Err("该地址已有不同的可信 SSH 主机密钥，连接已阻止。".into()),
                None => {
                    pins.insert(
                        endpoint.to_owned(),
                        Pin {
                            algorithm: key.algorithm.clone(),
                            fingerprint: key.fingerprint.clone(),
                        },
                    );
                    Ok(((), true))
                }
            })
        } else {
            let current = self.find_host(endpoint)?;
            if current.as_ref().is_some_and(|current| current != key) {
                return Err("该地址已有不同的可信 SSH 主机密钥，连接已阻止。".into());
            }
            Ok(())
        }
    }

    fn read_pins(&self) -> Result<BTreeMap<String, Pin>, String> {
        verify_directory(&self.0)?;
        let Some(bytes) = read_bounded(&self.0.join(TRUST_FILE), MAX_TRUST_BYTES)? else {
            return Ok(BTreeMap::new());
        };
        let Pins(pins) = serde_json::from_slice(&bytes)
            .map_err(|_| "本机 SSH 主机信任记录无法解析，已阻止连接并保留原文件。")?;
        if pins
            .iter()
            .any(|(endpoint, pin)| !valid_endpoint(endpoint) || !pin.valid())
        {
            return Err("本机 SSH 主机信任记录无效，已阻止连接并保留原文件。".into());
        }
        Ok(pins)
    }

    fn mutate_pins<T>(
        &self,
        action: impl FnOnce(&mut BTreeMap<String, Pin>) -> Result<(T, bool), String>,
    ) -> Result<T, String> {
        verify_directory(&self.0)?;
        fs::create_dir_all(&*self.0).map_err(|_| "无法创建原生认证配置目录。")?;
        verify_directory(&self.0)?;
        let lock_path = self.0.join(TRUST_LOCK);
        verify_entry(&lock_path, false)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)
            .map_err(|_| "无法打开 SSH 主机信任记录锁。")?;
        lock.try_lock()
            .map_err(|_| "SSH 主机信任记录正在使用，请重试。")?;
        let mut pins = self.read_pins()?;
        let (result, changed) = action(&mut pins)?;
        if changed {
            let bytes =
                serde_json::to_vec_pretty(&pins).map_err(|_| "无法生成 SSH 主机信任记录。")?;
            if bytes.len() as u64 > MAX_TRUST_BYTES {
                return Err("SSH 主机信任记录超过存储上限。".into());
            }
            write_atomic(self.0.join(TRUST_FILE), &bytes)
                .map_err(|_| "无法保存 SSH 主机信任记录，已保留原文件。")?;
        }
        Ok(result)
    }
}

impl Pin {
    fn valid(&self) -> bool {
        !self.algorithm.is_empty()
            && self.algorithm.len() <= 96
            && self.algorithm.bytes().all(|c| c.is_ascii_graphic())
            && self
                .fingerprint
                .strip_prefix("SHA256:")
                .is_some_and(|value| {
                    value.len() == 43
                        && value
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/'))
                })
    }

    fn matches(&self, key: &AcceptedHostKey) -> bool {
        self.algorithm == key.algorithm && self.fingerprint == key.fingerprint
    }

    fn into_key(self) -> AcceptedHostKey {
        AcceptedHostKey {
            algorithm: self.algorithm,
            fingerprint: self.fingerprint,
        }
    }
}

fn valid_endpoint(value: &str) -> bool {
    if let Ok(address) = value.parse::<std::net::SocketAddr>() {
        return address.port() != 0;
    }
    value.rsplit_once(':').is_some_and(|(host, port)| {
        port.parse::<u16>()
            .ok()
            .and_then(|port| super::endpoint(host, port).ok())
            .as_deref()
            == Some(value)
    })
}

fn credential_name(id: &str) -> Result<String, String> {
    let (asset, kind) = id.split_once(':').ok_or("凭据引用格式无效。")?;
    if asset.is_empty()
        || asset.len() > 128
        || !asset
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        || !matches!(kind, "password" | "passphrase" | "private_key")
    {
        return Err("凭据引用格式无效。".into());
    }
    Ok(format!("{asset}{kind}.cred"))
}

pub(crate) fn read_dpapi_credential(
    path: &Path,
    limit: u64,
) -> Result<Option<Zeroizing<String>>, String> {
    let Some(raw) = read_bounded(path, limit)? else {
        return Ok(None);
    };
    // Core's read() can import legacy XOR files. Decrypt only the exact DPAPI
    // bytes checked here, since native stores never use the legacy format.
    let encrypted = raw
        .strip_prefix(DPAPI_HEADER)
        .filter(|bytes| !bytes.is_empty())
        .ok_or("原生凭据损坏或不是 DPAPI 格式。原文件已保留。")?;
    let decoded = DpapiCodec.decrypt(encrypted)?;
    let clear = match String::from_utf8(decoded) {
        Ok(value) => Zeroizing::new(value),
        Err(error) => {
            let _discard = Zeroizing::new(error.into_bytes());
            return Err("本机凭据编码无效。".into());
        }
    };
    if clear.trim().is_empty() {
        return Err("本机凭据为空。".into());
    }
    Ok(Some(clear))
}

pub(crate) fn read_bounded(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, String> {
    if !verify_entry(path, false)? {
        return Ok(None);
    }
    let file = fs::File::open(path).map_err(|_| "无法打开原生认证配置文件。")?;
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "无法读取原生认证配置文件。")?;
    if bytes.len() as u64 > limit {
        return Err("原生认证配置文件超过大小上限。".into());
    }
    Ok(Some(bytes))
}

pub(crate) fn verify_directory(directory: &Path) -> Result<(), String> {
    if directory
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err("原生认证配置目录包含父路径组件。".into());
    }
    for path in directory.ancestors() {
        verify_entry(path, true)?;
    }
    Ok(())
}

pub(crate) fn verify_entry(path: &Path, directory: bool) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata)
            if !is_link(&metadata)
                && ((directory && metadata.is_dir()) || (!directory && metadata.is_file())) =>
        {
            Ok(true)
        }
        Ok(_) => Err("原生认证配置路径指向链接或类型无效。".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err("无法检查原生认证配置路径。".into()),
    }
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.is_symlink()
    }
}

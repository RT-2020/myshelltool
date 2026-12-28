//! Authentication options and the native profile's SSH identity store.

pub mod asset_secrets;
mod dpapi;
mod identity;
#[allow(unused_imports)]
pub(crate) use dpapi::DpapiCodec;
#[cfg(any(feature = "mcp", all(feature = "gateway", windows)))]
pub(crate) use identity::read_bounded;
pub use identity::{IdentityStore, ServiceCredential, TrustedHost};
#[cfg(any(feature = "mcp", all(feature = "gateway", windows)))]
pub(crate) use identity::{read_dpapi_credential, verify_directory, verify_entry};

use std::{net::IpAddr, path::PathBuf};

use zeroize::Zeroize;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthMethod {
    Password,
    PrivateKey,
    KeyboardInteractive,
    Agent,
}

pub struct Authentication {
    pub method: AuthMethod,
    pub password: Option<SecretSource>,
    pub private_key: Option<PrivateKeySource>,
    pub passphrase: Option<SecretSource>,
    pub keyboard_fallback: bool,
}

impl Authentication {
    pub fn password(password: SecretSource) -> Self {
        Self {
            method: AuthMethod::Password,
            password: Some(password),
            private_key: None,
            passphrase: None,
            keyboard_fallback: false,
        }
    }
}

pub enum SecretSource {
    Memory(String),
    Stored(String),
}

impl Drop for SecretSource {
    fn drop(&mut self) {
        if let Self::Memory(secret) = self {
            secret.zeroize();
        }
    }
}

pub enum PrivateKeySource {
    File(PathBuf),
    Stored(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostKeyDecision {
    Reject,
    TrustOnce,
    Remember,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcceptedHostKey {
    pub algorithm: String,
    pub fingerprint: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyboardPrompt {
    pub text: String,
    pub echo: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyboardChallenge {
    pub name: String,
    pub instructions: String,
    pub prompts: Vec<KeyboardPrompt>,
}

pub(crate) fn endpoint(host: &str, port: u16) -> Result<String, &'static str> {
    if host.is_empty() || port == 0 || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("SSH 主机或端口无效。");
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => Ok(format!("{address}:{port}")),
        Ok(IpAddr::V6(address)) => Ok(format!("[{address}]:{port}")),
        Err(_) if !host.contains([':', '/', '\\', '@', '[', ']']) => {
            Ok(format!("{}:{port}", host.to_ascii_lowercase()))
        }
        Err(_) => Err("SSH 主机地址无效。"),
    }
}

use std::{net::IpAddr, path::PathBuf};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{App, AppContext, Context, Entity, Subscription, Window};
use myshelltool_core::ConnectionAsset;
use myshelltool_desktop::auth::{AuthMethod, Authentication, PrivateKeySource, SecretSource};

use super::Workbench;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) username: String,
}

pub(super) struct SearchMatch {
    pub(super) label: String,
    pub(super) target: Target,
    pub(super) asset: Option<String>,
}

impl Target {
    pub(super) fn from_asset(asset: &ConnectionAsset) -> Self {
        Self {
            host: asset.host.clone(),
            port: asset.port,
            username: asset.username.clone(),
        }
    }

    pub(super) fn endpoint(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub(super) fn title(&self) -> String {
        format!("{}@{}", self.username, self.endpoint())
    }

    pub(super) fn parse_quick(value: &str) -> Result<Self, &'static str> {
        const FORMAT: &str = "请输入 ssh user@host[:port]。";
        let mut words = value.split_whitespace();
        if words.next() != Some("ssh") {
            return Err(FORMAT);
        }
        let target = words.next().ok_or(FORMAT)?;
        if words.next().is_some() {
            return Err(FORMAT);
        }
        let (username, address) = target.split_once('@').ok_or(FORMAT)?;
        let (host, port) = if let Some(address) = address.strip_prefix('[') {
            let (host, suffix) = address.split_once(']').ok_or(FORMAT)?;
            if host.parse::<std::net::Ipv6Addr>().is_err() {
                return Err(FORMAT);
            }
            let port = if suffix.is_empty() {
                "22"
            } else {
                suffix.strip_prefix(':').ok_or(FORMAT)?
            };
            (host, port)
        } else {
            address.split_once(':').unwrap_or((address, "22"))
        };
        Self::validate(host, port, username)
    }

    pub(super) fn validate(
        raw_host: &str,
        port: &str,
        username: &str,
    ) -> Result<Self, &'static str> {
        let raw_host = raw_host.trim();
        let host = raw_host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .filter(|host| host.parse::<std::net::Ipv6Addr>().is_ok())
            .unwrap_or(raw_host);
        if host.is_empty()
            || host.chars().any(|c| c.is_whitespace() || c.is_control())
            || (host.parse::<IpAddr>().is_err() && host.contains([':', '/', '\\', '@', '[', ']']))
        {
            return Err("请输入有效的主机名或 IP 地址。端口应填写在单独一栏。");
        }
        let port = port
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or("端口应在 1 到 65535 之间。")?;
        if username.is_empty() || username.chars().any(char::is_control) {
            return Err("请输入 SSH 用户名。");
        }
        Ok(Self {
            host: host.into(),
            port,
            username: username.into(),
        })
    }
}

pub(super) struct ConnectionForm {
    pub(super) host: Entity<InputState>,
    pub(super) port: Entity<InputState>,
    pub(super) username: Entity<InputState>,
    pub(super) password: Entity<InputState>,
    pub(super) private_key: Entity<InputState>,
    pub(super) passphrase: Entity<InputState>,
    pub(super) method: AuthMethod,
    pub(super) asset: Option<ConnectionAsset>,
    _submit: Subscription,
}

pub(super) const MISSING_PASSWORD: &str = "请输入 SSH 密码，或选择带已保存凭据的资产。";
pub(super) const MISSING_PRIVATE_KEY: &str = "请选择本机私钥，或复制已保存的私钥资产。";

impl ConnectionForm {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workbench>) -> Self {
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let submit = cx.subscribe_in(&password, window, |view, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                view.connect(window, cx);
            }
        });
        Self {
            host: cx.new(|cx| InputState::new(window, cx).placeholder("主机名或 IP")),
            port: cx.new(|cx| InputState::new(window, cx).default_value("22")),
            username: cx.new(|cx| InputState::new(window, cx)),
            password,
            private_key: cx.new(|cx| InputState::new(window, cx).placeholder("本机私钥绝对路径")),
            passphrase: cx.new(|cx| InputState::new(window, cx).masked(true)),
            method: AuthMethod::Password,
            asset: None,
            _submit: submit,
        }
    }

    pub(super) fn target(&self, cx: &App) -> Result<Target, &'static str> {
        Target::validate(
            &self.host.read(cx).value(),
            &self.port.read(cx).value(),
            &self.username.read(cx).value(),
        )
    }

    pub(super) fn fill(&mut self, target: &Target, window: &mut Window, cx: &mut App) {
        self.host.update(cx, |state, cx| {
            state.set_value(target.host.clone(), window, cx)
        });
        self.port.update(cx, |state, cx| {
            state.set_value(target.port.to_string(), window, cx)
        });
        self.username.update(cx, |state, cx| {
            state.set_value(target.username.clone(), window, cx)
        });
        self.asset = None;
        self.method = AuthMethod::Password;
        self.private_key
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.clear_secrets(window, cx);
    }

    pub(super) fn configure_asset(
        &mut self,
        asset: ConnectionAsset,
        window: &mut Window,
        cx: &mut App,
    ) {
        use myshelltool_core::AuthMethod as AssetAuth;

        self.method = match asset.auth_method {
            AssetAuth::Password => AuthMethod::Password,
            AssetAuth::PrivateKey => AuthMethod::PrivateKey,
            AssetAuth::Agent => AuthMethod::Agent,
            AssetAuth::Token => AuthMethod::Password,
        };
        let path = asset
            .private_key_path
            .as_deref()
            .unwrap_or_default()
            .to_owned();
        self.private_key
            .update(cx, |state, cx| state.set_value(path, window, cx));
        self.asset = Some(asset);
    }

    pub(super) fn matching_asset(&self, target: &Target) -> Option<&ConnectionAsset> {
        self.asset
            .as_ref()
            .filter(|asset| Target::from_asset(asset) == *target)
    }

    pub(super) fn authentication(
        &self,
        target: &Target,
        cx: &App,
    ) -> Result<Authentication, &'static str> {
        let asset = self.matching_asset(target);
        if asset.is_some_and(|asset| asset.auth_method == myshelltool_core::AuthMethod::Token) {
            return Err("该旧资产使用原生客户端不支持的认证类型。请先编辑资产的认证方式。");
        }
        let password = if self.method == AuthMethod::Password {
            self.get_secret(
                &self.password,
                asset.and_then(|asset| asset.credential_id.as_deref()),
                cx,
            )
            .ok_or(MISSING_PASSWORD)?
            .into()
        } else {
            None
        };
        let private_key = if self.method == AuthMethod::PrivateKey {
            let path_value = self.private_key.read(cx).value();
            let path = path_value.trim();
            if path.is_empty() {
                asset
                    .and_then(|asset| asset.private_key_credential_id.as_ref())
                    .cloned()
                    .map(PrivateKeySource::Stored)
                    .ok_or(MISSING_PRIVATE_KEY)?
                    .into()
            } else {
                let file = PathBuf::from(path);
                if !file.is_absolute() {
                    return Err("请输入本机私钥文件的绝对路径。");
                }
                Some(PrivateKeySource::File(file))
            }
        } else {
            None
        };
        let passphrase = (self.method == AuthMethod::PrivateKey)
            .then(|| {
                self.get_secret(
                    &self.passphrase,
                    asset.and_then(|asset| asset.passphrase_credential_id.as_deref()),
                    cx,
                )
            })
            .flatten();
        Ok(Authentication {
            method: self.method,
            password,
            private_key,
            passphrase,
            keyboard_fallback: false,
        })
    }

    fn get_secret(
        &self,
        field: &Entity<InputState>,
        stored: Option<&str>,
        cx: &App,
    ) -> Option<SecretSource> {
        let contents = field.read(cx).text();
        if contents.len() == 0 {
            stored.map(|id| SecretSource::Stored(id.to_string()))
        } else {
            Some(SecretSource::Memory(contents.to_string()))
        }
    }

    pub(super) fn clear_secrets(&self, window: &mut Window, cx: &mut App) {
        self.password
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.passphrase
            .update(cx, |state, cx| state.set_value("", window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::Target;

    #[test]
    fn quick_connect_defaults_to_port_22_and_accepts_bracketed_ipv6() {
        let default = Target::parse_quick("ssh user@example.test").unwrap();
        assert_eq!(default.title(), "user@example.test:22");
        let ipv6 = Target::parse_quick("ssh user@[::1]:2222").unwrap();
        assert_eq!(ipv6.host, "::1");
        assert_eq!(ipv6.title(), "user@[::1]:2222");
    }

    #[test]
    fn quick_connect_rejects_ambiguous_targets_and_command_arguments() {
        for invalid in [
            "ssh user@::1",
            "ssh user@host:0",
            "ssh user@[example.test]",
            "ssh user@host echo text",
            "ssh user@other@host",
        ] {
            assert!(Target::parse_quick(invalid).is_err(), "accepted {invalid}");
        }
    }
}

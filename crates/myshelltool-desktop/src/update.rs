//! The native Windows installer feed has a separate signing identity from Tauri.

mod protocol;
mod transfer;
#[cfg(all(windows, target_arch = "x86_64"))]
mod windows;

#[cfg(test)]
mod tests;

use std::{fmt, sync::Arc};

pub use protocol::Release;
pub use transfer::StagedInstaller;

use protocol::{Channel, parse_stable_version};
use transfer::Transport;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

const MANIFEST: Option<&str> = option_env!("MYSHELLTOOL_NATIVE_UPDATE_MANIFEST");
const PUBLIC_KEY: Option<&str> = option_env!("MYSHELLTOOL_NATIVE_UPDATE_PUBLIC_KEY");
const BUILD_NOTES: Option<&str> = option_env!("MYSHELLTOOL_NATIVE_BUILD_NOTES");
const EMBEDDED_NOTES: &str = include_str!("update/本地更新日志.md");
const MAX_NOTES: usize = 48 * 1024;

pub fn build_notes() -> Option<&'static str> {
    BUILD_NOTES
        .map(str::trim)
        .filter(|notes| !notes.is_empty() && protocol::valid_notes(notes))
        .or_else(|| {
            (APP_VERSION == "1.0.11").then(|| EMBEDDED_NOTES.trim_start_matches("## ").trim_end())
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallationStatus {
    Managed,
    Portable,
    RegistrationMismatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    Isolated,
    Platform,
    Portable,
    InstallRegistration,
    MissingConfiguration,
    InvalidConfiguration,
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Isolated => "隔离测试禁止访问在线更新服务。",
            Self::Platform => "在线更新只支持原生 Windows x64 安装版。",
            Self::Portable => "便携版请从发布页下载新版，解压后运行。",
            Self::InstallRegistration => {
                "原生安装登记与当前程序不一致。请通过发行者修复安装登记后再检查更新。"
            }
            Self::MissingConfiguration => "发行者尚未为此构建配置独立的原生发布地址和验签公钥。",
            Self::InvalidConfiguration => "原生更新发布地址或验签公钥配置无效，已停用在线更新。",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateError {
    Network,
    Timeout,
    Http,
    TooLarge,
    Format,
    Signature,
    Identity,
    Version,
    Downgrade,
    Digest,
    Storage,
    Installer,
    Launch,
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Network => "无法连接已配置的原生更新渠道。",
            Self::Timeout => "原生更新请求超过时间限制。",
            Self::Http => "原生更新服务未返回有效响应。更新渠道不允许重定向。",
            Self::TooLarge => "更新清单或安装包超过允许的大小。",
            Self::Format => "更新清单格式不符合原生发布契约。",
            Self::Signature => "原生发布签名无法验证。",
            Self::Identity => "此发布不属于当前原生应用、平台或安装渠道。",
            Self::Version => "原生发布版本号无效。",
            Self::Downgrade => "更新渠道报告的版本低于当前安装版本，已拒绝。",
            Self::Digest => "下载文件的长度或 SHA-256 与签名清单不一致。",
            Self::Storage => "无法在独立临时目录保存或重新读取安装包。",
            Self::Installer => "无法核对下载文件的原生安装器身份或版本。",
            Self::Launch => "无法安全启动原生安装程序。",
        })
    }
}

impl std::error::Error for UpdateError {}

#[derive(Clone)]
pub struct UpdateService {
    channel: Channel,
    installed: semver::Version,
    transport: Arc<dyn Transport>,
}

pub enum CheckResult {
    Current,
    Available(Release),
}

impl UpdateService {
    pub fn from_build(installed_native: bool, isolated: bool) -> Result<Self, Unavailable> {
        let installation = if installed_native {
            InstallationStatus::Managed
        } else {
            InstallationStatus::Portable
        };
        Self::for_installation(installation, isolated)
    }

    pub(crate) fn for_installation(
        installation: InstallationStatus,
        isolated: bool,
    ) -> Result<Self, Unavailable> {
        let (manifest, public_key) = configured_channel(
            installation,
            isolated,
            cfg!(all(windows, target_arch = "x86_64")),
            MANIFEST,
            PUBLIC_KEY,
        )?;
        let channel =
            Channel::new(manifest, public_key).map_err(|_| Unavailable::InvalidConfiguration)?;
        let installed =
            parse_stable_version(APP_VERSION).map_err(|_| Unavailable::InvalidConfiguration)?;
        let transport =
            transfer::HttpTransport::new().map_err(|_| Unavailable::InvalidConfiguration)?;
        Ok(Self {
            channel,
            installed,
            transport: Arc::new(transport),
        })
    }

    pub async fn check(&self) -> Result<CheckResult, UpdateError> {
        let manifest = transfer::get_manifest(
            self.transport.as_ref(),
            self.channel.endpoint(),
            self.channel.github_repo(),
        )
        .await?;
        let release = self.channel.verify(&manifest)?;
        match release.version().cmp(&self.installed) {
            std::cmp::Ordering::Less => Err(UpdateError::Downgrade),
            std::cmp::Ordering::Equal => Ok(CheckResult::Current),
            std::cmp::Ordering::Greater => Ok(CheckResult::Available(release)),
        }
    }

    pub async fn download(
        &self,
        release: Release,
        progress: impl Fn(u64, u64) + Send,
    ) -> Result<StagedInstaller, UpdateError> {
        self.check_download(&release)?;
        transfer::stage(
            self.transport.as_ref(),
            release,
            progress,
            inspect_platform_installer,
        )
        .await
    }

    fn check_download(&self, release: &Release) -> Result<(), UpdateError> {
        if !self.channel.issued(release) {
            return Err(UpdateError::Identity);
        }
        if release.version() <= &self.installed {
            return Err(UpdateError::Downgrade);
        }
        Ok(())
    }
}

fn configured_channel<'a>(
    installation: InstallationStatus,
    isolated: bool,
    supported: bool,
    manifest: Option<&'a str>,
    key: Option<&'a str>,
) -> Result<(&'a str, &'a str), Unavailable> {
    if isolated {
        return Err(Unavailable::Isolated);
    }
    if !supported {
        return Err(Unavailable::Platform);
    }
    match (
        manifest.filter(|value| !value.is_empty()),
        key.filter(|value| !value.is_empty()),
    ) {
        (Some(manifest), Some(key)) => match installation {
            InstallationStatus::Managed => Ok((manifest, key)),
            InstallationStatus::Portable => Err(Unavailable::Portable),
            InstallationStatus::RegistrationMismatch => Err(Unavailable::InstallRegistration),
        },
        (None, None) => Err(Unavailable::MissingConfiguration),
        _ => Err(Unavailable::InvalidConfiguration),
    }
}

fn inspect_platform_installer(
    path: &std::path::Path,
    version: &semver::Version,
) -> Result<(), UpdateError> {
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        windows::inspect(path, version)
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        let _ = (path, version);
        Err(UpdateError::Installer)
    }
}

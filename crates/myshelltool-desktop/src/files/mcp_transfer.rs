//! A GUI-selected, reviewed transfer without replacement or arbitrary addressing.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::{
    EntryKind, FileClient, FileError, TransferControl, join_local_path, join_remote_path,
    local::{local_destination, path_text},
    other,
    remote_overwrite::{DirectoryIdentity, confirm_directory, directory_identity},
    stat_local,
    tree::{LocalDirectoryIdentity, local_directory_identity},
};

pub(crate) const MAX_BYTES: usize = crate::mcp::MAX_TRANSFER_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Upload,
    Download,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pair {
    pub direction: Direction,
    pub local: PathBuf,
    pub remote: String,
    pub connection: u64,
    pub local_generation: u64,
    pub remote_generation: u64,
}

#[derive(Clone)]
pub struct Plan {
    pub pair: Pair,
    pub client: FileClient,
    pub digest: [u8; 32],
    pub bytes: u64,
    pub local_canonical: PathBuf,
    local_root: LocalDirectoryIdentity,
    remote_root: DirectoryIdentity,
}

impl Pair {
    pub fn local_text(&self) -> &str {
        self.local.to_str().unwrap_or_default()
    }

    pub fn name(&self) -> &str {
        self.remote.rsplit('/').next().unwrap_or_default()
    }

    pub fn checked(&self) -> bool {
        let local_ok = self.local.is_absolute()
            && !self.local_text().starts_with("\\\\")
            && self.local.components().all(|part| match part {
                std::path::Component::Normal(part) => {
                    part.to_str().is_some_and(safe_local_component)
                }
                std::path::Component::ParentDir | std::path::Component::CurDir => false,
                _ => true,
            });
        local_ok
            && crate::mcp::shareable_path(&self.remote)
            && super::remote_overwrite::protect_upload_target(&self.remote).is_ok()
            && self
                .remote
                .split('/')
                .filter(|name| !name.is_empty())
                .all(safe_local_component)
            && !self
                .remote
                .split('/')
                .nth(1)
                .is_some_and(|name| matches!(name, "var" | "root" | "opt" | "srv"))
            && self.local.file_name().and_then(|value| value.to_str()) == Some(self.name())
            && matches!(
                Path::new(self.name())
                    .extension()
                    .and_then(|value| value.to_str())
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
                Some("txt" | "md" | "csv" | "tsv" | "json" | "yaml" | "yml" | "log")
            )
    }

    pub async fn prepare(
        self,
        client: FileClient,
        cancel: CancellationToken,
    ) -> Result<Arc<Plan>, FileError> {
        if !self.checked() {
            return Err(rejected());
        }
        let control = TransferControl {
            cancel,
            ..Default::default()
        };
        let pair = self;
        let (remote_parent, _) = pair.remote.rsplit_once('/').ok_or_else(rejected)?;
        let local_canonical = client
            .transfer_step(&control, local_destination(&pair.local))
            .await?;
        if path_text(&local_canonical)? != pair.local_text()
            || client.canonicalize(remote_parent).await? != remote_parent
        {
            return Err(rejected());
        }
        let local_root =
            local_directory_identity(local_canonical.parent().ok_or_else(rejected)?).await?;
        let connection = client.connection().await?;
        let remote_root = client
            .using_sftp(
                &connection,
                directory_identity(&connection.session, remote_parent),
            )
            .await?;
        let local_entry = client
            .transfer_step(&control, stat_local(&local_canonical))
            .await?;
        let remote_entry = client
            .transfer_step(&control, client.stat(&pair.remote))
            .await?;
        let (source, occupied) = match pair.direction {
            Direction::Upload => (local_entry, remote_entry),
            Direction::Download => (remote_entry, local_entry),
        };
        if occupied.is_some() {
            return Err(FileError::Conflict);
        }
        let source = source
            .filter(|source| source.kind == EntryKind::File && source.size <= MAX_BYTES as u64)
            .ok_or_else(rejected)?;
        if pair.direction == Direction::Download
            && !source.permissions.is_some_and(|mode| mode & 0o7111 == 0)
        {
            return Err(rejected());
        }
        #[cfg(unix)]
        if pair.direction == Direction::Upload {
            use std::os::unix::fs::PermissionsExt;
            let attrs = tokio::fs::symlink_metadata(&local_canonical)
                .await
                .map_err(|_| rejected())?;
            if attrs.permissions().mode() & 0o7111 != 0 {
                return Err(rejected());
            }
        }
        let bytes = match pair.direction {
            Direction::Upload => {
                client
                    .transfer_step(&control, super::read_local(&local_canonical, MAX_BYTES))
                    .await?
            }
            Direction::Download => {
                client
                    .transfer_step(&control, client.read_file(&pair.remote, MAX_BYTES))
                    .await?
            }
        };
        let bytes = Zeroizing::new(bytes);
        let text = std::str::from_utf8(&bytes).map_err(|_| rejected())?;
        if bytes.len() as u64 != source.size || !safe_text(text) {
            return Err(rejected());
        }
        let digest = Sha256::digest(bytes.as_slice()).into();
        client.check_transfer(&control)?;
        Ok(Arc::new(Plan {
            pair,
            client,
            digest,
            bytes: bytes.len() as u64,
            local_canonical,
            local_root,
            remote_root,
        }))
    }
}

impl Plan {
    pub fn sha256(&self) -> String {
        self.digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub async fn execute(&self, control: TransferControl) -> Result<u64, FileError> {
        self.client.check_transfer(&control)?;
        if local_destination(&self.pair.local).await? != self.local_canonical
            || local_directory_identity(self.local_canonical.parent().ok_or_else(rejected)?).await?
                != self.local_root
        {
            return Err(FileError::Conflict);
        }
        let connection = self.client.connection().await?;
        self.client
            .using_sftp(
                &connection,
                confirm_directory(&connection.session, &self.remote_root),
            )
            .await?;
        self.client.check_transfer(&control)?;
        match self.pair.direction {
            Direction::Upload => self.client.upload_reviewed(self, control).await,
            Direction::Download => self.client.download_reviewed(self, control).await,
        }
    }
}

pub(crate) fn upload_target(root: &str, name: &str) -> Option<String> {
    join_remote_path(root, name).ok()
}
pub(crate) fn download_target(root: &Path, name: &str) -> Option<PathBuf> {
    join_local_path(root, name).ok()
}

fn safe_local_component(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    !value.starts_with('.')
        && !value.contains(':')
        && !value.chars().any(crate::mcp::unsafe_display_char)
        && !matches!(
            lower.as_str(),
            "windows"
                | "program files"
                | "program files (x86)"
                | "programdata"
                | "appdata"
                | "system volume information"
                | "windows.old"
                | "recovery"
                | "$recycle.bin"
                | "etc"
                | "proc"
                | "sys"
                | "dev"
                | "boot"
                | "run"
                | "root"
        )
        && myshelltool_core::redact_output(value) == value
        && !myshelltool_core::mcp_file_policy::is_sensitive_remote_path(&lower)
        && !lower.split(['.', '-', '_', ' ']).any(|word| {
            matches!(
                word,
                "password"
                    | "passwords"
                    | "passphrase"
                    | "credential"
                    | "credentials"
                    | "secret"
                    | "secrets"
                    | "token"
                    | "tokens"
            )
        })
}

fn safe_text(text: &str) -> bool {
    !text
        .trim_start_matches(['\u{feff}', ' ', '\r', '\n', '\t'])
        .starts_with("#!")
        && crate::mcp::shareable_transfer_text(text)
}

fn rejected() -> FileError {
    other("仅允许用户选择的安全目录与不超过 128 KiB 的普通非敏感文本文件。")
}

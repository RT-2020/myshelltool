mod capacity;
mod reading;
mod streaming;
#[cfg(test)]
mod tests;

use std::path::{Component, Path, PathBuf};

use super::{
    FileClient, FileError, SftpConnection, local::local_destination, other, remote_destination,
};

pub(crate) use capacity::{Capacity, CapacityIssue};
pub(crate) use reading::{
    DirectoryCursor, RecyclePlan, TextRevision, create_workspace, list_page, read_page, search,
};
pub(crate) use streaming::{
    StageEvent, TransferError, TransferPlan, TransferRequest, path_identity,
};

pub(crate) fn valid_remote(path: &str) -> bool {
    let mut checked = String::with_capacity(path.len());
    for ch in path.chars() {
        let point = ch as u32;
        if (0xe000..=0xe07f).contains(&point) {
            let decoded = char::from_u32(point - 0xe000).unwrap_or('\0');
            if matches!(decoded, '/' | '\\') {
                return false;
            }
            checked.push(decoded);
        } else {
            checked.push(ch);
        }
    }
    path.len() <= 4096
        && checked.starts_with('/')
        && !checked.contains(['\\', '\u{fffd}'])
        && !checked.chars().any(crate::mcp::unsafe_display_char)
        && (checked == "/" || checked[1..].split('/').all(safe_component))
        && !matches!(
            checked.split('/').nth(1),
            Some("dev" | "proc" | "sys" | "run" | "boot")
        )
        && !myshelltool_core::mcp_file_policy::is_sensitive_remote_path(&checked)
}

async fn checked_remote_target(
    client: &FileClient,
    connection: &SftpConnection,
    path: &str,
) -> Result<String, FileError> {
    if path == "/" || !valid_remote(path) {
        return Err(other("远端路径不允许共享。"));
    }
    let resolved = client
        .using_sftp(connection, remote_destination(&connection.session, path))
        .await?;
    if resolved != path || !valid_remote(&resolved) {
        return Err(FileError::Conflict);
    }
    Ok(resolved)
}

fn safe_component(component: &str) -> bool {
    let lower = component.to_ascii_lowercase();
    !matches!(component, "" | "." | "..")
        && !component.chars().any(crate::mcp::unsafe_display_char)
        && myshelltool_core::redact_output(component) == component
        && !matches!(
            lower.as_str(),
            ".ssh"
                | ".gnupg"
                | ".aws"
                | ".azure"
                | ".kube"
                | ".git-credentials"
                | ".netrc"
                | "credentials"
                | "secrets"
                | "credentials.json"
                | "id_rsa"
                | "id_dsa"
                | "id_ecdsa"
                | "id_ed25519"
        )
        && !lower.starts_with(".myshelltool-")
}

async fn checked_local(path: &Path, profile: &Path) -> Result<PathBuf, FileError> {
    fn safe_path(path: &Path) -> bool {
        if !path.is_absolute() {
            return false;
        }
        let mut microsoft = false;
        for part in path.components() {
            match part {
                Component::Normal(name) => {
                    let Some(name) = name.to_str() else {
                        return false;
                    };
                    let lower = name.to_ascii_lowercase();
                    if !safe_component(name)
                        || myshelltool_core::mcp_file_policy::is_sensitive_remote_path(name)
                        || matches!(lower.as_str(), "windows.old" | "recovery")
                        || microsoft && matches!(lower.as_str(), "protect" | "crypto" | "vault")
                    {
                        return false;
                    }
                    microsoft = lower == "microsoft";
                }
                Component::RootDir | Component::Prefix(_) => {}
                _ => return false,
            }
        }
        true
    }
    if !safe_path(path) {
        return Err(other("本机路径不允许共享。"));
    }
    let destination = local_destination(path).await?;
    if !safe_path(&destination) {
        return Err(other("本机规范路径不允许共享。"));
    }
    for parent in path
        .ancestors()
        .skip(1)
        .filter(|parent| parent.file_name().is_some())
    {
        let metadata = tokio::fs::symlink_metadata(parent)
            .await
            .map_err(|error| super::io_error("核对本机目录路径", error))?;
        if super::local::local_kind(&metadata) != super::EntryKind::Directory {
            return Err(FileError::Conflict);
        }
    }
    let profile = tokio::fs::canonicalize(profile)
        .await
        .map_err(|_| other("无法核实本机应用数据目录。"))?;
    if super::transfer_targets::local_targets_overlap(&profile, &destination) {
        return Err(other("本机应用数据目录不允许共享。"));
    }
    Ok(destination)
}

pub(crate) fn hex(digest: [u8; 32]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(64);
    for byte in digest {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn remote_wire_escapes_cannot_bypass_path_policy() {
        for path in [
            "/tmp/../etc/shadow",
            "/tmp/.ssh/id_rsa",
            "/tmp/key.pem",
            "/tmp/x\u{e02f}private",
            "/tmp/a\u{e02e}key",
        ] {
            assert!(!valid_remote(path), "{path}");
        }
        assert!(valid_remote("/tmp/report.\u{e0ff}\u{e06c}\u{e06f}\u{e067}"));
    }
}

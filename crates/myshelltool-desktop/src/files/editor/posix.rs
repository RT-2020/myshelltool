//! OpenSSH POSIX rename using a separate SFTP subsystem on the authenticated SSH connection.

use russh_sftp::{
    client::{Config, RawSftpSession, error::Error as SftpError},
    protocol::{FileAttributes, Packet, StatusCode},
};
use tokio::sync::oneshot;
use tokio_util::sync::DropGuard;

use super::{FileClient, FileError, other, remote_error, same_remote_revision};
use crate::files::{OPERATION_TIMEOUT, SftpRequest, SftpStream};

pub(super) const EXTENSION: &str = "posix-rename@openssh.com";

pub(in crate::files) struct PosixRename {
    raw: RawSftpSession,
    _close: DropGuard,
}

impl PosixRename {
    pub(in crate::files) async fn open(client: &FileClient) -> Result<Self, FileError> {
        client
            .connected(async {
                let (reply, response) = oneshot::channel();
                client
                    .0
                    .open
                    .send(SftpRequest {
                        reply,
                        close: client.0.disconnect.clone(),
                    })
                    .await
                    .map_err(|_| FileError::Disconnected)?;
                let SftpStream { stream, close } =
                    response.await.map_err(|_| FileError::Disconnected)??;
                let close = close.drop_guard();
                let raw = RawSftpSession::new_with_config(
                    stream,
                    Config {
                        request_timeout_secs: OPERATION_TIMEOUT.as_secs() + 5,
                        ..Config::default()
                    },
                );
                let version = raw
                    .init()
                    .await
                    .map_err(|error| remote_error("协商远程原子替换", error))?;
                if version.version != 3
                    || version.extensions.get(EXTENSION).map(String::as_str) != Some("1")
                {
                    return Err(other(
                        "远程服务未协商原子覆盖扩展。未改动原文件，请另存为新文件。",
                    ));
                }
                Ok(Self { raw, _close: close })
            })
            .await
    }

    pub(in crate::files) async fn replace_guarded(
        &self,
        stage: &str,
        destination: &str,
        expected: &FileAttributes,
        before_commit: impl FnOnce() -> Result<(), FileError>,
    ) -> Result<(), FileError> {
        let attrs = match self.raw.lstat(destination).await {
            Ok(reply) => reply.attrs,
            Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
                return Err(FileError::Conflict);
            }
            Err(error) => return Err(remote_error("提交前核对远程文件", error)),
        };
        if !same_remote_revision(&attrs, expected) {
            return Err(FileError::Conflict);
        }
        let data = russh_sftp::ser::to_bytes(&(stage, destination))
            .map_err(|_| other("无法编码远程文件路径。"))?;
        before_commit()?;
        match self.raw.extended(EXTENSION, data.to_vec()).await {
            Ok(Packet::Status(status)) if status.status_code == StatusCode::Ok => Ok(()),
            Ok(Packet::Status(status))
                if !matches!(
                    status.status_code,
                    StatusCode::NoConnection | StatusCode::ConnectionLost
                ) =>
            {
                Err(remote_error(
                    "服务端拒绝原子替换",
                    SftpError::Status(status),
                ))
            }
            _ => Err(FileError::CommitUnconfirmed(
                "未收到远程原子替换回执。目标可能已写入，请刷新目录核对。".into(),
            )),
        }
    }
}

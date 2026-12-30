mod browsing;
mod schema;
mod transfers;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use serde_json::{Map, Value, json};

use crate::files::{FileError, TransferControl};

use super::agent::{Asset, Context};

pub(super) use schema::tools;

type Reply<T> = Result<T, Value>;
type Arguments = Map<String, Value>;

#[derive(Default)]
pub(crate) struct Files {
    transfers: Mutex<HashMap<([u8; 32], String), Arc<transfers::Entry>>>,
    cursors: Arc<Mutex<HashMap<String, browsing::Cursor>>>,
}

impl Files {
    pub(crate) async fn call(&self, ctx: Context, name: &str, mut args: Arguments) -> Reply<Value> {
        let asset_id = string(&mut args, "asset_id", 1024)?;
        let local = matches!(
            name,
            "sftp_upload" | "sftp_download" | "sftp_transfer_status" | "sftp_transfer_cancel"
        );
        let asset = ctx.asset(&asset_id, local)?;
        match name {
            "sftp_upload" | "sftp_download" | "sftp_write_file" => {
                self.transfer(&ctx, asset, name, args).await
            }
            "sftp_transfer_status" | "sftp_transfer_cancel" => {
                self.transfer_status(&ctx, &asset, name, args)
            }
            "sftp_list" | "sftp_read_file" | "file_search" | "disk_usage" | "sftp_recycle"
            | "sftp_remove" => self.browse(&ctx, asset, name, args).await,
            _ => Err(error("unknown_tool", "未找到文件工具。")),
        }
    }
}

fn error(code: &str, message: &str) -> Value {
    json!({"code":code,"message":message})
}

fn invalid(message: &str) -> Value {
    error("invalid_arguments", message)
}

fn current(asset: &Asset) -> Reply<()> {
    asset
        .current()
        .then_some(())
        .ok_or_else(|| error("authorization_changed", "资产授权已失效。"))
}

fn control(asset: &Asset) -> TransferControl {
    let asset = asset.clone();
    TransferControl {
        cancel: asset.cancel().child_token(),
        before_commit: Some(Arc::new(move || asset.current())),
        ..Default::default()
    }
}

fn file_error(error: FileError, phase: &str, write_started: bool) -> Value {
    let (code, status, retryable) = match &error {
        FileError::Conflict => ("target_conflict", "conflict", false),
        FileError::Cancelled => ("cancelled", "cancelled", !write_started),
        FileError::Disconnected => ("connection_lost", "failed", !write_started),
        FileError::CommitUnconfirmed(_) => ("commit_unconfirmed", "unconfirmed", false),
        FileError::Other(_) => ("file_operation_failed", "failed", !write_started),
    };
    json!({"code":code,"phase":phase,"status":status,"write_started":write_started,"retryable":retryable,"message":error.to_string()})
}

fn optional_string(args: &mut Arguments, name: &str, max_bytes: usize) -> Reply<Option<String>> {
    args.remove(name)
        .map(|value| match value {
            Value::String(text)
                if !text.is_empty()
                    && text.len() <= max_bytes
                    && !text.chars().any(super::unsafe_display_char) =>
            {
                Ok(text)
            }
            _ => Err(invalid(&format!("参数 {name} 不是有效文本。"))),
        })
        .transpose()
}

fn string(args: &mut Arguments, name: &str, max_bytes: usize) -> Reply<String> {
    optional_string(args, name, max_bytes)?.ok_or_else(|| invalid(&format!("缺少参数 {name}。")))
}

fn number(args: &mut Arguments, name: &str, default: u64, max: u64) -> Reply<u64> {
    args.remove(name).map_or(Ok(default), |value| {
        value
            .as_u64()
            .filter(|value| *value <= max)
            .ok_or_else(|| invalid(&format!("参数 {name} 超出整数范围。")))
    })
}

fn boolean(args: &mut Arguments, name: &str, default: bool) -> Reply<bool> {
    args.remove(name).map_or(Ok(default), |value| {
        value
            .as_bool()
            .ok_or_else(|| invalid(&format!("参数 {name} 须为布尔值。")))
    })
}

fn no_remaining(args: &Arguments) -> Reply<()> {
    args.is_empty()
        .then_some(())
        .ok_or_else(|| invalid("请求含未受支持的参数。"))
}

fn identifier(args: &mut Arguments, field: &str) -> Reply<Option<String>> {
    optional_string(args, field, 32)?
        .map(|id| {
            (id.len() == 32
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
            .then_some(id)
            .ok_or_else(|| invalid(&format!("参数 {field} 应为 32 位小写十六进制编号。")))
        })
        .transpose()
}

fn intent(args: &mut Arguments) -> Reply<String> {
    let text = string(args, "intent", 512)?;
    if myshelltool_core::redact_output(&text) != text {
        return Err(invalid("意图含无法安全展示的内容。"));
    }
    Ok(text)
}

async fn approval(
    asset: &Asset,
    action: &str,
    manual: bool,
    title: &str,
    detail: &str,
) -> Reply<()> {
    current(asset)?;
    if manual {
        asset.confirm(title, detail).await?;
    }
    current(asset)?;
    asset.audit(action, if manual { "approved" } else { "auto_approved" })
}

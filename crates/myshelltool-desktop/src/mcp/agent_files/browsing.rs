use std::time::{Duration, SystemTime};

use crate::files::{
    EntryKind, FileClient, FileEntry,
    agent::{
        Capacity, DirectoryCursor, RecyclePlan, TextRevision, list_page, read_page, search,
        valid_remote,
    },
};

use super::*;

const CURSOR_TTL: Duration = Duration::from_secs(120);
const MAX_CURSORS: usize = 24;

pub(super) struct Cursor {
    owner: [u8; 32],
    asset: Asset,
    path: String,
    kind: CursorKind,
}

enum CursorKind {
    Directory(DirectoryCursor),
    Text { revision: TextRevision, offset: u64 },
}

impl Files {
    pub(super) async fn browse(
        &self,
        ctx: &Context,
        asset: Asset,
        name: &str,
        mut args: Arguments,
    ) -> Reply<Value> {
        let action = match name {
            "sftp_list" => "sftp_list",
            "sftp_read_file" => "sftp_read_file",
            "disk_usage" => "disk_usage",
            "file_search" => "file_search",
            "sftp_recycle" | "sftp_remove" => "sftp_recycle",
            _ => return Err(invalid("未知文件操作。")),
        };
        let path = if matches!(name, "sftp_list" | "disk_usage") {
            optional_string(&mut args, "path", 4096)?.unwrap_or_else(|| ".".into())
        } else {
            string(&mut args, "path", 4096)?
        };
        if name == "sftp_remove" {
            let mode = optional_string(&mut args, "mode", 16)?;
            let recursive = boolean(&mut args, "recursive", false)?;
            if mode.as_deref() != Some("recycle") || recursive {
                return Err(
                    json!({"code":"permanent_delete_unavailable","message":"旧版永久删除入口需要改用 sftp_recycle，或以 mode=recycle 回收精确路径。","next_action":"调用 sftp_recycle 并在本机确认。"}),
                );
            }
        }
        if !(path == "." && matches!(name, "sftp_list" | "disk_usage")) && !valid_remote(&path) {
            return Err(invalid("远端路径不允许共享。"));
        }
        let input = match action {
            "sftp_list" => Input::Directory {
                limit: number(&mut args, "limit", 100, 100)?.max(1) as usize,
                cursor: identifier(&mut args, "cursor")?,
            },
            "sftp_read_file" => Input::Text {
                offset: number(&mut args, "offset", 0, u64::MAX)?,
                limit: number(&mut args, "maxBytes", 8192, 16_384)?.max(1) as usize,
                cursor: identifier(&mut args, "cursor")?,
            },
            "file_search" => {
                let recursive = boolean(&mut args, "recursive", false)?;
                let depth = number(&mut args, "maxDepth", if recursive { 8 } else { 0 }, 8)? as u8;
                Input::Search {
                    filter: super::super::FileSearch::parse(&mut args).map_err(invalid)?,
                    depth,
                }
            }
            "sftp_recycle" => Input::Recycle {
                intent: args
                    .contains_key("intent")
                    .then(|| intent(&mut args))
                    .transpose()?,
            },
            _ => Input::Capacity,
        };
        no_remaining(&args)?;
        let control = control(&asset);
        let (path, mut client) = if path == "." {
            asset.audit(action, "requested")?;
            let client = asset.files().await?;
            let path = client
                .canonicalize(".")
                .await
                .map_err(|issue| file_error(issue, "resolve", false))?;
            if !valid_remote(&path) {
                return Err(invalid("远端默认目录不允许共享。"));
            }
            (path, Some(client))
        } else {
            (path, None)
        };
        if !matches!(input, Input::Recycle { .. }) {
            approval(
                &asset,
                action,
                ctx.strict(),
                "批准远端文件查询",
                &format!("路径 {path}"),
            )
            .await?;
        }
        let result = match input {
            Input::Directory { limit, cursor } => {
                let directory = match cursor {
                    Some(id) => match self.take_cursor(ctx, &asset, &path, &id)? {
                        CursorKind::Directory(directory) => Some(directory),
                        _ => return Err(cursor_expired()),
                    },
                    None => None,
                };
                let files = connect(&asset, &mut client).await?;
                let (page, next) = list_page(files, &path, directory, limit, &control)
                    .await
                    .map_err(|issue| file_error(issue, "list", false))?;
                current(&asset)?;
                let cursor = next
                    .map(|next| self.store_cursor(ctx, &asset, &path, CursorKind::Directory(next)))
                    .transpose()?;
                let rows: Vec<_> = page.entries.into_iter().map(row).collect();
                Ok(
                    json!({"path":path,"source":"live_sftp","entries":rows,"cursor":cursor,"eof":page.done,"truncated":!page.done,"scannedEntries":page.scanned,"skippedEntries":page.skipped}),
                )
            }
            Input::Text {
                offset,
                limit,
                cursor,
            } => {
                let previous = match cursor {
                    Some(id) => match self.take_cursor(ctx, &asset, &path, &id)? {
                        CursorKind::Text {
                            revision,
                            offset: expected,
                        } if offset == expected => Some(revision),
                        _ => return Err(cursor_expired()),
                    },
                    None if offset == 0 => None,
                    None => return Err(cursor_expired()),
                };
                let files = connect(&asset, &mut client).await?;
                let (page, version) =
                    read_page(&files, &path, previous.as_ref(), offset, limit, &control)
                        .await
                        .map_err(|issue| file_error(issue, "read", false))?;
                current(&asset)?;
                let cursor = page
                    .next_offset
                    .map(|offset| {
                        self.store_cursor(
                            ctx,
                            &asset,
                            &path,
                            CursorKind::Text {
                                revision: version,
                                offset,
                            },
                        )
                    })
                    .transpose()?;
                let mut value = serde_json::to_value(page)
                    .map_err(|_| error("response_unavailable", "无法编码文本页面。"))?;
                value["cursor"] = json!(cursor);
                value["path"] = json!(path);
                Ok(value)
            }
            Input::Search { filter, depth } => {
                let now = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .map_err(|_| error("clock_unavailable", "本机时钟不可用，无法比较修改时间。"))?
                    .as_secs();
                let matcher = filter
                    .name
                    .as_deref()
                    .map(super::super::file_search::compile_glob)
                    .transpose()
                    .map_err(invalid)?;
                let mut missing_mtime = 0;
                let mut missing_size = 0;
                let files = connect(&asset, &mut client).await?;
                let results = search(
                    files,
                    &path,
                    depth,
                    filter.limit,
                    |entry| {
                        if matcher
                            .as_ref()
                            .is_some_and(|name| !name.is_match(&entry.name))
                        {
                            return false;
                        }
                        if let Some(minimum) = filter.min_size_mb {
                            if !entry.size_reported {
                                missing_size += 1;
                                return false;
                            }
                            if entry.size.div_ceil(1024 * 1024) <= minimum {
                                return false;
                            }
                        }
                        if let Some(bound) = filter.mtime_days {
                            let Some(modified) = entry.modified else {
                                missing_mtime += 1;
                                return false;
                            };
                            let days = (i128::from(now) - i128::from(modified)).div_euclid(86_400);
                            if bound < 0 && days >= -i128::from(bound)
                                || bound >= 0 && days <= i128::from(bound)
                            {
                                return false;
                            }
                        }
                        true
                    },
                    &control,
                )
                .await
                .map_err(|issue| file_error(issue, "search", false))?;
                let rows: Vec<_> = results.entries.into_iter().map(row).collect();
                Ok(
                    json!({"path":path,"source":"live_sftp","recursive":depth != 0,"limit":filter.limit,"maxDepth":depth,"entries":rows,
                    "scannedEntries":results.scanned,"matchedEntries":rows.len(),"filteredEntries":results.filtered,"skippedEntries":results.skipped,
                    "unreadableDirectories":results.unreadable_directories,"unvisitedDirectories":results.depth_limited,
                    "partial":results.unreadable_directories > 0 || results.depth_limited > 0,"truncated":results.truncated,
                    "missingModificationTime":missing_mtime,"missingSize":missing_size}),
                )
            }
            Input::Capacity => {
                let files = connect(&asset, &mut client).await?;
                let capacity = Capacity::remote(&files, &path, &control, async || {
                    asset.diagnostic().await.ok()
                })
                .await;
                capacity
                    .map(|sample| json!({"path":path,"scope":"directory","capacity":sample}))
                    .map_err(|issue| json!(issue))
            }
            Input::Recycle { intent } => {
                asset.audit(action, "requested")?;
                let files = connect(&asset, &mut client).await?;
                let plan = RecyclePlan::prepare(&files, &path, &control)
                    .await
                    .map_err(|issue| file_error(issue, "preflight", false))?;
                let detail = format!(
                    "远端路径 {}\n用途 {}\n原生回收项保存在同一目录。目录的子项随目录一同移动。",
                    plan.path(),
                    intent.as_deref().unwrap_or("回收此项")
                );
                approval(&asset, action, true, "确认回收远端文件", &detail).await?;
                if !asset.path_free(plan.path()).await {
                    return Err(error("target_in_use", "远端目标正被编辑器占用。"));
                }
                let receipt = plan
                    .execute(&files, &control)
                    .await
                    .map_err(|issue| file_error(issue, "recycle", false))?;
                let recovery_path = receipt.path().to_owned();
                if asset
                    .recycled(files.clone(), receipt.clone())
                    .await
                    .is_err()
                {
                    if asset.current() && files.restore_entry(&receipt).await.is_ok() {
                        return Err(error(
                            "recycle_receipt_failed_restored",
                            "未能登记回收项，原路径已恢复。",
                        ));
                    }
                    return Err(
                        json!({"code":"recycle_unconfirmed","status":"unconfirmed","message":"回收移动后无法登记或恢复，请在原生端核对回收路径。","recovery_path":recovery_path,"retryable":false}),
                    );
                }
                Ok(json!({"path":path,"status":"recycled","recovery_path":recovery_path}))
            }
        };
        current(&asset)?;
        asset.audit(
            action,
            if result.is_ok() {
                "completed"
            } else {
                "failed"
            },
        )?;
        result
    }

    fn take_cursor(&self, ctx: &Context, asset: &Asset, path: &str, id: &str) -> Reply<CursorKind> {
        let mut cursors = self.cursors.lock().map_err(|_| cursor_expired())?;
        let matches = cursors.get(id).is_some_and(|cursor| {
            cursor.owner == ctx.owner()
                && cursor.asset.identity() == asset.identity()
                && cursor.asset.current()
                && cursor.path == path
        });
        if !matches {
            return Err(cursor_expired());
        }
        cursors
            .remove(id)
            .map(|cursor| cursor.kind)
            .ok_or_else(cursor_expired)
    }

    fn store_cursor(
        &self,
        ctx: &Context,
        asset: &Asset,
        path: &str,
        kind: CursorKind,
    ) -> Reply<String> {
        let mut cursors = self.cursors.lock().map_err(|_| cursor_expired())?;
        if cursors.len() >= MAX_CURSORS {
            return Err(error(
                "cursor_capacity",
                "当前分页句柄已达上限，请在其他查询结束后重新读取。",
            ));
        }
        let id = format!("{:032x}", rand::random::<u128>());
        cursors.insert(
            id.clone(),
            Cursor {
                owner: ctx.owner(),
                asset: asset.without_task(),
                path: path.to_owned(),
                kind,
            },
        );
        let pending = Arc::downgrade(&self.cursors);
        let expires = id.clone();
        let cancel = asset.cancel();
        tokio::spawn(async move {
            tokio::select! { _ = tokio::time::sleep(CURSOR_TTL) => {}, _ = cancel.cancelled() => {} }
            if let Some(pending) = pending.upgrade()
                && let Ok(mut cursors) = pending.lock()
            {
                cursors.remove(&expires);
            }
        });
        Ok(id)
    }
}

enum Input {
    Directory {
        limit: usize,
        cursor: Option<String>,
    },
    Text {
        limit: usize,
        offset: u64,
        cursor: Option<String>,
    },
    Search {
        filter: super::super::FileSearch,
        depth: u8,
    },
    Recycle {
        intent: Option<String>,
    },
    Capacity,
}

async fn connect(asset: &Asset, cached: &mut Option<FileClient>) -> Reply<FileClient> {
    match cached.take() {
        Some(client) => Ok(client),
        None => asset.files().await,
    }
}

fn cursor_expired() -> Value {
    error("cursor_expired", "续页无效或已过期，请从第一页重新读取。")
}

fn row(entry: FileEntry) -> Value {
    json!({"name":entry.name,"path":entry.path,"kind":if entry.kind == EntryKind::Directory { "directory" } else { "file" },
        "size":entry.size_reported.then_some(entry.size),"modified":entry.modified,"modifiedUnixSeconds":entry.modified,"permissions":entry.permissions})
}

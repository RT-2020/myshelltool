# IPC 契约与数据模型

> **何时必读**：新增/修改 Tauri 命令或事件、改同步（sync）语义、改 MCP 工具、动持久化文件格式前。
> 硬约束（命令注册、camelCase、凭据红线）以 [`AGENTS.md`](../AGENTS.md) §4.3 / §8 为准；本文是完整清单与契约细节。
>
> 维护：命令/事件/持久化格式增删或语义变化时改本文；`AGENTS.md` §6/§7 只保留索引与不变量，不回贴细节。

## IPC 契约（前端 ↔ Rust，关键命令清单）

前端通过 `src/services/backend.ts` 的 `invokeBackend(command, args)` / `listenBackendEvent(event, handler)` 调用 Rust。**非 Tauri runtime 会抛错**（浏览器预览模式无 SSH 功能）。

### 命令分组（在 `src-tauri/src/lib.rs` 与 `ssh.rs` 注册）

**资产持久化**（`lib.rs`，存 `<app_data_dir>/connection-assets.json`）
- `list_connection_assets` → `{ source, count, assets, groups }`
- `save_connection_asset({ asset, edit? })` 返回更新后的列表。当前编辑器传 `edit: { previous, credentials }`。新建时 previous 为 null，已有同标识连接则拒绝。编辑时 previous 为上次读取的原始资产，磁盘记录不一致则在写入凭据前拒绝。credentials 只在命令内使用，支持 password、passphrase、privateKey 和对应 clear 标志。旧调用省略 edit 时保留元数据 upsert 行为。
- `delete_connection_asset({ id, previous? })` 由界面传入原始记录复核，仅清理归该资产所有且没有其他引用的凭据。省略 previous 的旧调用仍仅删除元数据。
- 编辑、删除与同步恢复持有同一本机写锁。先校验、保留原凭据密文，再变更凭据，最后原子替换资产文件。写入报错后补偿回滚，未完成回滚会明确报错。多文件操作不提供进程崩溃或断电后的事务恢复。
- 收到其他窗口的 `assets-changed` 后，主窗口撤销基于旧资产的冲突确认并重查状态。跨窗回读不广播、不推送，迟到的列表不能替换较新的列表。
- `rename_asset_group({ oldPath, newPath })` / `dissolve_asset_group({ path })` / `create_asset_group({ path })` → 分组批量操作
- `import_ssh_config_preview({ path?, format? })` 默认读取 OpenSSH config，扩展名为 CSV 时读取 UTF-8 表格，也可显式指定 `openssh` 或 `csv`。返回 `{sourcePath,candidates,warnings}`。候选含名称、主机、用户名、端口、分组、私钥路径、跳板及重复原因。CSV 只接受元数据列，未知列不回传。重复按名称或主机、端口和用户名组合判定，包含文件内部重复。
- `import_connection_metadata({rows})` 仅新增。每行提交 `originalName,name,host,port,username,group,identityFile,jumpHost`。重复连接需要改名，重名或校验失败时整批不写。后端分配新 ID，不接收凭据、现有 ID 或私钥内容。

**凭据**（`lib.rs`，存 `<app_data_dir>/credentials/<id>.cred`）
- `save_credential({ id, secret })` / `get_credential_status({ id })` / `delete_credential({ id })`
- 资产凭据 id 使用 `<assetId>:<kind>`，kind 为 `password`、`passphrase` 或 `private_key`。状态检查仅在文件明确不存在时返回 `exists=false`，空文件、类型错误和无法读取元数据均报错。

**Gist 资产同步**（`sync.rs`，v1.3）
- `sync_status` → 同步配置状态（是否已配置 / 上次同步时间 / gist_id 掩码 / `auto_sync_enabled`＝本机已记住免密密钥 / **`local_has_changes`【v2.7】＝本机有未推送改动**，面板据此决定「推送到云端 / 从云端拉取」谁是主按钮）
- `sync_setup({masterPassword,gistId?,confirmRestore?})` 创建非公开备份或解密已有备份。本机已有资产或分组时，先返回 `ConfirmRestore{token,assets,groups}`，界面确认后再提交。后端重读两端并验证标识，旧确认不能继续写入。
- **`sync_discover_gists()`** → 换机恢复免填 Gist ID：列出当前 GitHub 账号下的备份候选（`GET /gists` 分页拉满，per_page=100 上限 10 页），**按文件名 `myshelltool-sync.json` 过滤**（description 用户可改，不是判定标记），只读元数据不碰加密载荷。返回 `[{ gist_id, updated_at }]`，顺序不做承诺（前端 `Date.parse` 解析后排序，未知/非法时间排尾）。PAT 未配置 → Err 引导先登录；HTTP 401（token 被 revoke）→ Err 指向「账号」区重新登录。选中候选后仍走 `sync_setup` 提交（签名未变）
- `sync_push({masterPassword})` 和 `sync_pull({masterPassword})` 支持已启用的本机免密。已有备份通过内置 Git 按远端修订非强制推送，禁止回退到无条件 PATCH。超时或写后未确认时保留本机改动，先核对再操作。冲突返回 `local_json,remote_json,remote_rev,revision,conflict_id`，前两项只用于展示。
- 拉取在返回结论前复核本机指纹。等待云端时本机发生变化，拒绝返回旧结论。旧状态缺指纹时，同版且资产、分组、凭据逐项一致才补齐基线。已开启凭据同步且关联文件缺失时，可确认采用远端恢复，禁止推送不完整的本地副本。
- `sync_resolve_conflict({masterPassword,choice,conflictId})` 仅接受 `local` 或 `remote`。后端以当前绑定、账号、本机资产和加密凭据摘要、云端内容与 Git 修订复核确认。恢复从同一份解密数据写入资产及凭据，失败回滚，不推进成功时间。缺少确认标识的旧请求拒绝并提示重新拉取。
- `sync_check_remote_updates()` 返回 `status,has_updates,local_rev,remote_rev,revision,gist_id`。状态有 `unconfigured/unverified/equal/newer/rewound/diverged/invalid/missing/unauthorized/unavailable`。检查不更改上次成功时间，版本一致不保证可解密。
- `sync_reset_master_password({oldPassword,newPassword})` 验证旧密码及修订，重新加密云端完整备份。保留本机未推送修改。另有 `sync_clear` 清除本机配置。
- **`sync_generate_recovery_password()`**【v2.7】→ 生成 24 位高熵恢复密码（去歧义字符集，`core::recovery_code`）→ 存 SecretStore（id `sync-recovery-password`，DPAPI）→ **返回明文**供界面填入并明示一次。让用户"零输入"也能建备份，且换机时有据可依（不依赖外部密码管理器）
- **`sync_reveal_recovery_password()`**【v2.7】→ 读回已保存的恢复密码（供「换机恢复 → 查看这台电脑的恢复密码」）；用户手输的密码从未保存，此处返回 None 时前端如实说明"应用没有保存它"

**GitHub Device Flow 登录**（`sync_oauth.rs`，v1.3；【v2.7】抗抖动改造）
- `sync_oauth_start({ provider })` → `{ userCode, verificationUri, expiresIn, interval }`（`Err` = 请求设备码失败/未注册 client_id）
- `sync_oauth_poll()` → tag enum `status`：`pending` / `slow_down`（带 `user_code`、【`interval`】）| `denied` | `expired` | `success` | **`unstable{user_code, reason}`**（本次没问到：网络/代理抖动、429/5xx、非 JSON 响应 → 前端退避重试，**设备码仍有效**）| `superseded`（后端已无本流程 session → 前端静默回 idle）| **`failed{reason}`**（GitHub 明确报错 / token 落库失败 → 终态）。`Err` 只留给后端内部错误（锁中毒）
- `sync_oauth_cancel()` → 清内存槽（单槽：新 start 覆盖旧 start）

**SSH 会话/终端**（`ssh.rs`）
- `ssh_connect({...})` → 返回 `session_id`；参数含 host/port/username/authMethod（**v0.20 新增 Agent**：SSH agent 认证——named pipe 优先→Pageant 兜底、逐 key 尝试、私钥留在 agent 进程密钥零复制；headless/MCP 同路径支持）/credentialId/privateKeyPath 等；【v0.20/SSH P1】新增可选 `connectTimeoutSecs`（TCP+握手超时，空=不设）与 `keepaliveIntervalSecs`（keepalive 间隔，空=默认 30；inactivity 固定 = keepalive×10，保持「探测重试窗口充足」的分工约束）。资产 ConnectionAsset 增同名字段（serde default 兼容旧 JSON），编辑器表单可配；GUI/headless/MCP/SFTP/隧道/跳板全路径生效（跳板连接用跳板资产自己的参数）。
- **【v0.20/SSH P2】partial-success 认证链**：服务器 `AuthenticationMethods publickey,password` 双因子场景——russh 0.49 把 USERAUTH_FAILURE 的 partial 标志折叠成 false（无法精确区分「被拒」与「需第二因子」），故采用**顺序因子策略**（语义超集）：主方式失败后先尝试另一因子（PrivateKey 失败+有存密码→password；Password 失败+有私钥素材→publickey，素材惰性预读），成功即过；第二因子也失败落回原 keyboard-interactive 兜底。单因子服务器零影响。GUI 与 headless 双路径
- **【v0.20 已删】`ssh_list_directory`**（原「无会话回落一次性连接列目录」）：用户实测（2026-09-23）断开资产后点文件区刷新会静默把服务器重新连上取目录——违反断开语义、与终端「手动断开即断开」不一致（自动重连仅限远端异常关闭）、公网服务器有认证惩罚风险。文件面板刷新现仅走 `sftp_list_dir` 会话通道，无会话时明确提示先连接；连带删除 ephemeral 连接登记机制（host key 跨窗口路由只认 connecting 会话）
- `ssh_write` / `ssh_resize` / `ssh_disconnect` / `ssh_confirm_host_key` / `ssh_keyboard_response`

**终端粘贴守卫**（`lib.rs`）
- `dangerous_paste_check({ text })`【2026-10/审查修复】→ GUI 终端粘贴守卫的**权威判定**（纯函数，core「16 条黑名单 ∪ catastrophic 层（rm_root / chmod 系统目录）」并集），返回 `{ pattern, sample } | null`。FE 唯一调用方 `checkDangerousPaste`（`lib/dangerousCommands.ts`）；IPC 不可用时保守折叠（先回落 FE 正则、再未命中强制弹确认，哨兵 pattern 折叠为空串不可被「本会话不再拦截」记录）。背景：FE 正则与 core 黑名单 pattern 1 同源同漏 `rm -fr /` / `rm -r -f /` / `--force --recursive` 等分离/逆序形态，见修复史 2026-10-15 节。

**SFTP**（`ssh.rs`）
- `sftp_list_dir`（裸读写 `sftp_read_file` / `sftp_write_file` 已删除：GUI 编辑器走 `sftp_read_text` / `sftp_write_text`，MCP 文件工具走 `mcp/file_tools.rs`，两者都不经过 IPC 裸命令）
- **`sftp_chmod({ sessionId, path, mode })`【v0.20/SSH P2】**：修改远端权限（mode 八进制字符串，前置校验 3-4 位、仅 0-7、4 位首位须 0——setuid/setgid/sticky 暂不支持；russh-sftp setstat 只改 permissions 位；vendored fork 新增 `set_metadata` 透传）。GUI 入口：远程面板右键「修改权限…」（编辑器通用输入弹窗，预填当前权限，前后端双校验）
- **`sftp_readlink({ sessionId, path })`【v0.20/SSH P2】**：读符号链接目标。GUI 入口：symlink 条目右键「查看链接目标」
- `sftp_list_dir` 的 **path 为空串 = 服务器默认目录**：后端 `canonicalize(".")` 解析登录用户真实家目录（root → /root）并在返回的 `path` 字段回传绝对路径；前端不再猜测 home（旧版 `/home/<username>` 对 root 必错、tag 硬编码目录不存在即 No such file，已废弃）
- 流式上传：`sftp_upload_from_file({ sessionId, localPath, remotePath, transferId })`（【v2.9】替代旧 `sftp_upload_start/chunk/finalize` 三件套）——前端只传本机路径，后端读盘直写 SFTP（1 MiB 读块 + russh-sftp 写流水线），**字节不再经 IPC**（旧 8 MiB 分块经 JSON 数字数组序列化约 4 倍膨胀）。进度经 `sftp-transfer-progress` 事件节流上报（与下载同口径：1 MiB / 200ms + 收尾必发）；`total` 取打开时刻的本地文件长度（传输期间增长不截断，读到 EOF）。本机路径经 `fs_local::resolve_input_path` 解析（系统目录黑名单与面板读取同源）。取消/中途失败会**尽力删除远端半截文件**（对称下载侧的半截清理）。
- `sftp_upload_cancel({ transferId })` → 置共享取消旗标，上传循环在下一个读块边界中止（幂等，找不到条目不报错）；前端 `cancelTransfer` 先置本地标记再调本命令，后端 reject 后按取消态收敛（不挂重试）。
- **`sftp_download_cancel({ transferId })`【v0.20/S9】** → 下载取消：与上传共用 `transfer_cancels` 旗标表（`UploadCancelEntry` 已更名 `TransferCancelEntry`），下载循环在 64KiB 读块边界检查；取消后端返回 `[download:cancelled]` 错误前缀，前端收敛为 cancelled 态（非 error、不弹重试），半截本地文件走既有清理分支删除。TransferDrawer 上传/下载行均有取消按钮（「下载不可取消」边界解除）。
- `sftp_download_to_file` / `sftp_mkdir` / `sftp_rename` / `sftp_remove` / `sftp_stat`
  - 下载已改为**流式落盘**（后端分块读 → `tokio::fs` 直接写本地文件，进度事件节流 1 MiB / 200ms）；字节不再经过 IPC，也不返回 `Vec<u8>`。前端用 `plugin:dialog|open`（`directory: true`）让用户选**保存目录**、文件名沿用远端名，再调用它；批量下载整批只弹一次目录框（不是每文件一次）。
- **【v0.21/B2】冲突三选 + 目录整传 = 前端编排，仅 `sftp_stat` 契约细化**：
  - 上传/下载同名冲突统一「覆盖 / 跳过 / 重命名」三选（`lib/fileOverwrite.ts` 串行确认队列，重命名只改目标路径直接传、不走 rename 命令；探测：远端 `sftp_stat`、本地 `fs_local_stat`，**无法确认一律按可能存在走确认** fail-closed）。下载此前对本地已存在文件静默覆盖，B2 起有冲突门。目录/多文件批次可勾选「应用到本批剩余冲突」（仅覆盖/跳过；重命名始终逐条；并发批次下已入队的同批 pending 随默认一并结算，不逐个弹窗）。
  - **`sftp_stat` 三态契约（与 `fs_local_stat` 对齐）**：`Ok(null)` = 明确不存在（后端结构化判定 `StatusCode::NoSuchFile`，**不是**前端对错误串做 /no such file/ 正则——那是形状猜测，错误文案一变就会把「无法确认」误判成「不存在」绕过覆盖确认）；`Err` = 无法确认（权限/超时/连接断，前端保守走确认）。
  - 目录整传（`lib/dirTransfer.ts`）：前端逐层 `fs_local_list_dir` / `sftp_list_dir` 递归收集（深度上限 16、文件数上限 2000，超限整批中止不截断；symlink 跳过不下钻）→ mkdir 幂等（失败 → stat 复核为 directory 则复用，是文件/无法确认/明确不存在均中止）→ 逐文件复用流式上传/下载管线。整批取消走批次旗标（收集/mkdir 即停）+ 现有 `transfer_cancels` 通道中止在途文件（并发批次下已在途的文件一并取消收敛 cancelled）。
  - **并发传输（B2 并发修复）**：设置面板可配全局并发 1~5（默认 3，`lib/transferConcurrency.ts`，localStorage 持久化）；目录上传/下载按池并行（单项失败不炸批，批摘要如实区分完成/失败/跳过）。**同目标互斥**：同一会话内对同一目标路径（上传=远端、下载=本地）的「探测→决策→写入」经 `serializeOnTarget` 串行化——SFTP create 是 O_TRUNC，两条传输交错写同一文件会静默损坏内容；串行化保证后到者探测必然看到先到者落盘（含半截文件），正确走冲突三选。后端锁模型：`sftp_cache` 的 Mutex 只覆盖 create/open（打开句柄），数据循环在锁外（russh-sftp 内部 req_id+oneshot 支持并发请求）；`get_or_create_sftp` insert 前二次检查防并发冷缓存重复建链。

**编辑器文本读写**（`ssh/text_file.rs` + `fs_local.rs` + `editor_store.rs`，v0.18 内置编辑器专用链路）
- `sftp_read_text({ sessionId, path, encoding? })` / `fs_local_read_text({ path, encoding? })` → `ReadTextResult { content, encoding, hasBom, eol("lf"|"crlf"|"mixed"), size, modified, readOnly? }`。防线：lossy 路径守卫 → 句柄/路径 stat 判 **2 MiB 上限**（超过 `[editor:too-large]`，确定性错误不给重试）→ 二进制嗅探（`core::remote_text` 三态，选了 GBK 也救不了 PNG）→ 未指定编码仅接受 UTF-8（非 UTF-8 报 `[editor:not-utf8]` 含首个非法偏移，前端提供「按 GBK 重试」）→ 指定编码走 `core::text_codec` 白名单严格转码（encoding_rs `had_errors` 当硬错误，绝不 lossy）。UTF-8 BOM 读入剥离、写回按 keepBom 还原。
- `sftp_write_text` / `fs_local_write_text`（参数多一组：`{ ..., content, encoding?, eol?("lf"|"crlf"|null=原样), keepBom?, expectedSize?, expectedModified?, backup? }`）→ `WriteTextResult { status: "written"|"conflict", size, modified, conflictNote? }`。语义：
  - **expected 守护写**：`expectedSize`/`expectedModified` 任一提供即守护（stat 不一致返回 `status:"conflict"`，**不写任何字节**，前端三选：覆盖=expected 置空重写 / 另存为 / 重新加载）；两者都为 null = 强制写（新建/另存为，前端已做自己的覆盖确认）。
  - **原子写**：`<path>.myshelltool.<uuid>.tmp` + rename 覆盖兜底（`ssh::sftp_rename_with_overwrite_fallback`，从 MCP `sftp_ops.rs` 提取共享；**失败不删 temp**——temp 是新数据唯一副本，错误信息带 temp 路径）。本地侧 Windows rename 不覆盖 → 先 remove 再 rename（注释说明窗口期）。
  - **写前备份**：`backup=true` 且目标存在 → 旧字节先快照进 app-data `editor-backups/`（每文件滚动 3 份）；备份写失败**中止保存**（fail-closed：没有备份的覆盖等于裸覆盖）。
- 错误前缀协议（前端 `lib/editor/editorIo.ts` 分类依据）：Err(String) 正文以 `[editor:kind]` 开头，kind ∈ too-large / binary / not-utf8 / encoding / lossy / not-found / dir / permission；无前缀按网络类（可重试）。
- `editor_backup_list({ target, path })` / `editor_backup_read({ target, path, id, encoding? })`：备份元数据与只读读取（id 为纯数字毫秒时间戳，进文件名前校验防穿越）。
- `editor_draft_save({ target, path, content, encoding, eol })` / `editor_draft_get` / `editor_draft_delete`：草稿存 app-data `editor-drafts/`（UTF-8 正文 + meta；key=FNV-1a64(target+path)，meta 回存原文并校验防串）。

**隧道**（`ssh.rs`，仅内存）
- `tunnel_create` / `tunnel_start` / `tunnel_stop` / `tunnel_list` / `tunnel_delete`
- **【v2.9】remote（远程端口转发）已实现**：`TunnelConfig.asset_id`（serde default None）是 remote 的必填认证上下文——`tunnel_start` 按 asset_id 从本地资产库解析认证（与 MCP `exec_on_asset` 同路径），经 `connect_headless_with` 建**专用连接**后发 `tcpip-forward`（russh 0.49 的该方法要 `&mut Handle`，共享 `Arc<Handle>` 给不出）；host key 用 headless 同款「仅 known_hosts 精确匹配」策略（后台连接不弹窗）。到达的 `forwarded-tcpip` 通道只在「端口与已登记转发匹配且地址相容」时接管桥接到 `local_addr:local_port`，未登记通道一律丢弃（防恶意服务器借客户端探测本机服务）。停止/删除/会话清理 abort 驻守任务 → drop Handle → 服务器监听随连接消失；驻守任务发现连接死亡会回写 `active=false` + error（tunnel_list 不谎报）。local/dynamic 不变（复用会话句柄）。

**资源监控**（`resource_monitor.rs`）
- `resource_monitor_start` / `_stop` / `_snapshot` / `_list_active`

**网关向导**（`gateway_cmd.rs`，v0.22；内核在 `crates/myshelltool-gateway`，见部署指南）
- `gateway_wizard_start({ vpsHost, vpsPort, vpsUsername })` — 两段式第一步：生成挂载密钥对（私钥暂存 SecretStore `gateway-wizard-mount-key`，finish 时消费删除），返回 `{ mount_public_key, docker_template }`（已代入公钥的 relay docker run 模板）
- `gateway_wizard_finish({ vpsHost, vpsPort, vpsUsername, remotePort, allowedTargets?, password, savePath })` — 第二步：probe 连 VPS 抓 host key pin（**认证前 KEX 阶段**，fail 即 Err 带部署指引）→ 生成网关 host key + 客户端钥 → **防静默轮换**（known_hosts 已有 `VPS:挂载口` 的不同公钥则阻止）→ 组 bundle 加密导出到 savePath → 返回 `{ bundle_path, client_private_key, known_host_port, known_key_type, known_key_hex, asset_host, asset_port }`。**凭据不经此命令落库**：客户端私钥由前端经常规 `saveAsset` 链保存（`<资产id>:private_key` 常规命名，同步/删除/Gist 备份零特判）
- `gateway_pretrust_host_key({ hostPort, keyType, keyHex, confirmReplace? })` — 预写本机 known_hosts（幂等：相同 key 重复写 no-op；不同 key 默认拒绝防静默覆盖既有信任；**v0.21.2** `confirmReplace: true` 为 GUI 显式确认后的替换——bundle→口令模式等换网关身份的迁移场景，拒绝文案以「确认切换到新网关」标记供前端识别挂起确认流）
- `gateway_import_bundle({ path, password })` — **v0.20.1 跳板机侧 GUI 导入**（装完 mst 点选 bundle 替代 CLI `--import`）：与 CLI 同一内核 `gw_run::import_bundle`，DPAPI 落位于本应用数据目录（两路互认）；返回 `{ vps_host, vps_port, mount_port, listen_port, schtasks_command }`（schtasks 已代入当前安装路径）
- `gateway_launch()` — spawn 独立 `--gateway` 常驻进程（Windows `DETACHED_PROCESS`，关 GUI 不随父退出）
- `gateway_setup_from_secret({ host, secret, port?, mountPort?, allowedTargets? })` — **v0.21「服务器+口令」两栏口径**（密钥从口令 Argon2id 派生，零文件）：口令存 SecretStore `gateway-secret`（DPAPI），运行配置 mode=secret（密钥各运行时现派生不落盘；relay pin 亦随配置自描述落盘，运行时仍以派生为唯一权威）；relay 侧须同口令 `docker run -e GATEWAY_SECRET=...`。**v0.21.2** 挂载口/白名单参数化（默认 2222/空=允许全部；白名单执法在跳板机内嵌 server）
- `gateway_generate_secret()` — **v0.21.2 本机口令模式**：生成 20 位强随机口令（复用 core 恢复密码生成器，去歧义字母数字——人工读给客户/手输跳板机无误读面），不落盘
- `gateway_secret_derive({ host, secret, port?, mountPort? })` — **v0.21.2 本机口令模式一次性派生**（纯函数零状态）：口令含单引号拒绝（撕裂部署命令）；返回 `{ docker_command, client_private_key, known_host_port, known_key_type, known_key_hex, asset_host, asset_port }`——「复制 relay 部署命令」与「写入本机配置」两按钮同源消费，凭据照例经返回值交前端走常规 saveAsset 链，known_hosts 预写由前端调 pretrust（冲突以 `[pretrust:conflict]` 前缀标记，前端据此挂起显式确认流）
- `gateway_status()` — 网关运行状态（跨进程只读）：独立网关进程写 `gateway-status.json`（状态迁移立即写 + 10s 心跳维持新鲜），GUI 读 + 25s 新鲜度判定；state ∈ mounted/mounting/reconnecting/stopped/not_configured
- 同一 exe 的 `--gateway [--import <file>]` CLI 分支不经 IPC（main.rs 在 Tauri 之前分流，AttachConsole 回显 + gateway.log）

**本地文件**（`fs_local.rs`）
- `fs_local_home_dir` / `fs_local_list_dir` / `fs_local_mkdir` / `fs_local_delete` / `fs_local_rename` / `fs_local_stat`
  - `fs_local_stat(path)` → 单路径 stat（`Option<RemoteFileEntry>`：name/path/kind/size/modified）。**【v0.21/B2】`Ok(null)` = 明确不存在**（`ErrorKind::NotFound`，Windows 的 ERROR_FILE_NOT_FOUND / ERROR_PATH_NOT_FOUND 均映射此 kind），其余失败仍 Err——下载冲突门据此区分「明确不存在」与「无法确认」（Err 一律按可能存在走确认，fail-closed；若不区分则每次全新下载都会误弹覆盖确认）。上传入口继续用它过滤目录并取进度分母初始值。
  - 【v2.9 已删】`fs_local_read_chunk` / `fs_local_write_chunk`：分块上传链路消亡后双双无调用方（后者本就无），按死代码红线移除。

**MCP 服务**（`lib.rs` 调 `mcp/http_server.rs` + `mcp/probe.rs`）
- `mcp_status` → 【v1.4】HTTP 健康检查 + 聚合能力清单。返回 `McpStatus { serverName, serverVersion, endpoint, dataDir, probe: McpProbeResult, tools[], resources[], prompts[] }`。`probe.ok` 是状态灯唯一信号源（向自己的 HTTP endpoint 发 initialize 握手，不再 spawn 子进程）。`endpoint` 是 MCP HTTP URL，**【v0.20/A1】含入口鉴权 token**（如 `http://127.0.0.1:41235/mcp/<token>`），面板「复制配置」直接可用；探测请求同样带 token（否则 401，状态灯全灭）。
- `mcp_reset_token` → 【v0.20/A1】重置入口鉴权 token：换新（CSPRNG 256-bit → base64url）→ 更新共享 Arc（运行中 server 立即按新值校验，**旧 token 即刻失效**）→ 重写 mcp-endpoint.json → 【v0.21】连带清空 mcp-sessions.json 名单（旧 token 的 host URL 已 401，到不了 session 层）→ 返回含新 token 的完整 URL。endpoint 文件缺失（server 未起来）或落盘失败返回 Err（不假装成功）。
- `mcp_get_config` → 【v2】读 MCP 危险命令拦截等级（内存共享配置，不动盘）。
- `mcp_set_config({ level })` → 【v2】切换拦截等级（`minimal` 仅硬拦毁灭性命令、其余直接执行 / `strict` 非白名单一律确认；毁灭性命令两档恒拦）→ 更新共享 Arc（已建 MCP 会话下次调用即生效）→ 落盘 mcp-config.json；无效 level 返 Err。
- `mcp_list_execution_logs({ limit? })` → 【v2】读 MCP 工具执行日志最近条目（timestampMs 倒序，limit 缺省 200）。
- `mcp_clear_execution_logs` → 【v2】清空 MCP 执行日志。
- 【v1.4 已删】`mcp_approval_resolve`（原 v1.1 pipe 审批回传，内嵌后无 pipe）
- **MCP 工具面【v0.20/3-6 月段】**：`exec_many`（多机 fan-out：`asset_ids` 数组 + `command` + `intent`；单次上限 64 台、并发 8 台排队（= 会话池容量）；逐目标 scope 判定 / 三层会话复用（GUI→池→新建）/ 每目标 16KiB 输出限幅标 truncated；审批按 command 文本一次判定（ShellExec 策略）放行整批。MCP 工具总数 15）
- **【intent 契约强制】**：schema 声明 `intent` 必填的七个执行类工具（`ssh_exec` / `exec_many` / `ssh_exec_async` / `sftp_write_file` / `sftp_upload` / `sftp_download` / `sftp_remove`），`call_tool` 入口在 scope/审批判定**之前**强制校验——缺 intent（缺失/非字符串/空白串）一律拒绝执行（错误信息提示补 intent 重发，调用方 AI 下轮可自愈），并按 `decision=rejected`、`outcome=skipped` 落执行日志（fail-closed：审批对照信息缺失朝更严方向处理；此前 Minimal 档静默放行、审计降级为「（未声明）」）。覆盖面以 registry schema 的 required 列表为唯一权威，新增带 intent 的工具自动纳入。查询类工具（disk_usage / journal_query / process_list 等）schema 无 intent 参数，不受此门影响，其日志条目「意图：（未声明）」为设计语义。
- **C1 长任务【v0.20/3-6 月段】**：`ssh_exec_async`（后台执行返回 job_id；断连真取消——远端收 SIGHUP）+ `job_status`（状态/退出码/输出字节/错误）+ `job_output`（offset/limit 分页，单页上限 1MiB）+ `job_cancel`（disconnect 收敛 cancelled）。job 内存态不落盘、TTL 30 分钟、条数上限 32、单 job 输出 8MiB ring buffer（截头保尾如实报 dropped）。ssh_exec_async 标注 rmcp TaskSupport::Optional（host 支持原生 tasks 时自动走任务流）。工具总数 19。**【v0.19.1 真机验收修正】**断连取消时 exec 的 channel wait 收到 Close 自然结束循环返回 Ok——**Ok 分支同样查 cancel_requested 收敛 Cancelled**（否则取消后误记 done/exit_code=unknown）
- **C3 只读工具【v0.20/3-6 月段】**：`journal_query`（journalctl 结构化查询：unit/since/until/grep/limit——服务端固定模板 `env LC_ALL=C journalctl --no-pager -o short-iso -n <limit>`；跨发行版口径：不用 -g（systemd>=237 限制）改管道 grep -F、非 systemd 返回 127 与降级指引；注入防护：unit 白名单 + since/until/grep 禁单引号反斜杠）
- `port_listen`（监听端口结构化：**ss → netstat → lsof 三级降级链固化在服务端**（`if command -v ss … elif netstat … elif lsof … else exit 127`），输出首行标注实际命中工具；三段均 `env LC_ALL=C`；lsof 兜底段后置 grep LISTEN（rc 反映 grep）；tcpOnly 参数收窄协议面；无自由文本参数——模板完全固定不可注入）
- `process_list`（进程列表结构化：ps POSIX 列集 `pid,ppid,user,%cpu,%mem,rss,stat,etime,comm`；`--no-headers` 是 procps 扩展——**子 shell 包裹** `(cmd1 || cmd2)` 保证 BSD 降级路径也进同一 `sort -k<N> -nr | head -N` 管道（shell `|` 优先于 `||`，不包裹首选路径会绕过排序）；sortBy=cpu/mem 枚举白名单、limit 数字——无自由文本）
- 原生 `native-mcp-scope.json` 保留 schema 1，新增可选 `agentAccess` 列表。每项包含 `identity`（资产、路由与可信主机身份的 SHA-256 摘要）及 `sudo` 策略，旧文件和空列表不授予后台访问。配置变更撤销旧请求，损坏或无法复核时拒绝访问。仅该列表中的资产支持按需连接，不扩大文件、隧道和编辑器权限。
- **原生 desktop MCP `ssh_exec`** 接收 `asset_id`、`command` 和 `intent`。原生 1.0.7 支持当前已保存会话和用户明确授权的后台资产。可选布尔值 `sudo` 请求由桌面端执行单条命令的提权策略，禁止传密码。除预授权的固定只读查询外，原生窗口逐次显示目标、命令及用途供用户审批，命中共享毁灭性命令规则直接拒绝。独立 SSH exec 通道以协议退出状态和两路输出返回 `exit_code`、`stdout`、`stderr`。命令和用途分别限 4096 和 512 个 UTF-8 字节，输出合计限 128 KiB，执行阶段限 15 秒。审计保存工具和批准结果，结果待核对时记 `command:unconfirmed`，不写命令、用途或输出。
- **原生 desktop MCP `process_list`**：仅针对 MCP 面板当前已批准的连接会话开放，每次调用均需人工审批；经独立 SSH exec 子通道运行固定只读 ps 模板，与 PTY/SFTP 生命周期隔离。参数 `sortBy=cpu|mem`、`limit=1..200`，不接受命令文本；procps 两种列形态失败后尝试 BusyBox 列集并标记 RSS 降级。远端输出最多 128 KiB，缺少 ps、输出/退出码回执无效或会话/授权变化均拒绝返回。原生审计只保存操作名及 `sortBy`/`limit` 摘要，不保存命令、进程名或输出。
- `file_search`（按条件查找文件：find POSIX 形态，name 通配/minSizeMb/mtimeDays；**不用 GNU 专有格式化输出选项**；**结果落临时文件再 head 截断**——`rc_find` 如实反映 find（管道后 rc 恒为 head 的，no-pipeline-rc-echo 事故口径），mktemp 失败退化为 /tmp 专名文件；结果上限默认 100 最大 1000 防炸上下文；path 禁空格/分号/单引号）
- `service_control`（systemctl start/stop/restart/reload：action **枚举白名单**（语义化风险——比 ssh_exec 更明确地被拦）；执行后自动补 is-active 确认最终态；**Policy=RemoteWrite**——Minimal 直接执行记日志 / Strict 弹窗确认（审批文案动态生成：服务名+动作+后果））
- 原生 GPUI 的 `service_control` 只接收 `asset_id`、`service` 和 `action`。服务名必须是单个完整的 `.service` 单元。MCP 客户端不能传入 `sudo`、密码或其他额外参数。用户可在已保存资产的当前会话审批卡片中选择「使用 sudo」并单次确认。密码仅通过独立 SSH 通道传给本次远端 sudo 进程，不进入 MCP 协议、审计或持久化凭据。sudo 路径在核实 SSH 退出状态和服务状态字段后返回固定结果，失败时隐藏远端原文。审计沿用 `approved_service_mutation`，`parameterSummary` 为固定值 `sudo:confirmed` 或 `sudo:unconfirmed`，分别表示结果已核实或仍待核对。提交前的取消或拒绝仍记为 `refused`。
- `tunnel_list`（列出隧道与状态：kind/active/error 字段；只读）
- `tunnel_create`（**remote 转发**：走资产专用连接，**复用 GUI tunnel_create/tunnel_start 同一路径**（G3：不另写）；MVP 仅 remote（local/dynamic 需活跃会话，提示经 GUI 建——诚实边界）；scope 判定同 exec；**Policy=RemoteWrite**（网络暴露面变更，审批文案注明非回环绑定的外网可达风险））
- **C5 prompts 多资产【v0.20/3-6 月段，MCP 阶段 C 收官】**：三个诊断 prompt 的 `asset_id` → **`asset_ids`**（JSON 数组 / 逗号分隔 / 单值三形态兼容，旧 `asset_id` 参数名后向兼容）；diagnose_server 多机时输出**对比表**口径（行=检查项、列=资产、突出偏离基线者）；audit_security/cleanup_disk 的手编命令段改为引导用 C3 固化工具（port_listen/process_list/file_search）；**「查不到 ≠ 无异常」纪律保留并扩展多机语义**（一台失败 ≠ 该台无异常 ≠ 其他台可跳过——4 个单测锁住，CI Linux 真跑）。**MCP 阶段 C 全部完成（26 工具 + 3 prompts 多资产）**

### 事件（Rust → 前端，`listenBackendEvent`）
- `sftp-transfer-progress`、`ssh-host-key-verify`、`ssh-keyboard-interactive`、`ssh-session-status`
- `ssh_connect` 可传 `attemptId`。主机密钥事件回传 `attempt_id` 和完整 `host_port`，只有对应握手仍在进行时才显示确认。握手结束或标签关闭时取消确认，已失效的请求不能接受密钥。
- 【v2.5】`resource-monitor-error`（payload camelCase `sessionId`/`reason`）：远端无 /proc（非 Linux）等不可恢复采样失败，emit 后该会话轮询即停止，前端展示错误态
- 【v1.4 已删】`mcp-approval-verify`（原 v1.1 pipe 审批委托事件，内嵌后无 pipe）

---

## 数据模型

### ConnectionAsset（连接资产，`crates/myshelltool-core/src/asset_store.rs`）
```rust
id, name, host, port(u16), username, auth_method(Password|PrivateKey|Token),
private_key_path(Option), group(String, '/' 分隔多级路径如 "生产/数据库"),
tags(Vec<String>), status(Connected|Warning|Idle), last_connected,
credential_id(Option), passphrase_credential_id(Option),
private_key_credential_id(Option), jump_host(Option, "host"/"host:port"；链由资产嵌套表达、上限 4 跳【v0.21/B3】)
```
- 前端经 `normalizeAsset()`（`backend.ts`）规整：默认 port=22、group=「未分组」、status=Idle。
- **分组不是独立实体**，是 `asset.group` 字符串字段（`/` 分隔层级）。空分组用 `ConnectionAssetStore.groups: Vec<String>` 单独持久化。
- 「未分组」是保留顶级，不可重命名/解散。

### 持久化分层
- **资产元数据** → `connection-assets.json`（JSON-on-disk，无密钥）
- **凭据** → `credentials/<id>.cred`（弱 XOR 混淆，非加密）
- **同步状态与会话密钥**。`sync-state.json` 在原字段上增加可选 `last_synced_revision`、`last_synced_payload_hash`、`last_synced_local_hash`。旧状态缺指纹时需拉取核对。已开启免密时，`credentials/sync-session-key.cred` 经 DPAPI 保护，使用与备份相同的派生 salt。
- **恢复密码** → `credentials/sync-recovery-password.cred`（DPAPI）。**【v2.7】只保存应用生成的那份**（用户点「生成强密码」时写入）；用户手输的密码一律不落盘（[`AGENTS.md`](../AGENTS.md) §8 凭据红线的范围）。`sync_setup` / `sync_reset_master_password` 成功后若发现保存值与本次使用的主密码不同 → **删除**（那份已打不开当前备份，留着会让「查看」给出错值）
- **Gist 同步载荷** → `SyncPayload { version, blob{salt,nonce,ciphertext}, remote_rev }`。**【v2.7】`blob.salt` 必须非空**：会话密钥 = `Argon2id(主密码, salt)`，salt 不随载荷上传时换机后主密码无法重建同一把 key（备份永久解不开）。会话密钥路径与主密码路径共用同一 salt，故**同一份密文两条路都能解**；`crypto::encrypt_with_key` 对空 salt 直接返回 Err（fail-closed，杜绝再产出「只有本机能解」的载荷）。**【v2.7】只支持这一种格式**：`parse_vault_plaintext` 只认 `SyncVaultData`（不再兼容旧版「纯 assets JSON」），`crypto::decrypt` / `decrypt_with_key` 对空 salt 统一返回 `LEGACY_PAYLOAD_REJECTED`（明确说「旧格式不再支持，请重推一次」）——不允许出现「密码路径报错、会话密钥路径却能悄悄解开」的半支持状态
- **known_hosts** → `known_hosts.json`
- **MCP 拦截等级** → `mcp-config.json`（【v2】minimal/strict，缺省 Minimal；与 endpoint 同目录，经 mcp_data_dir() 解析）
- **MCP 入口鉴权 token** → `mcp-endpoint.json` 的 `authToken` 字段（【v0.20/A1】256-bit CSPRNG → base64url 43 字符；`#[serde(default)]` 兼容旧文件——读出空串时 fail-closed 全拒。token 同时存于 AppState 内存 Arc 供中间件校验，**不进日志**。**【v0.21】跨重启复用**：启动时先从本文件恢复旧 token（读不到/为空才新生成），仅手动 `mcp_reset_token` 轮换——此前每次重启轮换会让 host 配置的带 token URL 全部 401）
- **MCP 执行日志** → `mcp-execution-log.json`（【v2】30 天惰性清理 + 上限 1000 条，append 时触发；tokio Mutex 串行化 + `.tmp`/rename 原子写；不含任何凭据字段）
- **原生 MCP 审计** → `mcp-secrets/audit.json`（原生审计条目可带 `parameterSummary`；旧条目缺字段按空值读取；process_list 摘要仅含固定 sort 枚举和 1..200 的 limit）
- **MCP transport 会话名单** → `mcp-sessions.json`（【v0.21】最近 16 条 session id + host initialize 参数，超出按插入序淘汰；损坏读作空名单=等价无恢复。配合 token 复用实现 MCP 会话跨重启恢复：rmcp tower 层在内存 miss 时自动 load → 同 id 重建 → 重放握手。`mcp_reset_token` 连带清空；条目无凭据，恢复仍受 token 鉴权前置拦截）
- **活跃会话/隧道/SFTP 缓存** → 纯内存（重启丢失）

### McpStatus / McpProbeResult（MCP 健康检查，`lib.rs` + `mcp/probe.rs` + `mcp/http_server.rs`）
- **设计取舍（v1.4）**：MCP server 内嵌 GUI 进程，用 Streamable HTTP transport 对外暴露（`http://127.0.0.1:41235/mcp`）。状态灯 = HTTP 健康检查：GUI 每次 `mcp_status` 向自己的 endpoint 发 MCP `initialize` 握手，成功即「可用」。**不再 spawn 子进程**（v1.2 的一次性 spawn 已废弃，根治僵尸进程 + os error 32）。
- **【v0.20/A1】入口鉴权**：`127.0.0.1` 不是安全边界（本机任意进程可连回环端口），故入口加 token——路由形态 `/mcp/<token>`（主）+ `Authorization: Bearer` header（辅），统一 401 不区分「路径错」与「token 错」。判定在 `core::mcp_auth`（段边界/fail-closed 有穷举单测）；中间件 AllowRewrite 剥掉 token 段再进路由。重置走 `mcp_reset_token`（内存 Arc 即时生效 + 落盘）。
- **v1.4 架构变化**：取消双二进制（删 `bin/mcp.rs` + `pipe.rs`），MCP server 直接跑在 GUI 进程内，SSH 会话/资产/审批同进程访问。任何合规 MCP host（Claude Code / Cursor）经 HTTP URL 连入。
- `McpProbeResult { ok: bool, reason?, detail?, exePath, serverInfo?, probedAt }`
  - `reason` 失败分类码：`endpoint_not_found`（server 未启动/未写 endpoint 配置）/ `http_error`（连不上）/ `timeout`（2s）/ `bad_protocol`（握手响应异常）
  - `exePath`：v1.4 语义改为 HTTP endpoint URL（字段名保留兼容前端 mcp.ts）
- 前端 `mcp.ts` 的 `clientConnected` computed 读 `probe.ok`（命名保留是为避免连锁改名，语义已是健康检查结果）。

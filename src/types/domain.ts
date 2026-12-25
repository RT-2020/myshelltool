// 共享领域类型：由 services/backend.ts 的 normalize 函数提炼。
// 字段保持 snake_case，与 Rust 端（src-tauri / myshelltool-core）的 IPC 序列化字段一致，勿改 camelCase。

/** normalizeAsset 的返回契约（资产状态/认证方式宽松为 string：normalize 只做默认值兜底，不校验枚举）。 */
export interface NormalizedConnectionAsset {
  id: string;
  name: string;
  host: string;
  port: number;
  username: string;
  auth_method: string;
  private_key_path: string | null;
  group: string;
  tags: string[];
  status: string;
  last_connected: string;
  credential_id: string | null;
  passphrase_credential_id: string | null;
  private_key_credential_id: string | null;
  /** v0.20（SSH P0-2）：ProxyJump 跳板主机标识（host / host:port，空=null） */
  jump_host: string | null;
  /** v0.20（SSH P1）：TCP 建连超时秒（空 = 不设） */
  connect_timeout_secs: number | null;
  /** v0.20（SSH P1）：keepalive 间隔秒（空 = 默认 30） */
  keepalive_interval_secs: number | null;
}

export type TunnelKind = 'local' | 'remote' | 'dynamic';

/** normalizeTunnelConfig 的返回契约。 */
export interface NormalizedTunnelConfig {
  id: string;
  name: string;
  kind: TunnelKind;
  local_addr: string;
  local_port: number;
  remote_addr: string;
  remote_port: number;
  session_id: string;
  auto_start: boolean;
  /** 远程转发（kind === 'remote'）的认证资产来源（本地资产库 id）；其余类型为 null。 */
  asset_id: string | null;
}

/** normalizeTunnelStatus 的返回契约。 */
export interface NormalizedTunnelStatus {
  id: string;
  config: NormalizedTunnelConfig;
  active: boolean;
  error: string | null;
}

// ============================================================
// 资产持久化命令返回（lib.rs）
// ============================================================

/** list/save/delete_connection_asset 与分组批量命令的返回（assets 为 IPC 原始记录，经 normalizeAsset 规整）。 */
export interface AssetListResult {
  source: string;
  /** 兼容回退键（assetSourceText 的 source || mode 兜底链）。 */
  mode?: string;
  count?: number | null;
  assets?: Record<string, unknown>[];
  groups?: string[];
}

/** get_credential_status / delete_credential 的状态返回。 */
export interface CredentialStatusResult {
  exists: boolean;
}

/** saveAsset 的入参（编辑器表单的部分资产字段；id 缺省时由 uniqueAssetId 生成）。 */
export type ConnectionAssetInput = Partial<NormalizedConnectionAsset>;

/** saveAsset 的凭据入参：三种凭据各自「提供新值」或「清除已存」。 */
export interface AssetSaveCredentials {
  password?: string;
  clearPassword?: boolean;
  passphrase?: string;
  clearPassphrase?: boolean;
  privateKey?: string;
  clearPrivateKey?: boolean;
}

/** 分组树节点（assets store buildGroupTree 的产物，AssetGroupNode 递归消费）。 */
export interface GroupTreeNode {
  name: string;
  path: string;
  parent: string;
  children: GroupTreeNode[];
  items: NormalizedConnectionAsset[];
}

// ============================================================
// 文件 / SFTP / 本地文件（ssh.rs RemoteFileEntry + fs_local.rs）
// ============================================================

/** 远程/本地目录条目（Rust RemoteFileEntry 的宽松契约：permissions/user/group 后端可缺省）。 */
export interface RemoteFileEntry {
  name: string;
  path: string;
  /** 'file' | 'directory' | 'symlink'（Rust 端字符串，宽松 string）。 */
  kind: string;
  size?: number | null;
  modified?: string | null;
  permissions?: string | null;
  user?: string | null;
  group?: string | null;
}

/** sftp_list_dir 返回。 */
export interface RemoteDirectoryListResult {
  host?: string;
  path: string;
  entries?: RemoteFileEntry[];
}

/** fs_local_list_dir 返回（parent 供 navigateLocalUp 用）。 */
export interface LocalDirectoryListResult {
  path: string;
  parent?: string;
  entries?: RemoteFileEntry[];
}

// ============================================================
// SSH 会话（ssh.rs）
// ============================================================

/** ssh_connect 返回。 */
export interface SshConnectResult {
  session_id: string;
  connected: boolean;
  error?: string | null;
}

/** ssh-host-key-verify 事件 payload（HostKeyVerifyEvent，serde 默认 snake_case）。 */
export interface HostKeyVerifyPayload {
  request_id: string;
  attempt_id?: string | null;
  host_port?: string | null;
  key_type?: string | null;
  fingerprint?: string | null;
  is_changed?: boolean | null;
}

/** ssh-keyboard-interactive 事件 payload（宽松：前端只透传展示 + 按 request_id 回传）。 */
export interface KeyboardInteractivePayload {
  request_id: string;
  name?: string | null;
  instruction?: string | null;
  prompts?: Array<{ text?: string; echo?: boolean }> | null;
}

/** sftp-transfer-progress 事件 payload。 */
export interface TransferProgressPayload {
  transfer_id: string;
  bytes_transferred: number;
  total_bytes: number;
}

// ============================================================
// 资源监控（resource_monitor.rs，rename_all=camelCase）
// ============================================================

/** 单个挂载点容量（resource_monitor.rs DiskMountInfo，伪文件系统已过滤）。 */
export interface DiskMountInfo {
  mount: string;
  total: number;
  used: number;
}

export interface ResourceSnapshot {
  sessionId: string;
  timestamp: number;
  cpuUsage: number;
  cpuCores?: number;
  memTotal: number;
  memUsed: number;
  netRxBytes: number;
  netTxBytes: number;
  diskReadBytes: number;
  diskWriteBytes: number;
  diskTotal?: number;
  diskUsed?: number;
  /** 多挂载点容量明细；空/缺省（df 段失败或旧后端）时前端回退 diskTotal/diskUsed 单行。 */
  disks?: DiskMountInfo[];
  /** 次要段（net/diskstats/df）解析失败时的降级说明；Rust 侧 serde skip_serializing_if=None，全部正常时字段缺省。 */
  degraded?: string;
}

// ============================================================
// MCP（lib.rs McpStatus + mcp/config.rs + mcp/execution_log.rs）
// ============================================================

export interface McpToolInfo {
  name: string;
  description: string;
  /** "readonly" | "dangerous"。 */
  tag: string;
}

export interface McpResourceInfo {
  uri: string;
  name: string;
  /** 序列化名按实际到达形状宽松声明（camel/snake 均可选）。 */
  isTemplate?: boolean;
  is_template?: boolean;
}

export interface McpPromptInfo {
  name: string;
  description: string;
  arguments?: string[];
}

export interface McpProbeResult {
  ok: boolean;
  reason?: string | null;
  detail?: string | null;
  exePath?: string;
  serverInfo?: { name?: string; version?: string } | null;
  probedAt?: string;
}

/** mcp_status 返回（前端按 camelCase 读取，字段宽松可选）。 */
// ============================================================
// OpenSSH config 导入（v0.20，SSH P0-1）
// ============================================================

/** import_ssh_config_preview 返回的单个候选（camelCase 由 Rust serde 保证）。 */
export interface SshImportCandidate {
  group?: string | null;
  conflictReason?: string | null;
  alias: string;
  host: string;
  port: number;
  username: string | null;
  identityFile: string | null;
  proxyJump: string | null;
  /** 同 host:port:username 的现有资产 id（冲突提示用） */
  conflictExistingId: string | null;
  conflictExistingName: string | null;
}

/** import_ssh_config_preview 返回。 */
export interface SshImportPreview {
  sourcePath: string;
  candidates: SshImportCandidate[];
  warnings?: string[];
}

export interface McpStatusResult {
  serverName?: string;
  serverVersion?: string;
  endpoint?: string;
  dataDir?: string;
  probe?: McpProbeResult | null;
  tools?: McpToolInfo[];
  resources?: McpResourceInfo[];
  prompts?: McpPromptInfo[];
}

/** mcp-tool-approval 事件 payload（v1.5 GUI 弹窗审批）。 */
export interface McpApprovalPrompt {
  request_id: string;
  intent?: string | null;
  command?: string | null;
  consequence?: string | null;
}

/** mcp_get_config / mcp_set_config 返回。 */
export interface McpConfigResult {
  level?: string | null;
  /** v0.20（B1）：授权范围（allowedGroups/allowedTags/deniedAssetIds/allowLocalFs/denyAll）；旧配置无此字段 */
  scope?: {
    allowedGroups?: string[];
    allowedTags?: string[];
    deniedAssetIds?: string[];
    allowLocalFs?: boolean;
    denyAll?: boolean;
  };
}

/** mcp_list_execution_logs 返回条目（execution_log.rs，rename_all=camelCase）。 */
export interface McpExecutionLogEntry {
  id: string;
  timestampMs: number;
  level: string;
  tool: string;
  assetId: string;
  assetName: string;
  host: string;
  port: number;
  username: string;
  command: string;
  intent: string;
  decision: string;
  outcome: string;
  outputSummary: string;
  /** v0.20（A4）：registry 风险等级（readonly/write/destructive）；旧日志为空串 */
  risk?: string;
  /** v0.20（A4）：命中的审批策略分支（shell_exec/remote_write/…）；旧日志为空串 */
  policy?: string;
  /** v0.20（A4）：执行段耗时毫秒（不含审批等待；未执行=0） */
  durationMs?: number;
  /** v0.20（A4）：会话来源 new（B3 会话池后含 gui/pool）；旧日志为空串 */
  sessionSource?: string;
}

// ============================================================
// Gist 同步（sync.rs）
// ============================================================

/** sync_status 返回。 */
export interface SyncStatusResult {
  configured: boolean;
  last_synced_at?: string | null;
  gist_id_masked?: string | null;
  /** 完整 Gist ID（数据定位符，非密钥）：供「换机恢复」复制，新电脑填它找回同一份备份。 */
  gist_id?: string | null;
  pat_configured?: boolean;
  auto_sync_enabled?: boolean;
  sync_credentials?: boolean;
  /** 【v2.7】本机资产自上次同步后是否有改动（保守判定：读不出 mtime/时间一律 true）。
   *  面板据此显示「有改动待推送」并让「推送到云端」成为主操作——此前这个信号只有
   *  后端 pull 判定用，前端看不到，用户不知道该按哪个按钮。 */
  local_has_changes?: boolean;
  /** 【v2.7】本机是否保存了自动生成的恢复密码（决定「查看恢复密码」入口显隐）。 */
  recovery_password_saved?: boolean;
}

/** sync_setup 返回（serde tag="kind"）。 */
export type SyncSetupResult =
  | { kind: 'ConfirmRestore'; token: string; assets: number; groups: number }
  | { kind: 'Created'; gist_id_masked?: string }
  | { kind: 'PulledRemote'; assets_json?: string }
  | { kind: 'AlreadyConfigured'; gist_id_masked?: string };

/** sync_push 返回。 */
export interface SyncPushResult {
  success?: boolean;
  message: string;
  new_rev?: number | null;
}

/** sync_pull 返回（serde tag="decision"）。 */
export type SyncPullResult =
  | { decision: 'NoChange' }
  | {
      decision: 'Pulled';
      assets_json?: string;
      new_rev?: number;
      /** v2.6：本次有 N 项凭据未能写入本机（资产已拉取但密码/私钥不可用）——必须提示用户。 */
      credentials_failed?: number;
    }
  | { decision: 'LocalNewer' }
  | { decision: 'Conflict'; local_json: string; remote_json: string; remote_rev: number; revision: string; conflict_id: string };

/** sync_check_remote_updates 返回。 */
export type RemoteCheckState = 'idle' | 'checking' | 'local_error' | 'unconfigured' | 'unverified' | 'equal'
  | 'newer' | 'missing' | 'unauthorized' | 'unavailable' | 'invalid' | 'rewound' | 'diverged';

export interface RemoteUpdateStatus {
  status: RemoteCheckState;
  gist_id?: string | null;
  revision?: string | null;
  has_updates: boolean;
  local_rev?: number | null;
  remote_rev?: number | null;
}

/** sync_discover_gists 返回项：按文件名标记识别出的备份 Gist 候选（换机恢复免填 Gist ID）。 */
export interface SyncGistCandidate {
  gist_id: string;
  updated_at?: string | null;
}

/** sync store 的冲突暂存（pull 返回 Conflict 时存双方 JSON，字段宽松可选：透传给 IPC）。 */
export interface SyncConflictStash {
  conflictId: string;
  revision: string;
  localJson?: string;
  remoteJson?: string;
  remoteRev?: number;
}

// ============================================================
// UI（ui store）
// ============================================================

/** GlobalModals 注册的弹窗类型字面量联合（10 A7）。 */
export type ModalType =
  | 'assetEditor'
  | 'reauthPassword'
  | 'tunnelCreate'
  | 'gatewayWizard'
  | 'tokenConfig'
  | 'hostKeyVerify'
  | 'keyboardInteractive'
  | 'mcpApproval'
  | 'mcpPanel'
  | 'settings'
  | 'mkdir'
  | 'rename'
  | 'localMkdir'
  | 'localRename'
  | 'confirmDelete'
  | 'confirmFileDelete'
  | 'confirmFileOverwrite'
  | 'renameGroup'
  | 'createGroup'
  | 'moveAsset'
  | 'confirmCloseAssetWindow'
  | 'confirmBatchCloseTabs'
  | 'editorDialog';

/**
 * ui.modal 的 payload。type 约束为已知 ModalType 联合或 null，避免拼错静默落入兜底分支。
 */
export interface ModalState {
  type: ModalType | null;
  asset?: NormalizedConnectionAsset | null;
  payload?: Record<string, unknown> | null;
  onConfirm?: (() => void) | null;
}

export type ToastLevel = 'info' | 'success' | 'warn' | 'error';

export interface ToastAction {
  label: string;
  run: () => void;
}

export interface ToastItem {
  id: number;
  level: string;
  message: string;
  action: ToastAction | null;
  /** 多按钮扩展（下载完成 toast 的「打开」「所在文件夹」）；旧 action 单按钮保持兼容。 */
  actions?: ToastAction[];
}

/** notify 的可选参数（announce 不带 level，保持仅状态栏的旧行为）。 */
export interface NotifyOptions {
  level?: string;
  duration?: number;
  action?: ToastAction | null;
  actions?: ToastAction[];
}

/** backend_status 命令返回（lib.rs BackendStatus）。 */
export interface BackendStatusState {
  ready: boolean;
  mode: string;
}

/** 全局搜索建议（ui store searchState.suggestions 元素）。 */
export type SearchSuggestion =
  | { kind: 'quick-connect'; username: string; host: string; port: number; label: string }
  | { kind: 'asset'; asset: NormalizedConnectionAsset };

/** 全局搜索状态（ui store searchState）。 */
export interface SearchState {
  open: boolean;
  query: string;
  suggestions: SearchSuggestion[];
}

/** 终端内联搜索状态（sessions store terminalSearch）。 */
export interface TerminalSearchState {
  open: boolean;
  query: string;
  direction: string;
  result: string | null;
}

// ─── 弹窗表单态（GlobalModals 与其 Content 子组件共享；编辑态字段的宽松类型
// 由输入控件回传 string 所致，提交时按 saveAsset 入参契约收窄）───

/** 资产编辑表单（tags 编辑态为逗号串，port/auth_method 收 AppInput/AppSelect 的 string 回传）。 */
export interface AssetEditorForm {
  id: string;
  name: string;
  host: string;
  port: number | string;
  username: string;
  auth_method: string | number;
  private_key_path: string;
  group: string;
  tags: string;
  status: string;
  credential_id: string | null;
  passphrase_credential_id: string | null;
  private_key_credential_id: string | null;
  /** v0.20（SSH P0-2）：ProxyJump 跳板主机标识（host / host:port，空=null） */
  jump_host: string | null;
  /** v0.20（SSH P1）：TCP 建连超时秒（空 = 不设） */
  connect_timeout_secs: number | string;
  /** v0.20（SSH P1）：keepalive 间隔秒（空 = 默认 30） */
  keepalive_interval_secs: number | string;
}

/** 资产编辑器的凭据表单（clear* 为「清除已存凭据」标记，与重新输入互斥）。 */
export interface CredentialEditorForm {
  password: string;
  passphrase: string;
  privateKey: string;
  clearPassword: boolean;
  clearPassphrase: boolean;
  clearPrivateKey: boolean;
}

/** 隧道新建表单（端口为 string，提交时 Number() 转换）。 */
export interface TunnelEditorForm {
  name: string;
  kind: string | number;
  local_addr: string;
  local_port: string;
  remote_addr: string;
  remote_port: string;
  auto_start: boolean;
}

import type { metadataRow } from '@/lib/sshImport';
import { buildGroupTree } from '@/lib/assetGroupTree';
import { defineStore } from 'pinia';
import { computed, ref } from 'vue';
import type {
  AssetListResult,
  AssetSaveCredentials,
  ConnectionAssetInput,
  CredentialStatusResult,
  GroupTreeNode,
  ModalState,
  NormalizedConnectionAsset
} from '@/types/domain';
import {
  invokeBackend,
  normalizeAsset,
  slugify
} from '../services/backend';
import { errorMessage } from '../lib/errorMessage';
import { CROSS_WINDOW_EVENTS, emitCrossWindow } from '@/lib/crossWindowEvents';

/** assets store 实际消费的 workbench bridge 最小结构。 */
interface AssetsWorkbenchBridge {
  announce(message: string): unknown;
  modal: ModalState;
  clearFileSelection(): void;
  autoPushIfEnabled(): void | Promise<void>;
  /**
   * selectedAsset 切换通知（files store 消费：重置远程面板残留 + 有会话时自动
   * 加载）。可选：注入方缺该方法时降级为不通知（旧行为）。
   */
  handleAssetSelected?(assetId: string): void;
}
/**
 * useAssetsStore — Wave 2 Step 2.2
 *
 * 从 workbench.js 抽取连接资产相关 state / actions / computed。
 *
 * 跨 store 桥接（lazy getter 注入）：
 *   - workbench.announce(message) / statusMessage
 *   - workbench.modal（saveAsset 完成后清空）
 *   - workbench.clearFileSelection()（selectAsset 时清空 files 选中）
 *
 * localStorage keys（CRITICAL Critic 改进 3，禁重命名）：
 *   - 'myshelltool-assets' 由 useUiStore 管理；assets store 不直接读写
 */
export const useAssetsStore = defineStore('assets', () => {
  // ============================================================
  // State（原 workbench.js:34-53）
  // ============================================================
  const assetSource = ref<AssetListResult>({ source: 'loading', count: 0 });
  const assets = ref<NormalizedConnectionAsset[]>([]);
  const selectedAssetId = ref<string | null>(null);
  const githubPatConfigured = ref(false);
  // 显式声明的分组路径（含空分组）。后端 ConnectionAssetStore.groups 同步而来。
  // asset.group 仅存路径字符串，无 asset 的分组刷新后丢失，故用独立列表持久化。
  const declaredGroups = ref<string[]>([]);
  let listRevision = 0;

  // ============================================================
  // 跨 store 桥接（lazy）
  // ============================================================
  let workbenchBridge: AssetsWorkbenchBridge | null = null;
  function attachWorkbench(store: AssetsWorkbenchBridge) {
    workbenchBridge = store;
  }
  function wb(): AssetsWorkbenchBridge {
    if (!workbenchBridge) {
      throw new Error('assets store: workbench bridge not attached. Call assetsStore.attachWorkbench(workbenchStore) at App.vue init.');
    }
    return workbenchBridge;
  }
  /**
   * 广播资产库变更（v0.21 B1 跨窗口同步）。
   * 事件接收方 reloadAssets({ broadcast: false }) 回读磁盘，保证最终一致；
   * 本窗口不依赖事件（本地已更新），失败也只是其它窗口稍后刷新才看到。
   */
  function broadcastAssetsChanged() {
    // 本窗口写入也会使此前发出的跨窗回读过期，包括仅调整分组顺序的操作。
    listRevision++;
    void emitCrossWindow(CROSS_WINDOW_EVENTS.ASSETS_CHANGED, { count: assets.value.length });
  }

  function announce(message: string) {
    if (workbenchBridge && typeof workbenchBridge.announce === 'function') {
      return workbenchBridge.announce(message);
    }
    // eslint-disable-next-line no-console
    console.log('[assets] announce:', message);
  }

  /**
   * v1.6 自动同步 helper：资产写操作完成后调用，经 workbench bridge 触发
   * syncStore.autoPushIfEnabled。bridge 未注入时静默跳过（启动序列尚未完成）。
   */
  function maybeAutoPush() {
    if (workbenchBridge && typeof workbenchBridge.autoPushIfEnabled === 'function') {
      workbenchBridge.autoPushIfEnabled();
    }
  }

  // ============================================================
  // Computed（原 workbench.js:85-100）
  // ============================================================
  const selectedAsset = computed(() => assets.value.find(asset => asset.id === selectedAssetId.value) || assets.value[0] || null);

  // ------------------------------------------------------------
  // 分组嵌套树：asset.group 用 '/' 分隔层级（如 "生产/数据库/主"）。
  // buildGroupTree 把扁平 asset 列表 + 显式分组声明聚合成递归树。
  //
  // 树根 root = { name:'', path:'', children:[...], items:[] }
  // 节点     = { name, path, parent, children:[], items:[] }
  // 「未分组」是保留顶级节点，path='未分组'，始终置于 children 末尾。
  //
  // 算法：
  //   1. 收集所有路径 = declaredGroups ∪ 所有 asset.group（排除「未分组」）。
  //   2. 按 '/' 拆分递归 ensureNode(path)，维护 path→node 映射，挂到 parent.children。
  //   3. 每个 asset 推入 nodeMap.get(asset.group).items；group==='未分组' 推入未分组节点。
  //   4. 节点顺序：路径按首次出现顺序（声明优先，asset.group 补充）。
  // ------------------------------------------------------------

  const groupedAssets = computed(() => buildGroupTree(assets.value, declaredGroups.value));

  const assetSourceText = computed(() => `${assetSource.value.source || assetSource.value.mode || 'unknown'} · ${assetSource.value.count ?? assets.value.length} 项`);
  const syncText = computed(() => githubPatConfigured.value ? 'PAT 已配置' : 'PAT 未配置');

  // ============================================================
  // Actions
  // ============================================================
  function selectAsset(id: string, announceSelection = true) {
    if (!assets.value.some(asset => asset.id === id)) return;
    selectedAssetId.value = id;
    // 切换 asset 必须清空选择 — 调用 workbench bridge（workbench 转发到 files store）
    if (workbenchBridge && typeof workbenchBridge.clearFileSelection === 'function') {
      workbenchBridge.clearFileSelection();
    }
    // 文件面板归属联动：重置上一资产的远程目录残留，新资产有会话时自动加载。
    // 漏通知的表现：连接第二个资产后面板仍显示第一个资产的目录。
    try {
      workbenchBridge?.handleAssetSelected?.(id);
    } catch { /* files 侧刷新失败不影响选中 */ }
    if (announceSelection && selectedAsset.value) announce('已选择连接：' + selectedAsset.value.name);
  }

  function credentialIdFor(assetId: string, kind: string) {
    return `${assetId}:${kind}`;
  }

  /** id 消歧后缀：base 空着就原样用，否则 base-2、base-3…（本 store 既有命名风格）。 */
  function dedupeId(base: string, used: Set<string>) {
    let candidate = base;
    let index = 2;
    while (used.has(candidate)) {
      candidate = base + '-' + index;
      index += 1;
    }
    used.add(candidate);
    return candidate;
  }

  // 载入列表归一化：normalizeAsset 对无 id 资产以 name / host 的 slug 兜底，两条 slug
  // 相同的资产（重名主机；「生产 Web」与「生产-Web」）于是拿到同一个 id。id 既是
  // save_connection_asset 的 upsert 键，又是凭据键名前缀（credentialIdFor）——碰撞的
  // 真实损失：后保存的资产静默覆盖先有那份、两个资产共用一份凭据（A 的密码被 B 的
  // 保存覆盖，表现是「连接成功但用的是另一台的密码」）。故载入即消歧：首个出现的 id
  // 保持不变，后续碰撞项追加 -2 / -3；只改 id，不动其它字段，不丢数据。
  function normalizeAssetList(rawList?: AssetListResult['assets']): NormalizedConnectionAsset[] {
    const list = (rawList || []).map(normalizeAsset);
    const seen = new Set<string>();
    let dupes = 0;
    for (const asset of list) {
      const id = dedupeId(asset.id, seen); // 已占用则追加 -2 / -3
      if (id !== asset.id) { asset.id = id; dupes += 1; }
    }
    if (dupes) console.warn(`[assets] 检测到 ${dupes} 个重复资产 id，已自动消歧`);
    return list;
  }

  // 生成新资产 id；查重依据默认取内存列表，新建路径传磁盘 ∪ 内存（见 saveAsset）。
  function uniqueAssetId(name?: string, host?: string, takenIds?: ReadonlySet<string>) {
    return dedupeId(slugify(name || host || 'asset'), new Set(takenIds ?? assets.value.map(item => item.id)));
  }

  // 使用后端原始记录复核旧值，避免 UI 默认分组和时间文案改变比较结果。
  function previousAsset(id: string) {
    const previous = assetSource.value.assets?.find(item => item.id === id);
    if (!previous) throw new Error('连接已变化，请刷新资产后重试');
    // 其他窗口可能在编辑器或删除确认框停留期间更新了本机列表。
    const opened = wb().modal.asset;
    // 连接成功只在界面刷新上次连接时间，不应使刚打开的编辑器失效。
    if (opened?.id === id && JSON.stringify(normalizeAsset({ ...opened, last_connected: previous.last_connected })) !== JSON.stringify(normalizeAsset(previous))) {
      throw new Error('连接在打开弹窗后已变化，请关闭弹窗并核对最新内容');
    }
    return previous;
  }

  async function saveAsset(input: ConnectionAssetInput, credentials: AssetSaveCredentials = {}, idBase?: string) {
    const previous = input.id ? previousAsset(input.id) : null;
    let id = input.id;
    if (!id) {
      // 检查失败不能降级成仅在内存中查重。真正的插入条件由后端在写锁内复核。
      const disk = await invokeBackend<AssetListResult>('list_connection_assets');
      if (!Array.isArray(disk.assets)) throw new Error('无法核对本机连接，已停止保存');
      const diskIds = new Set([...normalizeAssetList(disk.assets), ...assets.value].map(asset => asset.id));
      id = uniqueAssetId(idBase || input.name, input.host, diskIds);
    }
    const item = normalizeAsset({
      ...input,
      id,
      last_connected: previous?.last_connected || '从未'
    });
    const result = await invokeBackend<AssetListResult>('save_connection_asset', {
      asset: item,
      edit: { previous, credentials }
    });
    assets.value = normalizeAssetList(result.assets);
    declaredGroups.value = result.groups || [];
    assetSource.value = { ...result, count: result.count ?? result.assets?.length ?? assets.value.length };
    selectAsset(item.id, false);
    wb().modal = { type: null, asset: null };
    announce('连接资产已保存：' + item.name);
    broadcastAssetsChanged();
    maybeAutoPush(); // v1.6 自动同步（moveAsset/duplicateAsset 复用本函数，自动覆盖）
  }

  // ------------------------------------------------------------
  // 删除与凭据清理在同一次后端操作中完成，失败保留原资产和凭据。
  // ------------------------------------------------------------
  async function deleteAsset(id: string) {
    const target = assets.value.find(asset => asset.id === id);
    const result = await invokeBackend<AssetListResult>('delete_connection_asset', {
      id, previous: previousAsset(id)
    });
    assets.value = normalizeAssetList(result.assets);
    declaredGroups.value = result.groups || [];
    assetSource.value = { ...result, count: result.count ?? result.assets?.length ?? assets.value.length };
    // 删除当前选中项后，回退到首项（或空）
    if (selectedAssetId.value === id) {
      selectedAssetId.value = assets.value[0]?.id || null;
    }
    wb().modal = { type: null, asset: null };
    announce('已删除连接资产：' + (target?.name || id));
    broadcastAssetsChanged();
    maybeAutoPush();
  }

  // ------------------------------------------------------------
  // 外部（当前唯一调用方：sync store 的 pull / resolveConflict / setup）把
  // connection-assets.json 整体改写成另一份数据后，前端内存态**必须重载**：
  // 后端已写盘 ≠ 前端列表已同步。不重载的后果不是「显示旧数据」这么轻——
  // uniqueAssetId 是在旧列表里查重的，会生成一个磁盘上已存在的 id，
  // save_connection_asset 以 upsert 静默覆盖刚拉取来的资产。
  //
  // 归属层说明：资产生命周期（assets/declaredGroups/assetSource）的 owner 是
  // 本 store，故载入逻辑写在这里；sync store 经 workbench bridge 注入调用，
  // 不直接 import（AGENTS.md §4.2 禁止循环 import）。
  // ------------------------------------------------------------
  async function reloadAssets({ broadcast = true }: { broadcast?: boolean } = {}) {
    // 同步命令返回时已经落盘。本窗口读盘失败也不能阻止其他窗口刷新。
    if (broadcast) broadcastAssetsChanged();
    const revision = ++listRevision;
    const result = await invokeBackend<AssetListResult>('list_connection_assets');
    if (revision !== listRevision) return false;
    assets.value = normalizeAssetList(result.assets);
    declaredGroups.value = result.groups || [];
    assetSource.value = { ...result, count: result.count ?? result.assets?.length ?? assets.value.length };
    // 选中项若在拉取后的列表里已不存在，回落到首项（与 deleteAsset 的回退口径一致）；
    // 仍存在则保持用户当前选择。
    if (!selectedAssetId.value || !assets.value.some(asset => asset.id === selectedAssetId.value)) {
      selectedAssetId.value = assets.value[0]?.id || null;
    }
    return true;
  }

  // ------------------------------------------------------------
  // 复制连接资产：生成新 id（原名加 -copy 后缀），不带凭据（安全），
  // 重置 last_connected。直接落库，不开编辑器。
  // ------------------------------------------------------------
  async function duplicateAsset(asset: NormalizedConnectionAsset) {
    try {
      await saveAsset(
        {
          ...asset,
          id: undefined,
          name: asset.name + ' (副本)',
          credential_id: null,
          passphrase_credential_id: null,
          private_key_credential_id: null,
          last_connected: '从未'
        },
        {},
        asset.name + '-copy'
      );
    } catch (error) {
      announce('复制连接失败：' + errorMessage(error));
      return;
    }
    // 副本不带凭据（credential 三字段显式置空）——提示里说清，避免用户
    // 拿副本直连才发现没有密码/私钥（真机验收 2026-09-23 的困惑反馈）。
    announce('已复制连接资产：' + asset.name + ' (副本，不含密码/私钥等凭据，连接前请编辑补充)');
  }

  // ------------------------------------------------------------
  // 移动单个资产到目标分组（单条，复用 saveAsset，无需新命令）。
  // ------------------------------------------------------------
  async function moveAsset(id: string, newGroup: string) {
    const asset = assets.value.find(a => a.id === id);
    if (!asset) return;
    await saveAsset({ ...asset, group: newGroup }, {});
    announce('已移动连接到分组：' + newGroup);
  }

  // ------------------------------------------------------------
  // 分组批量操作（重命名 / 解散 / 新建）—— 走后端批量命令，
  // 一次写盘更新所有匹配 asset，原子且高效。
  // ------------------------------------------------------------
  async function renameGroup(oldPath: string, newPath: string) {
    const result = await invokeBackend<AssetListResult>('rename_asset_group', { oldPath, newPath });
    assets.value = normalizeAssetList(result.assets);
    declaredGroups.value = result.groups || [];
    assetSource.value = { ...result, count: result.count ?? result.assets?.length ?? assets.value.length };
    wb().modal = { type: null };
    announce('分组已重命名：' + oldPath + ' → ' + newPath);
    broadcastAssetsChanged();
    maybeAutoPush();
  }

  async function dissolveGroup(path: string) {
    const result = await invokeBackend<AssetListResult>('dissolve_asset_group', { path });
    assets.value = normalizeAssetList(result.assets);
    declaredGroups.value = result.groups || [];
    assetSource.value = { ...result, count: result.count ?? result.assets?.length ?? assets.value.length };
    announce('分组已解散：' + path);
    broadcastAssetsChanged();
    maybeAutoPush();
  }

  async function createGroup(path: string) {
    const result = await invokeBackend<AssetListResult>('create_asset_group', { path });
    assets.value = normalizeAssetList(result.assets);
    declaredGroups.value = result.groups || [];
    assetSource.value = { ...result, count: result.count ?? result.assets?.length ?? assets.value.length };
    wb().modal = { type: null };
    announce('已新建分组：' + path);
    broadcastAssetsChanged();
    maybeAutoPush();
  }

  // ------------------------------------------------------------
  // 重排分组顺序（支撑拖拽排序）。orderedPaths 是全部 group 路径的新顺序
  // （扁平，父在子前，DFS 先序）。后端要求它是当前 declaredGroups 的一个排列，
  // 否则报错且不落盘（保护：前端漏传不丢分组）。
  // ------------------------------------------------------------
  async function reorderGroups(orderedPaths?: string[] | null) {
    const next = (orderedPaths || []).filter(p => p && p !== '未分组');
    // 乐观本地更新：若集合匹配则立即重排 declaredGroups，避免拖拽后视觉回弹。
    const curSet = new Set(declaredGroups.value);
    const nextSet = new Set(next);
    const setsEqual = curSet.size === nextSet.size && [...nextSet].every(p => curSet.has(p));
    if (!setsEqual) {
      announce('分组排序失败：传入分组与现有不一致');
      return;
    }
    try {
      const result = await invokeBackend<AssetListResult>('reorder_asset_groups', { paths: next });
      declaredGroups.value = result.groups || [];
      broadcastAssetsChanged();
      maybeAutoPush();
    } catch (error) {
      announce('分组排序失败：' + errorMessage(error));
    }
  }

  async function saveToken(secret: string) {
    if (!secret.trim()) {
      announce('token 不能为空');
      return false;
    }
    await invokeBackend('save_credential', { id: 'github-pat', secret });
    const status = await invokeBackend<CredentialStatusResult>('get_credential_status', { id: 'github-pat' });
    githubPatConfigured.value = Boolean(status.exists);
    announce('同步配置已保存，本地安全存储：' + (githubPatConfigured.value ? '已配置' : '未配置'));
    return true;
  }

  async function deleteToken() {
    await invokeBackend('delete_credential', { id: 'github-pat' });
    githubPatConfigured.value = false;
    announce('已清除本地安全存储中的 token');
  }

  /**
   * 刷新 github-pat 配置状态（Device Flow 登录成功后由 useGithubDeviceLogin 调用；
   * 写法同 saveToken：get_credential_status → exists 布尔）。
   */
  async function refreshGithubPatStatus() {
    const status = await invokeBackend<CredentialStatusResult>('get_credential_status', { id: 'github-pat' });
    githubPatConfigured.value = Boolean(status.exists);
  }

  // ============================================================
  // v0.20（SSH P0-1）：OpenSSH config 导入对话框开关。
  // 预览/导入流程在 lib/sshImport.ts（store 只持状态——450+ 行贴线纪律）。
  // ============================================================
  async function importMetadata(rows: ReturnType<typeof metadataRow>[]) {
    const result = await invokeBackend<AssetListResult>('import_connection_metadata', { rows });
    assets.value = normalizeAssetList(result.assets);
    declaredGroups.value = result.groups || [];
    assetSource.value = { ...result, count: assets.value.length };
    if (!selectedAssetId.value && assets.value.length) selectAsset(assets.value[0].id, false);
    broadcastAssetsChanged();
    maybeAutoPush();
  }

  const importDialogOpen = ref(false);
  function openImportDialog() {
    importDialogOpen.value = true;
  }
  function closeImportDialog() {
    importDialogOpen.value = false;
  }

  return {
    // state
    assetSource,
    assets,
    selectedAssetId,
    githubPatConfigured,
    declaredGroups,
    importDialogOpen, importMetadata,
    // computed
    selectedAsset,
    groupedAssets,
    assetSourceText,
    syncText,
    // bridge
    attachWorkbench,
    // actions
    selectAsset,
    credentialIdFor,
    uniqueAssetId,
    /**
     * 列表级归一化（含重复 id 消歧）。对外导出是因为**启动载入**发生在
     * workbench 的初始化里（`workbench.ts` 的 `Promise.all` 之后直接赋值
     * assetsStore.assets），不属于本 store 的任何 action——若那条路径漏掉消歧，
     * 磁盘上两个同 slug 的无 id 资产在启动后就会同 id，编辑其一会 upsert 覆盖
     * 另一个并共用 `credentialIdFor(id, ...)` 的凭据键。
     */
    normalizeAssetList,
    saveAsset,
    deleteAsset,
    reloadAssets,
    duplicateAsset,
    moveAsset,
    renameGroup,
    dissolveGroup,
    createGroup,
    reorderGroups,
    saveToken,
    deleteToken,
    refreshGithubPatStatus,
    // v0.20（SSH P0-1）导入
    openImportDialog,
    closeImportDialog
  };
});

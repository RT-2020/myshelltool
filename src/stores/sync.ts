import { defineStore } from 'pinia';
import { computed, ref } from 'vue';
import type {
  NotifyOptions,
  RemoteCheckState,
  RemoteUpdateStatus,
  SyncConflictStash,
  SyncPullResult,
  SyncPushResult,
  SyncSetupResult,
  SyncStatusResult
} from '@/types/domain';
import { invokeBackend, isTauriRuntime } from '../services/backend';
import { errorMessage } from '../lib/errorMessage';
import { bindAutoSyncQueueContext, enqueueAutoPush } from '@/lib/autoSyncQueue';

/** sync store 实际消费的 workbench bridge 最小结构。
 *  assetsStore：拉取/冲突解决后必须重载前端资产内存态（见 reloadAssetsFromBackend）。 */
interface SyncWorkbenchBridge {
  announce?(message: string, opts?: NotifyOptions): unknown;
  assetsStore?(): { reloadAssets(): Promise<boolean> } | null;
}

/**
 * useSyncStore — v1.3 Gist 同步前端状态 + actions（v1.6 增自动同步）。
 *
 * 对接 src-tauri/src/sync.rs 的 10 个命令（v1.6 +3：auto_sync 三件套）。负责：
 * - 同步状态展示（sync_status → 状态栏真实同步状态）
 * - push/pull/冲突解决/重置密码/清空 的 action 封装
 * - 冲突暂存（pull 返回 Conflict 时存双方 JSON，供冲突框展示后选择）
 * - v1.6 自动同步：enable/disable + 会话密钥路径 push/pull（无需主密码）+ 远端更新探测
 *
 * 与 assets store 的关系：assets 的写操作完成后调 maybeAutoPush（经 workbench bridge），
 * 触发本 store 的 autoPushIfEnabled —— 若 autoSyncEnabled 则后台 push（不打断用户操作，结果经 toast 告知）。
 */
export const useSyncStore = defineStore('sync', () => {
  // ============================================================
  // State
  // ============================================================
  const status = ref<SyncStatusResult | null>(null); // sync_status 返回
  const loading = ref(false); // 操作进行中（防重复）
  /**
   * 【v2.7】当前在跑的是哪个动作（'push' | 'pull' | null）。
   * 面板据此把进行方向画出来（rail 上箭头朝外/朝内）并给对应按钮"推送中…"文案 ——
   * 只有一个 loading 布尔值时，界面只能含糊地说「同步中…」，用户看不出数据在往哪走。
   */
  const activeOp = ref<'push' | 'pull' | null>(null);
  const lastMessage = ref(''); // 最近操作结果文案（成功/失败）
  // 冲突暂存：pull 返回 Conflict 时存，冲突框据此展示 + 用户选择后清空
  const conflict = ref<SyncConflictStash | null>(null);
  let generation = 0;
  let localRevision = 0;
  const remoteCheck = ref<RemoteCheckState>('idle');
  function beginOperation() {
    generation++;
    remoteCheck.value = 'idle';
    loading.value = true;
  }
  function endOperation() {
    loading.value = false;
    void checkRemoteUpdates({ announce: false });
  }
  const remoteHasUpdates = computed(() => ['newer', 'diverged'].includes(remoteCheck.value));
  const canPush = computed(() => remoteCheck.value === 'equal' && !loading.value && !conflict.value);

  // ============================================================
  // Computed
  // ============================================================
  const configured = computed(() => Boolean(status.value?.configured));
  const patConfigured = computed(() => Boolean(status.value?.pat_configured));
  const lastSyncedAt = computed(() => status.value?.last_synced_at ?? null);
  const gistIdMasked = computed(() => status.value?.gist_id_masked ?? null);
  // v1.6：是否启用自动同步（会话密钥已派生）
  const autoSyncEnabled = computed(() => Boolean(status.value?.auto_sync_enabled));
  // 【v2.7】本机是否有未推送改动（后端保守判定）——面板据此决定"该按哪个按钮"
  const localHasChanges = computed(() => Boolean(status.value?.local_has_changes));
  // 【v2.7】本机是否保存了自动生成的恢复密码（用户手输的密码一律不保存）
  const recoveryPasswordSaved = computed(() => Boolean(status.value?.recovery_password_saved));
  // 是否同步凭据与私钥（默认 true）
  const syncCredentialsEnabled = computed(() => status.value?.sync_credentials ?? true);
  // 状态栏同步文案：优先真实同步状态，回退 PAT 配置状态
  const syncText = computed(() => {
    if (loading.value) return '同步中…';
    if (lastMessage.value) return lastMessage.value;
    if (configured.value) return autoSyncEnabled.value ? '同步已配置（自动）' : '同步已配置';
    if (patConfigured.value) return 'PAT 已配置';
    return '未配置同步';
  });

  // ============================================================
  // Actions
  // ============================================================

  /**
   * 后端已把 connection-assets.json 整体改写（pull / 远端覆盖本地冲突 / setup 拉取
   * 远端）后，重载前端资产内存态——**后端写盘 ≠ 前端状态已同步**。
   *
   * 不重载的后果不只是「列表显示旧数据」：uniqueAssetId 在旧列表里查重，会生成
   * 一个磁盘上已存在的 id，随后的 save_connection_asset upsert 会静默覆盖刚拉取
   * 来的资产（主机/用户名被改，凭据引用也可能错位）。
   *
   * 桥未注入时（单元测试/启动序列未完成）不静默吞：打日志留痕，且不假装成功。
   */
  async function reloadAssetsFromBackend(): Promise<boolean> {
    const assetsStore = workbenchBridge?.assetsStore?.();
    if (!assetsStore) {
      // 不静默吞：toast 已说「拉取成功」而列表是旧的，正是本轮要修的缺陷形态
      flashMessage('资产已恢复，但列表未重载，请重新打开应用', 'error');
      return false;
    }
    try {
      if (!await assetsStore.reloadAssets()) {
        flashMessage('备份已落盘，期间资产又有变动，请核对当前列表。', 'warn');
        return false;
      }
      return true;
    } catch (error) {
      flashMessage('备份已落盘，但本机列表重载失败。请重新打开应用后核对资产。', 'error');
      return false;
    }
  }

  /** 本地、远端检查共用序号，迟到的结果不得改变新账号或新备份的状态。 */
  async function refreshStatus(): Promise<void> {
    await loadStatus(++generation);
  }

  async function loadStatus(request: number) {
    if (!isTauriRuntime()) return;
    remoteCheck.value = 'checking';
    try {
      const next = await invokeBackend<SyncStatusResult>('sync_status');
      if (request !== generation) return;
      if (next.gist_id !== status.value?.gist_id || !next.pat_configured) conflict.value = null;
      status.value = next;
      remoteCheck.value = next.configured ? 'idle' : 'unconfigured';
    } catch {
      if (request === generation) remoteCheck.value = 'local_error';
    }
  }

  /**
   * 首次设置同步。
   * @param masterPassword 主密码
   * @param gistId 可选已有 gist_id（换机器场景）
   * @returns SyncSetupResult（Created/PulledRemote/AlreadyConfigured）；loading 中或失败返回 null
   */
  async function setup(masterPassword: string, gistId?: string, confirmRestore?: string): Promise<SyncSetupResult | null> {
    if (loading.value) return null;
    beginOperation();
    lastMessage.value = '';
    try {
      const result = await invokeBackend<SyncSetupResult>('sync_setup', {
        masterPassword,
        gistId: gistId || null,
        confirmRestore: confirmRestore || null
      });
      if (result.kind === 'ConfirmRestore') return result;
      await refreshStatus();
      // PulledRemote：后端已用远端数据覆盖本地 connection-assets.json，必须重载前端列表
      if (result.kind === 'PulledRemote' && !await reloadAssetsFromBackend()) return null;
      flashMessage(result.kind === 'Created' ? '✓ 同步已配置（新 Gist）'
        : result.kind === 'PulledRemote' ? '✓ 已拉取远端数据'
        : '同步已配置，无需重复设置', result.kind === 'AlreadyConfigured' ? 'info' : 'success');
      return result;
    } catch (error) {
      flashMessage(`✗ ${errorMessage(error)}`, 'error');
      return null;
    } finally {
      endOperation();
    }
  }

  /**
   * 推送本地资产到 Gist。
   * @param masterPassword 主密码。v1.6：留空时走会话密钥路径（自动同步）。
   */
  async function push(masterPassword = ''): Promise<SyncPushResult | null> {
    if (loading.value) return null;
    beginOperation();
    activeOp.value = 'push';
    lastMessage.value = '';
    try {
      const result = await invokeBackend<SyncPushResult>('sync_push', { masterPassword });
      await refreshStatus();
      flashMessage(result.message, 'success');
      return result;
    } catch (error) {
      flashMessage(`✗ 推送失败：${errorMessage(error)}`, 'error');
      return null;
    } finally {
      endOperation();
      activeOp.value = null;
    }
  }

  /**
   * 拉取 Gist + 冲突检测。
   * @param masterPassword 主密码。v1.6：留空时走会话密钥路径。
   * 返回 Conflict 时存入 conflict 暂存区（供冲突框展示）。
   * @returns SyncPullResult 的 decision；loading 中或失败返回 null
   */
  async function pull(masterPassword = ''): Promise<SyncPullResult | null> {
    if (loading.value) return null;
    const revision = localRevision;
    beginOperation();
    activeOp.value = 'pull';
    lastMessage.value = '';
    try {
      const result = await invokeBackend<SyncPullResult>('sync_pull', { masterPassword });
      await refreshStatus();
      if (revision !== localRevision && result.decision !== 'Pulled') {
        flashMessage('本机资产已变化，请重新拉取并核对差异。', 'warn');
        return null;
      }
      switch (result.decision) {
        case 'NoChange':
          flashMessage('已是最新（双方都无变更）', 'info');
          break;
        case 'Pulled':
          // 后端已写盘（connection-assets.json = 远端数据），必须重载前端内存态，
          // 否则「✓ 已拉取」toast 与陈旧列表并存，后续 upsert 会覆盖刚拉取的资产
          if (!await reloadAssetsFromBackend()) return null;
          // 凭据未完全恢复时不能只说「已拉取」：用户会以为可以直接连，
          // 实际连接以「认证失败」表现（后端已在日志写明是哪几项）。
          if (result.credentials_failed) {
            flashMessage(
              `✓ 已拉取远端数据（rev ${result.new_rev}），但 ${result.credentials_failed} 项凭据未能恢复到本机（这些资产连接时会认证失败，请重新输入密码）`,
              'warn'
            );
          } else {
            flashMessage(`✓ 已拉取远端数据（rev ${result.new_rev}）`, 'success');
          }
          break;
        case 'LocalNewer':
          flashMessage('本地比远端新，建议推送', 'info');
          break;
        case 'Conflict':
          // 存入冲突暂存区，前端据此弹冲突框
          conflict.value = {
            localJson: result.local_json,
            remoteJson: result.remote_json,
            remoteRev: result.remote_rev,
            revision: result.revision,
            conflictId: result.conflict_id
          };
          break;
      }
      return result;
    } catch (error) {
      flashMessage(`✗ 拉取失败：${errorMessage(error)}`, 'error');
      return null;
    } finally {
      endOperation();
      activeOp.value = null;
    }
  }

  /**
   * 解决冲突（用户在冲突框选择后调）。
   * @param masterPassword 主密码。v1.6：留空时走会话密钥路径。
   * @param choice 'local' | 'remote'
   */
  async function resolveConflict(masterPassword = '', choice: string) {
    if (!conflict.value) return;
    if (loading.value) return;
    beginOperation();
    try {
      await invokeBackend('sync_resolve_conflict', {
        masterPassword,
        choice,
        conflictId: conflict.value.conflictId
      });
      conflict.value = null;
      await refreshStatus();
      if (choice === 'remote' && !await reloadAssetsFromBackend()) return;
      flashMessage(choice === 'local' ? '✓ 已用本地覆盖远端' : '✓ 已用远端覆盖本地', 'success');
    } catch (error) {
      conflict.value = null;
      flashMessage('冲突处理失败，请重新拉取。' + errorMessage(error), 'error');
      return;
    } finally {
      endOperation();
    }
  }

  /** 重置主密码（需旧密码验证）。重置后若已启用自动同步，会话密钥自动重新派生。 */
  async function resetMasterPassword(oldPassword: string, newPassword: string) {
    if (loading.value) return;
    beginOperation();
    try {
      await invokeBackend('sync_reset_master_password', {
        oldPassword,
        newPassword
      });
      flashMessage('✓ 主密码已重置', 'success');
      return true;
    } catch (error) {
      flashMessage(`✗ ${errorMessage(error)}`, 'error');
      return null;
    } finally {
      endOperation();
    }
  }

  /** 清空同步配置（忘了主密码的逃生口）。同时清除会话密钥。 */
  async function clearSync() {
    if (loading.value) return;
    beginOperation();
    try {
      await invokeBackend('sync_clear');
      conflict.value = null;
      await refreshStatus();
      flashMessage('已清空同步配置', 'info');
    } catch (error) {
      flashMessage(`✗ ${errorMessage(error)}`, 'error');
      return null;
    } finally {
      endOperation();
    }
  }

  /** 清空冲突暂存区（用户在冲突框点"取消"）。 */
  function dismissConflict() {
    conflict.value = null;
  }

  // ============================================================
  // v1.6 自动同步 actions（恢复密码的生成/查看在 useSyncRecoveryPassword：
  // 那两个动作只服务首次设置与换机恢复两处界面，且要保证明文不常驻 store）
  // ============================================================

  /** 使用已核验的备份派生本机密钥。启用免密不额外覆盖备份。 */
  async function enableAutoSync(masterPassword: string) {
    if (loading.value) return false;
    beginOperation();
    lastMessage.value = '';
    try {
      await invokeBackend('sync_enable_auto_sync', { masterPassword });
      await refreshStatus();
      flashMessage('已启用自动同步', 'success');
      return true;
    } catch (error) {
      flashMessage(`✗ ${errorMessage(error)}`, 'error');
      return false;
    } finally {
      endOperation();
    }
  }

  // ============================================================
  /** 关闭自动同步：删除会话密钥。 */
  async function disableAutoSync() {
    if (loading.value) return false;
    beginOperation();
    try {
      await invokeBackend('sync_disable_auto_sync');
      await refreshStatus();
      flashMessage('已关闭自动同步', 'info');
      return true;
    } catch (error) {
      flashMessage(`✗ ${errorMessage(error)}`, 'error');
      return false;
    } finally {
      endOperation();
    }
  }

  async function checkRemoteUpdates(opts?: { announce?: boolean }) {
    if (!isTauriRuntime()) return;
    const request = ++generation;
    await loadStatus(request);
    if (request !== generation || remoteCheck.value === 'local_error' || !configured.value) return;
    const id = status.value?.gist_id;
    remoteCheck.value = 'checking';
    if (!patConfigured.value) {
      remoteCheck.value = 'unauthorized';
      return;
    }
    try {
      const result = await invokeBackend<RemoteUpdateStatus>('sync_check_remote_updates');
      if (request !== generation || id !== status.value?.gist_id) return;
      if (!id || result.gist_id !== id) {
        remoteCheck.value = 'unverified';
        conflict.value = null;
        return;
      }
      if (conflict.value && result.revision && conflict.value.revision !== result.revision) {
        conflict.value = null;
        flashMessage('备份已变化，请重新拉取并确认差异', 'warn');
      }
      const equal = result.local_rev != null && result.local_rev === result.remote_rev && !!result.revision;
      remoteCheck.value = result.status === 'equal' && !equal ? 'invalid' : result.status || 'unverified';
      if (remoteHasUpdates.value && opts?.announce !== false) {
        workbenchBridge?.announce?.('云端备份有变化，请在设置中拉取并核对', { level: 'info' });
      }
    } catch {
      if (request === generation) remoteCheck.value = 'unavailable';
    }
  }

  function invalidateLocalReview() {
    localRevision++;
    if (!conflict.value) return false;
    conflict.value = null;
    flashMessage('本机资产已变化，请重新拉取并核对差异。', 'warn');
    return true;
  }

  function onExternalAssetsChanged() {
    invalidateLocalReview();
    // 发起写入的窗口负责推送。接收方只检查状态，避免广播触发重复写入。
    if (!loading.value) void checkRemoteUpdates({ announce: false });
  }

  /**
   * 资产写操作后自动推送（v1.6 核心：经 workbench bridge 由 assets store 调用）。
   *
   * - 仅在 autoSyncEnabled 时触发；走会话密钥路径（masterPassword 留空）
   * - **不弹窗、不阻塞**：不 await（调用方 fire-and-forget），不打断用户资产操作
   * - 本窗口的保存请求由 autoSyncQueue 合并。
   */
  async function autoPushIfEnabled() {
    if (!isTauriRuntime()) return;
    if (invalidateLocalReview() || !autoSyncEnabled.value) {
      void checkRemoteUpdates({ announce: false });
      return;
    }
    enqueueAutoPush();
  }

  // ============================================================
  // 跨 store 桥接（lazy）—— assets store / workbench 调用
  // ============================================================
  let workbenchBridge: SyncWorkbenchBridge | null = null;
  function attachWorkbench(bridge: SyncWorkbenchBridge) {
    workbenchBridge = bridge;
  }

  // 自动推送队列的依赖透传（绑定式 ctx，先例 terminalLifecycle）：
  // announce 经闭包惰性读 workbenchBridge，attachWorkbench 前调用也不悬空。
  bindAutoSyncQueueContext({
    refreshStatus,
    canContinue: () => autoSyncEnabled.value && !conflict.value && !loading.value,
    recheck: () => checkRemoteUpdates({ announce: false }),
    announce: (message, opts) => workbenchBridge?.announce?.(message, opts)
  });

type SyncNoticeLevel = 'info' | 'success' | 'warn' | 'error';

function flashMessage(msg: string, level: SyncNoticeLevel = 'info') {
  lastMessage.value = msg;
  // 状态栏徽章沿用旧行为：提示/成功类 4 秒后自动清除，警告/错误保留待用户处理
  if (level === 'info' || level === 'success') {
    setTimeout(() => { if (lastMessage.value === msg) lastMessage.value = ''; }, 4000);
  }
  // 同步是后台动作，结果只在状态栏徽章上一闪而过等于没有反馈——同时出 toast
  workbenchBridge?.announce?.(msg, { level });
}

  /**
   * 切换是否同步凭据与托管私钥。
   * @param enabled 是否开启
   */
  async function setSyncCredentialsEnabled(enabled: boolean) {
    if (!isTauriRuntime()) return;
    try {
      await invokeBackend('sync_set_credentials_enabled', { enabled });
      await checkRemoteUpdates({ announce: false });
      flashMessage(enabled ? '✓ 已开启凭据与私钥同步' : '已关闭凭据与私钥同步（仅同步资产元数据）', enabled ? 'success' : 'info');
    } catch (error) {
      flashMessage(`✗ 操作失败：${errorMessage(error)}`, 'error');
    }
  }

  return {
    // state
    status, loading, lastMessage, conflict, remoteHasUpdates, remoteCheck, canPush, activeOp,
    // computed
    configured, patConfigured, lastSyncedAt, gistIdMasked, autoSyncEnabled, localHasChanges, recoveryPasswordSaved, syncCredentialsEnabled, syncText,
    // bridge
    attachWorkbench,
    // actions
    refreshStatus, setup, push, pull, resolveConflict,
    resetMasterPassword, clearSync, dismissConflict,
    // v1.6 自动同步
    enableAutoSync, disableAutoSync, checkRemoteUpdates, autoPushIfEnabled, onExternalAssetsChanged,
    // 凭据同步开关
    setSyncCredentialsEnabled
  };
});

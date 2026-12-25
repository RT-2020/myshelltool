/**
 * autoSyncQueue — 自动同步串行推送队列（从 stores/sync.ts 按域拆出）。
 *
 * 合并同一窗口在途的保存请求。跨窗口串行与跨设备修订校验由后端负责。
 * 提交未确认时不自动重试，等待用户核对远端状态。
 *
 * 绑定式 context（先例 lib/terminalLifecycle）：sync store setup 时 bind 一次；
 * lib 不反向 import Pinia。
 */
import { invokeBackend } from '@/services/backend';
import { errorMessage } from '@/lib/errorMessage';
import type { NotifyOptions } from '@/types/domain';

export interface AutoSyncQueueContext {
  /** push 成功后刷新 sync_status（store action 透传）。 */
  refreshStatus(): Promise<void>;
  canContinue(): boolean;
  recheck(): Promise<void>;
  /** 结果播报（store 的 workbench bridge 透传；桥未注入时 undefined 即不播）。 */
  announce?(message: string, opts?: NotifyOptions): unknown;
}

let bound: AutoSyncQueueContext | null = null;

export function bindAutoSyncQueueContext(ctx: AutoSyncQueueContext): void {
  bound = ctx;
}

function qc(): AutoSyncQueueContext {
  if (!bound) throw new Error('autoSyncQueue 未绑定 context（sync store 未初始化）');
  return bound;
}

/** 在途标记 + 重放标记（模块级单例——自动推送队列全局只有一条，与 sync store 同生命周期）。 */
let autoPushInFlight = false;
let autoPushPending = false;

/**
 * 入队一次自动推送。调用方（sync store 的 autoPushIfEnabled）负责触发前置守卫
 * （autoSyncEnabled / 未解决冲突 / Tauri runtime），本函数只管串行化执行与结果播报：
 * 成功 toast 只在队列排空后弹一条；全失败则不弹成功（失败逐条 announce error，
 * 不打断用户——典型：冲突，让用户手动处理）。
 */
export function enqueueAutoPush() {
  if (autoPushInFlight) {
    // 合并：在途 push 结束后重放一次，不并发、也不静默丢弃
    autoPushPending = true;
    return;
  }
  autoPushInFlight = true;
  void (async () => {
    try {
      do {
        autoPushPending = false;
        if (!qc().canContinue()) return;
        try {
          await invokeBackend('sync_push', { masterPassword: '' });
          await qc().refreshStatus();
        } catch (error) {
          qc().announce?.('自动同步未完成：' + errorMessage(error) + '（请到同步面板处理）', { level: 'error' });
          return; // 在途结果不明时禁止重放合并队列。
        }
      } while (autoPushPending);
      qc().announce?.('已推送本次资产改动', { level: 'success' });
    } finally {
      autoPushPending = false;
      void qc().recheck();
      autoPushInFlight = false;
    }
  })();
}

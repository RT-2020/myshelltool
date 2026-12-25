/**
 * sessionEvents — 后端事件接线（host key / keyboard interactive / 会话状态）+
 * 一次性连接登记表 + prompt 解析回传，从 sessions store 按域拆出（第二刀）。
 *
 * 路由契约（跨窗口）：Rust app.emit 是全局广播，各窗口独立 Pinia 实例都收到
 * 同一份事件；认领条件 = 本窗口有 connecting 会话或在途一次性连接，不认领即
 * 静默跳过（属正确的窗口路由，不是吞错误）。绑定式 context；绑定即注册
 * hostKey/keyboard 监听与 58s 超时 watcher（detached effectScope，防嵌套
 * 实例化时 activeEffect 为 null 崩溃——原注释语义保留）。
 */
import { effectScope, watch, type Ref } from 'vue';
import type {
  HostKeyVerifyPayload,
  KeyboardInteractivePayload,
  ModalState,
  NormalizedConnectionAsset,
  NotifyOptions
} from '@/types/domain';
import { invokeBackend, isTauriRuntime, listenBackendEvent } from '@/services/backend';
import { errorMessage } from '@/lib/errorMessage';
import type { SessionEntry } from '@/lib/terminalTypes';

// 事件 channel 常量（原 workbench.js:12-14）。传输进度事件归 files store。
const HOST_KEY_VERIFY_EVENT = 'ssh-host-key-verify';
const KEYBOARD_INTERACTIVE_EVENT = 'ssh-keyboard-interactive';
// 统一会话状态事件：Rust 在 连接成功 / 远端关闭 / 用户断开 三处 emit。
const SESSION_STATUS_EVENT = 'ssh-session-status';

export interface SessionEventsContext {
  sessions: Ref<SessionEntry[]>;
  hostKeyPrompt: Ref<HostKeyVerifyPayload | null>;
  keyboardPrompt: Ref<KeyboardInteractivePayload | null>;
  setModal(modal: ModalState): void;
  modalType(): ModalState['type'];
  selectedAsset(): NormalizedConnectionAsset | null;
  announce(message: string, opts?: NotifyOptions): void;
}

let bound: SessionEventsContext | null = null;
let hostKeyUnlisten: TauriUnlistenFn | null = null;
let keyboardUnlisten: TauriUnlistenFn | null = null;
let statusUnlisten: TauriUnlistenFn | null = null;
let hostKeyTimeout: ReturnType<typeof setTimeout> | null = null;
let _ensureHostKeyListeners: (() => Promise<void>) | null = null;

function ec(): SessionEventsContext {
  if (!bound) throw new Error('sessionEvents 未绑定 context（sessions store 未初始化）');
  return bound;
}

/**
 * 绑定 store 上下文并立即注册 hostKey/keyboard 监听与 58s 超时 watcher。
 * 58s watcher 用 detached effectScope：sessions store 被嵌套实例化时外层
 * scope 未激活，watch() 会因 activeEffect === null 崩溃（原注释语义保留）。
 */
export function bindSessionEventsContext(ctx: SessionEventsContext): void {
  bound = ctx;

  const sessionScope = effectScope(true);
  sessionScope.run(() => {
    _ensureHostKeyListeners = async function ensureHostKeyListeners() {
      if (typeof window === 'undefined') return;
      try {
        if (!hostKeyUnlisten) {
          hostKeyUnlisten = await listenBackendEvent(HOST_KEY_VERIFY_EVENT, onHostKeyVerifyEvent);
        }
        if (!keyboardUnlisten) {
          keyboardUnlisten = await listenBackendEvent(KEYBOARD_INTERACTIVE_EVENT, onKeyboardInteractiveEvent);
        }
      } catch (error) {
        // eslint-disable-next-line no-console
        console.warn('host key / keyboard listener registration deferred:', errorMessage(error));
      }
    };

    // 立即注册（原 workbench.js:94-96）
    if (typeof window !== 'undefined') {
      _ensureHostKeyListeners();
    }

    // 本机超时稍早于后端的 60 秒。TCP 握手可能有更短的超时，由下方的会话状态监听处理。
    watch(ctx.hostKeyPrompt, prompt => {
      if (hostKeyTimeout) {
        clearTimeout(hostKeyTimeout);
        hostKeyTimeout = null;
      }
      if (prompt) {
        hostKeyTimeout = setTimeout(() => {
          if (ctx.hostKeyPrompt.value?.request_id === prompt.request_id) {
            void resolveHostKeyPrompt(prompt.request_id, false);
            ctx.announce('主机密钥验证超时，请重新连接', { level: 'warn' });
          }
        }, 58000);
      }
    });
    watch(() => {
      const prompt = ctx.hostKeyPrompt.value;
      return prompt && !hostKeySession(prompt) ? prompt.request_id : null;
    }, requestId => {
      if (requestId) void resolveHostKeyPrompt(requestId, false);
    }, { flush: 'sync' });
  });
}

// ============================================================
// Listeners — 三个 unlisten 句柄（CRITICAL Critic 改进 2/4）
// ============================================================
// 跨窗口事件路由守卫（多 WebviewWindow / 每窗口独立 Pinia 实例）：
// Rust 侧 app.emit 是全局广播，所有窗口都会收到同一份 host key /
// keyboard 事件。认领条件 = 本窗口有 status==='connecting' 的会话——
// **不认领即代表事件属于别的窗口**，静默跳过是正确的路由行为（不是吞错误）。
// 守卫对本窗口 connecting 会话恒通过，单窗口使用路径行为不变。
// （v0.20 2026-09-23：原「在途一次性连接」条件随 ssh_list_directory 回落分支
// 删除——文件面板不再有会话外的连接，host key 事件只可能来自真实会话。）
export function ownsConnectPrompt(hostPort?: string | null) {
  if (!hostPort) {
    // keyboard 事件 payload 无 host 字段，无法精确路由：本窗口有 connecting
    // 会话即认领。残留边界：两窗口同时 connecting（尤其同一 host）时无法区分
    // 归属，可能双弹框——已知边界，暂不修。
    return ec().sessions.value.some(s => s.status === 'connecting' && !s.manualDisconnect);
  }
  return ec().sessions.value.some(s => s.status === 'connecting' && !s.manualDisconnect
    && hostPort === `${s.asset.host}:${s.asset.port}`);
}

function hostKeySession(prompt: HostKeyVerifyPayload) {
  const candidates = ec().sessions.value.filter(s => s.status === 'connecting'
    && !s.manualDisconnect && prompt.host_port === `${s.asset.host}:${s.asset.port}`
    && (prompt.attempt_id ? s.connectAttemptId === prompt.attempt_id : !s.connectAttemptId));
  return candidates.length === 1 ? candidates[0] : undefined;
}

// host key / keyboard 共用 handler：ensureHostKeyListeners 与
// setupEventListeners 两个注册点引用同一份，路由守卫只写一处。
export function onHostKeyVerifyEvent(event: TauriEvent) {
  const payload = (event?.payload || null) as HostKeyVerifyPayload | null;
  if (!payload?.request_id) return;
  const owner = hostKeySession(payload);
  if (!owner) return;
  const previous = ec().hostKeyPrompt.value;
  if (previous) {
    if (previous.request_id !== payload.request_id) {
      void invokeBackend('ssh_confirm_host_key', { requestId: payload.request_id, accepted: false }).catch(() => null);
    }
    return;
  }
  ec().hostKeyPrompt.value = payload;
  ec().setModal({ type: 'hostKeyVerify', asset: owner.asset });
}

export function onKeyboardInteractiveEvent(event: TauriEvent) {
  if (!ownsConnectPrompt()) return;
  ec().keyboardPrompt.value = event.payload as KeyboardInteractivePayload;
  ec().setModal({ type: 'keyboardInteractive', asset: ec().selectedAsset() });
}

// 用 detached effect scope 注册 hostKeyPrompt watcher + 立即触发的
// ensureHostKeyListeners 调用。当 sessions store 被嵌套实例化（如
// workbench setup 期间调用 useSessionsStore()）时，外层 effect scope
// 还未激活，Vue 的 watch() 会因 activeEffect === null 而崩溃。
// detached scope 把这些副作用从父 scope 解绑，避免 reactivity 报错。
export function ensureHostKeyListeners(): Promise<void> | undefined {
  if (_ensureHostKeyListeners) return _ensureHostKeyListeners();
}


export async function setupEventListeners() {
  if (!isTauriRuntime()) return;

  // 传输进度事件（sftp-transfer-progress）不在本 store 监听：它是全局广播，
  // files store 的 setupEventListeners 已注册同名监听并直接调用自己的
  // updateTransferProgress（transferQueue 归 files 所有）。此处原先的第二份监听是
  // Wave 2.2 拆分过渡期留下的，经 workbench bridge 转发到的是同一个函数 ——
  // 结果每条进度事件都要跑两遍队列查找与速度/ETA 计算，多窗口下再乘以窗口数，故移除。
  if (!hostKeyUnlisten) {
    hostKeyUnlisten = await listenBackendEvent(HOST_KEY_VERIFY_EVENT, onHostKeyVerifyEvent);
  }
  if (!keyboardUnlisten) {
    keyboardUnlisten = await listenBackendEvent(KEYBOARD_INTERACTIVE_EVENT, onKeyboardInteractiveEvent);
  }
  // 统一会话状态监听：Rust emit 后更新 session.status（权威源，乐观更新外
  // 的确认/补充；disconnected 让侧栏圆点等派生 UI 即时变灰）。
  if (!statusUnlisten) {
    statusUnlisten = await listenBackendEvent(SESSION_STATUS_EVENT, event => {
      const { session_id, status } = (event.payload || {}) as { session_id?: string; status?: string };
      if (!session_id || !status) return;
      // 按真实 session_id 匹配；connected 事件早于 pending→真实 id 切换到达时
      // 无法命中（此时 connectSelected 的乐观更新已先行设置 status，无需补刀）。
      const session = ec().sessions.value.find(s => s.sessionId === session_id);
      if (session) session.status = status;
    });
  }
}

export async function disposeEventListeners() {
  if (hostKeyTimeout) { clearTimeout(hostKeyTimeout); hostKeyTimeout = null; }
  if (typeof hostKeyUnlisten === 'function') { await hostKeyUnlisten(); hostKeyUnlisten = null; }
  if (typeof keyboardUnlisten === 'function') { await keyboardUnlisten(); keyboardUnlisten = null; }
  if (typeof statusUnlisten === 'function') { await statusUnlisten(); statusUnlisten = null; }
}

// ============================================================

// ============================================================
// Host key / keyboard resolve
// ============================================================
export async function resolveHostKeyPrompt(requestId: string, accepted: boolean) {
  const ctx = ec();
  const prompt = ctx.hostKeyPrompt.value;
  if (prompt?.request_id !== requestId) return;
  const accept = accepted && Boolean(hostKeySession(prompt));
  ctx.hostKeyPrompt.value = null;
  if (ctx.modalType() === 'hostKeyVerify') ctx.setModal({ type: null, asset: null });
  try {
    await invokeBackend('ssh_confirm_host_key', { requestId, accepted: accept });
  } catch (error) {
    if (accepted) ctx.announce('主机密钥响应失败：' + errorMessage(error));
  }
}

export async function resolveKeyboardPrompt(requestId: string, responses: string[]) {
  try {
    await invokeBackend('ssh_keyboard_response', { requestId, responses });
  } catch (error) {
    ec().announce('键盘交互响应失败：' + errorMessage(error));
  }
  ec().keyboardPrompt.value = null;
}

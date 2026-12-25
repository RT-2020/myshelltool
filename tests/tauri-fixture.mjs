/** 注入到页面的 mock 后端：invoke 按 command 分发表，listen 捕获 handler 供测试 emit。 */
// mock 后端是**数据驱动**的（函数无法跨 evaluate 序列化）：
// spec = { value } 静态返回 | { error } 抛错 | { dynamic: 'connect' } 生成递增 session id
//      | { dynamic: 'upload-gate' } 挂起上传直到被取消 | { dynamic: 'cancel-upload' } 解除挂起并 reject。
export const MOCK_INIT = `
window.__tauriMock = {
  calls: [],
  invokeSpecs: {
    backend_status: { value: { ready: true, mode: 'desktop' } },
    sync_status: { value: { configured: false, pat_configured: true } },
    mcp_status: { value: { running: false } },
    tunnel_list: { value: [] },
    list_connection_assets: { value: { source: 'local', count: 1, assets: [{"id": "ipc-test-1", "name": "ipc-test", "host": "127.0.0.1", "port": 2222, "username": "root", "auth_method": "Password", "private_key_path": null, "group": "未分组", "tags": [], "status": "Idle", "credential_id": "ipc-test-1:password", "passphrase_credential_id": null, "last_connected": null}], groups: [] } },
    get_credential_status: { value: { exists: true } },
    fs_local_home_dir: { value: 'C:/Users/test' },
    resource_monitor_list_active: { value: [] },
  },
  eventHandlers: {},
  connectCounter: 0,
  uploadGates: {},
  dirMap: {},
  statMap: {},
};
window.__TAURI__ = {
  core: {
    invoke: async (command, args) => {
      window.__tauriMock.calls.push({ command, args });
      const spec = window.__tauriMock.invokeSpecs[command];
      if (!spec) throw new Error('mock backend: no handler for ' + command);
      if (spec.error) throw new Error(spec.error);
      if (spec.dynamic === 'connect') {
        window.__tauriMock.connectCounter += 1;
        return { session_id: 'real-sess-' + window.__tauriMock.connectCounter, connected: true };
      }
      // 上传闸门：模拟「在途大文件上传」——invoke 挂起，直到 sftp_upload_cancel 解除
      if (spec.dynamic === 'upload-gate') {
        return new Promise((resolve, reject) => {
          window.__tauriMock.uploadGates[args.transferId] = { resolve, reject };
        });
      }
      if (spec.dynamic === 'cancel-upload') {
        const gate = window.__tauriMock.uploadGates[args.transferId];
        if (gate) {
          delete window.__tauriMock.uploadGates[args.transferId];
          gate.reject(new Error('upload cancelled by user'));
        }
        return null;
      }
      // 目录列表回显：请求哪个目录就返回哪个目录（模拟后端真实语义——
      // sftp_list_dir 的 result.path 是服务器解析后的绝对路径）。
      if (spec.dynamic === 'list-echo') {
        return { path: args.path || '/root', entries: [] };
      }
      // B2 目录整传：按路径映射返回目录内容（dirMap[path] = entries）。
      if (spec.dynamic === 'dir-map') {
        const map = window.__tauriMock.dirMap || {};
        return { path: args.path || '', entries: map[args.path] || [] };
      }
      // B2 冲突三选探测：按路径映射 stat 结果（undefined = null = 不存在，
      // 'error' = 抛错模拟无法确认）。
      if (spec.dynamic === 'stat-map') {
        const map = window.__tauriMock.statMap || {};
        const hit = map[args.path];
        if (hit === 'error') throw new Error('stat failed (mock): ' + args.path);
        return hit === undefined ? null : hit;
      }
      // B2 并发测试（3i 同名双写防护）：上传即落盘——upload invoke 把
      // remotePath 记入 statMap，模拟 SFTP create(O_TRUNC) 的「上传开始目标
      // 即存在」语义（半截文件 stat 也命中，与真实后端一致）。
      if (spec.dynamic === 'upload-mark') {
        (window.__tauriMock.statMap ||= {})[args.remotePath] = {
          name: String(args.remotePath).split('/').pop(), kind: 'file', size: 1
        };
        return null;
      }
      // B2 并发测试（3j 并发上限）：延迟 resolve 的慢速上传，记录在途并发峰值。
      if (spec.dynamic === 'upload-slow') {
        window.__tauriMock.uploadInFlight = (window.__tauriMock.uploadInFlight || 0) + 1;
        window.__tauriMock.uploadPeak = Math.max(window.__tauriMock.uploadPeak || 0, window.__tauriMock.uploadInFlight);
        return new Promise(resolve => setTimeout(() => {
          window.__tauriMock.uploadInFlight -= 1;
          resolve(null);
        }, 80));
      }
      // B2 并发测试（3j 池吞错不炸批）：按 remotePath 注定的失败上传。
      if (spec.dynamic === 'upload-fail-marked') {
        if (String(args.remotePath).includes('boom')) throw new Error('mock upload failure for ' + args.remotePath);
        return null;
      }
      return spec.value;
    },
  },
  event: {
    listen: async (name, handler) => {
      (window.__tauriMock.eventHandlers[name] ||= []).push(handler);
      return () => {
        const list = window.__tauriMock.eventHandlers[name] || [];
        const i = list.indexOf(handler);
        if (i >= 0) list.splice(i, 1);
      };
    },
    emit: async () => {},
  },
  window: { getCurrentWindow: () => ({ label: 'main' }) },
};
`;

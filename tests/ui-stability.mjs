// 同步、会话、导入和小屏。真实 Pinia、Vue 和 xterm，Tauri 边界使用可控响应。
import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { chromium } from 'playwright';
import { MOCK_INIT } from './tauri-fixture.mjs';

// 启动时须保留 Windows 指定的目标屏。若框架先居中，Rust 读取到的就已经是主屏。
const config = JSON.parse(readFileSync(new URL('../src-tauri/tauri.conf.json', import.meta.url), 'utf8'));
const mainWindow = config.app.windows.find(window => window.label === 'main');
assert.equal(mainWindow.visible, false, '主窗口复核工作区前必须保持隐藏');
assert.equal(mainWindow.center, false, '主窗口只能在确认目标工作区后居中');
assert(mainWindow.x == null && mainWindow.y == null, '不要用固定坐标替换系统启动位置');

const browser = await chromium.launch({ headless: true });
const problems = [];
async function open(viewport = { width: 1366, height: 800 }) {
  const p = await browser.newPage({ viewport, reducedMotion: 'reduce' });
  p.setDefaultTimeout(8000);
  p.on('pageerror', error => problems.push(error.message));
  p.on('console', msg => {
    if (['warning', 'error'].includes(msg.type()) && !msg.text().includes('GL Driver Message')) problems.push(msg.text());
  });
  // 回归使用系统回退字体，避免外部字体样式表阻塞页面初始化。
  await p.route('https://fonts.googleapis.com/**', route => route.fulfill({ contentType: 'text/css', body: '' }));
  await p.addInitScript(MOCK_INIT);
  await p.addInitScript(() => { window.__TAURI_INTERNALS__ = { invoke: async cmd => cmd === 'plugin:app|version' ? '0.21.4' : null }; });
  await p.goto(process.env.MYSHELLTOOL_BASE_URL ?? 'http://127.0.0.1:41234/', { waitUntil: 'domcontentloaded' });
  await p.waitForFunction(() => window.__myshelltool?.workbench.assets.length === 1);
  await p.evaluate(() => {
    window.w = window.__myshelltool.workbench;
    window.m = window.__tauriMock;
    window.specs = m.invokeSpecs;
    Object.assign(specs, {
      ssh_connect: { dynamic: 'connect' }, ssh_write: { value: null }, ssh_resize: { value: null },
      ssh_disconnect: { value: null }, sftp_list_dir: { value: { path: '/', entries: [] } },
      fs_local_list_dir: { value: { entries: [] } }, resource_monitor_start: { value: null },
      resource_monitor_stop: { value: null }
    });
    const invoke = window.__TAURI__.core.invoke;
    m.gates = [];
    m.count = name => m.calls.filter(c => c.command === name).length;
    window.__TAURI__.core.invoke = (name, args) => {
      if (specs[name]?.dynamic !== 'defer') return invoke(name, args);
      m.calls.push({ command: name, args });
      return new Promise((resolve, reject) => m.gates.push({ resolve, reject }));
    };
    window.drop = () => {
      const handlers = m.eventHandlers['ssh-closed-' + w.activeSessionId];
      if (handlers?.length !== 1) throw new Error('missing or duplicated close listener');
      handlers[0]({ payload: 'transport closed' });
    };
  });
  return p;
}

async function sync() {
  const p = await open();
  await p.evaluate(() => {
    m.base = { configured: true, pat_configured: true, auto_sync_enabled: true, gist_id: 'fixture-a',
      local_has_changes: false, last_synced_at: '2026-01-01T00:00:00Z' };
    m.same = { status: 'equal', gist_id: 'fixture-a', revision: 'one', local_rev: 4, remote_rev: 4 };
    specs.sync_status = { value: m.base };
    specs.sync_check_remote_updates = { dynamic: 'defer' };
  });
  await p.click('button[aria-label="打开设置"]');
  const nav = name => p.locator('.settings-nav .nav-item', { hasText: name }).click();
  await nav('同步');
  const status = text => p.locator('.sync-panel .state-label', { hasText: text }).waitFor();
  await status('正在检查云端');
  await p.evaluate(() => m.gates.shift().reject('offline'));
  await status('无法连接云端');
  await p.locator('[data-sync-check]').click();
  await p.waitForFunction(() => m.gates.length === 1);
  await nav('传输');
  await nav('同步');
  await p.waitForFunction(() => m.gates.length === 2);
  await p.evaluate(() => m.gates.pop().resolve({ ...m.same, status: 'newer', remote_rev: 5 }));
  await status('云端有新版本');
  await p.evaluate(() => m.gates.shift().resolve(m.same));
  await status('云端有新版本');
  await p.evaluate(() => { void w.syncCheckRemoteUpdates(); });
  await p.waitForFunction(() => m.gates.length === 1);
  await p.evaluate(async () => {
    specs.sync_status = { value: { ...m.base, gist_id: 'fixture-b' } };
    specs.sync_check_remote_updates = { value: { ...m.same, gist_id: 'fixture-b' } };
    await w.syncCheckRemoteUpdates();
    m.gates.shift().resolve({ ...m.same, status: 'newer', remote_rev: 6 });
  });
  await status('云端版本一致');
  for (const [code, label] of [['missing','找不到备份'], ['rewound','云端版本回退'],
    ['invalid','备份格式异常'], ['unauthorized','GitHub 授权不可用'], ['diverged','相同版本的内容不同']]) {
    await p.evaluate(async code => {
      specs.sync_status = { value: m.base };
      specs.sync_check_remote_updates = { value: { ...m.same, status: code } };
      await w.syncCheckRemoteUpdates();
    }, code);
    await status(label);
    assert(await p.locator('[data-sync-push]').isDisabled());
  }
  await p.evaluate(async () => {
    specs.sync_status = { value: { ...m.base, local_has_changes: true } };
    specs.sync_check_remote_updates = { value: m.same };
    await w.syncCheckRemoteUpdates();
    specs.sync_pull = { value: { decision: 'Conflict', revision: 'one', conflict_id: 'old',
      remote_rev: 4, remote_json: '{"groups":["right"]}', local_json: '{"groups":["left"]}' } };
  });
  await status('有改动待推送');
  await p.locator('[data-sync-pull]').click();
  await p.locator('.conflict-block').waitFor();
  assert((await p.locator('.diff-summary').innerText()).includes('分组名称不同'));
  await p.evaluate(async () => {
    specs.sync_check_remote_updates = { value: { ...m.same, status: 'newer', revision: 'two', remote_rev: 5 } };
    await w.syncCheckRemoteUpdates();
  });
  await p.locator('.conflict-block').waitFor({ state: 'detached' });
  assert.equal(await p.evaluate(() => m.count('sync_resolve_conflict')), 0);
  assert.equal(await p.evaluate(async () => {
    specs.sync_pull = { value: { decision: 'Pulled', new_rev: 5 } };
    specs.list_connection_assets = { error: 'read failed' };
    await w.syncPull();
    return w.toasts.at(-1)?.level;
  }), 'error');
  await p.close();
}

async function restoreConfirmation() {
  const p = await open();
  await p.evaluate(() => {
    specs.sync_discover_gists = { dynamic: 'defer' };
    specs.sync_setup = { value: { kind: 'ConfirmRestore', token: 'reviewed', assets: 1, groups: 2 } };
    // 仅用浏览器内合成输入，测试只记录路由参数和调用次数。
    const invoke = window.__TAURI__.core.invoke;
    window.__TAURI__.core.invoke = (cmd, args) => {
      if (cmd === 'sync_setup') {
        const { gistId, confirmRestore } = args;
        return invoke(cmd, { gistId, confirmRestore });
      }
      return invoke(cmd, args);
    };
  });
  await p.click('button[aria-label="打开设置"]');
  await p.locator('.settings-nav .nav-item', { hasText: '同步' }).click();
  await p.getByRole('button', { name: '从已有备份恢复' }).click();
  await p.waitForFunction(() => m.gates.length === 1);
  await p.getByRole('button', { name: /手动填 Gist ID/ }).click();
  const manual = p.locator('.backup-finder input[type="text"]');
  await manual.fill('manual-fixture');
  await p.evaluate(() => m.gates.shift().resolve([
    { gist_id: 'other-fixture', updated_at: '2026-01-01T00:00:00Z' }
  ]));
  await p.locator('.candidate').waitFor();
  assert(!await p.locator('.candidate input').isChecked());
  const password = p.locator('.setup-card input[type="password"]').first();
  await password.evaluate(input => {
    input.value = crypto.randomUUID();
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  const submit = p.locator('[data-sync-setup]');
  const calls = () => p.evaluate(() => m.calls.filter(c => c.command === 'sync_setup').map(c => c.args));
  await submit.click();
  await p.getByText('确认覆盖本机并恢复').waitFor();
  assert.deepEqual(await calls(), [{ gistId: 'manual-fixture', confirmRestore: null }]);
  await password.press('Enter');
  assert.equal((await calls()).length, 1);
  await p.getByRole('button', { name: '取消覆盖' }).click();
  assert.equal((await calls()).length, 1);
  await submit.click();
  await p.getByText('确认覆盖本机并恢复').waitFor();
  await p.locator('.candidate input').check();
  await p.getByRole('button', {name: '从云端恢复'}).waitFor();
  assert.equal(await manual.inputValue(), '');
  await submit.click();
  await p.getByText('确认覆盖本机并恢复').waitFor();
  assert.deepEqual((await calls()).at(-1), { gistId:'other-fixture', confirmRestore:null });
  await p.evaluate(() => {
    specs.sync_setup = { value: { kind: 'PulledRemote' } };
    specs.sync_status = { value: { configured:true, gist_id:'other-fixture', pat_configured:true } };
    specs.sync_check_remote_updates = { value: { status:'equal', gist_id:'other-fixture', revision:'x', local_rev:1, remote_rev:1 } };
  });
  await submit.click();
  await p.locator('[data-sync-check]').waitFor();
  assert.deepEqual((await calls()).at(-1), { gistId:'other-fixture', confirmRestore:'reviewed' });
  assert.equal(await p.evaluate(() => m.count('list_connection_assets')), 2);
  await p.close();
}

async function sessions() {
  const p = await open();
  await p.evaluate(async () => {
    Object.assign(w.assets[0], { auth_method: 'PrivateKey', private_key_path: null, private_key_credential_id: 'test:private_key' });
    specs.ssh_connect = { value: { connected: false, error: 'Connection refused' } };
    await w.connectSelected();
  });
  assert.equal(await p.evaluate(() => m.count('ssh_connect')), 1, '托管私钥无路径时也应提交连接');
  await p.locator('.term-error-banner').waitFor();
  await p.evaluate(() => { specs.ssh_connect = { dynamic: 'connect' }; });
  await p.locator('.term-error-banner').getByText('重试').click();
  await p.waitForFunction(() => w.activeSession?.status === 'connected');
  await p.clock.install({ time: new Date('2026-01-01T00:00:00Z') });
  await p.clock.pauseAt(new Date('2026-01-01T00:00:02Z'));
  await p.evaluate(() => {
    window.originalTerm = w.activeSession.term;
    specs.ssh_connect = { value: { connected: false, error: 'refused' } };
    drop();
  });
  await p.clock.runFor(1000);
  assert.equal(await p.evaluate(() => w.activeSession?.status), 'error');
  await p.evaluate(() => { specs.ssh_connect = { dynamic: 'connect' }; });
  await p.clock.runFor(2000);
  assert(await p.evaluate(() => w.activeSession?.term === originalTerm && w.activeSession?.status === 'connected'));
  assert(await p.locator('.xterm-helper-textarea').isVisible());
  await p.clock.runFor(20000);
  await p.evaluate(() => drop());
  await p.clock.runFor(4000);
  await p.evaluate(() => drop());
  await p.clock.runFor(2000);
  const stable = () => p.evaluate(() => w.statusMessage.includes('连接已稳定'));
  await p.clock.runFor(15000);
  assert.equal(await stable(), false);
  await p.clock.runFor(5000);
  assert.equal(await stable(), true);
  await p.evaluate(() => { specs.ssh_connect = { dynamic: 'defer' }; drop(); });
  await p.clock.runFor(1000);
  assert.equal(await p.evaluate(() => w.activeSession?.status), 'connecting');
  await p.locator('.xterm-helper-textarea').press('Control+w');
  assert.equal(await p.evaluate(() => w.sessions.length), 0);
  const count = await p.evaluate(() => {
    m.gates.shift().resolve({ connected: true, session_id: 'arrived-late' });
    return m.count('ssh_connect');
  });
  await p.clock.runFor(30001);
  assert(await p.evaluate(n => w.sessions.length === 0 && !w.activeSessionId && m.count('ssh_connect') === n
    && m.calls.some(c => c.command === 'ssh_disconnect' && c.args.sessionId === 'arrived-late'), count));
  await p.close();
}

async function retryLimits() {
  for (const shortLived of [false, true]) {
    const p = await open();
    await p.evaluate(() => w.connectSelected());
    await p.clock.install({ time: new Date('2026-01-01T00:00:00Z') });
    await p.clock.pauseAt(new Date('2026-01-01T00:00:02Z'));
    await p.evaluate(short => {
      if (!short) specs.ssh_connect = { value: { connected: false, error: 'refused' } };
      drop();
    }, shortLived);
    for (const [i, delay] of [1000, 2000, 5000, 15000].entries()) {
      await p.clock.runFor(delay - 1);
      assert.equal(await p.evaluate(() => m.count('ssh_connect')), i + 1);
      await p.clock.runFor(1);
      assert.equal(await p.evaluate(() => m.count('ssh_connect')), i + 2);
      if (shortLived) {
        await p.clock.runFor(400);
        await p.evaluate(() => drop());
      }
    }
    assert.equal(await p.evaluate(() => w.activeSession.connectError), '自动重连失败，请手动重连');
    await p.clock.runFor(30001);
    assert.equal(await p.evaluate(() => m.count('ssh_connect')), 5);
    await p.close();
  }
}

async function simultaneousSessions() {
  const p = await open();
  await p.evaluate(async () => {
    w.assets.push({ ...w.assets[0], id: 'second', name: 'second', port: 2210 });
    for (const asset of w.assets) {
      w.selectAsset(asset.id, false);
      await w.connectSelected();
    }
    window.markers = ['alpha-中文-visible', 'beta-visible'];
    // 等待隐藏后的 ResizeObserver 完成，不能在异步排版前误判缓冲区稳定。
    await new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)));
    if (w.sessions.length !== 2 || w.sessions[0].term.cols < markers[0].length) {
      throw new Error('隐藏标签被压缩为极窄终端');
    }
    window.lines = () => w.sessions.map(s => {
      const buf = s.term.buffer.active;
      return Array.from({ length: buf.length }, (_, i) => buf.getLine(i).translateToString(true)).join(' ');
    });
    w.sessions.forEach((s, i) => {
      const payload = Array.from(new TextEncoder().encode(markers[i]));
      const emit = m.eventHandlers['ssh-output-' + s.sessionId][0];
      emit({ payload: payload.slice(0, 7) });
      emit({ payload: payload.slice(7) });
    });
  });
  await p.waitForFunction(() => lines().every((line, i) => line.includes(markers[i])));
  assert.deepEqual(await p.evaluate(() => lines().map(line => markers.map(marker => line.includes(marker)))),
    [[true, false], [false, true]]);
  for (const idx of [0, 1]) {
    await p.locator('[data-session-tab]').nth(idx).click();
    await p.locator('.xterm-helper-textarea:visible').press('k');
    assert(await p.evaluate(i => m.calls.filter(c => c.command === 'ssh_write').at(-1).args.sessionId === w.sessions[i].sessionId, idx));
  }
  await p.evaluate(async () => {
    await w.disconnectSession(w.sessions[0].sessionId);
    drop();
  });
  await p.locator('.xterm-helper-textarea').press('Control+w');
  assert(await p.evaluate(() => !w.sessions.length && !Object.entries(m.eventHandlers).some(([key, list]) =>
    (key.startsWith('ssh-closed-') || key.startsWith('ssh-output-')) && list.length)));
  await p.close();
}

async function assetKeyboardAndExpiredTrust() {
  const p = await open();
  const row = p.locator('.sb-asset').first();
  for (const [button, type] of [['编辑连接', 'assetEditor'], ['删除连接', 'confirmDelete']]) {
    await row.getByRole('button', { name: button }).press('Enter');
    assert.deepEqual(await p.evaluate(() => [w.modal.type, m.count('ssh_connect')]), [type, 0]);
    await p.keyboard.press('Escape');
    await p.waitForFunction(() => w.modal.type === null);
  }
  await p.evaluate(() => {
    specs.ssh_connect = { dynamic: 'defer' };
    specs.ssh_confirm_host_key = { value: null };
    window.promptFor = (attempt, port) => {
      for (const handler of m.eventHandlers['ssh-host-key-verify']) {
        handler({payload:{ request_id:'test-'+port, attempt_id:attempt, host_port:'127.0.0.1:'+port,
          key_type:'ssh-ed25519', fingerprint:'test-only', is_changed:false }});
      }
    };
  });
  await row.press('Enter');
  await p.waitForFunction(() => m.gates.length === 1);
  const attempt = await p.evaluate(() => m.calls.find(c => c.command === 'ssh_connect').args.attemptId);
  assert(attempt);
  await p.evaluate(() => { promptFor('other', 2222); promptFor(null, 2223); });
  assert.equal(await p.evaluate(() => w.modal.type), null);
  await p.evaluate(id => promptFor(id, 2222), attempt);
  await p.waitForFunction(() => w.modal.type === 'hostKeyVerify');
  await p.evaluate(() => m.gates.shift().resolve({connected:false,error:'timed out'}));
  await p.waitForFunction(() => w.activeSession?.status === 'error' && !w.modal.type);
  assert.equal(await p.evaluate(() => window.__myshelltool.sessions.hostKeyPrompt), null);
  await p.locator('.term-error-banner').getByText('重试').click();
  await p.waitForFunction(() => m.gates.length === 1);
  const retry = await p.evaluate(() => m.calls.filter(c => c.command === 'ssh_connect').at(-1).args.attemptId);
  assert.notEqual(retry, attempt);
  await p.evaluate(id => promptFor(id, 2222), attempt);
  assert.equal(await p.evaluate(() => w.modal.type), null);
  await p.evaluate(id => promptFor(id, 2222), retry);
  await p.waitForFunction(() => w.modal.type === 'hostKeyVerify');
  await p.evaluate(async () => {
    await w.disconnectSession(w.activeSessionId);
    m.gates.shift().resolve({connected:false,error:'cancelled'});
  });
  await p.waitForFunction(() => !w.modal.type && !w.sessions.length);
  assert.equal(await p.evaluate(() => m.calls.some(c => c.command === 'ssh_confirm_host_key' && c.args.accepted)), false);
  await p.close();
}

async function externalAssetChange() {
  const p = await open();
  const baseline = await p.evaluate(async () => {
    const config = { configured: true, pat_configured: true, auto_sync_enabled: true,
      gist_id: 'fixture', local_has_changes: false };
    specs.sync_status = { value: config };
    specs.sync_check_remote_updates = { value: {
      status: 'equal', gist_id: 'fixture', revision: 'one', local_rev: 1, remote_rev: 1
    } };
    specs.sync_pull = { value: { decision: 'Conflict', revision: 'one', conflict_id: 'before',
      remote_rev: 1, remote_json: '{"groups":["remote"]}', local_json: '{"groups":["local"]}' } };
    await w.syncCheckRemoteUpdates();
    await w.syncPull();
    window.changed = source => m.eventHandlers['assets-changed'][0]({ payload: { source } });
    return m.count('list_connection_assets');
  });
  await p.waitForFunction(() => w.syncConflict?.conflictId === 'before' && !w.syncLoading);
  await p.evaluate(() => changed('main'));
  assert.equal(await p.evaluate(() => m.count('list_connection_assets')), baseline);

  await p.evaluate(() => {
    const old = specs.list_connection_assets.value;
    m.before = old;
    specs.sync_status = { value: { ...specs.sync_status.value, local_has_changes: true } };
    specs.list_connection_assets = { dynamic: 'defer' };
    changed('asset-a');
    specs.list_connection_assets = { value: {
      ...old, assets: [{ ...old.assets[0], name: 'after-edit' }], groups: ['after-edit']
    } };
    changed('asset-b');
  });
  await p.waitForFunction(() => w.assets[0]?.name === 'after-edit' && m.gates.length === 1);
  await p.evaluate(async () => {
    m.gates.shift().resolve(m.before);
    await new Promise(resolve => requestAnimationFrame(() => resolve()));
  });
  assert.equal(await p.evaluate(() => w.assets[0]?.name), 'after-edit');
  assert.equal(await p.evaluate(() => w.syncConflict), null);
  assert.equal(await p.evaluate(() => m.count('sync_push') + m.count('sync_resolve_conflict')), 0);
  assert.equal(await p.evaluate(() => m.count('list_connection_assets')), baseline + 2);
  await p.evaluate(() => {
    specs.sync_pull = { dynamic: 'defer' };
    window.pendingPull = w.syncPull();
  });
  await p.waitForFunction(() => m.gates.length === 1);
  const outcome = await p.evaluate(async () => {
    changed('asset-b');
    m.gates.shift().resolve({ decision: 'Conflict', revision: 'one', conflict_id: 'late',
      remote_rev: 1, remote_json: '{}', local_json: '{}' });
    await pendingPull;
    return { conflict: w.syncConflict, writes: m.count('sync_push') + m.count('sync_resolve_conflict') };
  });
  assert.deepEqual(outcome, { conflict: null, writes: 0 });
  await p.close();
}

async function assetCommit() {
  const p = await open();
  const result = await p.evaluate(async () => {
    const initial = specs.list_connection_assets.value;
    const first = w.assets[0];
    const credential = crypto.randomUUID();
    const rejected = async task => {
      try { await task(); return false; } catch { return true; }
    };
    specs.list_connection_assets = { error: 'disk unavailable' };
    const blocked = await rejected(() => w.saveAsset({ name: 'new' }, { password: credential }));
    const premature = m.count('save_connection_asset') + m.count('save_credential');
    specs.list_connection_assets = { value: initial };
    specs.save_connection_asset = { error: 'file locked' };
    const editFailed = await rejected(() => w.saveAsset({ ...first, name: 'changed' },
      { privateKey: credential, clearPassword: true }));
    const call = m.calls.find(c => c.command === 'save_connection_asset');
    const unchanged = w.assets[0]?.name === first.name;
    specs.delete_connection_asset = { error: 'file locked' };
    const deleteFailed = await rejected(() => w.deleteAsset(first.id));
    const deletion = m.calls.find(c => c.command === 'delete_connection_asset');
    w.modal = { type: 'assetEditor', asset: first };
    specs.list_connection_assets = { value: { ...initial, assets: [{ ...initial.assets[0], host: 'changed.invalid' }] } };
    await w.reloadAssets({ broadcast: false });
    const stale = await rejected(() => w.saveAsset({ ...first, name: 'older' }));
    return {
      blocked, premature, editFailed, unchanged, deleteFailed, stale,
      editHasPrevious: call?.args.edit?.previous?.id === first.id,
      editHasKey: call?.args.edit?.credentials?.privateKey === credential,
      assetHasKey: JSON.stringify(call?.args.asset ?? {}).includes(credential),
      deleteHasPrevious: deletion?.args.previous?.id === first.id,
      writes: m.count('save_connection_asset'), separate: m.count('save_credential') + m.count('delete_credential'),
      pushes: m.count('sync_push')
    };
  });
  assert.deepEqual(result, {
    blocked: true, premature: 0, editFailed: true, unchanged: true, deleteFailed: true, stale: true,
    editHasPrevious: true, editHasKey: true, assetHasKey: false, deleteHasPrevious: true,
    writes: 1, separate: 0, pushes: 0
  });
  await p.close();
}

async function metadataImport() {
  const p = await open();
  await p.setViewportSize({ width: 517, height: 359 });
  await p.evaluate(() => {
    const common = { host: 'localhost', username: 'demo', port: 2223 };
    specs.import_ssh_config_preview = { value: { sourcePath: 'mock.csv', warnings: ['其他列已忽略'], candidates: [
      { ...common, alias: 'original', group: 'lab' },
      { ...common, alias: 'copy', conflictReason: '文件中已有相同连接' },
      { ...common, alias: 'existing', conflictExistingId: 'fixture', conflictReason: '本机已有同名连接' }
    ] } };
    specs.import_connection_metadata = { value: specs.list_connection_assets.value };
    specs['plugin:dialog|open'] = { value: 'mock.csv' };
  });
  await p.click('button[aria-label="打开设置"]');
  await p.locator('.settings-nav .nav-item', {hasText:'资产'}).click();
  await p.getByText('打开导入向导…').click();
  const dialog = p.locator('.app-modal');
  await dialog.locator('.cand-row').first().waitFor();
  await dialog.getByText('选择文件…').click();
  await p.waitForFunction(() => m.calls.some(c => c.command === 'import_ssh_config_preview' && c.args.path === 'mock.csv'));
  const checks = dialog.getByRole('checkbox');
  assert(await checks.nth(0).isChecked());
  assert(await checks.nth(1).isDisabled());
  assert(!(await checks.nth(2).isChecked()));
  assert((await dialog.innerText()).includes('其他列已忽略'));
  const rename = dialog.getByLabel('连接名称 2');
  await rename.fill('original');
  assert(await checks.nth(1).isDisabled());
  await rename.fill('renamed');
  await checks.nth(1).check();
  await rename.fill(' ORIGINAL ');
  const submit = dialog.getByRole('button', { name: '导入 2 台' });
  assert(await submit.isDisabled());
  await checks.nth(0).uncheck();
  assert(await dialog.getByRole('button', { name: '导入 1 台' }).isEnabled());
  assert(await checks.nth(0).isDisabled());
  await rename.fill('renamed');
  await checks.nth(0).check();
  assert(await submit.isEnabled());
  assert(await submit.evaluate(el => {
    const rect = el.getBoundingClientRect();
    return rect.bottom <= innerHeight && rect.right <= innerWidth && el.contains(document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2));
  }));
  await submit.click();
  await dialog.waitFor({state:'hidden'});
  const rows = await p.evaluate(() => m.calls.find(c => c.command === 'import_connection_metadata').args.rows);
  assert.deepEqual(rows.map(r => [r.name, r.group]), [['original','lab'], ['renamed','导入']]);
  assert(rows.every(r => !('id' in r || 'credentialId' in r || 'password' in r)));
  assert.equal(await p.evaluate(() => m.count('save_credential') + m.count('ssh_connect')), 0);
  await p.close();
}

async function cornerGeometry() {
  const p = await open({ width: 1200, height: 740 });
  const radius = locator => locator.evaluate(el => parseFloat(getComputedStyle(el).borderTopLeftRadius));
  const checkInset = async (surface, item) => {
    const innerRadius = await radius(item);
    const { outerRadius, inset } = await surface.evaluate(el => {
      const style = getComputedStyle(el);
      return {
        outerRadius: parseFloat(style.borderTopLeftRadius),
        inset: parseFloat(style.borderLeftWidth) + parseFloat(style.paddingLeft),
      };
    });
    assert(outerRadius > 0);
    assert.equal(innerRadius, Math.max(0, outerRadius - inset));
  };

  const asset = p.locator('.asset-node').first();
  await asset.click();
  assert.equal(await asset.evaluate(el => getComputedStyle(el).boxShadow), 'none', '资产选中态只保留独立状态条');
  await asset.click({ button: 'right' });
  const menu = p.locator('.app-context-menu');
  await checkInset(menu, menu.getByRole('menuitem').first());
  await p.keyboard.press('ArrowDown');
  await p.waitForFunction(() => document.activeElement?.matches('.app-context-menu-item.is-active'));
  assert.equal(await menu.getByRole('menuitem').nth(1).evaluate(el => el === document.activeElement), true);
  await p.keyboard.press('Escape');
  await menu.waitFor({ state: 'hidden' });
  const view = p.locator('.view-pills');
  await checkInset(view, view.locator('.view-pill.active'));

  await p.getByRole('button', { name: '打开设置' }).click();
  const settings = p.getByRole('dialog', { name: '设置' });
  assert.equal(await settings.evaluate(el => getComputedStyle(el).overflow), 'hidden');
  await settings.locator('.settings-nav .nav-item', { hasText: '资产' }).click();
  await p.evaluate(() => {
    specs.import_ssh_config_preview = { value: { sourcePath: 'mock', candidates: [], warnings: [] } };
  });
  const legacyRadius = await radius(settings);
  await settings.getByRole('button', { name: '打开导入向导…' }).click();
  const importer = p.locator('.app-modal');
  assert(legacyRadius > 0);
  assert.equal(await radius(importer), legacyRadius);

  await p.evaluate(() => { document.documentElement.dataset.osRound = 'false'; });
  // 等待减弱动效样式中的极短过渡完成，再读取最终圆角。
  await p.waitForFunction(selectors => selectors.every(selector => {
    const el = document.querySelector(selector);
    return el && getComputedStyle(el).borderTopLeftRadius === '0px';
  }), ['.app-modal', '.modal--settings', '.view-pills', '.view-pill.active']);
  assert(parseFloat(await p.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--radius-pill'))) > 0);
  await p.close();
}

async function compactConnection(width, height) {
  const p = await open({ width, height });
  await p.evaluate(() => {
    const invoke = window.__TAURI__.core.invoke;
    window.__TAURI__.core.invoke = async (name, args) => {
      if (name === 'save_connection_asset') {
        if (!args.edit?.credentials.password || args.edit.previous !== null) throw new Error('missing creation guard');
        const asset = { ...args.asset, credential_id: args.asset.id + ':password' };
        const list = specs.list_connection_assets.value;
        specs[name] = { value: { ...list, count: 2, assets: [...list.assets, asset] } };
      }
      return invoke(name, args);
    };
  });
  const quick = p.getByRole('textbox', { name: '快速连接' });
  if (width < 860) await p.locator('.sb-rail [aria-label="展开连接资产"]').click();
  await quick.fill('ssh demo@localhost:2223');
  await quick.press('Enter');
  await p.locator('[data-quick-save]').waitFor();
  assert.equal(await p.evaluate(() => m.count('save_connection_asset') + m.count('ssh_connect')), 0);
  await p.fill('[data-asset-field="password"] input', await p.evaluate(() => crypto.randomUUID()));
  await p.locator('#modalPrimary').click();
  await p.waitForFunction(() => w.activeSession?.status === 'connected');
  await p.locator('.xterm-helper-textarea:visible').press('k');
  assert(await p.evaluate(() => {
    // 会话建立时另有工作目录初始化写入。这里只计入本次键盘发送的单个 k。
    const events = m.calls.filter(c => ['save_connection_asset','ssh_connect'].includes(c.command)
      || (c.command === 'ssh_write' && c.args.data.length === 1 && c.args.data[0] === 'k'.charCodeAt(0)));
    return events.map(c => c.command).join() === 'save_connection_asset,ssh_connect,ssh_write'
      && events[0].args.asset.host === 'localhost' && events[0].args.asset.port === 2223
      && events[1].args.credentialId === events[0].args.asset.id + ':password'
      && events[2].args.sessionId === w.activeSessionId;
  }), 'quick connection order or target at ' + width);
  await p.locator('.xterm-helper-textarea:visible').press('Control+w');
  await p.waitForFunction(() => w.sessions.length === 0);
  await p.close();
}

async function quickAndCompact() {
  const p = await open();
  const quick = p.locator('input[aria-label="快速连接"]');
  for (const [value, error] of [['ssh', '请输入'], ['ssh demo@localhost:65536', '端口']]) {
    await quick.fill(value);
    await quick.press('Enter');
    assert((await p.locator('#quick-connect-error').innerText()).includes(error));
    assert(await quick.evaluate(n => document.activeElement === n));
    assert.deepEqual(await p.evaluate(() => w.toasts.map(t => t.message)), []);
  }
  await quick.fill('ssh demo@localhost:2223');
  await quick.press('Enter');
  await p.locator('[data-quick-save]').waitFor();
  assert.equal(await p.locator('#modalPrimary').innerText(), '保存并连接');
  await p.keyboard.press('Escape');
  await p.locator('#modalLayer').waitFor({ state: 'hidden' });
  assert.equal(await p.evaluate(() => m.count('save_connection_asset') + m.count('sync_push') + m.count('ssh_connect')), 0);
  await p.evaluate(() => {
    specs.sync_status = { value: { configured: true, pat_configured: true, gist_id: 'compact' } };
    specs.sync_check_remote_updates = { value: { status: 'equal', gist_id: 'compact', local_rev: 1, remote_rev: 1, revision: 'one' } };
  });
  for (const [width,height] of [[1024,720],[784,543],[624,432],[517,359]]) {
    await p.setViewportSize({width,height});
    const inside = sel => p.locator(sel).evaluate(el => {
      const b=el.getBoundingClientRect();
      return b.width > 0 && b.left >= 0 && b.right <= innerWidth && b.top >= 0 && b.bottom <= innerHeight
        && el.contains(document.elementFromPoint(b.x + b.width / 2, b.y + b.height / 2));
    });
    for (const sel of ['.window-btn.danger','button[aria-label="打开设置"]']) {
      assert(await inside(sel), 'window control outside ' + width + ': ' + sel);
    }
    await p.click('button[aria-label="打开设置"]');
    await p.locator('.settings-nav .nav-item', {hasText:'同步'}).click();
    await p.locator('[data-sync-pull]').waitFor();
    for (const sel of ['[data-sync-push]','[data-sync-pull]','#modalPrimary']) {
      await p.locator(sel).scrollIntoViewIfNeeded();
      assert(await inside(sel), 'sync control outside ' + width + ': ' + sel);
    }
    await p.keyboard.press('Escape');
    await p.locator('#modalLayer').waitFor({state:'hidden'});
  }
  await p.close();
}

try {
  await assetKeyboardAndExpiredTrust();
  await externalAssetChange();
  await assetCommit();
  await metadataImport();
  await cornerGeometry();
  for (const [width,height] of [[1024,720],[784,543],[517,359]]) await compactConnection(width,height);
  await quickAndCompact();
  await sync();
  await restoreConfirmation();
  console.log('sync UI passed');
  await sessions();
  await retryLimits();
  await simultaneousSessions();
  assert.deepEqual(problems, []);
  console.log('session lifecycle passed');
} finally {
  await browser.close();
}

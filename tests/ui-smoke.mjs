// UI smoke test (post-US-001/US-005 rewrite)
//
// 旧的 ui-smoke.mjs 和 ui-extended.mjs 强依赖被废弃的浏览器假后端
// （localStorage 资产持久化、sessionStorage token 模拟等）。ADR v3 R8
// 修订明确废弃浏览器预览模式，US-001 已删除 src/services/backend.js
// 的假后端函数。
//
// 真正的 Tauri runtime E2E 需要 tauri-driver + 真实 SSH 服务器矩阵，
// 是项目级后续工作（ADR v3 第 7 节 Follow-ups 已列入 P3）。
// 本文件作为最小 smoke：验证 Vite dev server 启动 + desktop-only-banner
// 在非 Tauri runtime 下显示。
// 注意：CI 只跑 npm run build（编译门禁），不跑本测试——UI 测试仅本地手动跑
// （先 npm run dev 起服务，再 npm run test:ui）。

import { strict as assert } from 'node:assert';
import { chromium } from 'playwright';

const baseUrl = process.env.MYSHELLTOOL_BASE_URL ?? 'http://127.0.0.1:41234/';

const browser = await chromium.launch({ headless: true });
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
  await page.goto(baseUrl, { waitUntil: 'networkidle' });

  const title = await page.title();
  if (!title.includes('myshelltool')) throw new Error(`unexpected title: ${title}`);

  // Desktop-only banner 应当显示（Vite dev server 不是 Tauri runtime）
  await page.waitForSelector('.desktop-only-banner', { timeout: 5000 });
  const bannerText = await page.locator('.desktop-only-banner').textContent();
  if (!bannerText?.includes('桌面客户端模式未启动')) {
    throw new Error(`desktop-only-banner text missing or wrong: ${bannerText}`);
  }

  // Window shell 应当仍然渲染
  const windowBox = await page.locator('.window').boundingBox();
  if (!windowBox) throw new Error('window shell missing');

  // 标题栏全局搜索（P1 回归锚点，2026-10）：TitleBarSearch 自 v0.20 S2 拆分起
  // 曾因漏 import 静默不渲染（vue-tsc / vite / size / ipc 四道门禁都不查模板
  // 组件解析），组件被 tree-shake 随版本发布。机械门禁
  // （scripts/component-resolve-guard.mjs，随 build 执行）+ 本存在性断言双保险。
  const searchBox = page.locator('.tb-search');
  if (!await searchBox.isVisible()) {
    throw new Error('titlebar global search (.tb-search) missing — TitleBarSearch unresolved again?');
  }
  const searchPlaceholder = await searchBox.locator('input').getAttribute('placeholder');
  if (searchPlaceholder !== '搜索连接 / 命令 / 文件') {
    throw new Error(`unexpected search placeholder: ${searchPlaceholder}`);
  }

  // Wave 5: 5 区域可见性断言（AC22）
  const regions = ['titlebar', 'sidebar', 'center-top', 'center-bottom', 'right', 'statusbar'];
  for (const region of regions) {
    const el = page.locator(`[data-region="${region}"]`).first();
    const visible = await el.isVisible().catch(() => false);
    if (!visible) throw new Error(`5-region layout: data-region="${region}" not visible`);
  }

  // Wave 5: 右侧栏资源监控占位（AC22 — 浏览器预览模式显示"需要桌面端"）
  const rmPanel = page.locator('[data-region="resource-monitor"]').first();
  const rmVisible = await rmPanel.isVisible().catch(() => false);
  if (!rmVisible) throw new Error('resource-monitor panel not visible');
  const rmText = await rmPanel.textContent();
  if (!rmText?.includes('需要桌面端')) {
    throw new Error(`resource-monitor should show "需要桌面端" in preview mode (got: ${rmText})`);
  }

  // Wave 5: 运维摘要面板渲染（AC10）
  const opsPanel = page.locator('[data-region="ops-summary"]').first();
  const opsVisible = await opsPanel.isVisible().catch(() => false);
  if (!opsVisible) throw new Error('ops-summary panel not visible');

  // —— 窄视口源头自适应（2026-09-21）：无横向溢出 + 两级自动折叠 ——
  // 红线背景：workbench-shell 曾有 min-width:1280px，<1280 视口 scrollWidth>clientWidth
  // 必溢出裁右栏；契约改为 ≥800 宽自适应（断点见 workbench-shell.narrow.scss /
  // useAdaptiveLayout.ts）。newPage 各自独立 context，localStorage 互不影响。
  for (const vw of [{ width: 960, height: 600 }, { width: 800, height: 560 }]) {
    const np = await browser.newPage({ viewport: vw });
    await np.goto(baseUrl, { waitUntil: 'networkidle' });
    await np.waitForSelector('.desktop-only-banner', { timeout: 5000 });
    // 溢出判定量 shell 自身盒宽而非 scrollWidth：body overflow:hidden 会把视口
    // 传播为不可滚动，documentElement.scrollWidth 恒等于 clientWidth（假阴性，
    // 2026-09-21 实测）。shell 盒宽 > 视口 = 布局地板回潮 = 右栏被裁。
    const noOverflow = await np.evaluate(() => {
      const shell = document.querySelector('.workbench-shell');
      return Boolean(shell) && shell.getBoundingClientRect().width <= window.innerWidth + 0.5;
    });
    if (!noOverflow) throw new Error(`narrow ${vw.width}px: horizontal overflow (shell wider than viewport)`);
    // 垂直溢出同口径断言（盒高而非 scrollHeight——overflow:hidden 假阴性同源）：
    // 布局若有 min-height 地板回潮，小视口下 shell 盒高会顶出视口（横向断言
    // 查不到）。窗口几何层的首开夹紧（useAdaptiveLayout maximize）是 Tauri
    // runtime 行为，浏览器测试覆盖不到，此处只防 CSS 层地板。
    const noVOverflow = await np.evaluate(() => {
      const shell = document.querySelector('.workbench-shell');
      return Boolean(shell) && shell.getBoundingClientRect().height <= window.innerHeight + 0.5;
    });
    if (!noVOverflow) throw new Error(`narrow ${vw.width}px: vertical overflow (shell taller than viewport)`);
    // 关键区域仍可见（右栏 <1024 自动折叠为 0 宽、侧栏 <860 收 44px rail，均不断言可见性）
    for (const region of ['titlebar', 'center-top', 'center-bottom', 'statusbar']) {
      const visible = await np.locator(`[data-region="${region}"]`).first().isVisible().catch(() => false);
      if (!visible) throw new Error(`narrow ${vw.width}px: data-region="${region}" not visible`);
    }
    // 自动折叠态（dataset）：<1024 右栏折叠；<860 侧栏也折叠
    const rightState = await np.evaluate(() => document.documentElement.dataset.right);
    if (rightState !== 'collapsed') {
      throw new Error(`narrow ${vw.width}px: right rail should be auto-collapsed (got: ${rightState})`);
    }
    const sidebarExpected = vw.width < 860 ? 'collapsed' : 'expanded';
    const sidebarState = await np.evaluate(() => document.documentElement.dataset.assets);
    if (sidebarState !== sidebarExpected) {
      throw new Error(`narrow ${vw.width}px: sidebar expected "${sidebarExpected}" (got: ${sidebarState})`);
    }
    await np.close();
  }

  // 终端高度视口夹紧回归（2026-09-21 文件区空态溢出修复）：持久化极端
  // terminalRatio 后缩小窗口，--terminal-h 必须被当前视口夹紧（文件区保底
  // CENTER_BOTTOM_MIN=120），否则文件区被挤出面板、空态内容溢出。
  // applyCssVars 的 ratio 路径曾只算不夹——拖拽/恢复路径有 maxTop 上限，
  // resize/常规写入路径漏了（见 usePanelResize.applyCssVars 注释）。
  const clampPage = await browser.newPage({ viewport: { width: 800, height: 560 } });
  await clampPage.addInitScript(() => {
    localStorage.setItem('myshelltool:layout:v1', JSON.stringify({ sidebarW: 260, rightW: 280, terminalRatio: 0.85 }));
  });
  await clampPage.goto(baseUrl, { waitUntil: 'networkidle' });
  const terminalH = await clampPage.evaluate(() => Number.parseFloat(document.documentElement.style.getPropertyValue('--terminal-h')));
  const expectedMax = 560 - 52 /*titlebar*/ - 28 /*statusbar*/ - 120 /*CENTER_BOTTOM_MIN*/;
  if (!Number.isFinite(terminalH) || terminalH > expectedMax + 0.5) {
    throw new Error(`terminal-h not viewport-clamped: ${terminalH}px > ${expectedMax}px (file area starved → empty state overflows panel)`);
  }
  await clampPage.close();

  // —— SshImportDialog footer 按钮渲染（P0 回归锚点，2026-11-11 设计方案 10 域 A1）——
  // 「取消/导入」写在 AppModal 的 #footer 具名插槽，而 AppModal 模板曾只有默认
  // 插槽出口——footer 从不渲染、导入主操作不可达（测试此前零覆盖故漏网）。
  // AppModal 已补 v-if="$slots.footer" 出口；此处走真实 UI 链路断言按钮可见可点。
  const importPage = await browser.newPage();
  await importPage.goto(baseUrl, { waitUntil: 'networkidle' });
  // 预览模式的 desktop-only 警示横幅（fixed 置顶、z-toast）覆盖标题栏、拦截指针
  // 事件——它不是被测对象，移除后走真实点击链路。
  await importPage.evaluate(() => document.querySelector('.desktop-only-banner')?.remove());
  await importPage.click('button[aria-label="打开设置"]');
  await importPage.waitForSelector('#modalLayer', { timeout: 5000 });
  await importPage.locator('#modalLayer .settings-nav .nav-item', { hasText: '资产' }).click();
  await importPage.locator('button', { hasText: '打开导入向导' }).click();
  await importPage.waitForSelector('.app-modal[role="dialog"]', { timeout: 5000 });
  const importDlg = importPage.locator('.app-modal');
  const legacyDlg = importPage.locator('.modal--settings');
  const radius = locator => locator.evaluate(el => parseFloat(getComputedStyle(el).borderTopLeftRadius));
  const modalRadius = await radius(legacyDlg);
  assert(modalRadius > 0);
  assert.equal(await radius(importDlg), modalRadius, '两类弹窗使用相同外角');
  assert.equal(await legacyDlg.evaluate(el => getComputedStyle(el).overflow), 'hidden');
  const switcher = importPage.locator('.view-pills');
  const inset = await switcher.evaluate(el => {
    const style = getComputedStyle(el);
    return parseFloat(style.borderLeftWidth) + parseFloat(style.paddingLeft);
  });
  assert.equal(await radius(switcher.locator('.view-pill.active')), await radius(switcher) - inset);
  await importPage.evaluate(() => { document.documentElement.dataset.osRound = 'false'; });
  await importPage.waitForFunction(selectors => selectors.every(selector => {
    const el = document.querySelector(selector);
    return el && getComputedStyle(el).borderTopLeftRadius === '0px';
  }), ['.app-modal', '.modal--settings', '.view-pills', '.view-pill.active']);
  const cancelBtn = importDlg.locator('.app-modal-footer button', { hasText: '取消' });
  const doImportBtn = importDlg.locator('.app-modal-footer button', { hasText: '导入' });
  if (!await cancelBtn.isVisible() || !await doImportBtn.isVisible()) {
    throw new Error('SshImportDialog footer buttons not rendered — AppModal footer outlet regressed?');
  }
  // 浏览器预览模式无 Tauri runtime，预览必失败且无勾选项——导入按钮应 disabled
  if (!await doImportBtn.isDisabled()) {
    throw new Error('import button should be disabled with no selection (preview mode)');
  }
  await cancelBtn.click();
  await importPage.waitForSelector('.app-modal[role="dialog"]', { state: 'detached', timeout: 5000 });
  await importPage.close();

  console.log('UI smoke test passed (Tauri-runtime-gated smoke + 5-region + resource-monitor placeholder + narrow-viewport adaptive + ssh-import footer buttons)');
} finally {
  await browser.close();
}

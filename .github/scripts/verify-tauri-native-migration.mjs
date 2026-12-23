import { chromium } from '../../legacy/node_modules/playwright/index.mjs';
import { setTimeout as delay } from 'node:timers/promises';

const address = 'http://127.0.0.1:' + process.env.MIGRATION_CDP_PORT;
let browser;
for (let attempt = 0; attempt < 60; attempt += 1) {
  try {
    browser = await chromium.connectOverCDP(address, { timeout: 1_000 });
    break;
  } catch (error) {
    if (attempt === 59) throw error;
    await delay(500);
  }
}

const page = browser.contexts()[0]?.pages()[0];
if (!page) throw new Error('Tauri WebView2 did not open a page');
const failures = [];
page.on('pageerror', (error) => failures.push(error.message));
page.on('console', (message) => {
  if (message.type() === 'error' || message.text().includes('[auto-update]')) {
    failures.push(message.text());
  }
});

await page.getByRole('button', { name: '打开设置', exact: true }).click();
const download = page.getByRole('button', { name: '下载并安装 v1.0.1', exact: true });
try {
  await download.waitFor({ timeout: 30_000 });
} catch (error) {
  const updateText = await page.locator('.update-hint').textContent().catch(() => '');
  throw new Error(`Legacy updater did not find 1.0.1. ${updateText}\n${failures.join('\n')}`, { cause: error });
}
if (failures.length) throw new Error(failures.join('\n'));
console.log('Legacy updater found 1.0.1 and rendered the download button');
await download.click({ noWaitAfter: true });
console.log('Clicked Download and install');
process.exit(0);

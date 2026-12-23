import { invokeBackend } from './services/backend';

const statusPath = import.meta.env.VITE_MIGRATION_STATUS_PATH;

async function writeStatus(content: string) {
  await invokeBackend('fs_local_write_text', { path: statusPath, content, backup: false });
}

async function waitForButton(selector: string, text?: string) {
  const deadline = Date.now() + 30_000;
  do {
    const buttons = Array.from(document.querySelectorAll<HTMLButtonElement>(selector));
    const button = buttons.find((item) => !item.disabled && (!text || item.textContent?.trim() === text));
    if (button) return button;
    await new Promise((resolve) => setTimeout(resolve, 250));
  } while (Date.now() < deadline);
  throw new Error(document.querySelector('.update-hint')?.textContent?.trim() || 'The update button did not appear');
}

async function verify() {
  try {
    await writeStatus('Opened the Tauri WebView2 test window');
    const settings = await waitForButton('button[aria-label="打开设置"]');
    settings.click();
    const update = await waitForButton('button', '下载并安装 v1.0.1');
    await writeStatus('Tauri found 1.0.1; invoking the download and install action');
    update.click();
  } catch (error) {
    await writeStatus(`Error: ${String(error)}`);
  }
}

void verify();

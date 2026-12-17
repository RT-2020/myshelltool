<script setup lang="ts">
import { computed } from 'vue';
import { Download, PanelRightClose, Pause, Play } from 'lucide-vue-next';
import ResourceMonitorPanel from '@/components/resource-monitor/ResourceMonitorPanel.vue';
import OpsSummaryPanel from './OpsSummaryPanel.vue';
import { useResourceMonitorStore } from '@/stores/resourceMonitor';
import { useSessionsStore } from '@/stores/sessions';
import { useWorkbenchStore } from '@/stores/workbench';
import { useClipboard } from '@/composables/useClipboard';

const emit = defineEmits<{ collapse: [] }>();

const rm = useResourceMonitorStore();
const sessions = useSessionsStore();
const workbench = useWorkbenchStore();
const clipboard = useClipboard();

const pauseBtnTitle = computed(() => {
  if (!sessions.activeSessionId) return '连接后可用';
  if (rm.paused) return '恢复采样';
  return rm.enabled ? '暂停采样' : '继续采样';
});

const exportBtnTitle = computed(() => (rm.snapshot ? '导出快照' : '连接后可用'));
const exportBtnAria = computed(() =>
  rm.snapshot ? '导出资源快照到剪贴板' : '无采样数据，连接后可用'
);

async function onPauseToggle() {
  if (rm.enabled) {
    try {
      await rm.pause();
      workbench.announce('已暂停资源采样');
    } catch (error) {
      workbench.announce(`暂停资源采样失败：${error instanceof Error ? error.message : String(error)}`, { level: 'error' });
    }
    return;
  }

  if (rm.paused) {
    try {
      await rm.resume(sessions.activeSessionId ?? undefined);
      workbench.announce('已恢复资源采样');
    } catch (error) {
      workbench.announce(`恢复资源采样失败：${error instanceof Error ? error.message : String(error)}`, { level: 'error' });
    }
    return;
  }

  if (sessions.activeSessionId) {
    try {
      await rm.start(sessions.activeSessionId);
      workbench.announce('已恢复资源采样');
    } catch (error) {
      workbench.announce(`恢复资源采样失败：${error instanceof Error ? error.message : String(error)}`, { level: 'error' });
    }
  }
}

async function onExport() {
  if (!rm.snapshot) return;

  const payload = {
    exportedAt: new Date().toISOString(),
    sessionId: sessions.activeSessionId,
    snapshot: rm.snapshot,
    history: rm.history
  };

  const ok = await clipboard.copy(JSON.stringify(payload, null, 2));
  // level 进 toast：不带 level 的 announce 只写底部状态栏，右栏场景看不到
  workbench.announce(ok ? '资源快照已复制到剪贴板' : '资源快照复制失败，请重试', { level: ok ? 'success' : 'error' });
}
</script>

<template>
  <aside class="right-sidebar" data-region="right" aria-label="监控侧边栏">
    <header class="rs-header">
      <div class="rs-header-left">
        <span class="rs-title">监控</span>
      </div>

      <div class="rs-header-actions">
        <button
          class="icon-btn"
          type="button"
          :title="pauseBtnTitle"
          :aria-label="pauseBtnTitle"
          :disabled="!sessions.activeSessionId"
          @click="onPauseToggle"
        >
          <Pause v-if="rm.enabled" :size="14" />
          <Play v-else :size="14" />
        </button>
        <button
          class="icon-btn"
          type="button"
          :title="exportBtnTitle"
          :aria-label="exportBtnAria"
          :disabled="!rm.snapshot"
          @click="onExport"
        >
          <Download :size="14" />
        </button>
        <button class="icon-btn" type="button" title="收起右侧栏" aria-label="收起右侧栏" @click="emit('collapse')">
          <PanelRightClose :size="14" />
        </button>
      </div>
    </header>

    <div class="rs-body">
      <ResourceMonitorPanel />
      <OpsSummaryPanel />
    </div>
  </aside>
</template>

<style scoped lang="scss">
@use '@/styles/_tokens' as *;

.right-sidebar {
  grid-area: right;
  display: grid;
  grid-template-rows: auto 1fr;
  min-width: 0;
  min-height: 0;
  height: 100%;
  overflow: hidden;
  background: var(--app-panel);
  border-left: 1px solid var(--app-border);
}

.rs-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-2);
  // 高度与终端标签条（.region-terminal 32px）、左栏 sb-header 对齐，三列头部横线共线
  height: 32px;
  padding: 0 var(--space-3);
  border-bottom: 1px solid var(--app-border-soft);
  background: var(--app-panel);
}

.rs-header-left {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  min-width: 0;
}

.rs-title {
  font-family: var(--font-display);
  font-size: 11px;
  font-weight: 500;
  letter-spacing: 0.04em;
  color: var(--app-muted);
  white-space: nowrap;
}

.rs-header-actions {
  display: flex;
  gap: 2px;
  flex-shrink: 0;
}

// icon-btn 全局类（_utilities.scss）；仅保留本组件 24×24 紧凑尺寸的局部覆盖
.rs-header-actions .icon-btn {
  width: 24px;
  height: 24px;
}

.rs-body {
  min-height: 0;
  overflow-y: auto;
  scrollbar-width: thin;
  scrollbar-color: var(--app-border-strong) transparent;
  // 展开右栏（列宽 0→280 平滑过渡）时内容淡出接入；纯时长 token 防 animation
  // 双缓动被整行丢弃（_tokens.scss 的 --motion-* 是「时长+缓动」合体）。
  animation: rs-fade-in var(--dur-base) var(--ease-standard);
}
@keyframes rs-fade-in {
  from { opacity: 0; }
  to { opacity: 1; }
}

.rs-body::-webkit-scrollbar { width: 8px; }
.rs-body::-webkit-scrollbar-thumb {
  background: var(--app-border);
  border: 2px solid var(--app-panel);
  border-radius: var(--radius-xs);
}
.rs-body::-webkit-scrollbar-thumb:hover { background: var(--app-border-strong); }
</style>


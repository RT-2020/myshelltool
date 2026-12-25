<script setup lang="ts">
/** App 根级独立向导。文件选择、预览和逐项改名状态由此组件持有。 */
import { computed, ref, watch } from 'vue';
import { storeToRefs } from 'pinia';
import { FolderOpen, RefreshCw } from 'lucide-vue-next';
import { useAssetsStore } from '@/stores/assets';
import { useWorkbenchStore } from '@/stores/workbench';
import { invokeBackend } from '@/services/backend';
import { errorMessage } from '@/lib/errorMessage';
import {
  metadataRow, sanitizeProxyJump,
  previewSshConfig
} from '@/lib/sshImport';
import type { SshImportPreview } from '@/types/domain';
import AppModal from '@/components/ui/AppModal.vue';
import AppButton from '@/components/ui/AppButton.vue';
import AppCombobox from '@/components/ui/AppCombobox.vue';

const store = useWorkbenchStore();
const assetsStore = useAssetsStore();
const { declaredGroups, assets } = storeToRefs(assetsStore);

const preview = ref<SshImportPreview | null>(null);
const loading = ref(false);
const importing = ref(false);
const errorText = ref('');
const selected = ref<Set<number>>(new Set());
const names = ref<string[]>([]);
const source = ref<string>();
let generation = 0;
// 每次编辑只统计一次。未勾选的行不锁定名称，取消勾选后同名项可以重新选择。
const existingNames = computed(() => new Set(assets.value.map(a => a.name.trim().toLowerCase())));
const selectedNames = computed(() => {
  const counts = new Map<string, number>();
  for (const index of selected.value) {
    const name = names.value[index]?.trim().toLowerCase();
    if (name) counts.set(name, (counts.get(name) ?? 0) + 1);
  }
  return counts;
});

function invalid(i: number) {
  const item = preview.value?.candidates[i];
  const name = names.value[i]?.trim().toLowerCase();
  if (!item || !name) return '请输入名称';
  if ((item.conflictReason || item.conflictExistingId) && name === item.alias.trim().toLowerCase()) return '改名后可新增';
  if (existingNames.value.has(name)) return '名称已存在';
  if ((selectedNames.value.get(name) ?? 0) > (selected.value.has(i) ? 1 : 0)) return '批次内重名';
  return '';
}
const hasInvalid = computed(() => [...selected.value].some(i => invalid(i)));

async function runPreview(path?: string) {
  const request = ++generation;
  source.value = path;
  selected.value = new Set();
  names.value = [];
  loading.value = true;
  errorText.value = '';
  preview.value = null;
  try {
    const result = await previewSshConfig(path);
    if (request !== generation) return;
    preview.value = result;
    names.value = result.candidates.map(item => item.alias);
    // 默认勾选：无冲突项全选（多数用户一次全导入）
    selected.value = new Set(
      result.candidates
        .map((c, idx) => (c.conflictExistingId || c.conflictReason ? -1 : idx))
        .filter(i => i >= 0)
    );
  } catch (error) {
    if (request === generation) errorText.value = errorMessage(error);
  } finally {
    if (request === generation) loading.value = false;
  }
}

async function onPickFile() {
  const request = ++generation;
  try {
    await pickFile(request);
  } catch (error) {
    if (request === generation) errorText.value = errorMessage(error);
  }
}

async function pickFile(request: number) {
  // config 文件常无扩展名：过滤器给「所有文件」+ 常见命名
  const picked = await invokeBackend<string | null>('plugin:dialog|open', {
    options: {
      title: '选择 OpenSSH config 或 UTF-8 CSV 文件',
      multiple: false,
      directory: false,
      filters: [
        { name: '连接配置', extensions: ['config', 'conf', 'csv'] },
        { name: '所有文件', extensions: ['*'] }
      ]
    }
  });
  if (picked && request === generation) await runPreview(picked);
}

function toggle(idx: number) {
  const next = new Set(selected.value);
  if (next.has(idx)) next.delete(idx);
  else next.add(idx);
  selected.value = next;
}

// 目标分组：默认「导入」；选项 = 显式分组 ∪ 现有资产分组 ∪「导入」（新组，
// 导入即声明——首次导入的用户还没有任何分组）。
const importGroup = ref('导入');
const groupOptions = computed(() => {
  const set = new Set(['导入']);
  for (const g of declaredGroups.value || []) set.add(g);
  for (const a of assets.value || []) if (a.group && a.group !== '未分组') set.add(a.group);
  return [...set].map(g => ({ label: g, value: g }));
});

async function onImport() {
  const list = preview.value?.candidates;
  if (!list || !selected.value.size || importing.value || hasInvalid.value) return;
  importing.value = true;
  errorText.value = '';
  try {
    const rows = list.flatMap((item, i) =>
      selected.value.has(i) ? [metadataRow(item, names.value[i], importGroup.value)] : []
    );
    await assetsStore.importMetadata(rows);
    store.announce('已新增 ' + rows.length + ' 个连接', { level: 'success' });
    assetsStore.closeImportDialog();
  } catch (error) {
    errorText.value = errorMessage(error);
  } finally {
    importing.value = false;
  }
}

watch(() => assetsStore.importDialogOpen, open => {
  if (open) void runPreview();
  else { generation++; preview.value = null; names.value = []; selected.value.clear(); }
}, { immediate: true });
</script>

<template>
  <AppModal
    :open="assetsStore.importDialogOpen"
    title="导入 OpenSSH config 或 CSV"
    width="640px"
    @close="!importing && assetsStore.closeImportDialog()"
  >
    <div class="import-stack">
      <p class="muted intro">
        默认读取 <code>~/.ssh/config</code>。CSV 使用 UTF-8，可含 BOM。必填 host、username，可选 name、port、group。
        分组列为空时使用下方分组。仅导入元数据，忽略其他列，不导入密码或密钥内容。
      </p>

      <div class="toolbar-row">
        <AppButton variant="ghost" size="sm" :loading="loading" :disabled="importing" @click="runPreview(source)">
          <RefreshCw v-if="!loading" :size="12" />重新解析
        </AppButton>
        <AppButton variant="ghost" size="sm" :disabled="loading || importing" @click="onPickFile">
          <FolderOpen :size="12" />选择文件…
        </AppButton>
        <span v-if="preview" class="muted num source-path" :title="preview.sourcePath">{{ preview.sourcePath }}</span>
      </div>

      <p v-for="(warning,i) in preview?.warnings" :key="i" class="error-text">{{ warning }}</p>
      <p v-if="errorText" class="error-text" role="alert">{{ errorText }}</p>
      <p v-else-if="loading" class="muted">正在解析…</p>
      <p v-else-if="preview && preview.candidates.length === 0" class="muted">
        未找到有效的连接记录。
      </p>

      <template v-if="preview && preview.candidates.length > 0">
        <div class="list-head">
          <span class="muted">共 {{ preview.candidates.length }} 台 · 已选 {{ selected.size }} 台（冲突项默认跳过）</span>
          <label class="setting-field group-field">
            <span class="muted field-label">默认分组</span>
            <AppCombobox
              :model-value="importGroup"
              :options="groupOptions"
              class="group-select"
              placeholder="选择或输入，如 生产/数据库"
              @update:model-value="v => (importGroup = String(v))"
            />
          </label>
        </div>
        <ul class="cand-list">
          <li
            v-for="(c, idx) in preview.candidates"
            :key="idx"
            :class="{ 'is-conflict': c.conflictReason || c.conflictExistingId, 'is-checked': selected.has(idx) }"
          >
            <div class="cand-row">
              <input
                type="checkbox"
                :aria-label="'选择 ' + c.alias"
                :disabled="importing || (!selected.has(idx) && !!invalid(idx))"
                :checked="selected.has(idx)"
                @change="toggle(idx)"
              />
              <input v-model="names[idx]" class="cand-name" :disabled="importing" :aria-label="'连接名称 ' + (idx + 1)" />
              <span class="cand-host num">{{ c.host }}:{{ c.port }}</span>
              <span class="cand-user muted">{{ c.username || '(本机用户名)' }}</span>
              <span class="cand-auth muted">{{ c.identityFile ? '私钥' : '密码' }}</span>
              <span v-if="c.proxyJump" class="muted" :title="`ProxyJump: ${c.proxyJump}`">跳板</span>
              <span class="cand-user muted">{{ c.group || importGroup }}</span>
            </div>
            <p v-if="c.conflictReason || invalid(idx)" class="row-note">
              {{ c.conflictReason }} {{ invalid(idx) || '已改名，勾选后另存为新连接' }}
            </p>
            <p v-if="sanitizeProxyJump(c.proxyJump).warning" class="row-note">{{ sanitizeProxyJump(c.proxyJump).warning }}</p>
          </li>
        </ul>
      </template>
    </div>

    <template #footer>
      <AppButton variant="ghost" :disabled="importing" @click="assetsStore.closeImportDialog()">取消</AppButton>
      <AppButton
        variant="primary"
        :disabled="selected.size === 0 || importing || loading || hasInvalid"
        :loading="importing"
        @click="onImport"
      >
        导入 {{ selected.size > 0 ? `${selected.size} 台` : '' }}
      </AppButton>
    </template>
  </AppModal>
</template>

<style scoped lang="scss">
@use '@/styles/_tokens' as *;

.import-stack {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  font-size: var(--text-sm);
}
.intro {
  margin: 0;
  font-size: var(--text-xs);
  line-height: 1.5;
}
.toolbar-row {
  display: flex;
  align-items: center;
  gap: var(--space-2);
}
.source-path {
  flex: 1 1 0;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: var(--text-xs);
}
.error-text {
  margin: 0;
  color: var(--danger);
  font-size: var(--text-xs);
  line-height: 1.5;
  word-break: break-all;
}

.list-head {
  flex-wrap: wrap;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
  font-size: var(--text-xs);
}
.group-field {
  display: flex;
  align-items: center;
  gap: var(--space-2);
}
.field-label { flex-shrink: 0; }
.group-select { min-width: 160px; }

.cand-list {
  margin: 0;
  padding: 0;
  list-style: none;
  max-height: 320px;
  overflow: auto;
  border: 1px solid var(--app-border);
  border-radius: var(--radius-md);
}
.cand-list li + li { border-top: 1px solid var(--app-border-soft); }
.cand-row {
  flex-wrap: wrap;
  display: flex;
  align-items: center;
  gap: var(--space-2);
  padding: var(--space-1) var(--space-2);
}
.cand-row:hover { background: var(--app-hover); }
.is-checked { background: var(--app-panel-2); }
.cand-name {
  flex: 1 1 30%;
  font: inherit;
  padding: var(--space-1);
  background: var(--app-control);
  border: 1px solid var(--app-border);
  border-radius: var(--radius-sm);
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: 600;
  color: var(--app-strong);
}
.cand-host { min-width: 0; overflow-wrap: anywhere; flex: 1 1 auto; font-size: var(--text-xs); }
.cand-user, .cand-auth { min-width: 0; overflow-wrap: anywhere; font-size: var(--text-xs); }
.row-note {
  margin: 0;
  padding: var(--space-1) var(--space-2);
  color: var(--warn);
  font-size: var(--text-xs);
  overflow-wrap: anywhere;
}
.cand-name:focus-visible { outline: none; box-shadow: var(--focus-ring); }
</style>

<script setup lang="ts">
import { ref, computed, onMounted, onBeforeUnmount } from 'vue';
import { ChevronDown, Check } from 'lucide-vue-next';

/** 下拉选项契约（label 宽松可空：typeahead 有 || '' 兜底）。 */
interface SelectOption {
  label?: string;
  value: string | number;
}

const props = withDefaults(
  defineProps<{
    modelValue?: string | number;
    options?: SelectOption[];
    placeholder?: string;
    disabled?: boolean;
  }>(),
  {
    modelValue: '',
    options: () => [],
    placeholder: '',
    disabled: false
  }
);
const emit = defineEmits<{ 'update:modelValue': [value: string | number] }>();

const open = ref(false);
const rootRef = ref<HTMLElement | null>(null);
const menuRef = ref<HTMLElement | null>(null);
const activeIndex = ref(-1);

let typeaheadTimer: ReturnType<typeof setTimeout> | null = null;
let typeaheadBuffer = '';

const currentLabel = computed(() => {
  const found = props.options.find((o) => o.value === props.modelValue);
  return found ? found.label : '';
});

const activeDescendant = computed(() => {
  if (!open.value || activeIndex.value < 0) return undefined;
  const opt = props.options[activeIndex.value];
  return opt ? `app-select-option-${opt.value}` : undefined;
});

function closeMenu() {
  open.value = false;
  activeIndex.value = -1;
  typeaheadBuffer = '';
}

function toggle() {
  if (props.disabled) return;
  if (open.value) closeMenu();
  else {
    open.value = true;
    activeIndex.value = -1;
  }
}

function select(value: string | number) {
  emit('update:modelValue', value);
  closeMenu();
}

function scrollActiveIntoView() {
  if (activeIndex.value < 0 || !menuRef.value) return;
  const el = menuRef.value.querySelectorAll('.app-select-option')[activeIndex.value];
  if (el) el.scrollIntoView({ block: 'nearest' });
}

function moveHighlight(dir: number) {
  const len = props.options.length;
  if (!len) return;
  let next = activeIndex.value + dir;
  if (next < 0) next = len - 1;
  if (next >= len) next = 0;
  activeIndex.value = next;
  scrollActiveIntoView();
}

function jumpHighlight(index: number) {
  const len = props.options.length;
  if (!len) return;
  activeIndex.value = Math.max(0, Math.min(index, len - 1));
  scrollActiveIntoView();
}

function onTypeahead(char: string) {
  const len = props.options.length;
  if (!len) return;
  typeaheadBuffer = (typeaheadBuffer + char).slice(-20);
  if (typeaheadTimer) clearTimeout(typeaheadTimer);
  typeaheadTimer = setTimeout(() => {
    typeaheadBuffer = '';
  }, 800);
  const q = typeaheadBuffer.toLowerCase();
  for (let i = 0; i < len; i++) {
    const label = String(props.options[i].label || '');
    if (label.toLowerCase().startsWith(q)) {
      activeIndex.value = i;
      scrollActiveIntoView();
      return;
    }
  }
}

function onDocClick(e: MouseEvent) {
  if (rootRef.value && !rootRef.value.contains(e.target as Node)) {
    closeMenu();
  }
}

// 与 AppContextMenu 同一模式：右键不产生 click，「菜单外右键」要靠 mousedown 覆盖。
function onDocMouseDown(e: MouseEvent) {
  if (rootRef.value && !rootRef.value.contains(e.target as Node)) {
    closeMenu();
  }
}

// 系统浮层/任务栏抢走焦点时下拉无法交互，必须收起，否则挂在失焦窗口上。
function onWindowBlur() {
  if (open.value) closeMenu();
}

function onKeydown(e: KeyboardEvent) {
  if (!open.value) return;
  if (e.key === 'Escape') {
    e.preventDefault();
    closeMenu();
    return;
  }
  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    e.preventDefault();
    moveHighlight(e.key === 'ArrowDown' ? 1 : -1);
    return;
  }
  if (e.key === 'Home') {
    e.preventDefault();
    jumpHighlight(0);
    return;
  }
  if (e.key === 'End') {
    e.preventDefault();
    jumpHighlight(props.options.length - 1);
    return;
  }
  if (e.key === 'Enter' || e.key === ' ') {
    e.preventDefault();
    const opt = props.options[activeIndex.value];
    if (opt) select(opt.value);
    return;
  }
  // Typeahead：可打印字符（排除组合键）
  if (e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
    onTypeahead(e.key);
  }
}

onMounted(() => {
  document.addEventListener('click', onDocClick);
  document.addEventListener('mousedown', onDocMouseDown);
  document.addEventListener('keydown', onKeydown);
  window.addEventListener('blur', onWindowBlur);
});
onBeforeUnmount(() => {
  document.removeEventListener('click', onDocClick);
  document.removeEventListener('mousedown', onDocMouseDown);
  document.removeEventListener('keydown', onKeydown);
  window.removeEventListener('blur', onWindowBlur);
  if (typeaheadTimer) clearTimeout(typeaheadTimer);
});
</script>

<template>
  <div class="app-select" ref="rootRef">
    <button
      type="button"
      class="app-select-trigger"
      :class="{ 'is-open': open, 'is-disabled': disabled }"
      :disabled="disabled"
      aria-haspopup="listbox"
      :aria-expanded="open"
      :aria-activedescendant="activeDescendant"
      @click="toggle"
    >
      <span class="app-select-value" :class="{ 'is-placeholder': !currentLabel }">
        {{ currentLabel || placeholder }}
      </span>
      <ChevronDown :size="14" class="app-select-caret" />
    </button>
    <!-- .prevent/.stop 必须加在菜单根上：弹窗里的 AppSelect 常被 <label> 包裹，选项点击若
         进入 label 的默认动作，label 会把 click 转发给关联控件（trigger）→ toggle 又把刚
         关掉的菜单弹开（表现为"选完不收起"）。Chromium 里该转发走默认动作阶段，
         stopPropagation 拦不住、必须 preventDefault；.stop 一并拦掉向上冒泡。 -->
    <Transition name="app-select-menu">
      <ul v-if="open" ref="menuRef" class="app-select-menu" role="listbox" @click.prevent.stop>
        <li v-if="!options.length" class="app-select-empty" role="presentation">暂无可选项</li>
        <li
          v-for="opt in options"
          :key="opt.value"
          :id="`app-select-option-${opt.value}`"
          class="app-select-option"
          :class="{ 'is-selected': opt.value === modelValue, 'is-active': activeIndex >= 0 && options[activeIndex] === opt }"
          role="option"
          tabindex="-1"
          :aria-selected="opt.value === modelValue"
          @click="select(opt.value)"
        >
          <span class="app-select-option-label">{{ opt.label }}</span>
          <Check v-if="opt.value === modelValue" :size="14" class="app-select-check" />
        </li>
      </ul>
    </Transition>
  </div>
</template>

<style scoped lang="scss">
@use '@/styles/_tokens' as *;

.app-select {
  position: relative;
  display: inline-block;
}

.app-select-trigger {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-2);
  width: 100%;
  padding: 6px 10px;
  background: var(--app-control);
  color: var(--app-text);
  border: 1px solid var(--app-border);
  border-radius: var(--radius-sm);
  font-size: var(--text-sm);
  font-family: var(--font-body);
  cursor: pointer;
  text-align: left;
  transition: background var(--dur-fast) var(--ease-standard),
    border-color var(--dur-fast) var(--ease-standard),
    box-shadow var(--dur-fast) var(--ease-standard);
}
.app-select-trigger:hover:not(:disabled) {
  border-color: var(--app-border-strong);
}
.app-select-trigger:active:not(:disabled) {
  background: var(--app-active);
}
.app-select-trigger.is-disabled {
  opacity: 0.5;
  cursor: not-allowed;
}
.app-select-trigger.is-open {
  border-color: var(--accent);
  box-shadow: var(--focus-ring);
}
.app-select-trigger:focus-visible {
  border-color: var(--accent);
  box-shadow: var(--focus-ring);
}

.app-select-value {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.app-select-value.is-placeholder {
  color: var(--app-subtle);
}

.app-select-caret {
  color: var(--app-muted);
  flex: 0 0 auto;
  transition: transform var(--dur-fast) var(--ease-standard);
}
.app-select-trigger.is-open .app-select-caret {
  transform: rotate(180deg);
}

.app-select-menu {
  position: absolute;
  top: calc(100% + 4px);
  left: 0;
  right: 0;
  z-index: var(--z-dropdown);
  list-style: none;
  margin: 0;
  padding: var(--space-1);
  background: var(--app-panel);
  border: 1px solid var(--app-border);
  border-radius: var(--radius-md);
  box-shadow: var(--app-shadow);
  max-height: 240px;
  overflow: auto;
}

.app-select-option {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-2);
  padding: 6px 10px;
  border-radius: var(--radius-xs);
  font-size: var(--text-sm);
  color: var(--app-text);
  cursor: pointer;
}
.app-select-option:hover {
  background: var(--app-hover);
}
.app-select-option:active {
  background: var(--app-active);
}
.app-select-empty {
  padding: 6px 10px;
  font-size: var(--text-xs);
  color: var(--app-muted);
  text-align: center;
}
.app-select-option.is-active {
  background: var(--app-hover);
}
.app-select-option.is-selected {
  color: var(--accent);
}
.app-select-option-label {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.app-select-check {
  flex: 0 0 auto;
}

.app-select-menu-enter-active,
.app-select-menu-leave-active {
  transition: opacity var(--dur-fast) var(--ease-standard),
    transform var(--dur-fast) var(--ease-standard);
}
.app-select-menu-enter-from,
.app-select-menu-leave-to {
  opacity: 0;
  transform: translateY(-4px);
}
</style>

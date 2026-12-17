<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue';
import {
  DEFAULT_PLOT_H,
  DEFAULT_PLOT_W,
  PLOT_PAD_Y,
  buildAreaPathFromCoords,
  buildLinePathFromCoords,
  computePointCoords,
  formatRelativeTime,
  type PlotPoint
} from './chart-utils';

export interface PlotSeries {
  id: string;
  label: string;
  points: number[];
  color: string;
  dashed?: boolean;
  fillArea?: boolean;
  formatValue: (v: number) => string;
}

const props = withDefaults(defineProps<{
  series: PlotSeries[];
  yMax: number;
  yTopLabel: string;
  yMidLabel: string;
  yBottomLabel?: string;
  height?: number;
  hasData?: boolean;
}>(), {
  yBottomLabel: '0',
  height: DEFAULT_PLOT_H,
  hasData: true
});

const uid = useId();
const wrapRef = ref<HTMLElement | null>(null);
const canvasRef = ref<HTMLElement | null>(null);
const tipRef = ref<HTMLElement | null>(null);
const plotW = ref(DEFAULT_PLOT_W);
const hoverIndex = ref<number | null>(null);
const tipSize = ref({ w: 0, h: 0 });

let resizeObserver: ResizeObserver | null = null;

onMounted(() => {
  const el = canvasRef.value;
  if (!el) return;
  const updateWidth = () => {
    const w = Math.round(el.clientWidth);
    if (w > 40) plotW.value = w;
  };
  updateWidth();
  if (typeof ResizeObserver !== 'undefined') {
    resizeObserver = new ResizeObserver(updateWidth);
    resizeObserver.observe(el);
  }
});

onBeforeUnmount(() => {
  resizeObserver?.disconnect();
  resizeObserver = null;
});

interface RenderedSeries extends PlotSeries {
  gradId: string;
  coords: PlotPoint[];
  linePath: string;
  areaPath: string;
  lastPoint: PlotPoint | null;
}

const renderedSeries = computed<RenderedSeries[]>(() =>
  props.series.map((s) => {
    const coords = props.hasData
      ? computePointCoords(s.points, props.yMax, plotW.value, props.height)
      : [];
    const linePath = buildLinePathFromCoords(coords);
    const areaPath = s.fillArea ? buildAreaPathFromCoords(coords, props.height) : '';
    const lastPoint = coords.length ? coords[coords.length - 1] : null;
    return {
      ...s,
      gradId: `${uid}-${s.id}`,
      coords,
      linePath,
      areaPath,
      lastPoint
    };
  })
);

const filledSeries = computed(() => renderedSeries.value.filter((s) => s.fillArea));

const primaryCoords = computed(() => {
  for (const s of renderedSeries.value) {
    if (s.coords.length) return s.coords;
  }
  return [];
});

function onPointerMove(e: PointerEvent) {
  const el = canvasRef.value;
  const coords = primaryCoords.value;
  if (!el || !props.hasData || !coords.length) {
    hoverIndex.value = null;
    return;
  }
  const svgEl = el.querySelector('svg');
  const rect = (svgEl ?? el).getBoundingClientRect();
  if (rect.width <= 0) {
    hoverIndex.value = null;
    return;
  }
  // 指针位置换算到 viewBox 坐标系，避免边框/亚像素缩放导致准星与指针偏移
  const localX = ((e.clientX - rect.left) / rect.width) * plotW.value;
  if (localX < coords[0].x - 10) {
    hoverIndex.value = null;
    return;
  }
  let bestIdx = 0;
  let bestDist = Infinity;
  for (let i = 0; i < coords.length; i += 1) {
    const d = Math.abs(coords[i].x - localX);
    if (d < bestDist) {
      bestDist = d;
      bestIdx = i;
    }
  }
  hoverIndex.value = bestIdx;
}

function onPointerLeave() {
  hoverIndex.value = null;
}

const hoverMeta = computed(() => {
  if (hoverIndex.value === null || !primaryCoords.value.length) return null;
  const idx = hoverIndex.value;
  const primaryLen = primaryCoords.value.length;
  const pointsFromEnd = primaryLen - 1 - idx;
  const anchorX = primaryCoords.value[idx]?.x ?? 0;

  const items = renderedSeries.value
    .map((s) => {
      const targetIdx = s.coords.length - 1 - pointsFromEnd;
      if (targetIdx < 0 || targetIdx >= s.coords.length) return null;
      const pt = s.coords[targetIdx];
      return {
        id: s.id,
        label: s.label,
        color: s.color,
        dashed: Boolean(s.dashed),
        point: pt,
        text: s.formatValue(pt.value)
      };
    })
    .filter((x): x is NonNullable<typeof x> => Boolean(x));

  if (!items.length) return null;
  return {
    anchorX,
    timeLabel: formatRelativeTime(pointsFromEnd),
    items
  };
});

// 浮标渲染后测量实际尺寸，用于按采样点位置避让并限制在容器内（不依赖固定宽度假设）
watch(hoverMeta, (meta) => {
  if (!meta) {
    tipSize.value = { w: 0, h: 0 };
    return;
  }
  const el = tipRef.value;
  if (!el) return;
  const w = el.offsetWidth;
  const h = el.offsetHeight;
  if (w !== tipSize.value.w || h !== tipSize.value.h) tipSize.value = { w, h };
}, { flush: 'post' });

const tipPos = computed(() => {
  const meta = hoverMeta.value;
  if (!meta) return { left: 0, top: 0 };
  const wrapEl = wrapRef.value;
  const canvasEl = canvasRef.value;
  const wrapW = wrapEl?.clientWidth ?? plotW.value;
  const canvasLeft = canvasEl?.offsetLeft ?? 0;
  const w = tipSize.value.w;
  const h = tipSize.value.h || 19;
  const ax = canvasLeft + meta.anchorX;

  // 水平：优先放在采样点右侧 10px，放不下改左侧，最后 clamp 在容器内
  let left = ax + 10;
  if (left + w > wrapW - 4) left = ax - 10 - w;
  left = Math.min(Math.max(4, left), Math.max(4, wrapW - w - 4));

  // 垂直：整体避开所有序列的采样点。优先放采样点上方；若上方会压到卡片读数/标题区
  // （仅允许占用画布与头部之间 6px 留白），改放下方，最多临时盖住脚注时间行。
  const ys = meta.items.map((item) => item.point.y);
  const minY = Math.min(...ys);
  const maxY = Math.max(...ys);
  const aboveTop = minY - h - 8;
  const top = aboveTop >= -6 ? aboveTop : maxY + 8;

  return { left, top };
});

const yTopLine = PLOT_PAD_Y;
const yMidLine = computed(() => props.height / 2);
const yBottomLine = computed(() => props.height - PLOT_PAD_Y);
const hasAnyPoints = computed(() => props.hasData && primaryCoords.value.length > 0);
</script>

<template>
  <div ref="wrapRef" class="tp-wrap">
    <div class="tp-y-axis" :style="{ height: `${height}px` }" aria-hidden="true">
      <span class="tp-tick is-top">{{ yTopLabel }}</span>
      <span class="tp-tick is-mid">{{ yMidLabel }}</span>
      <span class="tp-tick is-bottom">{{ yBottomLabel }}</span>
    </div>

    <div
      ref="canvasRef"
      class="tp-canvas"
      :style="{ height: `${height}px` }"
      @pointermove="onPointerMove"
      @pointerleave="onPointerLeave"
    >
      <svg class="tp-svg" :viewBox="`0 0 ${plotW} ${height}`" aria-hidden="true">
        <defs>
          <linearGradient
            v-for="s in filledSeries"
            :key="s.gradId"
            :id="s.gradId"
            gradientUnits="userSpaceOnUse"
            x1="0"
            :y1="yTopLine"
            x2="0"
            :y2="yBottomLine"
          >
            <stop offset="0%" :stop-color="s.color" stop-opacity="0.26" />
            <stop offset="100%" :stop-color="s.color" stop-opacity="0.02" />
          </linearGradient>
        </defs>

        <!-- 水平参考刻度线（与左侧 Y 轴 100% / 50% / 0 严格对齐） -->
        <line class="tp-grid-top" x1="0" :y1="yTopLine" :x2="plotW" :y2="yTopLine" />
        <line class="tp-grid-mid" x1="0" :y1="yMidLine" :x2="plotW" :y2="yMidLine" />
        <line class="tp-grid-base" x1="0" :y1="yBottomLine" :x2="plotW" :y2="yBottomLine" />

        <template v-if="hasAnyPoints">
          <template v-for="s in filledSeries" :key="`${s.id}-area`">
            <path v-if="s.areaPath" :d="s.areaPath" :fill="`url(#${s.gradId})`" stroke="none" />
          </template>
          <template v-for="s in renderedSeries" :key="`${s.id}-line`">
            <path
              v-if="s.linePath"
              :d="s.linePath"
              class="tp-line"
              :class="{ 'is-dashed': s.dashed }"
              :style="{ stroke: s.color }"
            />
          </template>

          <!-- 悬停交叉准星与采样点指示 -->
          <template v-if="hoverMeta">
            <line
              class="tp-crosshair"
              :x1="hoverMeta.anchorX"
              :y1="yTopLine"
              :x2="hoverMeta.anchorX"
              :y2="yBottomLine"
            />
            <g v-for="item in hoverMeta.items" :key="`hover-${item.id}`">
              <circle :cx="item.point.x" :cy="item.point.y" r="5.5" :fill="item.color" fill-opacity="0.22" />
              <circle
                :cx="item.point.x"
                :cy="item.point.y"
                r="3"
                :fill="item.color"
                stroke="var(--plot-bg, var(--app-panel))"
                stroke-width="1.5"
              />
            </g>
          </template>

          <!-- 常态末点指示：明确标识最新实时值在曲线上的落点 -->
          <template v-else>
            <g v-for="s in renderedSeries" :key="`live-${s.id}`">
              <template v-if="s.lastPoint">
                <circle :cx="s.lastPoint.x" :cy="s.lastPoint.y" r="5" :fill="s.color" fill-opacity="0.2" />
                <circle
                  :cx="s.lastPoint.x"
                  :cy="s.lastPoint.y"
                  r="2.6"
                  :fill="s.color"
                  stroke="var(--plot-bg)"
                  stroke-width="1.5"
                />
              </template>
            </g>
          </template>
        </template>

        <line
          v-else
          class="tp-empty-line"
          x1="4"
          :y1="yBottomLine"
          :x2="Math.max(8, plotW - 4)"
          :y2="yBottomLine"
        />
      </svg>
    </div>

    <!-- 悬停智能读数浮标：按采样点位置避让（优先对侧/上下翻转），不裁切不遮挡当前采样点 -->
    <div
      v-if="hoverMeta"
      ref="tipRef"
      class="tp-tooltip"
      :style="{ left: `${tipPos.left}px`, top: `${tipPos.top}px` }"
      aria-hidden="true"
    >
      <span class="tp-tip-time">{{ hoverMeta.timeLabel }}</span>
      <span v-for="item in hoverMeta.items" :key="item.id" class="tp-tip-item">
        <i class="tp-tip-dot" :style="{ background: item.color }"></i>
        <span v-if="hoverMeta.items.length > 1" class="tp-tip-lbl">{{ item.label }}</span>
        <span class="tp-tip-val">{{ item.text }}</span>
      </span>
    </div>
  </div>
</template>

<style scoped lang="scss">
@use '@/styles/_tokens' as *;

.tp-wrap {
  position: relative;
  display: grid;
  grid-template-columns: var(--tp-axis-w, 38px) minmax(0, 1fr);
  align-items: stretch;
  gap: var(--tp-gap, 4px);
  min-width: 0;
}

.tp-y-axis {
  position: relative;
  color: var(--app-muted);
  font: 500 10px/1 var(--font-mono);
  font-variant-numeric: tabular-nums;
  text-align: right;
  user-select: none;
}

.tp-tick {
  position: absolute;
  right: 0;
  white-space: nowrap;

  &.is-top { top: 1px; }
  &.is-mid { top: 50%; transform: translateY(-50%); }
  &.is-bottom { bottom: 1px; }
}

// 用 inset box-shadow 画边框而不是 border：全局 border-box 下 border 会把内容区高度
// 压掉 2px，使 SVG viewBox 与视口不等比，默认 preserveAspectRatio 触发整体缩小与留白。
.tp-canvas {
  position: relative;
  min-width: 0;
  overflow: hidden;
  border-radius: var(--radius-sm);
  background: var(--plot-bg, var(--app-panel));
  box-shadow: inset 0 0 0 1px var(--app-border);
  cursor: crosshair;
}

.tp-svg {
  display: block;
  width: 100%;
  height: 100%;
}

.tp-grid-top {
  stroke: var(--app-border-strong);
  stroke-opacity: 0.35;
  stroke-dasharray: 2 3;
  stroke-width: 1;
}

.tp-grid-mid {
  stroke: var(--app-border-strong);
  stroke-opacity: 0.55;
  stroke-dasharray: 3 3;
  stroke-width: 1;
}

.tp-grid-base {
  stroke: var(--app-border-strong);
  stroke-opacity: 0.85;
  stroke-width: 1;
}

.tp-line {
  fill: none;
  stroke-width: 1.8;
  stroke-linecap: round;
  stroke-linejoin: round;
}

.tp-line.is-dashed {
  stroke-width: 1.6;
  stroke-dasharray: 5 3;
  stroke-linecap: butt;
}

.tp-crosshair {
  stroke: var(--app-muted);
  stroke-opacity: 0.75;
  stroke-dasharray: 2 2;
  stroke-width: 1;
}

.tp-empty-line {
  stroke: var(--app-border-strong);
  stroke-dasharray: 3 3;
  stroke-width: 1.2;
}

.tp-tooltip {
  position: absolute;
  z-index: var(--z-base);
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 2px 5px;
  max-width: calc(100% - 10px);
  padding: 2px 5px;
  border: 1px solid var(--app-border);
  border-radius: var(--radius-xs);
  background: var(--app-panel);
  box-shadow: var(--shadow-xs);
  color: var(--app-strong);
  font: 500 10px/1.3 var(--font-mono);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  pointer-events: none;
}

.tp-tip-time {
  color: var(--app-muted);
}

.tp-tip-item {
  display: inline-flex;
  align-items: center;
  gap: 3px;
}

.tp-tip-dot {
  width: 5px;
  height: 5px;
  border-radius: var(--radius-pill);
  flex-shrink: 0;
}

.tp-tip-lbl {
  color: var(--app-muted);
}

.tp-tip-val {
  color: var(--app-strong);
  font-weight: 600;
}
</style>

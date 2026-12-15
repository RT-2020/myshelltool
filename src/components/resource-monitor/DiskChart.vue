<script setup lang="ts">
import { computed } from 'vue';
import TelemetryPlot, { type PlotSeries } from './TelemetryPlot.vue';
import {
  SAMPLE_WINDOW_LABEL,
  computeNiceCeiling,
  formatAxisRate,
  formatBytes,
  formatRate,
  formatRelativeTime,
  peakOf,
  thresholdTone
} from './chart-utils';
import type { DiskMountInfo } from '@/types/domain';

const props = withDefaults(defineProps<{
  readPoints?: number[];
  writePoints?: number[];
  readRate?: number;
  writeRate?: number;
  diskTotal?: number;
  diskUsed?: number;
  disks?: DiskMountInfo[];
  hasData?: boolean;
}>(), {
  readPoints: () => [],
  writePoints: () => [],
  readRate: 0,
  writeRate: 0,
  diskTotal: 0,
  diskUsed: 0,
  disks: () => [],
  hasData: true
});

const allPoints = computed(() => [...props.readPoints, ...props.writePoints]);
const rawPeak = computed(() => peakOf(allPoints.value));
const yMax = computed(() => computeNiceCeiling(rawPeak.value, 1024));
const yTopLabel = computed(() => formatAxisRate(yMax.value));
const yMidLabel = computed(() => formatAxisRate(yMax.value / 2));

const readText = computed(() => (props.hasData ? formatRate(props.readRate) : '—'));
const writeText = computed(() => (props.hasData ? formatRate(props.writeRate) : '—'));
const readPeak = computed(() => peakOf(props.readPoints));
const writePeak = computed(() => peakOf(props.writePoints));
const spanLabel = computed(() => {
  const len = Math.max(props.readPoints.length, props.writePoints.length);
  return props.hasData && len > 1 ? formatRelativeTime(len - 1) : '-2m';
});
const detailText = computed(() =>
  props.hasData ? `读取 ${formatRate(props.readRate)} · 写入 ${formatRate(props.writeRate)}` : '暂无数据'
);
const cardTitle = computed(() =>
  props.hasData && allPoints.value.length
    ? `${SAMPLE_WINDOW_LABEL} · 峰值 读 ${formatRate(readPeak.value)} / 写 ${formatRate(writePeak.value)} · 量程 ${yTopLabel.value}`
    : SAMPLE_WINDOW_LABEL
);

interface MountRow {
  mount: string;
  total: number;
  used: number;
  pct: number;
  tone: 'normal' | 'warn' | 'danger';
}
function toRow(m: { mount: string; total: number; used: number }): MountRow {
  const pct = m.total > 0 ? Math.min(100, Math.round((m.used / m.total) * 100)) : 0;
  return { ...m, pct, tone: thresholdTone(pct) };
}
const mountRows = computed<MountRow[]>(() => props.disks.map(toRow));
const fallbackRow = computed<MountRow | null>(() =>
  props.diskTotal > 0 ? toRow({ mount: '根分区', total: props.diskTotal, used: props.diskUsed }) : null
);
const displayRows = computed<MountRow[]>(() =>
  mountRows.value.length ? mountRows.value : (fallbackRow.value ? [fallbackRow.value] : [])
);

const series = computed<PlotSeries[]>(() => [
  {
    id: 'disk-rd',
    label: '读',
    points: props.readPoints,
    color: 'var(--info)',
    fillArea: true,
    formatValue: v => formatRate(v)
  },
  {
    id: 'disk-wr',
    label: '写',
    points: props.writePoints,
    color: 'var(--warn)',
    dashed: true,
    fillArea: false,
    formatValue: v => formatRate(v)
  }
]);
</script>

<template>
  <article class="metric-card" :title="cardTitle">
    <div class="metric-head">
      <div class="metric-title-wrap">
        <span class="metric-name">磁盘</span>
      </div>
      <span v-if="displayRows.length" class="metric-pill">{{ displayRows.length }} 挂载点</span>
    </div>

    <div class="dual-readouts" :title="detailText" :aria-label="detailText">
      <div class="dual-item">
        <span class="dual-label">
          <i class="dual-key" style="border-top-color: var(--info)" aria-hidden="true"></i>
          读取
        </span>
        <span class="dual-val">{{ readText }}</span>
      </div>
      <div class="dual-item">
        <span class="dual-label">
          <i class="dual-key is-dashed" style="border-top-color: var(--warn)" aria-hidden="true"></i>
          写入
        </span>
        <span class="dual-val">{{ writeText }}</span>
      </div>
    </div>

    <TelemetryPlot
      :series="series"
      :y-max="yMax"
      :y-top-label="yTopLabel"
      :y-mid-label="yMidLabel"
      y-bottom-label="0"
      :height="48"
      :has-data="hasData"
    />

    <div v-if="hasData && allPoints.length" class="metric-foot">
      <span>{{ spanLabel }}</span>
      <span>现在</span>
    </div>

    <!-- 多挂载点容量列表：挂载点 + 用量/总量 + 百分比 + 清晰对比度阈值进度条 -->
    <div v-if="displayRows.length" class="disk-list">
      <div
        v-for="row in displayRows"
        :key="row.mount"
        class="disk-row"
        :title="`${row.mount} · 已用 ${formatBytes(row.used)} / 总量 ${formatBytes(row.total)} (${row.pct}%)`"
      >
        <div class="disk-row-head">
          <span class="disk-mount">{{ row.mount }}</span>
          <span class="disk-cap">{{ formatBytes(row.used) }} / {{ formatBytes(row.total) }}</span>
          <span class="disk-pct" :class="'is-' + row.tone">{{ row.pct }}%</span>
        </div>
        <div class="disk-bar" aria-hidden="true">
          <div class="disk-bar-fill" :class="'is-' + row.tone" :style="{ width: row.pct + '%' }"></div>
        </div>
      </div>
    </div>
  </article>
</template>

<style scoped lang="scss">
@use './_chart-shared' as *;

.disk-list {
  display: flex;
  flex-direction: column;
  gap: 7px;
  max-height: 176px;
  margin-top: 2px;
  padding-top: 8px;
  border-top: 1px solid var(--app-border-soft);
  overflow-y: auto;
}

.disk-row {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
}

.disk-row-head {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto auto;
  align-items: baseline;
  gap: 6px;
  min-width: 0;
}

.disk-mount {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--app-text);
  font: 500 11px/1.25 var(--font-mono);
}

.disk-cap {
  color: var(--app-muted);
  font: 500 10.5px/1.25 var(--font-mono);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.disk-pct {
  color: var(--app-text);
  font: 600 11px/1.25 var(--font-mono);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;

  &.is-warn { color: var(--warn); }
  &.is-danger { color: var(--danger); }
}

.disk-bar {
  width: 100%;
  height: 5px;
  overflow: hidden;
  border-radius: var(--radius-pill);
  background: var(--track-bg);
}

.disk-bar-fill {
  height: 100%;
  border-radius: inherit;
  background: var(--success);
  transition: width var(--motion-base);

  &.is-warn { background: var(--warn); }
  &.is-danger { background: var(--danger); }
}
</style>

<script setup lang="ts">
import { computed } from 'vue';
import TelemetryPlot, { type PlotSeries } from './TelemetryPlot.vue';
import {
  SAMPLE_WINDOW_LABEL,
  formatBytes,
  formatRelativeTime,
  peakOf,
  thresholdTone
} from './chart-utils';

const props = withDefaults(defineProps<{
  points?: number[];
  memTotal?: number;
  memUsed?: number;
  hasData?: boolean;
}>(), {
  points: () => [],
  memTotal: 0,
  memUsed: 0,
  hasData: true
});

const usedPct = computed(() => {
  if (!props.memTotal) return 0;
  return Math.min(100, Math.max(0, (props.memUsed / props.memTotal) * 100));
});
const tone = computed(() => (props.hasData && props.memTotal > 0 ? thresholdTone(usedPct.value) : 'normal'));
const strokeColor = computed(() => {
  if (tone.value === 'danger') return 'var(--danger)';
  if (tone.value === 'warn') return 'var(--warn)';
  return 'var(--success)';
});

const valueText = computed(() => {
  if (!props.hasData) return '—';
  if (!props.memTotal) return formatBytes(props.memUsed);
  return usedPct.value.toFixed(1);
});

const memAvail = computed(() => Math.max(0, props.memTotal - props.memUsed));
const capacityText = computed(() => {
  if (!props.hasData) return '暂无数据';
  if (!props.memTotal) return `已用 ${formatBytes(props.memUsed)}`;
  return `${formatBytes(props.memUsed)} / ${formatBytes(props.memTotal)}`;
});
const peakText = computed(() =>
  props.hasData && props.points.length ? `${peakOf(props.points).toFixed(1)}%` : '暂无'
);
const spanLabel = computed(() =>
  props.hasData && props.points.length > 1 ? formatRelativeTime(props.points.length - 1) : '-2m'
);
const cardTitle = computed(() =>
  props.hasData && props.points.length
    ? `${SAMPLE_WINDOW_LABEL} · 窗口峰值 ${peakText.value} · ${capacityText.value}`
    : SAMPLE_WINDOW_LABEL
);

const series = computed<PlotSeries[]>(() => [
  {
    id: 'mem',
    label: '内存',
    points: props.points,
    color: strokeColor.value,
    fillArea: true,
    formatValue: v => `${v.toFixed(1)}%`
  }
]);
</script>

<template>
  <article class="metric-card" :title="cardTitle">
    <div class="metric-head">
      <div class="metric-title-wrap">
        <span class="metric-swatch" :style="{ background: strokeColor }" aria-hidden="true"></span>
        <span class="metric-name">内存</span>
      </div>
      <span
        class="metric-readout"
        :class="{ 'is-warn': tone === 'warn', 'is-danger': tone === 'danger' }"
        :title="capacityText"
        :aria-label="capacityText"
      >
        <span class="num">{{ valueText }}</span>
        <span v-if="hasData && memTotal" class="unit">%</span>
      </span>
    </div>

    <TelemetryPlot
      :series="series"
      :y-max="100"
      y-top-label="100%"
      y-mid-label="50%"
      y-bottom-label="0%"
      :height="48"
      :has-data="hasData"
    />

    <div v-if="hasData && memTotal > 0" class="mem-summary">
      <div class="mem-track" aria-hidden="true">
        <div
          class="mem-fill"
          :class="{ 'is-warn': tone === 'warn', 'is-danger': tone === 'danger' }"
          :style="{ width: `${usedPct.toFixed(1)}%` }"
        ></div>
      </div>
      <div class="mem-meta">
        <span class="mem-used">{{ capacityText }}</span>
        <span class="mem-avail">可用 {{ formatBytes(memAvail) }}</span>
      </div>
    </div>
    <div v-else-if="hasData" class="metric-foot">
      <span>{{ spanLabel }}</span>
      <span class="metric-foot-stats" :title="capacityText">{{ capacityText }}</span>
      <span>现在</span>
    </div>
  </article>
</template>

<style scoped lang="scss">
@use './_chart-shared' as *;

.mem-summary {
  display: flex;
  flex-direction: column;
  gap: 5px;
  padding-top: 2px;
}

.mem-track {
  width: 100%;
  height: 5px;
  overflow: hidden;
  border-radius: var(--radius-pill);
  background: var(--track-bg);
}

.mem-fill {
  height: 100%;
  border-radius: inherit;
  background: var(--success);
  transition: width var(--motion-base);

  &.is-warn { background: var(--warn); }
  &.is-danger { background: var(--danger); }
}

.mem-meta {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: var(--space-2);
  font: 500 11px/1.2 var(--font-mono);
  font-variant-numeric: tabular-nums;
}

.mem-used {
  color: var(--app-text);
}

.mem-avail {
  color: var(--app-muted);
}
</style>

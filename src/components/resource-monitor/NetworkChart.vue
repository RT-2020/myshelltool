<script setup lang="ts">
import { computed } from 'vue';
import TelemetryPlot, { type PlotSeries } from './TelemetryPlot.vue';
import {
  SAMPLE_WINDOW_LABEL,
  computeNiceCeiling,
  formatAxisRate,
  formatRate,
  formatRelativeTime,
  peakOf
} from './chart-utils';

const props = withDefaults(defineProps<{
  rxPoints?: number[];
  txPoints?: number[];
  rxRate?: number;
  txRate?: number;
  hasData?: boolean;
}>(), {
  rxPoints: () => [],
  txPoints: () => [],
  rxRate: 0,
  txRate: 0,
  hasData: true
});

const allPoints = computed(() => [...props.rxPoints, ...props.txPoints]);
const rawPeak = computed(() => peakOf(allPoints.value));
const yMax = computed(() => computeNiceCeiling(rawPeak.value, 1024));
const yTopLabel = computed(() => formatAxisRate(yMax.value));
const yMidLabel = computed(() => formatAxisRate(yMax.value / 2));

const rxText = computed(() => (props.hasData ? formatRate(props.rxRate) : '—'));
const txText = computed(() => (props.hasData ? formatRate(props.txRate) : '—'));
const rxPeak = computed(() => peakOf(props.rxPoints));
const txPeak = computed(() => peakOf(props.txPoints));
const peakBadge = computed(() =>
  props.hasData && allPoints.value.length
    ? `峰值 ↓${formatAxisRate(rxPeak.value)} · ↑${formatAxisRate(txPeak.value)}`
    : ''
);
const spanLabel = computed(() => {
  const len = Math.max(props.rxPoints.length, props.txPoints.length);
  return props.hasData && len > 1 ? formatRelativeTime(len - 1) : '-2m';
});
const detailText = computed(() =>
  props.hasData ? `接收 ${formatRate(props.rxRate)} · 发送 ${formatRate(props.txRate)}` : '暂无数据'
);
const cardTitle = computed(() =>
  props.hasData && allPoints.value.length
    ? `${SAMPLE_WINDOW_LABEL} · 峰值 RX ${formatRate(rxPeak.value)} / TX ${formatRate(txPeak.value)} · 量程 ${yTopLabel.value}`
    : SAMPLE_WINDOW_LABEL
);

const series = computed<PlotSeries[]>(() => [
  {
    id: 'net-rx',
    label: '↓',
    points: props.rxPoints,
    color: 'var(--info)',
    fillArea: true,
    formatValue: v => formatRate(v)
  },
  {
    id: 'net-tx',
    label: '↑',
    points: props.txPoints,
    color: 'var(--success)',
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
        <span class="metric-name">网络</span>
      </div>
      <span v-if="peakBadge" class="metric-pill">{{ peakBadge }}</span>
    </div>

    <div class="dual-readouts" :title="detailText" :aria-label="detailText">
      <div class="dual-item">
        <span class="dual-label">
          <i class="dual-key" style="border-top-color: var(--info)" aria-hidden="true"></i>
          接收
        </span>
        <span class="dual-val">{{ rxText }}</span>
      </div>
      <div class="dual-item">
        <span class="dual-label">
          <i class="dual-key is-dashed" style="border-top-color: var(--success)" aria-hidden="true"></i>
          发送
        </span>
        <span class="dual-val">{{ txText }}</span>
      </div>
    </div>

    <TelemetryPlot
      :series="series"
      :y-max="yMax"
      :y-top-label="yTopLabel"
      :y-mid-label="yMidLabel"
      y-bottom-label="0"
      :height="54"
      :has-data="hasData"
    />

    <div v-if="hasData && allPoints.length" class="metric-foot">
      <span>{{ spanLabel }}</span>
      <span>现在</span>
    </div>
  </article>
</template>

<style scoped lang="scss">
@use './_chart-shared' as *;
</style>

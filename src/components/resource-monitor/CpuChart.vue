<script setup lang="ts">
import { computed } from 'vue';
import TelemetryPlot, { type PlotSeries } from './TelemetryPlot.vue';
import {
  SAMPLE_WINDOW_LABEL,
  formatRelativeTime,
  peakOf,
  thresholdTone
} from './chart-utils';

const props = withDefaults(defineProps<{
  points?: number[];
  current?: number;
  cores?: number;
  hasData?: boolean;
}>(), {
  points: () => [],
  current: 0,
  cores: 0,
  hasData: true
});

const tone = computed(() => (props.hasData ? thresholdTone(props.current) : 'normal'));
const strokeColor = computed(() => {
  if (tone.value === 'danger') return 'var(--danger)';
  if (tone.value === 'warn') return 'var(--warn)';
  return 'var(--accent)';
});

const valueText = computed(() => (props.hasData ? props.current.toFixed(1) : '—'));
const avgValue = computed(() => {
  if (!props.hasData || !props.points.length) return 0;
  return props.points.reduce((sum, v) => sum + (Number.isFinite(v) ? v : 0), 0) / props.points.length;
});
const peakValue = computed(() => (props.hasData ? peakOf(props.points) : 0));
const avgText = computed(() => (props.hasData && props.points.length ? `${avgValue.value.toFixed(1)}%` : '—'));
const peakText = computed(() => (props.hasData && props.points.length ? `${peakValue.value.toFixed(1)}%` : '—'));
const spanLabel = computed(() =>
  props.hasData && props.points.length > 1 ? formatRelativeTime(props.points.length - 1) : '-2m'
);
const readoutLabel = computed(() => (props.hasData ? `CPU 使用率 ${valueText.value}%` : '暂无采样数据'));
const cardTitle = computed(() =>
  props.hasData && props.points.length
    ? `${SAMPLE_WINDOW_LABEL} · 均值 ${avgText.value} · 峰值 ${peakText.value}`
    : SAMPLE_WINDOW_LABEL
);

const series = computed<PlotSeries[]>(() => [
  {
    id: 'cpu',
    label: 'CPU',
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
        <span class="metric-name">CPU</span>
        <span v-if="hasData && cores > 0" class="metric-pill">{{ cores }} 核</span>
      </div>
      <span
        class="metric-readout"
        :class="{ 'is-warn': tone === 'warn', 'is-danger': tone === 'danger' }"
        :title="readoutLabel"
        :aria-label="readoutLabel"
      >
        <span class="num">{{ valueText }}</span>
        <span v-if="hasData" class="unit">%</span>
      </span>
    </div>

    <TelemetryPlot
      :series="series"
      :y-max="100"
      y-top-label="100%"
      y-mid-label="50%"
      y-bottom-label="0%"
      :height="54"
      :has-data="hasData"
    />

    <div v-if="hasData && points.length" class="metric-foot">
      <span>{{ spanLabel }}</span>
      <span>现在</span>
    </div>

    <div v-if="hasData && points.length" class="metric-stats-row">
      <span>均值 <strong>{{ avgText }}</strong></span>
      <span>峰值 <strong>{{ peakText }}</strong></span>
    </div>
  </article>
</template>

<style scoped lang="scss">
@use './_chart-shared' as *;
</style>

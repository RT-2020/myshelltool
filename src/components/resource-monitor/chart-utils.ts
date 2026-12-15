// Shared formatting, nice scaling, and 1:1 pixel SVG path helpers for resource-monitor charts.

export const DEFAULT_PLOT_W = 200;
export const DEFAULT_PLOT_H = 64;
export const PLOT_PAD_X = 6;
export const PLOT_PAD_Y = 6;
export const MAX_POINTS = 60;
export const SAMPLE_INTERVAL_SEC = 2;
export const SAMPLE_WINDOW_LABEL = '最近 60 个采样点（2 秒间隔 · 2 分钟窗口）';

export interface PlotPoint {
  x: number;
  y: number;
  value: number;
  /** Slot index in [0 .. MAX_POINTS - 1], right-aligned to latest sample. */
  slot: number;
}

function trimZero(raw: string): string {
  return raw.replace(/\.0+$/, '').replace(/(\.\d*[1-9])0+$/, '$1');
}

export function formatBytes(b: number | null | undefined): string {
  if (!b || !Number.isFinite(b) || b <= 0) return '0B';
  if (b < 1024) return `${Math.round(b)}B`;
  if (b < 1024 * 1024) return `${trimZero((b / 1024).toFixed(1))}KB`;
  if (b < 1024 * 1024 * 1024) return `${trimZero((b / 1024 / 1024).toFixed(1))}MB`;
  const gb = b / 1024 / 1024 / 1024;
  return `${trimZero(gb.toFixed(gb >= 10 ? 1 : 2))}GB`;
}

export function formatRate(bytesPerSec: number | null | undefined): string {
  if (!bytesPerSec || !Number.isFinite(bytesPerSec) || bytesPerSec <= 0) return '0B/s';
  if (bytesPerSec < 1024) return `${Math.round(bytesPerSec)}B/s`;
  if (bytesPerSec < 1024 * 1024) return `${(bytesPerSec / 1024).toFixed(1)}KB/s`;
  if (bytesPerSec < 1024 * 1024 * 1024) return `${(bytesPerSec / 1024 / 1024).toFixed(1)}MB/s`;
  return `${(bytesPerSec / 1024 / 1024 / 1024).toFixed(2)}GB/s`;
}

/** Compact rate label for Y-axis ticks (e.g. "0", "500B", "60K/s", "2.5M/s"). */
export function formatAxisRate(bytesPerSec: number | null | undefined): string {
  if (!bytesPerSec || !Number.isFinite(bytesPerSec) || bytesPerSec <= 0) return '0';
  if (bytesPerSec < 1024) return `${Math.round(bytesPerSec)}B/s`;
  if (bytesPerSec < 1024 * 1024) return `${trimZero((bytesPerSec / 1024).toFixed(1))}K/s`;
  if (bytesPerSec < 1024 * 1024 * 1024) return `${trimZero((bytesPerSec / 1024 / 1024).toFixed(1))}M/s`;
  return `${trimZero((bytesPerSec / 1024 / 1024 / 1024).toFixed(1))}G/s`;
}

const SUB_KB_STEPS = [100, 200, 400, 500, 800, 1024];
const UNIT_STEPS = [1, 1.5, 2, 3, 4, 5, 6, 8, 10, 15, 20, 25, 30, 40, 50, 60, 80, 100, 150, 200, 250, 300, 400, 500, 600, 800, 1024];

/** Snap raw peak up with ~15% headroom to a clean human-readable Y-axis ceiling. */
export function computeNiceCeiling(rawMax: number, minFloor = 1024): number {
  if (!Number.isFinite(rawMax) || rawMax <= 0) return minFloor;
  const target = rawMax * 1.15;
  if (target <= 1024) {
    for (const s of SUB_KB_STEPS) {
      if (s >= target) return s;
    }
    return 1024;
  }
  let unit = 1024;
  while (target / unit > 1024 && unit < 1024 ** 4) {
    unit *= 1024;
  }
  const scaled = target / unit;
  for (const s of UNIT_STEPS) {
    if (s >= scaled) return Math.round(s * unit);
  }
  return Math.ceil(scaled) * unit;
}

/** Format relative time from latest point (0 -> "现在", 1 -> "-2s", 30 -> "-1m"). */
export function formatRelativeTime(pointsFromEnd: number): string {
  if (pointsFromEnd <= 0) return '现在';
  const sec = Math.round(pointsFromEnd * SAMPLE_INTERVAL_SEC);
  if (sec < 60) return `-${sec}s`;
  const min = Math.floor(sec / 60);
  const rem = sec % 60;
  return rem === 0 ? `-${min}m` : `-${min}m${rem}s`;
}

export function thresholdTone(pct: number): 'normal' | 'warn' | 'danger' {
  if (pct >= 85) return 'danger';
  if (pct >= 70) return 'warn';
  return 'normal';
}

/** Max of finite, non-negative samples (0 when empty or all values are invalid). */
export function peakOf(points: number[]): number {
  let max = 0;
  for (const raw of points) {
    if (Number.isFinite(raw) && raw > max) max = raw;
  }
  return max;
}

export function computePointCoords(
  pts: number[],
  yMax: number,
  plotW: number,
  plotH: number
): PlotPoint[] {
  if (!pts.length) return [];
  const slice = pts.slice(-MAX_POINTS);
  const len = slice.length;
  const startSlot = MAX_POINTS - len;
  const usableW = Math.max(1, plotW - PLOT_PAD_X * 2);
  const usableH = Math.max(1, plotH - PLOT_PAD_Y * 2);
  const stepX = usableW / Math.max(1, MAX_POINTS - 1);
  const safeMax = Math.max(1e-6, yMax);

  return slice.map((raw, i) => {
    const v = Number.isFinite(raw) ? Math.max(0, raw) : 0;
    const clamped = Math.min(safeMax, v);
    const slot = startSlot + i;
    const x = PLOT_PAD_X + slot * stepX;
    const y = PLOT_PAD_Y + (1 - clamped / safeMax) * usableH;
    return { x, y, value: v, slot };
  });
}

export function buildLinePathFromCoords(coords: PlotPoint[]): string {
  if (!coords.length) return '';
  if (coords.length === 1) {
    const p = coords[0];
    const x0 = Math.max(PLOT_PAD_X, p.x - 3);
    return `M${x0.toFixed(1)},${p.y.toFixed(1)} L${p.x.toFixed(1)},${p.y.toFixed(1)}`;
  }
  return coords
    .map((p, i) => `${i === 0 ? 'M' : 'L'}${p.x.toFixed(1)},${p.y.toFixed(1)}`)
    .join(' ');
}

/**
 * Area path bounded strictly between firstPoint.x and lastPoint.x so partial history
 * (< 60 points) never renders a false diagonal ramp from the left edge.
 */
export function buildAreaPathFromCoords(coords: PlotPoint[], plotH: number): string {
  if (coords.length < 2) return '';
  const line = buildLinePathFromCoords(coords);
  const first = coords[0];
  const last = coords[coords.length - 1];
  const baseY = (plotH - PLOT_PAD_Y).toFixed(1);
  return `${line} L${last.x.toFixed(1)},${baseY} L${first.x.toFixed(1)},${baseY} Z`;
}

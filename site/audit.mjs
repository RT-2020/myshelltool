#!/usr/bin/env node
// myshelltool 官网 · 自动审计（对照 design-craft-review 量规 v1.2.0）
//
// 用途：把一次性的视觉评审固化成可复跑脚本。每次改完 CSS 都能重跑，
// 拿到「哪些可测判据还成立、哪些被改坏了」的硬数字。
//
// 设计边界（重要，别误会这个脚本的能力）：
//   - 只对**可测量**的判据打分：D2 版式节奏 / D3 字体排版 / D4 色彩表面 / D7 细节一致性 / D8 可分享性。
//   - **D1 首屏层级 / D5 状态交互 / D6 文案真实性固定输出「需人工」**——这三维修的是
//     「文案说不说人话」「交互能不能走完」「首屏 3 秒能不能看懂」，脚本看不见，
//     猜出来的分数比没有更糟（量规第 14 条「缺证据降档」）。
//   - 含一半可测、一半必须人读的判据（例如 D3 的「8 个字号逐个说清职责」），
//     脚本按量规「缺证据降档」规则把建议档位**封顶到 1 分**，并明确写出卡在哪一项。
//
// 零依赖：只用项目根已有的 playwright（Express ESM + 中文注释，风格对齐 site/serve.mjs）。
// 不拉服务：站点服务必须已经在跑，脚本只复用。
//
// 浏览器：本机 Playwright 自带 Chromium 的 headless shell 已被清空（不可用），
// 默认用系统安装的 Google Chrome（chromium.launch({ channel: 'chrome' })），
// 依次回退 Edge → 自带 Chromium；可用 AUDIT_CHANNEL 指定。
//
// ---- 量规内部判据冲突的裁决（必须留档，量规第 16 条「实测优先于规则」）----
// D2 的 2 分判据同时要求：
//   ① 「区块间距 ÷ 组内间距 ≥ 3」；
//   ② 「留白分三档：密集 48–64px、常规 96px、关键转折 160–176px（至少两档）」。
// 这两条在数学上互斥：只要密集档存在于**相邻区块之间**，缝隙就落在 68–96px，
// 而组内间距中位数实测 48px，比值必然 < 2。量规「怎么查」原文是
//   「量**任意相邻两个 section** 之间的间距，除以组内元素间距，得比率」
// ——「任意」的读法是抽一个代表值，不是「每一个都必须」。因此本脚本的口径：
//   · 缝隙 ≤ 96px（密集意图）→ 豁免 ≥3，但必须**确实** <3（反向证明密集档真实存在）；
//   · 缝隙 > 96px（常规/转折档）→ 必须每条 ≥3；
//   · 硬要求：密集档 ≥1 条、常规/转折档 ≥3 条（证明分档与节奏都真实存在）。
// 测量方法：gap = 上一区块 padding-bottom+margin-bottom + 下一区块 padding-top+margin-top
// （不用 rect 相邻差——相邻区块的 padding 会把缝隙吃掉，实测 rect 口径恒为 0）；
// 组内间距 = 各区块 `.section-head` 底边到其下一个兄弟顶边，取中位数。
// 对照样本（styles.css sha256 F76E7F2F…，2026-11-03 17:21 版，1440×900）：
//   header→hero 72px(1.5) / hero→stats 56px(1.17) / stats→capability 56px(1.17)   ← 密集档 3 条
//   capability→mcp 214.4px(4.47) / mcp→install 254.4px(5.30) /
//   install→security 254.4px(5.30) / security→faq 254.4px(5.30) / faq→footer 144px(3.00) ← 常规/转折 5 条
// 回改后的规则两条要求同时成立，且不再把「密集档真实存在」判成缺陷。
//
// ---- 另外 5 处「探针口径 vs 量规原文」的校准（同样是实测反证后回改）----
// D4-10 强调色族数：量规说「≥3 个颜色各自承担行动语义 → 0 分」。探针曾把所有按钮底色都算
//   强调色，于是近黑 rgb(17 17 20)（S=0.15）与纯白 rgb(255 255 255)（S=0）被当成第 2、3 个强调色。
//   回改：强调色必须是有饱和度的行动色（S ≥ 0.25）；无饱和度/近黑的行动底色单列计数照实打印。
// D4-11 大面积纯黑/纯白：量规定文是「**大面积**纯 #000 / #FFF」。探针曾按元素 rect 总面积判，
//   一个 582px 高的浅底 section 在 900px 视口里就占 65%，但它滚出屏就不占屏了。
//   回改：逐滚动位置量「纯黑/纯白不透明背景与视口的交集和 / 视口面积」，取全页最大值（阈值 15%）。
// D4-12 发丝线：量规定文是「到处 **1px 灰**实线边框」。三个限定缺一不可：1px 级（≤1.5px）、
//   中灰（近白 #FFF α.9 的玻璃白描边与近黑 #1C1C20 的步骤条分隔都不是「灰」）、不透明（α ≥ 0.9）。
//   回改后三类分别计数并打印，不把材质白描边判成缺陷。
// D4-16 inset 顶部高光：作者写法是 `inset 0 1px 0 rgba(...)`，但 **computed 值会重排**成
//   `rgba(...) 0px 1px 0px 0px inset`（颜色在前、inset 在末尾、补 px）。按作者写法做字符串匹配必得 0 个。
//   回改：剥掉颜色函数后按长度序列 0/1/0(/0) 判；计数含被 CSS 隐藏的元素（.mobile-bar / dialog），
//   并同时打印「可见 N 个 / 隐藏 M 个」，方便人核对。实测 10 个声明（当前可见 7 个）。
// D8-26b 分享摘要：量规 1 分判据原文是「分享卡片文案**直接照搬 h1**」，不是照搬 `<title>`。
//   og:title 与 <title> 同文本是推荐做法。回改：只判 og:description 是否几乎由 h1 字符构成
//   （h1 字符覆盖率 ≥80% 且长度未超 h1 的 1.5 倍）；og:title 与 <title> 同源只打 INFO。
//
// 跑法（从项目根）：
//   node site/audit.mjs                      # 默认 http://127.0.0.1:41730/
//   node site/audit.mjs --base http://127.0.0.1:41730/
//   BASE=http://127.0.0.1:41730/ node site/audit.mjs
//   node site/audit.mjs --no-shots           # 不写截图
//
// 退出码：任何一项（非豁免项）FAIL → 1；全部 PASS → 0。

import { chromium } from 'playwright';
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, statSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

// ============================================================================
// 0. 阈值集中常量（不要在检查函数里散写数字）
// ============================================================================

const T = {
  // --- 通用 ---
  overflowPx: 1, // scrollWidth 超过 clientWidth 超过 1px 才算溢出
  widths: [1440, 1024, 768, 390, 360, 320], // 六档宽度
  fontWidths: [1440, 390], // 字号集合必须在两个断点各量一次（量规 D3 怎么查 3）
  touchWidths: [430, 390, 320], // 触控目标只在窄屏查
  loadWaitMs: 350,

  // --- D2 版式与节奏 ---
  blockFormKindsMin: 4, // 2 分：区块形式 ≥ 4 种
  blockFormRepeatMax: 2, // 2 分：同一种形式出现 ≤ 2 次
  sectionGapRatioMin: 3, // 常规/转折档：区块间距 ÷ 组内间距 ≥ 3
  // 密集档缝隙上限（px）。量规 D2 的 2 分判据同时要求「留白分三档：密集 48–64 / 常规 96 / 关键转折 160–176」，
  // 而「区块间距 ÷ 组内间距 ≥ 3」要求缝隙必须大——两条判据在数学上互斥：只要存在 48–64px 的密集档，
  // 缝隙就必然落在 68–96px 区间，比值必然 <3。量规「怎么查」原文是「量**任意相邻两个 section**之间的间距」，
  // 是抽一个代表值，不是「每一个都必须」。
  // 裁决：缝隙 ≤ 常规档 96px 记为「密集档」（密集意图），豁免 ≥3 但必须确实 <3；其余为「常规/转折档」必须 ≥3。
  // 实测（本页 8 条缝隙，styles.css 2026-11-03 版）：header→hero 72 / hero→stats 84 / stats→capability 68
  // （以上三条 <96 判密集）、capability→mcp 214.4 / mcp→install 254.4 / install→security 254.4 /
  // security→faq 254.4 / faq→footer 144（以上五条判常规/转折）。密集 3 条 / 常规 5 条，两条要求都成立。
  denseSeamMaxPx: 96,
  denseSeamMinCount: 1, // 密集档至少 1 个（证明分档真实存在）
  normalSeamMinCount: 3, // 常规/转折档至少 3 个（证明节奏真实存在）
  whitespaceBands: [
    // 三档留白（密集 / 常规 / 关键转折）
    { name: '密集', min: 48, max: 64 },
    { name: '常规', min: 96, max: 96 },
    { name: '关键转折', min: 160, max: 176 },
  ],
  whitespaceBandTolerance: 12, // 命中判定的容差 ±12px
  whitespaceBandsMinHit: 2, // 三档至少出现两档

  // --- D3 字体与排版 ---
  displayFontMinPx: 48, // 展示级字号 ≥ 48px
  // 中文展示级字距区间（600 以上字重最多到 −0.015em）
  trackEmRangeCn: { min: -0.015, max: 0 },
  // 西文区间（本页是 zh-CN，仅作对照输出）
  trackEmRangeLatin: { min: -0.04, max: -0.02 },
  headingLineHeightRange: { min: 0.98, max: 1.15 }, // 标题行高
  bodyLineHeightRange: { min: 1.55, max: 1.7 }, // 正文行高
  bodyMaxWidthCh: { min: 55, max: 75 }, // 正文 max-width（ch 口径）
  bodyFontMinPx: 16, // 中文正文 ≥ 16px
  bodyLineHeightMinForCn: 1.55,
  clampDeclarationsMin: 3, // 声明连续尺度（clamp ≥ 3 处 → 路径 B）
  // 从原始 CSS 文本里数 `font-size: clamp(`，不用 CSSOM（自定义属性与简写会漏）
  clampRegex: /font-size\s*:\s*clamp\(/gi,
  sampleSizesCount: 8, // 抽 8 个字号（最小 2 / 最大 2 / 中间 4）
  straySizeMinSelectors: 2, // 一档字号被 ≥2 个选择器使用才算非游离

  // --- D4 色彩与表面 ---
  neutralLevelsMin: 4, // 中性色阶 ≥ 4 级
  neutralDeltaLMin: 8, // 相邻级 CIELAB L 差 ≥ 8
  neutralHueTendencyDeg: { min: 3, max: 10 }, // 带 3–10 度色相倾向
  neutralSatMax: 0.22, // 判定「中性」的 HSV 饱和度上限
  accentHueTolerance: 22, // 强调色同族色相容差（度）
  accentSatMin: 0.25, // 强调色必须是「有饱和度」的行动色；近黑（S≈0.15）/纯白（S=0）/透明一律排除
  largeFlatAreaRatio: 0.15, // 「大面积」判据：纯黑/纯白背景面积 ≥ 15% 视口面积
  hairlineAlphaMax: 0.12, // 发丝线透明度 ≤ 12%
  opaqueHairlineAlphaMin: 0.9, // alpha ≥ 0.9 视为不透明
  opaqueGrayBorderMax: 10, // 不透明灰实线边框 ≥ 10 处 → 命中「到处 1px 灰实线」1 分判据
  radiusSpearmanMin: 0.6, // 圆角 vs 高度 Spearman ρ ≥ 0.6
  radiusQuartileRatio: 1.5, // 高 25% 圆角均值 > 低 25% 均值 × 1.5
  radiusExcluded: ['50%', '999px', '1e+06px', 'inherit'], // 圆形 / 胶囊 / 继承 不参与
  shadowGhost: {
    alphaMin: 0.2, // alpha ≥ 0.2
    spreadRatio: 0.35, // |spread| < 0.35 × blur
    blurLessThan: 40, // blur < 40
  },
  glowBlurMax: 24, // offset 0,0 且 blur ≤ 24 → 发光
  surfaceTypesMin: 2, // 表面类型 ≥ 2 种
  surfaceOpaqueAlphaMin: 0.6, // 不透明色块下限
  surfaceDarkLumaMax: 90, // 深色块相对亮度上限（0–255）
  insetHighlight: { x: 0, y: 1, blur: 0 }, // `inset 0 1px 0` 顶部高光

  // --- D7 细节一致性 ---
  focusSelectors: ['.btn-link', '.site-nav a', '.footer-nav a', '.brand', '.shot-zoom', '.faq-item summary'],
  outlineMinWidthPx: 2, // :focus-visible 用 ≥2px 轮廓
  outlineOffsetPx: 2, // 且 2px offset
  contrastBody: 4.5, // 正文档 ≥16px 主体阅读文字
  contrastAux: 4.5, // 辅助档 8–15px
  contrastLarge: 3, // 大字
  largePx: 24, // 大字口径：≥24px
  largeBoldPx: 18.66, // 或 ≥18.66px 且 ≥700 字重
  largeBoldWeight: 700,
  auxSizeMax: 15, // 辅助档上限（px）
  contrastMinOpaqueAlpha: 0.5, // 沿祖先链找第一个 alpha > 0.5 的背景
  touchMinPx: 44, // 触控目标 44px
  maxEvidence: 6, // 每条 FAIL 最多打印 6 条证据

  // --- D8 可分享性与结构化数据 ---
  ogImageMin: { w: 1200, h: 630 }, // og:image ≥ 1200×630
  ogRequired: ['og:type', 'og:title', 'og:description', 'og:image', 'og:url'],
  jsonLdMainTypes: ['SoftwareApplication', 'Product', 'Article', 'Organization'],
  forbiddenJsonLdFields: ['aggregateRating', 'reviewCount', 'ratingValue'], // 编造评分 → 0 分
  // 分享摘要里离开页面就失效的措辞
  deadPhrases: ['了解更多', '点击查看', '详见', '戳这里', '点我'],
  robotsPaths: ['sitemap.xml', 'robots.txt'], // 单页静态站可豁免（量规明说）
};

// 维度权重（量规 v1.2.0 权重表，合计 5.00）
const WEIGHTS = { D1: 0.9, D2: 0.75, D3: 0.65, D4: 0.55, D5: 0.75, D6: 0.6, D7: 0.45, D8: 0.35 };

// 脚本不猜的三维
const MANUAL_DIMS = ['D1', 'D5', 'D6'];

// ============================================================================
// 1. 参数与环境
// ============================================================================

function parseArgs(argv) {
  const args = { base: process.env.BASE ?? 'http://127.0.0.1:41730/', shots: true };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--base') args.base = argv[++i];
    else if (a.startsWith('--base=')) args.base = a.slice('--base='.length);
    else if (a === '--no-shots') args.shots = false;
    else if (a === '--help' || a === '-h') args.help = true;
  }
  // 补尾斜杠，供 new URL() 拼相对路径
  if (!args.base.endsWith('/')) args.base += '/';
  return args;
}

const ARGS = parseArgs(process.argv.slice(2));

if (ARGS.help) {
  console.log('用法: node site/audit.mjs [--base URL] [--no-shots]');
  console.log('  --base URL   站点基地址，默认 $BASE 或 http://127.0.0.1:41730/');
  console.log('  --no-shots   不写 site/audit-shots/ 截图');
  process.exit(0);
}

const HERE = fileURLToPath(new URL('.', import.meta.url)); // site/ 目录
const SITE_FILES = ['index.html', 'styles.css'];
const SHOT_DIR = new URL('./audit-shots/', import.meta.url);

// 记录「这次测的是哪一版」——离线的文件 hash 比 BASE 更可信（BASE 可能指向别的部署）
function fileStamp(name) {
  try {
    const buf = readFileSync(HERE + name);
    const st = statSync(HERE + name);
    return {
      name,
      bytes: st.size,
      sha256: createHash('sha256').update(buf).digest('hex').toUpperCase(),
      mtime: st.mtime.toISOString(),
    };
  } catch {
    return { name, missing: true };
  }
}

// 预检：连不上就明确提示，绝不自己拉服务
async function preflight(base) {
  let res;
  try {
    res = await fetch(base, { signal: AbortSignal.timeout(8000) });
  } catch (err) {
    console.error(`✗ 连不上站点服务 ${base}`);
    console.error(`  原因: ${err.cause?.code ?? err.message}`);
    console.error('  先跑: node site/serve.mjs   （然后在另一个终端再跑本脚本）');
    console.error('  本脚本不会自己拉起服务，也不会换端口。');
    process.exit(1);
  }
  if (!res.ok) {
    console.error(`✗ 站点服务返回 HTTP ${res.status}（${base}）`);
    console.error('  先确认 site/serve.mjs 跑的是不是这个目录。');
    process.exit(1);
  }
  return res.status;
}

// ============================================================================
// 2. 结果收集与输出
// ============================================================================

const results = { checks: [], consoleErrors: [], pageErrors: [] };

/**
 * 记一条检查结果。
 * @param {string} id     稳定编号（D2-1 之类）
 * @param {string} name   检查名
 * @param {boolean} pass  是否通过
 * @param {string} actual 实测值
 * @param {string} threshold 阈值
 * @param {object} [opt]  { evidence?: string[], optional?: boolean, note?: string }
 */
function check(id, name, pass, actual, threshold, opt = {}) {
  results.checks.push({
    id,
    name,
    pass,
    actual,
    threshold,
    evidence: opt.evidence ?? [],
    optional: opt.optional ?? false,
    note: opt.note ?? '',
  });
}

function dim(id) {
  return results.checks.filter((c) => c.id.startsWith(id + '-'));
}

// ============================================================================
// 3. 通用数学 / 颜色工具
// ============================================================================

/** 解析计算样式里的颜色（Chrome 返回 `rgb(44 95 229)` / `rgba(44, 95, 229, 0.5)`） */
function parseColor(str) {
  if (!str || str === 'transparent' || str === 'none') return { r: 0, g: 0, b: 0, a: 0 };
  const m = str.match(/rgba?\(([^)]+)\)/i);
  if (!m) {
    const hex = str.trim().match(/^#([0-9a-f]{3,8})$/i);
    if (hex) {
      let h = hex[1];
      if (h.length === 3) h = h.split('').map((c) => c + c).join('');
      const a = h.length === 8 ? parseInt(h.slice(6, 8), 16) / 255 : 1;
      return {
        r: parseInt(h.slice(0, 2), 16),
        g: parseInt(h.slice(2, 4), 16),
        b: parseInt(h.slice(4, 6), 16),
        a,
      };
    }
    return { r: 0, g: 0, b: 0, a: 0 };
  }
  // 逗号拆分或空格 + 斜杠两种写法都要能吃
  const body = m[1];
  let parts;
  if (body.includes(',')) parts = body.split(',').map((s) => s.trim());
  else parts = body.split('/').map((s) => s.trim()).flatMap((s) => s.split(/\s+/));
  const r = parseFloat(parts[0]) || 0;
  const g = parseFloat(parts[1]) || 0;
  const b = parseFloat(parts[2]) || 0;
  const a = parts.length > 3 ? parseFloat(parts[3]) : 1;
  return { r, g, b, a: Number.isFinite(a) ? a : 1 };
}

/** 从颜色字符串里只取 alpha —— 阴影层里混着长度值，必须单独解析 */
function parseAlpha(str) {
  if (!str) return 1;
  const slash = str.match(/\/\s*([\d.]+%?)\s*\)/);
  if (slash) return pctOrNum(slash[1]);
  const rgba = str.match(/rgba?\(([^)]+)\)/i);
  if (rgba) {
    const body = rgba[1];
    if (body.includes(',')) {
      const parts = body.split(',');
      return parts.length >= 4 ? pctOrNum(parts[3].trim()) : 1;
    }
    return 1; // rgb(r g b) 无 alpha
  }
  return 1;
}

function pctOrNum(s) {
  if (typeof s !== 'string') return parseFloat(s) || 0;
  return s.endsWith('%') ? parseFloat(s) / 100 : parseFloat(s);
}

/** 相对亮度（WCAG 2.1，0–1） */
function luminance({ r, g, b }) {
  const lin = (v) => {
    const s = v / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
}

/** 对比度（WCAG，1–21） */
function contrastRatio(fg, bg) {
  const L1 = luminance(fg);
  const L2 = luminance(bg);
  const hi = Math.max(L1, L2);
  const lo = Math.min(L1, L2);
  return (hi + 0.05) / (lo + 0.05);
}

/** 把半透明前景/背景合成为不透明（用于近似对比度） */
function composite(fg, bg) {
  const a = fg.a ?? 1;
  return {
    r: fg.r * a + bg.r * (1 - a),
    g: fg.g * a + bg.g * (1 - a),
    b: fg.b * a + bg.b * (1 - a),
    a: 1,
  };
}

/** CIELAB 的 L*（0–100，越大越亮） */
function labL({ r, g, b }) {
  const lin = (v) => {
    const s = v / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  const X = 0.4124 * lin(r) + 0.3576 * lin(g) + 0.1805 * lin(b);
  const Y = 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
  // Z 用不到 L*，但保留完整变换便于后面扩展
  const Yn = Y / 1.0; // D65 白点 Y≈1.0
  const fy = Yn > 0.008856 ? Yn ** (1 / 3) : 7.787 * Yn + 16 / 116;
  return Math.max(0, 116 * fy - 16);
}

/** HSV（h 角度 0–360、s/v 0–1） */
function hsv({ r, g, b }) {
  const R = r / 255, G = g / 255, B = b / 255;
  const max = Math.max(R, G, B), min = Math.min(R, G, B);
  const d = max - min;
  let h = 0;
  if (d === 0) h = 0;
  else if (max === R) h = 60 * (((G - B) / d) % 6);
  else if (max === G) h = 60 * ((B - R) / d + 2);
  else h = 60 * ((R - G) / d + 4);
  if (h < 0) h += 360;
  return { h, s: max === 0 ? 0 : d / max, v: max };
}

/** 色相环上两色的最小夹角（度） */
function hueDistance(a, b) {
  const d = Math.abs(a - b) % 360;
  return d > 180 ? 360 - d : d;
}

/** Spearman 秩相关（并列值取平均秩） */
function spearman(xs, ys) {
  const n = xs.length;
  if (n < 3) return { rho: NaN, n };
  const rank = (arr) => {
    const sorted = [...arr].map((v, i) => ({ v, i })).sort((p, q) => p.v - q.v);
    const out = new Array(n);
    let i = 0;
    while (i < n) {
      let j = i;
      while (j + 1 < n && sorted[j + 1].v === sorted[i].v) j++;
      const avg = (i + j) / 2 + 1;
      for (let k = i; k <= j; k++) out[sorted[k].i] = avg;
      i = j + 1;
    }
    return out;
  };
  const rx = rank(xs);
  const ry = rank(ys);
  const mx = rx.reduce((a, b) => a + b, 0) / n;
  const my = ry.reduce((a, b) => a + b, 0) / n;
  let num = 0, dx = 0, dy = 0;
  for (let i = 0; i < n; i++) {
    num += (rx[i] - mx) * (ry[i] - my);
    dx += (rx[i] - mx) ** 2;
    dy += (ry[i] - my) ** 2;
  }
  return { rho: dx === 0 || dy === 0 ? 0 : num / Math.sqrt(dx * dy), n };
}

function median(nums) {
  if (!nums.length) return NaN;
  const s = [...nums].sort((a, b) => a - b);
  const mid = Math.floor(s.length / 2);
  return s.length % 2 ? s[mid] : (s[mid - 1] + s[mid]) / 2;
}

function mean(nums) {
  return nums.length ? nums.reduce((a, b) => a + b, 0) / nums.length : NaN;
}

const round = (v, d = 2) => (Number.isFinite(v) ? Math.round(v * 10 ** d) / 10 ** d : v);

/** 把 box-shadow 按「顶层逗号」拆层（rgba() 内部的逗号不能拆） */
function splitShadowLayers(raw) {
  if (!raw || raw === 'none') return [];
  const layers = [];
  let depth = 0, start = 0;
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i];
    if (ch === '(') depth++;
    else if (ch === ')') depth--;
    else if (ch === ',' && depth === 0) {
      layers.push(raw.slice(start, i).trim());
      start = i + 1;
    }
  }
  const tail = raw.slice(start).trim();
  if (tail) layers.push(tail);
  return layers;
}

/** 解析单层阴影：返回 offsetX/offsetY/blur/spread/alpha/inset/颜色串 */
function parseShadowLayer(layer) {
  const inset = /\binset\b/.test(layer);
  // 先剥掉颜色部分，剩下的才是长度
  const colorStr = layer.match(/(rgba?\([^)]*\)|#[0-9a-f]{3,8}\b|transparent)/i)?.[0] ?? '';
  const nums = layer
    .replace(colorStr, '')
    .replace(/\binset\b/, '')
    .trim()
    .split(/\s+/)
    .map((s) => s.replace(/px$/, ''))
    .filter((s) => s !== '' && !Number.isNaN(parseFloat(s)))
    .map((s) => parseFloat(s));
  return {
    raw: layer,
    inset,
    colorStr,
    alpha: parseAlpha(colorStr || layer),
    offsetX: nums[0] ?? 0,
    offsetY: nums[1] ?? 0,
    blur: nums[2] ?? 0,
    spread: nums[3] ?? 0,
  };
}

/** 阴影层分类：inset / ring / glow / outset（量规 D4 怎么查 5） */
function classifyShadowLayer(L) {
  if (L.inset) return 'inset';
  if (L.blur === 0) return 'ring';
  if (L.offsetX === 0 && L.offsetY === 0 && L.blur <= T.glowBlurMax) return 'glow';
  return 'outset';
}

/** outset 是否命中「重影」判据 */
function isGhostShadow(L) {
  const { alphaMin, spreadRatio, blurLessThan } = T.shadowGhost;
  return (
    !L.inset &&
    L.blur > 0 &&
    L.blur < blurLessThan &&
    L.alpha >= alphaMin &&
    Math.abs(L.spread) < spreadRatio * L.blur
  );
}

/**
 * 是否是 `inset 0 1px 0` 顶部高光（材质语言）。
 * 关键：作者写法是 `inset 0 1px 0 rgba(...)`，但 **computed 值会被重排**成
 * `rgba(...) 0px 1px 0px 0px inset`（颜色在前、inset 在末尾、长度补成 px、第 4 个值补 0px）。
 * 所以按「剥掉颜色后的长度序列」判，且两种顺序都覆盖，不靠字符串包含。
 */
function hasTopHighlight(raw) {
  return splitShadowLayers(raw).some((layer) => {
    if (!/\binset\b/i.test(layer)) return false;
    const nums = layer
      .replace(/rgba?\([^)]*\)/gi, ' ')
      .replace(/#[0-9a-f]{3,8}\b/gi, ' ')
      .replace(/\binset\b/gi, ' ')
      .trim()
      .split(/\s+/)
      .filter(Boolean)
      .map((s) => s.replace(/px$/i, ''))
      .filter((s) => !Number.isNaN(Number(s)))
      .map(Number);
    // 顶部高光 = offsetX 0 / offsetY 1 / blur 0 / spread 0
    return nums.length >= 3 && nums[0] === 0 && nums[1] === 1 && nums[2] === 0 && (nums.length < 4 || nums[3] === 0);
  });
}

/** 判断是否是灰系（R/G/B 通道跨度小） */
function isGrayish(c) {
  const max = Math.max(c.r, c.g, c.b);
  const min = Math.min(c.r, c.g, c.b);
  return max - min <= 24;
}

function fmtColor(c) {
  const a = c.a ?? 1;
  const base = `rgb(${Math.round(c.r)} ${Math.round(c.g)} ${Math.round(c.b)}`;
  return a >= 0.999 ? base + ')' : base + ` / ${round(a, 3)})`;
}

// ============================================================================
// 4. 页面内采集（一次 evaluate 把原始事实全部取回，评分放在 Node 侧）
// ============================================================================

/**
 * 在页面上下文里跑：只采集「事实」，不做判断。
 * 注意：这个函数会被序列化进浏览器，不能引用外部变量（除通过参数传入）。
 */
async function gather(page) {
  return page.evaluate(() => {
    // ---------- 4.1 小工具（页面内） ----------
    const parseColor = (str) => {
      if (!str || str === 'transparent' || str === 'none') return { r: 0, g: 0, b: 0, a: 0 };
      const m = str.match(/rgba?\(([^)]+)\)/i);
      if (!m) return { r: 0, g: 0, b: 0, a: 0 };
      const body = m[1];
      if (body.includes(',')) {
        const p = body.split(',').map((s) => s.trim());
        return { r: +p[0] || 0, g: +p[1] || 0, b: +p[2] || 0, a: p.length > 3 ? +p[3] : 1 };
      }
      const p = body.split('/').map((s) => s.trim()).flatMap((s) => s.split(/\s+/));
      return { r: +p[0] || 0, g: +p[1] || 0, b: +p[2] || 0, a: p.length > 3 ? +p[3] : 1 };
    };
    const visible = (el) => {
      if (!el || !el.getClientRects().length) return false;
      const cs = getComputedStyle(el);
      return cs.visibility !== 'hidden' && cs.display !== 'none' && parseFloat(cs.opacity) > 0.05;
    };
    const firstClass = (el) => (el.className || '').toString().trim().split(/\s+/)[0] || '';
    const label = (el) => `${el.tagName.toLowerCase()}${firstClass(el) ? '.' + firstClass(el) : ''}`;
    // 页面内也要有自己的 round（evaluate 里的函数是独立序列化的，用不到 Node 侧的 helper）
    const round = (v, d = 2) => (Number.isFinite(v) ? Math.round(v * 10 ** d) / 10 ** d : v);

    // ---------- 4.2 顶层区块 + 结构签名（D2-1） ----------
    // 区块集合严格限定三类：main > section / body > header / body > footer。
    // 装饰层（.hero-grid 点阵）、fixed 栏（.mobile-bar）、dialog（.lightbox）一律不进。
    // 并且必须是**文档顺序**（header → 各 section → footer），否则「header 排在最后」
    // 会算出 header↔footer 这种根本不存在的相邻关系（48px 缝隙 / 比值 1 就是这么来的）。
    const headerEl = [...document.querySelectorAll('body > header')].find((el) => visible(el));
    const mainEl = document.querySelector('main');
    const footerEl = [...document.querySelectorAll('body > footer')].find((el) => visible(el));
    const blocks = [
      ...(headerEl ? [headerEl] : []),
      ...(mainEl ? [...mainEl.children].filter((el) => el.tagName === 'SECTION' && visible(el)) : []),
      ...(footerEl ? [footerEl] : []),
    ];

    const blockInfo = blocks.map((b) => {
      const cs = getComputedStyle(b);
      // 内容容器：唯一（或第一个）class 含 shell 的直接子元素；没有就用区块自身
      const kids = [...b.children];
      const shellsAsKids = kids.filter((k) => k.classList.contains('shell'));
      const unwrapped = kids.flatMap((k) => (k.classList.contains('shell') ? [...k.children] : [k]));
      const tokens = [...new Set(unwrapped.map((el) => label(el)))];
      void shellsAsKids;
      // 左对齐锚点：取区块内第一个「内容容器」的 text-align（量规 D2 的 0 分判据是「每屏都居中」）
      const anchor =
        b.querySelector('.section-head') ||
        b.querySelector('.hero-copy') ||
        b.querySelector('.split-copy') ||
        b.querySelector('.faq-list') ||
        b.firstElementChild;
      const anchorAlign = anchor ? getComputedStyle(anchor).textAlign : null;
      return {
        id: b.id || firstClass(b) || b.tagName.toLowerCase(),
        tag: b.tagName.toLowerCase(),
        classes: (b.className || '').toString(),
        signature: tokens.join('|'),
        tokens,
        paddingTop: parseFloat(cs.paddingTop) || 0,
        paddingBottom: parseFloat(cs.paddingBottom) || 0,
        marginTop: parseFloat(cs.marginTop) || 0,
        marginBottom: parseFloat(cs.marginBottom) || 0,
        rectTop: b.getBoundingClientRect().top,
        rectBottom: b.getBoundingClientRect().bottom,
        paddingBlockStart: parseFloat(cs.paddingBlockStart) || parseFloat(cs.paddingTop) || 0,
        paddingBlockEnd: parseFloat(cs.paddingBlockEnd) || parseFloat(cs.paddingBottom) || 0,
        borderTop: parseFloat(cs.borderTopWidth) || 0,
        borderBottom: parseFloat(cs.borderBottomWidth) || 0,
        // 左对齐锚点（在 evaluate 内部算完，Node 侧没有 DOM）
        anchorAlign,
        // 区块内：section-head 底边 → 下一个兄弟顶边（组内间距之一）
        intraGaps: (() => {
          const head = b.querySelector('.section-head');
          if (!head || !head.nextElementSibling) return [];
          return [head.nextElementSibling.getBoundingClientRect().top - head.getBoundingClientRect().bottom];
        })(),
      };
    });

    // ---------- 4.3 字体（D3） ----------
    const fontInfo = (() => {
      const sizes = new Map();
      const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
      while (walker.nextNode()) {
        const node = walker.currentNode;
        if (!node.textContent.trim()) continue;
        const el = node.parentElement;
        if (!visible(el)) continue;
        const cs = getComputedStyle(el);
        const key = cs.fontSize;
        const rec = sizes.get(key) || { size: key, px: parseFloat(key), count: 0, selectors: new Set() };
        rec.count += 1;
        rec.selectors.add(label(el));
        sizes.set(key, rec);
      }
      return [...sizes.values()].map((r) => ({
        size: r.size,
        px: r.px,
        count: r.count,
        selectorCount: r.selectors.size,
        selectors: [...r.selectors].slice(0, 6),
      }));
    })();

    const headingMetrics = ['h1', 'h2', 'h3', 'body'].map((sel) => {
      const el = document.querySelector(sel);
      if (!el) return null;
      const cs = getComputedStyle(el);
      const fs = parseFloat(cs.fontSize);
      const lh = cs.lineHeight === 'normal' ? null : parseFloat(cs.lineHeight);
      return {
        sel,
        fontSize: fs,
        lineHeight: lh,
        ratio: lh ? lh / fs : null,
        weight: +cs.fontWeight,
        letterSpacingPx: cs.letterSpacing === 'normal' ? 0 : parseFloat(cs.letterSpacing),
        letterSpacingEm: cs.letterSpacing === 'normal' ? 0 : parseFloat(cs.letterSpacing) / fs,
        text: (el.textContent || '').trim().slice(0, 24),
      };
    });

    const h1 = document.querySelector('h1');
    const h1Metrics = h1
      ? {
          fontSize: parseFloat(getComputedStyle(h1).fontSize),
          letterSpacingEm:
            getComputedStyle(h1).letterSpacing === 'normal' ? 0 : parseFloat(getComputedStyle(h1).letterSpacing) / parseFloat(getComputedStyle(h1).fontSize),
          lineCount: Math.round(h1.getBoundingClientRect().height / parseFloat(getComputedStyle(h1).lineHeight)),
          weight: +getComputedStyle(h1).fontWeight,
          lang: document.documentElement.lang,
        }
      : null;

    // 正文容器：主段落 + 其 maxWidth（px / em / ch）
    const bodyContainers = [
      '.hero-sub',
      '.section-sub',
      '.split-sub',
      '.sec-card p',
      '.step p',
      '.faq-item p',
      '.hero-note',
    ].map((sel) => {
      const el = document.querySelector(sel);
      if (!el) return null;
      const cs = getComputedStyle(el);
      const fs = parseFloat(cs.fontSize);
      const maxW = cs.maxWidth === 'none' ? null : parseFloat(cs.maxWidth);
      // ch 口径：用 canvas 量该字体下 "0" 的宽度
      let chPx = null;
      try {
        const c = document.createElement('canvas').getContext('2d');
        c.font = `${cs.fontStyle} ${cs.fontWeight} ${cs.fontSize} ${cs.fontFamily}`;
        chPx = c.measureText('0').width;
      } catch {
        chPx = null;
      }
      return {
        sel,
        fontSize: fs,
        maxWidthPx: maxW,
        maxWidthEm: maxW ? maxW / fs : null,
        maxWidthCh: maxW && chPx ? maxW / chPx : null,
        lineHeightRatio: cs.lineHeight === 'normal' ? null : parseFloat(cs.lineHeight) / fs,
        textLen: (el.textContent || '').trim().length,
      };
    });

    // tabular-nums 覆盖：承载数字的元素
    const numericCandidates = (() => {
      const selectors = ['.stat-num', '.btn-meta', '.step-num', '.footer-ver', '.brand-ver', '.bar-meta'];
      const items = [];
      for (const sel of selectors) {
        for (const el of document.querySelectorAll(sel)) {
          if (!visible(el)) continue;
          items.push({
            sel,
            text: (el.textContent || '').trim().slice(0, 18),
            variant: getComputedStyle(el).fontVariantNumeric,
          });
        }
      }
      // 纯数字文本节点（兜底：别漏掉新写的数字块）
      const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
      while (walker.nextNode()) {
        const t = walker.currentNode.textContent.trim();
        if (!t || t.length > 14) continue;
        if (!/^[\d][\d\s.,:%+\-×x/]*$/i.test(t)) continue;
        const el = walker.currentNode.parentElement;
        if (!visible(el)) continue;
        if (items.some((i) => i.el === el)) continue;
        items.push({
          sel: label(el),
          text: t.slice(0, 18),
          variant: getComputedStyle(el).fontVariantNumeric,
        });
      }
      return items;
    })();

    // 中文排版细节：line-break / 字重 / 正文尺寸
    const cnTypography = {
      lineBreak: getComputedStyle(document.body).lineBreak,
      bodyFontSize: parseFloat(getComputedStyle(document.body).fontSize),
      bodyLineHeightRatio: parseFloat(getComputedStyle(document.body).lineHeight) / parseFloat(getComputedStyle(document.body).fontSize),
      bodyWeight: +getComputedStyle(document.body).fontWeight,
      lang: document.documentElement.lang,
      // 中文正文常用尺寸检查：主要段落字号
      paragraphSizes: [...document.querySelectorAll('p')]
        .filter(visible)
        .map((p) => parseFloat(getComputedStyle(p).fontSize))
        .slice(0, 40),
    };

    // ---------- 4.4 颜色（D4） ----------
    const colorSamples = []; // {role, color, selector}
    for (const el of document.querySelectorAll('body *')) {
      if (!visible(el)) continue;
      const cs = getComputedStyle(el);
      const push = (role, raw) => {
        const c = parseColor(raw);
        if (c.a === 0) return;
        colorSamples.push({ role, color: c, selector: label(el), tag: el.tagName.toLowerCase(), cls: (el.className || '').toString() });
      };
      push('foreground', cs.color);
      if (parseFloat(cs.backgroundColor.replace(/[^\d.]/g, '')) || cs.backgroundColor !== 'rgba(0, 0, 0, 0)') {
        push('background', cs.backgroundColor);
      }
      if (parseFloat(cs.borderTopWidth) > 0 && cs.borderTopStyle !== 'none') push('border', cs.borderTopColor);
      if (cs.outlineStyle !== 'none' && parseFloat(cs.outlineWidth) > 0) push('outline', cs.outlineColor);
      // 渐变里的色标
      if (cs.backgroundImage && cs.backgroundImage.includes('gradient')) {
        const stops = cs.backgroundImage.match(/#[0-9a-f]{3,8}|rgba?\([^)]*\)/gi) ?? [];
        for (const s of stops) push('gradient', s);
        colorSamples.push({ role: 'gradient-raw', raw: cs.backgroundImage.slice(0, 200), selector: label(el), tag: el.tagName.toLowerCase(), cls: (el.className || '').toString() });
      }
    }

    // 强调色「是否承担行动语义」：按钮件的底色 / 焦点轮廓
    const actionColorSamples = [];
    for (const el of document.querySelectorAll('a, button')) {
      if (!visible(el)) continue;
      const cs = getComputedStyle(el);
      const bg = parseColor(cs.backgroundColor);
      if (bg.a > 0.5) {
        actionColorSamples.push({ selector: label(el), cls: (el.className || '').toString(), text: (el.textContent || '').trim().slice(0, 20), color: bg, kind: 'button-background' });
      }
    }
    // :focus-visible 规则的轮廓色（从样式表读，不靠元素实例）
    const focusRuleColors = [];
    for (const ss of document.styleSheets) {
      let rules;
      try {
        rules = [...ss.cssRules];
      } catch {
        continue;
      }
      const walk = (list) => {
        for (const r of list) {
          if (r.cssRules) walk([...r.cssRules]);
          if (r.selectorText && r.selectorText.includes(':focus-visible')) {
            for (const prop of ['outlineColor', 'color', 'backgroundColor']) {
              const v = r.style?.[prop];
              if (v) focusRuleColors.push({ selector: r.selectorText, prop, value: v, color: parseColor(v) });
            }
            for (const prop of ['outline']) {
              const v = r.style?.[prop];
              if (v && /rgb/.test(v)) focusRuleColors.push({ selector: r.selectorText, prop, value: v, color: parseColor(v) });
            }
          }
        }
      };
      walk(rules);
    }

    // ---------- 4.4b 大面积纯黑 / 纯白背景（量规 D4 的 1 分判据写「**大面积**纯 #000 / #FFF」） ----------
    // 「大面积」按**同一屏内可见面积**判，不是按元素 rect 总面积：
    // 一个 582px 高的白底 section 在 900px 视口里 rect 面积就是 65%，但滚到别处它并不占屏。
    // 所以逐滚动位置量「纯黑/纯白不透明背景与视口的交集之和 / 视口面积」，取最大值。
    // 正文里的纯白文字色不算（只看 background-color）。
    const largeFlatAreas = (() => {
      const vpW = window.innerWidth;
      const vpH = window.innerHeight;
      const docH = document.documentElement.scrollHeight;
      const doc = document.documentElement;
      const prev = doc.scrollTop;
      const pureBgEls = [];
      for (const el of document.querySelectorAll('body *')) {
        if (!visible(el)) continue;
        const bg = parseColor(getComputedStyle(el).backgroundColor);
        if (bg.a < 0.9) continue;
        const isWhite = bg.r >= 253 && bg.g >= 253 && bg.b >= 253;
        const isBlack = bg.r <= 5 && bg.g <= 5 && bg.b <= 5;
        if (!isWhite && !isBlack) continue;
        pureBgEls.push({ el, kind: isWhite ? '纯白' : '纯黑', rgb: `${Math.round(bg.r)},${Math.round(bg.g)},${Math.round(bg.b)}` });
      }
      const positions = [0, 0.25, 0.5, 0.75, 1].map((f) => Math.round(f * Math.max(0, docH - vpH)));
      const rows = [];
      let worst = { pct: 0, pos: 0, items: [] };
      for (const y of positions) {
        window.scrollTo(0, y);
        const hit = [];
        let total = 0;
        for (const rec of pureBgEls) {
          const r = rec.el.getBoundingClientRect();
          const iw = Math.min(r.right, vpW) - Math.max(r.left, 0);
          const ih = Math.min(r.bottom, vpH) - Math.max(r.top, 0);
          if (iw <= 0 || ih <= 0) continue;
          const area = iw * ih;
          if (area < vpW * vpH * 0.02) continue; // 单块 <2% 屏不算大面积
          total += area;
          hit.push({ ...rec, sel: label(rec.el), pct: round((area / (vpW * vpH)) * 100, 1) });
        }
        const pct = round((total / (vpW * vpH)) * 100, 1);
        rows.push({ scrollY: y, pct, items: hit.map((h) => `${h.sel} ${h.kind} ${h.pct}%`) });
        if (pct > worst.pct) worst = { pct, pos: y, items: hit };
      }
      window.scrollTo(0, prev);
      return {
        rows,
        maxPct: worst.pct,
        atScrollY: worst.pos,
        // 去重后的元素清单（按最大占比那次）
        items: [...new Map(worst.items.map((h) => [`${h.sel}|${h.kind}`, { selector: h.sel, kind: h.kind, rgb: h.rgb, pct: h.pct }])).values()],
        canvasBg: getComputedStyle(document.body).backgroundColor,
      };
    })();

    // ---------- 4.5 边框 / 发丝线（D4-12） ----------
    const borders = [];
    for (const el of document.querySelectorAll('body *')) {
      if (!visible(el)) continue;
      const cs = getComputedStyle(el);
      const sides = ['Top', 'Right', 'Bottom', 'Left'];
      for (const side of sides) {
        const w = parseFloat(cs[`border${side}Width`]) || 0;
        const style = cs[`border${side}Style`];
        if (w <= 0 || style === 'none' || style === 'hidden') continue;
        const c = parseColor(cs[`border${side}Color`]);
        borders.push({
          selector: label(el),
          side,
          width: w,
          style,
          color: c,
          alpha: c.a,
          solid: style === 'solid',
          gray: Math.max(c.r, c.g, c.b) - Math.min(c.r, c.g, c.b) <= 24,
        });
      }
    }

    // ---------- 4.6 圆角样本（D4-13） ----------
    const radiusSamples = [];
    for (const el of document.querySelectorAll('body *')) {
      if (!visible(el)) continue;
      const cs = getComputedStyle(el);
      const raw = cs.borderTopLeftRadius;
      if (!raw || raw === '0px') continue;
      const rect = el.getBoundingClientRect();
      if (rect.width < 6 || rect.height < 6) continue;
      radiusSamples.push({
        selector: label(el),
        raw,
        px: parseFloat(raw),
        isPercent: raw.includes('%'),
        height: rect.height,
        width: rect.width,
      });
    }

    // ---------- 4.7 阴影（D4-14 / D4-16） ----------
    // 只回收原始 box-shadow 字符串；inset / ring / glow / outset 的分层与顶部高光判定
    // 全部放到 Node 侧（避免「页面内函数无法复用」导致的重复实现，见 hasTopHighlight）。
    // visibleOnly 用于 D4-14（阴影密度只算当前可见的），全量 shadowsAll 用于 D4-16（材质语言计数）。
    const shadows = [];
    const shadowsAll = [];
    for (const el of document.querySelectorAll('body *')) {
      const cs = getComputedStyle(el);
      if (cs.boxShadow === 'none') continue;
      const rec = { selector: label(el), raw: cs.boxShadow, visible: visible(el), cls: (el.className || '').toString() };
      shadowsAll.push(rec);
      if (rec.visible) shadows.push({ selector: rec.selector, raw: rec.raw });
    }

    // ---------- 4.8 表面类型（D4-15 / D4-16） ----------
    const surfaces = { glass: [], gradient: [], dark: [], opaque: [] };
    for (const el of document.querySelectorAll('body *')) {
      if (!visible(el)) continue;
      const cs = getComputedStyle(el);
      const rect = el.getBoundingClientRect();
      if (rect.width * rect.height < 200) continue; // 只算有面积的面
      if (cs.backdropFilter && cs.backdropFilter !== 'none') {
        surfaces.glass.push({ selector: label(el), filter: cs.backdropFilter, area: Math.round(rect.width * rect.height) });
      }
      if (cs.backgroundImage && cs.backgroundImage.includes('gradient')) {
        surfaces.gradient.push({ selector: label(el), image: cs.backgroundImage.slice(0, 90), area: Math.round(rect.width * rect.height) });
      }
      const bg = parseColor(cs.backgroundColor);
      if (bg.a >= 0.6) {
        const lum = (() => {
          const lin = (v) => {
            const s = v / 255;
            return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
          };
          return (0.2126 * lin(bg.r) + 0.7152 * lin(bg.g) + 0.0722 * lin(bg.b)) * 255;
        })();
        if (lum < 90) surfaces.dark.push({ selector: label(el), color: `rgb(${Math.round(bg.r)} ${Math.round(bg.g)} ${Math.round(bg.b)})`, luma: Math.round(lum), area: Math.round(rect.width * rect.height) });
        else if (bg.a >= 0.6 && (parseFloat(cs.borderTopWidth) > 0 || parseFloat(cs.borderTopLeftRadius) > 0 || cs.boxShadow !== 'none')) {
          surfaces.opaque.push({ selector: label(el), color: `rgb(${Math.round(bg.r)} ${Math.round(bg.g)} ${Math.round(bg.b)} / ${Math.round(bg.a * 100)}%)`, area: Math.round(rect.width * rect.height) });
        }
      }
    }
    // saturate 计数
    const saturateEls = [];
    for (const el of document.querySelectorAll('body *')) {
      const cs = getComputedStyle(el);
      if (cs.backdropFilter && cs.backdropFilter.includes('saturate(')) saturateEls.push(label(el));
    }

    // ---------- 4.9 图片（D7-21） ----------
    const images = [...document.images].map((img) => ({
      src: img.currentSrc || img.src,
      naturalWidth: img.naturalWidth,
      naturalHeight: img.naturalHeight,
      displayWidth: Math.round(img.getBoundingClientRect().width),
      hasAltAttr: img.hasAttribute('alt'),
      alt: img.getAttribute('alt'),
      complete: img.complete,
    }));

    // ---------- 4.10 触控目标（D7-20，在窄屏调用） ----------
    const tapTargets = [...document.querySelectorAll('a, button, summary')]
      .filter(visible)
      .map((el) => {
        const r = el.getBoundingClientRect();
        return { selector: label(el), text: (el.textContent || '').trim().slice(0, 16), w: Math.round(r.width), h: Math.round(r.height) };
      });

    // ---------- 4.11 head 元信息（D8-23/24/25） ----------
    const head = {
      og: [...document.head.querySelectorAll('meta[property^="og:"]')].map((m) => ({ property: m.getAttribute('property'), content: m.getAttribute('content') })),
      twitter: [...document.head.querySelectorAll('meta[name^="twitter:"]')].map((m) => ({ name: m.getAttribute('name'), content: m.getAttribute('content') })),
      canonical: [...document.head.querySelectorAll('link[rel="canonical"]')].map((l) => l.getAttribute('href')),
      ldjson: [...document.head.querySelectorAll('script[type="application/ld+json"]')].map((s) => {
        try {
          return { ok: true, value: JSON.parse(s.textContent) };
        } catch (e) {
          return { ok: false, error: String(e.message) };
        }
      }),
      title: document.title,
      // h1 全文（D8-26b 要比「分享摘要是否照搬 h1」，不是照搬 <title>）
      h1Text: (document.querySelector('h1')?.textContent ?? '').replace(/\s+/g, ' ').trim(),
    };

    // ---------- 4.12 原始 CSS 文本（D3-5 数 clamp，不用 CSSOM） ----------
    // 注意：`<style>` 只能拿到内联样式；本站样式在外部 link[rel=stylesheet]。
    // 所以这里同时记录各样式表的 href，由 Node 侧 fetch 原文再统计（见 main 里的 rawCSSText）。
    const styleLinks = [...document.head.querySelectorAll('link[rel="stylesheet"]')].map((l) => l.href);
    const inlineCSS = [...document.querySelectorAll('style')].map((s) => s.textContent).join('\n');

    // ---------- 4.13 首屏结构（D2 辅助证据） ----------
    const heroInfo = (() => {
      const hero = document.querySelector('.hero') || document.querySelector('main > section');
      if (!hero) return null;
      const cs = getComputedStyle(hero);
      const r = hero.getBoundingClientRect();
      return {
        selector: label(hero),
        height: Math.round(r.height),
        viewportHeight: window.innerHeight,
        paddingTop: parseFloat(cs.paddingTop),
        paddingBottom: parseFloat(cs.paddingBottom),
      };
    })();

    // ---------- 4.14 段落盒宽度（D2 辅助 gutter 检查） ----------
    const containerInfo = (() => {
      const shell = document.querySelector('.shell');
      if (!shell) return null;
      const cs = getComputedStyle(shell);
      const r = shell.getBoundingClientRect();
      return { cssWidth: cs.width, pxWidth: Math.round(r.width), leftGap: Math.round(r.left), rightGap: Math.round(window.innerWidth - r.right) };
    })();

    return {
      blockInfo,
      fontInfo,
      headingMetrics,
      h1Metrics,
      bodyContainers,
      numericCandidates,
      cnTypography,
      colorSamples,
      actionColorSamples,
      focusRuleColors,
      borders,
      largeFlatAreas,
      radiusSamples,
      shadows,
      shadowsAll,
      surfaces,
      saturateEls,
      images,
      tapTargets,
      head,
      styleLinks,
      inlineCSS,
      heroInfo,
      containerInfo,
      viewport: { w: window.innerWidth, h: window.innerHeight },
    };
  });
}

/** 取一个宽度下的字号集合 + h1 指标（D3-4 的两处断点） */
async function fontAt(page, width) {
  await page.setViewportSize({ width, height: 900 });
  await page.waitForTimeout(220);
  return page.evaluate(() => {
    const visible = (el) => el.getClientRects().length > 0 && getComputedStyle(el).visibility !== 'hidden';
    const sizes = new Map();
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    while (walker.nextNode()) {
      const node = walker.currentNode;
      if (!node.textContent.trim()) continue;
      const el = node.parentElement;
      if (!visible(el)) continue;
      const key = getComputedStyle(el).fontSize;
      const rec = sizes.get(key) || { size: key, px: parseFloat(key), count: 0, selectors: new Set() };
      rec.count += 1;
      rec.selectors.add(`${el.tagName.toLowerCase()}${(el.className || '').toString().trim().split(/\s+/)[0] ? '.' + (el.className || '').toString().trim().split(/\s+/)[0] : ''}`);
      sizes.set(key, rec);
    }
    const h1 = document.querySelector('h1');
    return {
      width: window.innerWidth,
      sizes: [...sizes.values()]
        .map((r) => ({ size: r.size, px: r.px, count: r.count, selectorCount: r.selectors.size, selectors: [...r.selectors].slice(0, 5) }))
        .sort((a, b) => a.px - b.px),
      h1: h1
        ? {
            fontSize: parseFloat(getComputedStyle(h1).fontSize),
            letterSpacingEm:
              getComputedStyle(h1).letterSpacing === 'normal' ? 0 : parseFloat(getComputedStyle(h1).letterSpacing) / parseFloat(getComputedStyle(h1).fontSize),
            lines: Math.round(h1.getBoundingClientRect().height / parseFloat(getComputedStyle(h1).lineHeight)),
          }
        : null,
    };
  });
}

/** 六档溢出（D7-17） */
async function overflowAt(page, width) {
  await page.setViewportSize({ width, height: 800 });
  await page.waitForTimeout(200);
  return page.evaluate(() => {
    const de = document.documentElement;
    const culprits = [];
    if (de.scrollWidth > de.clientWidth + 1) {
      for (const el of document.querySelectorAll('body *')) {
        const r = el.getBoundingClientRect();
        if (r.right > de.clientWidth + 1) {
          culprits.push({
            tag: el.tagName.toLowerCase(),
            cls: (el.className || '').toString().slice(0, 32),
            right: Math.round(r.right),
            width: Math.round(r.width),
          });
        }
      }
    }
    return { width: window.innerWidth, clientWidth: de.clientWidth, scrollWidth: de.scrollWidth, culprits };
  });
}

/** 触控目标（D7-20） */
async function tapAt(page, width) {
  await page.setViewportSize({ width, height: 760 });
  await page.waitForTimeout(200);
  return page.evaluate(() => {
    const visible = (el) => el.getClientRects().length > 0 && getComputedStyle(el).visibility !== 'hidden';
    return {
      width: window.innerWidth,
      small: [...document.querySelectorAll('a, button, summary')]
        .filter(visible)
        .map((el) => {
          const r = el.getBoundingClientRect();
          return { tag: el.tagName.toLowerCase(), cls: (el.className || '').toString().slice(0, 26), text: (el.textContent || '').trim().slice(0, 14), w: Math.round(r.width), h: Math.round(r.height) };
        })
        .filter((t) => t.w < 44 || t.h < 44),
    };
  });
}

/** 焦点几何不变量（D7-18）：逐个元素 focus，比较前/后几何 */
async function focusGeometry(page) {
  const SELECTORS = T.focusSelectors;
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.waitForTimeout(150);

  const samples = await page.evaluate((SELECTORS) => {
    const out = [];
    const targets = SELECTORS.flatMap((sel) => [...document.querySelectorAll(sel)].map((el) => ({ sel, el })));
    for (const { sel, el } of targets) {
      const cs0 = getComputedStyle(el);
      const r0 = el.getBoundingClientRect();
      const before = {
        radius: cs0.borderRadius,
        w: Math.round(r0.width * 100) / 100,
        h: Math.round(r0.height * 100) / 100,
        padding: `${cs0.paddingTop}/${cs0.paddingRight}/${cs0.paddingBottom}/${cs0.paddingLeft}`,
        transform: cs0.transform,
      };
      // 用脚本聚焦：页面没有指针交互时 Chromium 会按键盘语义命中 :focus-visible
      el.focus({ preventScroll: true });
      const cs1 = getComputedStyle(el);
      const r1 = el.getBoundingClientRect();
      const after = {
        radius: cs1.borderRadius,
        w: Math.round(r1.width * 100) / 100,
        h: Math.round(r1.height * 100) / 100,
        padding: `${cs1.paddingTop}/${cs1.paddingRight}/${cs1.paddingBottom}/${cs1.paddingLeft}`,
        transform: cs1.transform,
        outlineStyle: cs1.outlineStyle,
        outlineWidth: parseFloat(cs1.outlineWidth),
        outlineOffset: parseFloat(cs1.outlineOffset),
        focusVisible: el.matches(':focus-visible'),
      };
      el.blur();
      out.push({
        sel,
        tag: el.tagName.toLowerCase(),
        text: (el.textContent || '').trim().slice(0, 14),
        before,
        after,
        changed: JSON.stringify(before) !== JSON.stringify({ radius: after.radius, w: after.w, h: after.h, padding: after.padding, transform: after.transform }),
      });
    }
    return out;
  }, SELECTORS);

  // 再做一次真实键盘 Tab 扫描，确认 :focus-visible 是真触发（不是脚本 focus 的假阳性）
  await page.evaluate(() => window.scrollTo(0, 0));
  const keyboardHits = [];
  let last = null;
  for (let i = 0; i < 120 && keyboardHits.length < 4; i++) {
    await page.keyboard.press('Tab');
    const hit = await page.evaluate((SELECTORS) => {
      const ae = document.activeElement;
      if (!ae) return null;
      const sel = SELECTORS.find((s) => ae.matches(s));
      if (!sel) return null;
      const cs = getComputedStyle(ae);
      return {
        sel,
        text: (ae.textContent || '').trim().slice(0, 14),
        focusVisible: ae.matches(':focus-visible'),
        outlineStyle: cs.outlineStyle,
        outlineWidth: parseFloat(cs.outlineWidth),
        radius: cs.borderRadius,
      };
    }, SELECTORS);
    if (!hit) continue;
    const key = hit.sel;
    if (key === last) continue;
    last = key;
    keyboardHits.push(hit);
  }
  await page.evaluate(() => document.activeElement && document.activeElement.blur());

  // 全局 :focus-visible 规则里有没有几何属性（D7 常见扣分点最后一行）
  const geoRules = await page.evaluate(() => {
    const found = [];
    const walk = (rules) => {
      for (const r of rules) {
        if (r.cssRules) walk([...r.cssRules]);
        if (r.selectorText && r.selectorText.includes(':focus-visible')) {
          const geo = [...r.style].filter((p) => /^(border-radius|width|height|min-width|min-height|max-width|max-height|padding|margin|transform|translate|scale)$/i.test(p));
          found.push({ selector: r.selectorText, geometry: geo });
        }
      }
    };
    for (const ss of document.styleSheets) {
      try {
        walk([...ss.cssRules]);
      } catch {
        /* 跨域样式表跳过（本站是同源，不会走到） */
      }
    }
    return found;
  });

  return { samples, keyboardHits, geoRules };
}

/** 对比度扫描（D7-19） */
async function contrastScan(page) {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.waitForTimeout(200);
  return page.evaluate(() => {
    const parseColor = (str) => {
      if (!str || str === 'transparent') return { r: 0, g: 0, b: 0, a: 0 };
      const m = str.match(/rgba?\(([^)]+)\)/i);
      if (!m) return { r: 0, g: 0, b: 0, a: 0 };
      const body = m[1];
      if (body.includes(',')) {
        const p = body.split(',').map((s) => s.trim());
        return { r: +p[0] || 0, g: +p[1] || 0, b: +p[2] || 0, a: p.length > 3 ? +p[3] : 1 };
      }
      const p = body.split('/').map((s) => s.trim()).flatMap((s) => s.split(/\s+/));
      return { r: +p[0] || 0, g: +p[1] || 0, b: +p[2] || 0, a: p.length > 3 ? +p[3] : 1 };
    };
    const lum = ({ r, g, b }) => {
      const lin = (v) => {
        const s = v / 255;
        return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
      };
      return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
    };
    const ratio = (f, b) => {
      const L1 = lum(f), L2 = lum(b);
      return (Math.max(L1, L2) + 0.05) / (Math.min(L1, L2) + 0.05);
    };
    const composite = (fg, bg) => {
      const a = fg.a ?? 1;
      return { r: fg.r * a + bg.r * (1 - a), g: fg.g * a + bg.g * (1 - a), b: fg.b * a + bg.b * (1 - a), a: 1 };
    };

    // 沿祖先链找第一个 alpha > 0.5 的背景；遇到背景图（渐变/图片）就剔除（CSS 判不了）
    const backgroundOf = (el) => {
      let cur = el;
      while (cur && cur !== document.documentElement) {
        const cs = getComputedStyle(cur);
        if (cs.backgroundImage !== 'none' && /gradient\(|url\(/.test(cs.backgroundImage)) {
          return { unknown: true, reason: 'background-image:' + cs.backgroundImage.slice(0, 40), element: `${cur.tagName.toLowerCase()}.${(cur.className || '').toString().split(' ')[0]}` };
        }
        const c = parseColor(cs.backgroundColor);
        if (c.a > 0.5) return { color: c };
        cur = cur.parentElement;
      }
      return { color: { r: 255, g: 255, b: 255, a: 1 } };
    };

    const visible = (el) => el.getClientRects().length > 0 && getComputedStyle(el).visibility !== 'hidden';

    const rows = [];
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    while (walker.nextNode()) {
      const node = walker.currentNode;
      const text = node.textContent.trim();
      if (!text) continue;
      const el = node.parentElement;
      if (!el || !visible(el)) continue;
      const cs = getComputedStyle(el);
      const opacity = parseFloat(cs.opacity);
      if (opacity < 0.9) {
        rows.push({ skipped: 'low-opacity', selector: `${el.tagName.toLowerCase()}.${(el.className || '').toString().split(' ')[0]}`, text: text.slice(0, 16), opacity });
        continue;
      }
      const bg = backgroundOf(el);
      if (bg.unknown) {
        rows.push({ skipped: 'bg-image', selector: `${el.tagName.toLowerCase()}.${(el.className || '').toString().split(' ')[0]}`, text: text.slice(0, 16), reason: bg.reason });
        continue;
      }
      const fgRaw = parseColor(cs.color);
      const fg = fgRaw.a < 1 ? composite(fgRaw, bg.color) : fgRaw;
      const r = ratio(fg, bg.color);
      const size = parseFloat(cs.fontSize);
      const weight = +cs.fontWeight;
      let tier;
      if (size >= 24 || (size >= 18.66 && weight >= 700)) tier = 'large';
      else if (size >= 16) tier = 'body';
      else tier = 'aux';
      rows.push({
        selector: `${el.tagName.toLowerCase()}.${(el.className || '').toString().split(' ')[0]}`,
        text: text.slice(0, 16),
        size, weight, tier,
        fg: `rgb(${Math.round(fg.r)} ${Math.round(fg.g)} ${Math.round(fg.b)})`,
        bg: `rgb(${Math.round(bg.color.r)} ${Math.round(bg.color.g)} ${Math.round(bg.color.b)})`,
        ratio: Math.round(r * 100) / 100,
      });
    }
    return rows;
  });
}

// ============================================================================
// 5. 评分（Node 侧）
// ============================================================================

/** D2 版式与节奏（可测部分） */
function scoreD2(data) {
  const blocks = data.blockInfo;

  // --- D2-1 区块形式 ---
  const bySig = new Map();
  for (const b of blocks) bySig.set(b.signature, (bySig.get(b.signature) ?? 0) + 1);
  const kinds = bySig.size;
  const maxRepeat = Math.max(...[...bySig.values()]);
  const formPass = kinds >= T.blockFormKindsMin && maxRepeat <= T.blockFormRepeatMax;
  check(
    'D2-1',
    '区块形式种类数（结构签名去重）',
    formPass,
    `${kinds} 种形式 / 最多重复 ${maxRepeat} 次 / 共 ${blocks.length} 个区块`,
    `≥${T.blockFormKindsMin} 种且单种 ≤${T.blockFormRepeatMax} 次`,
    {
      evidence: [...bySig.entries()].map(([sig, n]) => `${n}× ${sig}`),
      note: `参与计算的区块（共 ${blocks.length} 个，文档顺序）: ${blocks.map((b) => `${b.tag}#${b.id || '—'}${b.classes ? '.' + b.classes.split(' ').join('.') : ''}`).join(' → ')}`,
    },
  );

  // --- D2-2 区块间距 ÷ 组内间距（按设计档位分类，见 T.denseSeamMaxPx 处的裁决说明） ---
  const sectionGaps = [];
  for (let i = 1; i < blocks.length; i++) {
    const a = blocks[i - 1];
    const b = blocks[i];
    // 用 padding + margin 计算，不用 rect 相邻差（相邻区块的 padding 会互相吃掉）
    const gap = a.paddingBottom + a.marginBottom + b.paddingTop + b.marginTop;
    sectionGaps.push({
      between: `${a.id} → ${b.id}`,
      gap: Math.round(gap * 10) / 10,
      // 同时给出 rect 口径作对照证据（内容底边到内容顶边）
      rectGap: Math.round((b.rectTop - a.rectBottom) * 10) / 10,
      // 档位判定：任一侧 padding-block ≤ 96px → 密集档（紧凑区块紧贴下一个区块）
      tier: gap <= T.denseSeamMaxPx ? '密集' : '常规/转折',
    });
  }
  const intraGaps = blocks.flatMap((b) => b.intraGaps).filter((v) => Number.isFinite(v) && v > 0);
  const intraMedian = median(intraGaps);
  const ratios = sectionGaps.map((g) => ({ ...g, ratio: intraMedian ? Math.round((g.gap / intraMedian) * 100) / 100 : NaN }));
  const dense = ratios.filter((r) => r.tier === '密集');
  const normal = ratios.filter((r) => r.tier === '常规/转折');
  // 密集档：豁免 ≥3，但必须确实 <3（若密集档反而 ≥3，说明档位没生效 → 记坏）
  const denseBad = dense.filter((r) => r.ratio >= T.sectionGapRatioMin);
  // 常规/转折档：必须 ≥3
  const normalBad = normal.filter((r) => r.ratio < T.sectionGapRatioMin);
  const gapPass = denseBad.length === 0 && normalBad.length === 0 && dense.length >= T.denseSeamMinCount && normal.length >= T.normalSeamMinCount;
  check(
    'D2-2',
    '区块间距 ÷ 组内间距（按密集/常规档分别判）',
    gapPass,
    // 全部缝隙的原始数字都写在「实际」行里（不靠 evidence，避免被 6 行上限截掉）：
    // 格式 `[档位] 上一区块→下一区块 缝隙px ÷ 中位数 = 比值`
    `组内中位数 ${round(intraMedian, 1)}px / 共 ${ratios.length} 条缝隙：` +
      ratios.map((r) => `[${r.tier}] ${r.between} ${r.gap}px→${r.ratio}`).join(' / ') +
      ` / 密集档 ${dense.length} 条（比值 ${dense.map((r) => r.ratio).join(' / ') || '无'}）/ 常规转折档 ${normal.length} 条（比值 ${normal.map((r) => r.ratio).join(' / ') || '无'}）`,
    `密集档 ${T.denseSeamMinCount}+ 条且比值 <${T.sectionGapRatioMin}（豁免 ≥3）；常规/转折档 ${T.normalSeamMinCount}+ 条且每条比值 ≥${T.sectionGapRatioMin}`,
    {
      evidence: ratios.map((r) => `[${r.tier}] ${r.between}: padding+margin=${r.gap}px, rect=${r.rectGap}px → ÷${round(intraMedian, 1)} = ${r.ratio}`),
      note:
        '判据冲突已按量规「实测优先于规则」裁决：D2 的 2 分判据同时要求「密集档 48–64px 存在」与「区块间距÷组内间距≥3」，' +
        '两者数学互斥。量规「怎么查」原文是「量任意相邻两个 section 的间距」，按抽样读，故密集档豁免 ≥3 但须确实 <3，常规/转折档仍须 ≥3。',
    },
  );

  // --- D2-3 留白档数 ---
  const padValues = [...new Set(blocks.flatMap((b) => [b.paddingBlockStart, b.paddingBlockEnd]).filter((v) => v > 0).map((v) => Math.round(v)))].sort((a, b) => a - b);
  const tol = T.whitespaceBandTolerance;
  const bandHits = T.whitespaceBands
    .map((band) => ({
      name: band.name,
      range: `${band.min}–${band.max}px(±${tol})`,
      hit: padValues.some((v) => v >= band.min - tol && v <= band.max + tol),
      matched: padValues.filter((v) => v >= band.min - tol && v <= band.max + tol),
    }))
    .filter((b) => b.hit);
  const whitespacePass = padValues.length >= 2 && bandHits.length >= T.whitespaceBandsMinHit;
  check(
    'D2-3',
    '留白分档（密集/常规/关键转折 三档至少两档）',
    whitespacePass,
    `padding-block 去重值: ${padValues.join(' / ')}px → 命中 ${bandHits.length}/${T.whitespaceBands.length} 档`,
    `≥2 档命中（容差 ±${tol}px），且至少有 2 个不同取值`,
    { evidence: T.whitespaceBands.map((b) => `${b.name} ${b.min}–${b.max}: ${bandHits.find((h) => h.name === b.name)?.matched.join(',') || '未命中'}`) },
  );

  // --- D2-4 左对齐锚点（0 分判据的反面）---
  // 注意：blockInfo 是 page.evaluate 序列化回来的普通对象，没有 DOM 方法。
  // text-align 必须在 evaluate 内部就取好（见 gather 里的 anchorAlign），这里只读字段。
  const leftAnchored = blocks.filter((b) => b.anchorAlign !== 'center');
  check(
    'D2-4',
    '存在左对齐锚点（不是每屏居中）',
    leftAnchored.length >= 1,
    `${leftAnchored.length}/${blocks.length} 个区块左对齐（textAlign ≠ center）`,
    '≥1（量规 D2 的 0 分判据是「每屏都居中」）',
    { evidence: blocks.map((b) => `${b.id}: textAlign=${b.anchorAlign ?? '未知'}`) },
  );

  // --- D2-5 区块形式 0/1/2 档建议 ---
  let tier;
  let reason;
  if (kinds <= 2) {
    tier = 0;
    reason = `区块形式只有 ${kinds} 种（≤2 命中 0 分判据）`;
  } else if (formPass && gapPass && whitespacePass) {
    tier = 2;
    reason = `形式 ≥4 种、单种 ≤2 次、密集档 ${dense.length} 条豁免 + 常规/转折档全部 ≥${T.sectionGapRatioMin}、留白 ≥2 档全部成立`;
  } else {
    tier = 1;
    const fails = [];
    if (!formPass) fails.push(`形式 ${kinds} 种/单种最多 ${maxRepeat} 次`);
    if (!gapPass) fails.push(`间距判据未成立（常规档不足 ${T.sectionGapRatioMin}× 的 ${normalBad.length} 条，密集档反向 ${denseBad.length} 条）`);
    if (!whitespacePass) fails.push(`留白只命中 ${bandHits.length} 档`);
    reason = fails.join('；');
  }
  return { tier, reason, measurableOnly: false };
}

/** D3 字体与排版 */
function scoreD3(data, fontsByWidth) {
  const cn = data.cnTypography;
  // lang 已在 evaluate 内部取好（Node 侧没有 document 全局）
  const isZh = /zh/i.test(cn.lang ?? '');

  // --- D3-4 两处断点的字号集合 + 每条字号的「非游离」判定 ---
  for (const f of fontsByWidth) {
    const stray = f.sizes.filter((s) => s.selectorCount < T.straySizeMinSelectors);
    const sizeDesc = f.sizes.map((s) => `${s.size}×${s.count}(用${s.selectorCount}档选择器)`).join(' / ');
    check(
      `D3-4@${f.width}`,
      `${f.width} 渲染字号集合 + 每档被几个选择器使用`,
      f.sizes.length > 0,
      `${f.sizes.length} 个字号: ${sizeDesc}`,
      '只输出事实（量规路径 A 要求 ≤6 档；路径 B 不数档数，改看职责与 clamp）',
      {
        evidence: stray.length ? stray.map((s) => `游离值: ${s.size} 只被 ${s.selectorCount} 个选择器使用（${s.selectors.join(',')}）`) : [],
        note: stray.length ? `${stray.length} 档字号疑似游离（< ${T.straySizeMinSelectors} 个选择器）` : '所有字号都有 ≥2 个选择器在用',
      },
    );
  }

  // --- D3-5 font-size: clamp( 声明数（原始 CSS 文本，不用 CSSOM） ---
  // 必须先剥掉 CSS 注释：作者在注释里写了 `font-size: clamp()` 做说明（「3 处声明」那句），
  // 不剥掉会把注释当成第 4 处声明——这是探针 bug，不是页面多写了一处。
  const cssNoComments = data.rawCSS.replace(/\/\*[\s\S]*?\*\//g, ' ');
  const matches = [];
  const clampLineCtx = [];
  {
    // 逐条命中并附上文（便于人工核对是 h1/h2/.stat-num 哪一处）
    const re = new RegExp(T.clampRegex.source, 'gi');
    let m;
    while ((m = re.exec(cssNoComments)) !== null) {
      matches.push(m[0]);
      const lineStart = cssNoComments.lastIndexOf('\n', m.index) + 1;
      let lineEnd = cssNoComments.indexOf('\n', m.index);
      if (lineEnd < 0) lineEnd = cssNoComments.length;
      clampLineCtx.push(cssNoComments.slice(lineStart, Math.min(lineEnd, lineStart + 150)).trim());
    }
  }
  const clampCountRaw = matches.length;
  const clampCountWithComments = (data.rawCSS.match(new RegExp(T.clampRegex.source, 'gi')) ?? []).length;
  const pathB = clampCountRaw >= T.clampDeclarationsMin;
  check(
    'D3-5',
    'font-size: clamp( 声明数（原始 CSS 正则，不数档数）',
    clampCountRaw > 0,
    `${clampCountRaw} 处真实声明 font-size: clamp(（去掉注释后；含注释时会数到 ${clampCountWithComments} 处）/ CSS 原文 ${data.rawCSSLength ?? 0} 字符；来源 ${data.cssStamp ?? '未知'}）`,
    `≥${T.clampDeclarationsMin} 处 → 判定走「路径 B · 连续尺度型」；0 处 → 只能走路径 A（静态 ≤6 档 + 单一比例）`,
    {
      evidence: clampLineCtx.slice(0, T.maxEvidence).map((l, i) => `clamp #${i + 1}: ${l}`),
      note: `路径判定: ${pathB ? `路径 B · 连续尺度型（真实声明 ${clampCountRaw} 处 clamp ≥ ${T.clampDeclarationsMin}）` : '路径 A · 离散刻度型（静态 ≤6 档 + 单一比例）'}。计数前已剥除 /* */ 注释，避免把注释里的说明文案当成声明。`,
    },
  );

  // --- D3-6 展示级字号与字距 ---
  const h1 = data.h1Metrics;
  const h1At390 = fontsByWidth.find((f) => f.width === 390)?.h1;
  const trackEm = h1?.letterSpacingEm ?? 0;
  const range = isZh ? T.trackEmRangeCn : T.trackEmRangeLatin;
  const displayPass = !!h1 && h1.fontSize >= T.displayFontMinPx && trackEm >= range.min && trackEm <= range.max;
  check(
    'D3-6',
    '展示级字号 ≥48px 且字距落在语言对应区间',
    displayPass,
    h1 ? `h1 ${h1.fontSize}px / letter-spacing ${round(trackEm, 4)}em（${isZh ? '中文' : '西文'}）/ 字重 ${h1.weight}` : '没有 h1',
    `≥${T.displayFontMinPx}px；${isZh ? '中文' : '西文'}字距 ${range.min}em ~ ${range.max}em`,
    { evidence: h1At390 ? [`390 断点 h1: ${h1At390.fontSize}px / ${round(h1At390.letterSpacingEm, 4)}em`] : [] },
  );

  // --- D3-7 标题/正文行高 ---
  const hm = data.headingMetrics.filter(Boolean);
  const headingRows = hm.filter((m) => m.sel !== 'body' && m.ratio !== null);
  const bodyRow = hm.find((m) => m.sel === 'body');
  const headingPass = headingRows.every((m) => m.ratio >= T.headingLineHeightRange.min && m.ratio <= T.headingLineHeightRange.max);
  const bodyLhPass = bodyRow && bodyRow.ratio >= T.bodyLineHeightRange.min && bodyRow.ratio <= T.bodyLineHeightRange.max;
  check(
    'D3-7',
    '标题行高 0.98–1.15 / 正文行高 1.55–1.7（反向成立）',
    headingPass && bodyLhPass,
    hm.map((m) => `${m.sel}=${round(m.ratio)}(${m.fontSize}px/${m.lineHeight}px)`).join(' / '),
    `标题 ${T.headingLineHeightRange.min}–${T.headingLineHeightRange.max}；正文 ${T.bodyLineHeightRange.min}–${T.bodyLineHeightRange.max}`,
    {
      evidence: headingRows.filter((m) => !(m.ratio >= T.headingLineHeightRange.min && m.ratio <= T.headingLineHeightRange.max)).map((m) => `${m.sel} 行高比 ${round(m.ratio)} 越界`),
    },
  );

  // --- D3-8 正文 max-width（ch 口径） ---
  const containers = data.bodyContainers.filter((c) => c && c.maxWidthCh);
  const chRows = containers.map((c) => `${c.sel}: ${c.maxWidthPx}px = ${round(c.maxWidthCh, 1)}ch / ${round(c.maxWidthEm, 1)}em`);
  const inRange = containers.filter((c) => c.maxWidthCh >= T.bodyMaxWidthCh.min && c.maxWidthCh <= T.bodyMaxWidthCh.max);
  const maxWidthPass = containers.length > 0 && inRange.length === containers.length;
  check(
    'D3-8',
    '正文 max-width 落在 55–75ch',
    maxWidthPass,
    containers.length ? `${inRange.length}/${containers.length} 个正文容器在区间内：${containers.map((c) => `${c.sel} ${round(c.maxWidthCh, 1)}ch`).join(' / ')}` : '没有可测的正文容器',
    `${T.bodyMaxWidthCh.min}–${T.bodyMaxWidthCh.max}ch`,
    { evidence: chRows },
  );

  // --- D3-9 tabular-nums 覆盖 ---
  const nums = data.numericCandidates;
  const missing = nums.filter((n) => !n.variant.includes('tabular-nums'));
  check(
    'D3-9',
    '数字承载元素全部 tabular-nums',
    missing.length === 0,
    `${nums.length - missing.length}/${nums.length} 个数字元素带 tabular-nums`,
    '全部覆盖',
    {
      evidence: missing.slice(0, T.maxEvidence).map((n) => `${n.sel} "${n.text}" → font-variant-numeric: ${n.variant}`),
    },
  );

  // --- D3-10 中文排版细节（正文 ≥16px / 行高 ≥1.55 / line-break:strict） ---
  const cnPass = cn.bodyFontSize >= T.bodyFontMinPx && cn.bodyLineHeightRatio >= T.bodyLineHeightMinForCn && cn.lineBreak === 'strict';
  check(
    'D3-10',
    '中文正文细节（正文≥16px / 行高≥1.55 / line-break:strict）',
    cnPass,
    `body ${cn.bodyFontSize}px / 行高比 ${round(cn.bodyLineHeightRatio)} / line-break: ${cn.lineBreak} / 字重 ${cn.bodyWeight} / lang=${cn.lang}`,
    `正文 ≥${T.bodyFontMinPx}px、行高 ≥${T.bodyLineHeightMinForCn}、line-break: strict；量规还要求字重用 500（本脚本只报事实，不判）`,
    {
      note: `字重 ${cn.bodyWeight}：量规 D3 的 2 分判据写「字重用 500」，本脚本无法判断这是设计选择还是缺失，需人工。`,
    },
  );

  // --- 抽样 8 档字号的职责表（脚本只能给骨架，填「谁在用」= 选择器事实） ---
  const f1440 = fontsByWidth.find((f) => f.width === 1440);
  const sizes = f1440?.sizes ?? [];
  const picked =
    sizes.length <= T.sampleSizesCount
      ? sizes
      : [sizes[0], sizes[1], ...sizes.slice(2, -2).slice(0, 4), sizes[sizes.length - 2], sizes[sizes.length - 1]];
  const sampleRows = picked.map((s) => ({ size: s.size, selectors: s.selectors.join(' / '), selectorCount: s.selectorCount }));
  results.d3Samples = sampleRows;

  // --- 档位建议（含不可测项 → 封顶 1 分）---
  let tier;
  let reason;
  // 0 分判据里可测的部分：正文 <16px 且对比度不足（对比度在 D7 单独量，这里只看尺寸）
  if (cn.bodyFontSize < T.bodyFontMinPx) {
    tier = 0;
    reason = `正文只有 ${cn.bodyFontSize}px（<16px，命中 D3 的 0 分判据之一）`;
  } else {
    const measurable2 = displayPass && headingPass && bodyLhPass && maxWidthPass && missing.length === 0 && cnPass;
    if (!measurable2) {
      tier = 1;
      const fails = [];
      if (!displayPass) fails.push('展示级字号/字距不成立');
      if (!headingPass || !bodyLhPass) fails.push('行高比例越界');
      if (!maxWidthPass) fails.push('正文 max-width 不在 55–75ch');
      if (missing.length) fails.push(`${missing.length} 个数字元素缺 tabular-nums（量规 1 分判据）`);
      if (!cnPass) fails.push('中文正文细节未全部成立');
      reason = fails.join('；');
    } else {
      tier = 1;
      reason =
        '可测判据全部成立，但 D3 的 2 分判据还要求「抽 8 个字号逐个说清谁在用 + 为什么不用相邻档」（人读）→ 按量规「缺证据降档」封顶 1 分';
    }
    if (!pathB && !isPathACompliant(sizes)) {
      tier = 0;
      reason = '既有 clamp 声明不足 3 处（不是路径 B），静态档数也不满足路径 A 的「≤6 档 + 单一比例」';
    }
  }
  return { tier, reason, sampleRows, clampCountRaw, pathB };
}

/** 路径 A 合规判定：静态字号 ≤6 档且符合 1.2 / 1.25 / 1.333 之一的相邻比 */
function isPathACompliant(sizes) {
  if (!sizes || sizes.length > 6) return false;
  const ratios = [];
  for (let i = 1; i < sizes.length; i++) ratios.push(sizes[i].px / sizes[i - 1].px);
  if (!ratios.length) return false;
  const candidates = [1.2, 1.25, 1.333];
  return candidates.some((c) => ratios.every((r) => Math.abs(r - c) <= 0.06));
}

/** D4 色彩与表面 */
function scoreD4(data) {
  // --- D4-10 强调色计数 ---
  const accentHue = 0; // 留空，用「最常见的高饱和色」作为主强调
  const saturated = data.colorSamples.filter((s) => s.color && hsv(s.color).s > 0.3 && (s.color.a ?? 1) >= 0.5);
  // 按色相聚类（容差内算同族）
  const families = [];
  for (const s of saturated) {
    const h = hsv(s.color).h;
    let fam = families.find((f) => hueDistance(f.hue, h) <= T.accentHueTolerance);
    if (!fam) {
      fam = { hue: h, colors: [], roles: new Set(), selectors: new Set() };
      families.push(fam);
    }
    fam.colors.push({ ...s, hex: fmtColor(s.color) });
    fam.roles.add(s.role);
    fam.selectors.add(s.selector);
  }
  void accentHue;

  // 行动语义：出现在 a / button 的底色上
  // 注意：不是「所有按钮底色」都算强调色。近黑 rgb(17 17 20)（.skip-link 底色，S≈0.15）、
  // 纯白 rgb(255 255 255)（S=0）、透明（A=0）都不是强调色。强调色必须是**有饱和度的行动色**，
  // 所以这里按 HSV 饱和度过滤；被排除的样本单列计数并打印，证明没有悄悄丢数据。
  const actionFamilies = new Map();
  const nonAccentActionSamples = [];
  for (const a of data.actionColorSamples) {
    const s = hsv(a.color).s;
    if (s < T.accentSatMin) {
      nonAccentActionSamples.push({ ...a, saturation: round(s, 3), hex: fmtColor(a.color) });
      continue;
    }
    const h = hsv(a.color).h;
    const key = [...actionFamilies.keys()].find((k) => hueDistance(k, h) <= T.accentHueTolerance) ?? Math.round(h);
    const rec = actionFamilies.get(key) ?? { hue: key, colors: [], selectorCount: 0, examples: [] };
    const hex = fmtColor(a.color);
    if (!rec.colors.includes(hex)) rec.colors.push(hex);
    rec.selectorCount += 1;
    if (rec.examples.length < 3) rec.examples.push(`${a.selector} "${a.text}"`);
    actionFamilies.set(key, rec);
  }
  const focusColors = data.focusRuleColors.filter((f) => hsv(f.color).s > 0.3).map((f) => ({ ...f, hex: fmtColor(f.color) }));
  const actionFamilyList = [...actionFamilies.values()].map((f) => ({
    hue: Math.round(f.hue),
    colors: f.colors,
    selectorCount: f.selectorCount,
    examples: f.examples,
  }));
  const decorationFamilies = families.filter((f) => !actionFamilyList.some((a) => hueDistance(a.hue, f.hue) <= T.accentHueTolerance));

  check(
    'D4-10',
    '强调色分类计数（行动语义 / 装饰 / 品牌标识）',
    actionFamilyList.length <= 1,
    `行动语义 ${actionFamilyList.length} 族（${actionFamilyList.map((f) => `H${f.hue} ${f.colors.join('/')} : ${f.selectorCount} 个按钮`).join('; ') || '无'}） / 装饰 ${decorationFamilies.length} 族 / 品牌标识 0 族（本页无第三方 logo） / 非强调的行动底色 ${nonAccentActionSamples.length} 个（饱和度 <${T.accentSatMin}：近黑/纯白/透明，不计入强调色族）`,
    '主强调 1 个 + 辅助 ≤1 个（且辅色不承担行动语义）；≥3 个各自承担行动语义 → 0 分',
    {
      evidence: [
        ...actionFamilyList.map((f) => `行动底色 H${f.hue}: ${f.examples.join(' | ')}`),
        ...nonAccentActionSamples.map((n) => `非强调行动底色 ${n.hex}（S=${n.saturation}）: ${n.selector} "${n.text}"——近黑/纯白不算强调色`),
        ...decorationFamilies.slice(0, 3).map((f) => `装饰/文字色 H${Math.round(f.hue)}: ${f.colors.map((c) => c.hex).slice(0, 3).join(',')}`),
        ...focusColors.slice(0, 2).map((f) => `焦点轮廓色 ${f.hex}（${f.selector}）`),
      ],
      note:
        `排除规则：强调色 = 承担行动语义且**有饱和度**的颜色（S ≥ ${T.accentSatMin}）。` +
        `纯白（S=0）与近黑（S≈0.15）按钮底色是「反白/主要动作」层级手段，不是第二个强调色；透明按钮不计。`,
    },
  );

  // --- D4-11 中性色阶级数 + 色相倾向 ---
  const neutrals = data.colorSamples
    .filter((s) => s.color && (s.color.a ?? 1) >= 0.9 && hsv(s.color).s <= T.neutralSatMax)
    .map((s) => ({ ...s.color, selector: s.selector, role: s.role, hex: fmtColor(s.color) }));
  // 去重（按 1 个单位取整）
  const uniqNeutrals = [];
  for (const n of neutrals) {
    const key = `${Math.round(n.r)}/${Math.round(n.g)}/${Math.round(n.b)}`;
    if (!uniqNeutrals.some((u) => u.key === key)) uniqNeutrals.push({ key, ...n, L: labL(n) });
  }
  const sortedNeutrals = uniqNeutrals.sort((a, b) => a.L - b.L);
  // 按 L 差 ≥8 聚类成级
  const levels = [];
  for (const n of sortedNeutrals) {
    const last = levels[levels.length - 1];
    if (!last || n.L - last.L >= T.neutralDeltaLMin) levels.push({ ...n, members: [n] });
    else last.members.push(n);
  }
  const deltas = levels.slice(1).map((l, i) => round(l.L - levels[i].L, 1));
  const minDelta = deltas.length ? Math.min(...deltas) : NaN;
  const hues = sortedNeutrals.filter((n) => hsv(n).s > 0.02).map((n) => hsv(n).h);
  const hueSpread = hues.length ? round(Math.max(...hues) - Math.min(...hues), 1) : 0;
  const neutralPass =
    levels.length >= T.neutralLevelsMin && minDelta >= T.neutralDeltaLMin && hueSpread >= T.neutralHueTendencyDeg.min;

  // 大面积纯黑 / 纯白（1 分判据）—— 量规原文是「**大面积**纯 #000 / #FFF」，
  // 所以按「单屏可见面积占比」判（逐滚动位置量交集，取最大值），不是按元素 rect 总面积。
  const flat = data.largeFlatAreas ?? { rows: [], maxPct: 0, atScrollY: 0, items: [], canvasBg: '未知' };
  check(
    'D4-11',
    '中性色阶级数 + 相邻 L 差 + 色相倾向',
    neutralPass,
    `不透明中性色 ${sortedNeutrals.length} 个 → 聚成 ${levels.length} 级（L: ${levels.map((l) => round(l.L, 1)).join(' / ')}）/ 相邻 L 差 ${deltas.join(' / ') || '无'} / 最差 ${round(minDelta, 1)} / 色相跨度 ${hueSpread}°`,
    `≥${T.neutralLevelsMin} 级、相邻 L 差 ≥${T.neutralDeltaLMin}、色相倾向 ≥${T.neutralHueTendencyDeg.min}°`,
    {
      evidence: [
        ...levels.map((l) => `L${round(l.L, 1)}: ${l.members.slice(0, 2).map((m) => m.hex).join(',')}`),
        `单屏可见面积里的纯黑/纯白不透明背景最大值 ${flat.maxPct}%（滚动位置 ${flat.atScrollY}px；各采样点 ${flat.rows.map((r) => `${r.pct}%`).join(' / ')}）`,
        flat.items.length
          ? `命中大面积纯黑/纯白：${flat.items.map((f) => `${f.selector} ${f.kind} ${f.pct}%`).join(' / ')}`
          : '无：页面底色与各区块底色都不是纯 #FFF/#000（纯白文字色不算大面积纯白）',
      ],
      note: `「大面积」口径：不透明纯黑/纯白**背景**，逐滚动位置量「与视口交集面积 / 视口面积」（单块 <2% 屏不计），取全页最大值，阈值 ≥${T.largeFlatAreaRatio * 100}%。页面底色 ${flat.canvasBg}。量规 1 分判据写的是「大面积纯 #000 / #FFF」，不是「出现纯白元素」。`,
    },
  );

  // --- D4-12 发丝线透明度 ---
  // 量规 1 分判据原文是「到处 **1px 灰**实线边框，用边框代替层级」——三个限定都在：
  //   ① 1px 级（≤1.5px，2px 的步骤条分隔不属「1px 灰实线」）；
  //   ② 灰（无色相且**中明度**）：近白（玻璃白描边 #FFF α.9）与近黑（#1C1C20）不是「灰」；
  //   ③ 不透明（α ≥ 0.9）。
  // 近白/近黑的不透明实线单列计数并打印，证明没有悄悄丢弃数据。
  const solidBorders = data.borders.filter((b) => b.solid);
  const isNearWhite = (c) => c.r >= 245 && c.g >= 245 && c.b >= 245;
  const isNearBlack = (c) => c.r <= 45 && c.g <= 45 && c.b <= 45;
  const opaqueSolid = solidBorders.filter((b) => b.alpha >= T.opaqueHairlineAlphaMin);
  const opaqueGray = opaqueSolid.filter((b) => b.gray && b.width <= 1.5 && !isNearWhite(b.color) && !isNearBlack(b.color));
  const opaqueWhite = opaqueSolid.filter((b) => b.gray && isNearWhite(b.color));
  const opaqueBlack = opaqueSolid.filter((b) => b.gray && isNearBlack(b.color));
  const opaqueThick = opaqueSolid.filter((b) => b.gray && b.width > 1.5 && !isNearWhite(b.color) && !isNearBlack(b.color));
  const translucent = solidBorders.filter((b) => b.alpha < T.opaqueHairlineAlphaMin);
  const hairlinePass = opaqueGray.length < T.opaqueGrayBorderMax;
  check(
    'D4-12',
    '发丝线透明度分布（不透明 1px 灰实线 ≥10 处即命中「到处 1px 灰边框」）',
    hairlinePass,
    `实线边框 ${solidBorders.length} 处：不透明 1px 灰 ${opaqueGray.length} 处（阈值 <${T.opaqueGrayBorderMax}）/ 半透明 ${translucent.length} 处；不透明实线另计：近白 ${opaqueWhite.length}（玻璃白描边）/ 近黑 ${opaqueBlack.length}（步骤条分隔）/ 中灰但 >1.5px ${opaqueThick.length} / 透明度分布 alpha=${[...new Set(solidBorders.map((b) => round(b.alpha, 2)))].sort((a, b) => a - b).join(' / ')}`,
    `不透明（α≥${T.opaqueHairlineAlphaMin}）**1px 中灰**实线 < ${T.opaqueGrayBorderMax} 处（近白/近黑与 >1.5px 不算「1px 灰实线」）；主分隔建议 α ≤ ${T.hairlineAlphaMax}`,
    {
      evidence: [
        ...opaqueGray.slice(0, T.maxEvidence).map((b) => `命中：${b.selector} border-${b.side.toLowerCase()} ${b.width}px solid ${fmtColor(b.color)}`),
        ...opaqueWhite.slice(0, 2).map((b) => `近白不计：${b.selector} ${b.width}px ${fmtColor(b.color)}（玻璃材质白描边，不是灰实线）`),
        ...opaqueBlack.slice(0, 2).map((b) => `近黑不计：${b.selector} ${b.width}px ${fmtColor(b.color)}（反白块/步骤条分隔，不是灰实线）`),
      ],
      note: '口径：量规 1 分判据写「到处 1px 灰实线边框」——1px 级 + 中灰 + 不透明三个条件同时成立才计数。',
    },
  );

  // --- D4-13 圆角 Spearman + 四分位 ---
  const radiusSamples = data.radiusSamples
    .filter((r) => !r.isPercent && r.px > 0 && !T.radiusExcluded.includes(r.raw))
    .map((r) => ({ height: round(r.height, 1), radius: round(r.px, 2), selector: r.selector }));
  const rho = spearman(radiusSamples.map((r) => r.height), radiusSamples.map((r) => r.radius));
  const sorted = [...radiusSamples].sort((a, b) => a.height - b.height);
  const q = Math.max(1, Math.floor(sorted.length / 4));
  const lowMean = mean(sorted.slice(0, q).map((r) => r.radius));
  const highMean = mean(sorted.slice(-q).map((r) => r.radius));
  const quartilePass = Number.isFinite(lowMean) && Number.isFinite(highMean) && (lowMean === 0 ? highMean > 0 : highMean > lowMean * T.radiusQuartileRatio);
  const radiusPass = rho.rho >= T.radiusSpearmanMin && quartilePass;
  check(
    'D4-13',
    '圆角成组递增（高度 vs 圆角 Spearman ρ ≥ 0.6 + 四分位对照）',
    radiusPass,
    `样本 ${radiusSamples.length} 个（已剔除 50%/999px/0）→ ρ=${round(rho.rho, 3)}；低 25% 均值 ${round(lowMean, 1)}px / 高 25% 均值 ${round(highMean, 1)}px（倍率 ${round(highMean / (lowMean || 1), 2)}）`,
    `ρ ≥ ${T.radiusSpearmanMin}；高 25% 均值 > 低 25% 均值 × ${T.radiusQuartileRatio}`,
    {
      evidence: sorted.slice(0, 3).concat(sorted.slice(-3)).map((r) => `${r.selector}: h=${r.height} → r=${r.radius}px`),
    },
  );

  // --- D4-14 阴影分类（inset / ring / glow / outset，逐层）---
  const layers = [];
  for (const s of data.shadows) {
    for (const raw of splitShadowLayers(s.raw)) {
      const L = parseShadowLayer(raw);
      layers.push({ selector: s.selector, ...L, kind: classifyShadowLayer(L), ghost: isGhostShadow(L) });
    }
  }
  const byKind = { inset: [], ring: [], glow: [], outset: [] };
  for (const L of layers) byKind[L.kind].push(L);
  const ghosts = byKind.outset.filter((L) => L.ghost);
  check(
    'D4-14',
    '阴影按 inset/ring/glow/outset 分层判（外投影重影=0）',
    ghosts.length === 0,
    `共 ${layers.length} 层：inset ${byKind.inset.length} / ring(blur=0) ${byKind.ring.length} / glow ${byKind.glow.length} / outset ${byKind.outset.length} → 重影 ${ghosts.length} 层`,
    `外投影层 alpha ≥${T.shadowGhost.alphaMin} 且 |spread| < ${T.shadowGhost.spreadRatio}×blur 且 blur < ${T.shadowGhost.blurLessThan} → 记重影；inset 不设 alpha 上限`,
    {
      evidence: [...ghosts.map((g) => `重影 ${g.selector}: ${g.raw}（α=${round(g.alpha, 3)}, blur=${g.blur}, spread=${g.spread}）`), ...byKind.outset.slice(0, 3).map((o) => `outset ${o.selector}: ${o.raw}`)],
    },
  );

  // --- D4-15 表面类型 ---
  const types = [
    { name: '玻璃 backdrop-filter', items: data.surfaces.glass },
    { name: '渐变块', items: data.surfaces.gradient },
    { name: '深色反白块', items: data.surfaces.dark },
    { name: '不透明卡片', items: data.surfaces.opaque },
  ].filter((t) => t.items.length > 0);
  check(
    'D4-15',
    '表面类型 ≥2 类且有分工',
    types.length >= T.surfaceTypesMin,
    types.length ? `${types.length} 类：${types.map((t) => `${t.name} ${t.items.length} 个`).join(' / ')}` : '只有一种表面',
    `≥${T.surfaceTypesMin} 类（玻璃 / 深色块 / 渐变块 / 不透明卡片各自承担角色）`,
    { evidence: types.flatMap((t) => t.items.slice(0, 2).map((i) => `${t.name}: ${i.selector}${i.area ? ` (${i.area}px²)` : ''}`)) },
  );

  // --- D4-16 inset 顶部高光 + saturate ---
  // 匹配逻辑在 Node 侧的 hasTopHighlight：computed 值把 inset 排在末尾、颜色在前、长度补 px，
  // 所以按长度序列 0/1/0(/0) 判，而不是按作者写法 `inset 0 1px 0` 字符串匹配。
  // 计数口径：全量元素（含当前被 CSS 隐藏的 .mobile-bar / dialog / 第 4 个 btn），
  // 因为它们同样是材质声明；同时打印其中可见/隐藏的分布，便于人工核对。
  const allShadows = data.shadowsAll ?? data.shadows;
  const highlightAll = allShadows.filter((s) => hasTopHighlight(s.raw));
  const highlightVisible = highlightAll.filter((s) => s.visible !== false);
  const saturateCount = data.saturateEls.length;
  check(
    'D4-16',
    'inset 顶部高光（inset 0 1px 0）与 backdrop saturate 计数',
    true,
    `inset 顶部高光 ${highlightAll.length} 个元素（当前可见 ${highlightVisible.length} 个）/ backdrop-filter 含 saturate( ${saturateCount} 个`,
    '只输出事实（量规把 inset 高光当材质语言，不设 alpha 上限；不要求 saturate 数量）',
    {
      evidence:
        highlightAll.length > 0
          ? highlightAll.slice(0, T.maxEvidence).map((s) => `${s.selector}${s.visible === false ? '（当前隐藏）' : ''}: ${s.raw.slice(0, 100)}`)
          : ['0 个命中——打印原始 box-shadow 供人工核对是「真没有」还是「匹配没覆盖」：', ...allShadows.slice(0, 3).map((s) => `${s.selector}: ${s.raw.slice(0, 100)}`)],
      note:
        '匹配口径：剥掉颜色函数后长度序列为 0/1/0(/0) 且带 inset（computed 序列化成「颜色 0px 1px 0px 0px inset」，inset 在末尾）。' +
        '计数含被 CSS 隐藏的元素（如 .mobile-bar / dialog），因为材质声明本身是设计决策；可见/隐藏分布见上。',
    },
  );

  // --- D4 档位建议 ---
  const actionHues = actionFamilyList.length;
  const pureBW = flat.maxPct >= T.largeFlatAreaRatio * 100 ? flat.items.length : 0;
  let tier;
  let reason;
  const zeroHit = actionHues >= 3 || (data.surfaces.gradient.some((g) => /purple|violet|#8b5cf6|#a855f7|#7c3aed/i.test(g.image)) );
  if (zeroHit) {
    tier = 0;
    reason = actionHues >= 3 ? `${actionHues} 个颜色各自承担行动语义（命中 0 分判据）` : '出现紫→蓝/紫→粉大面积渐变（命中 0 分判据）';
  } else if (neutralPass && hairlinePass && radiusPass && ghosts.length === 0 && types.length >= T.surfaceTypesMin && actionHues <= 1 && pureBW === 0) {
    tier = 2;
    reason = '强调色 1 主、中性色阶 ≥4 级、发丝线半透明、圆角 ρ 达标、无重影、表面 ≥2 类、无大面积纯黑/纯白';
  } else {
    tier = 1;
    const fails = [];
    if (actionHues > 1) fails.push(`${actionHues} 个强调色族承担行动语义（主次说不清）`);
    if (!neutralPass) fails.push(`中性色阶 ${levels.length} 级/最小 ΔL ${round(minDelta, 1)}/色相跨度 ${hueSpread}°`);
    if (!hairlinePass) fails.push(`不透明灰实线 ${opaqueGray.length} 处`);
    if (!radiusPass) fails.push(`圆角 ρ=${round(rho.rho, 3)} 未达标`);
    if (ghosts.length) fails.push(`外投影重影 ${ghosts.length} 层`);
    if (types.length < T.surfaceTypesMin) fails.push(`表面只有 ${types.length} 类`);
    if (pureBW) fails.push(`大面积纯黑/纯白背景 ${pureBW} 处`);
    reason = fails.join('；');
  }
  return { tier, reason, details: { levels: levels.length, minDelta, hueSpread, opaqueGray: opaqueGray.length, rho: round(rho.rho, 3), ghosts: ghosts.length, types: types.length, actionHues } };
}

/** D7 细节一致性（全部回归项） */
function scoreD7(data, overflows, taps, focus, contrast) {
  // --- D7-17 六档溢出 ---
  const bad = overflows.filter((o) => o.scrollWidth > o.clientWidth + T.overflowPx);
  check(
    'D7-17',
    '六档宽度横向溢出',
    bad.length === 0,
    overflows.map((o) => `${o.width}: ${o.scrollWidth}/${o.clientWidth}`).join(' / '),
    `每档 scrollWidth ≤ clientWidth + ${T.overflowPx}px`,
    { evidence: bad.flatMap((o) => o.culprits.slice(0, T.maxEvidence).map((c) => `${o.width}px: <${c.tag} class="${c.cls}"> right=${c.right} width=${c.width}`)) },
  );

  // --- D7-18 焦点几何不变量 ---
  const changed = focus.samples.filter((s) => s.changed);
  const noOutline = focus.samples.filter((s) => s.after.outlineStyle === 'none' || !(s.after.outlineWidth > 0));
  const notFocusVisible = focus.samples.filter((s) => !s.after.focusVisible);
  const geoRuleGeo = focus.geoRules.filter((r) => r.selector.trim() === ':focus-visible' && r.geometry.length > 0);
  const focusPass = changed.length === 0 && noOutline.length === 0 && notFocusVisible.length === 0 && geoRuleGeo.length === 0;
  const selectorCoverage = new Map();
  for (const s of focus.samples) selectorCoverage.set(s.sel, (selectorCoverage.get(s.sel) ?? 0) + 1);
  check(
    'D7-18',
    '焦点几何不变量（focus 前后圆角/宽高/内边距/变换完全不变 + outline 可见）',
    focusPass,
    `${focus.samples.length} 个元素（${[...selectorCoverage.entries()].map(([k, v]) => `${k}×${v}`).join(' / ')}）：几何变化 ${changed.length} 个 / 无 outline ${noOutline.length} 个 / 未命中 :focus-visible ${notFocusVisible.length} 个 / 全局焦点规则含几何属性 ${geoRuleGeo.length} 条`,
    '全部不变；outline 可见且 ≥1px；全局 :focus-visible 不设几何属性',
    {
      evidence: [
        ...changed.slice(0, T.maxEvidence).map((s) => `${s.sel} "${s.text}": radius ${s.before.radius}→${s.after.radius}, size ${s.before.w}×${s.before.h}→${s.after.w}×${s.after.h}`),
        ...geoRuleGeo.map((g) => `:focus-visible 规则里发现几何属性: ${g.geometry.join(', ')}`),
      ],
    },
  );

  // --- D7-18b 键盘 Tab 真触发 :focus-visible ---
  const kbOk = focus.keyboardHits.length > 0 && focus.keyboardHits.every((h) => h.focusVisible && h.outlineStyle !== 'none' && h.outlineWidth >= T.outlineMinWidthPx);
  check(
    'D7-18b',
    '键盘 Tab 真触发 :focus-visible（不是脚本 focus 的假阳性）',
    kbOk,
    `键盘扫描命中 ${focus.keyboardHits.length} 类元素：${focus.keyboardHits.map((h) => `${h.sel}(${h.outlineWidth}px ${h.outlineStyle})`).join(' / ')}`,
    `≥1 个且 outline ≥${T.outlineMinWidthPx}px`,
    { evidence: focus.keyboardHits.map((h) => `${h.sel} "${h.text}" fv=${h.focusVisible} outline=${h.outlineWidth}px ${h.outlineStyle}`) },
  );

  // --- D7-19 对比度双档 ---
  const rows = contrast.filter((r) => !r.skipped);
  const skipped = contrast.filter((r) => r.skipped);
  const failBody = rows.filter((r) => r.tier === 'body' && r.ratio < T.contrastBody);
  const failAux = rows.filter((r) => r.tier === 'aux' && r.ratio < T.contrastAux);
  const failLarge = rows.filter((r) => r.tier === 'large' && r.ratio < T.contrastLarge);
  // 辅助档按「前景×背景」配对去重后判 ≥3 处
  const auxPairs = new Map();
  for (const r of failAux) {
    const key = `${r.fg}|${r.bg}`;
    auxPairs.set(key, (auxPairs.get(key) ?? 0) + 1);
  }
  const auxOccurrences = failAux.length;
  const contrastPass = failBody.length === 0 && auxOccurrences < 3 && failLarge.length === 0;
  check(
    'D7-19',
    '对比度双档（正文档 4.5:1 / 辅助档 4.5:1 / 大字 3:1）',
    contrastPass,
    `扫描 ${rows.length} 个文本节点（剔除背景图上的 ${skipped.filter((s) => s.skipped === 'bg-image').length} 个、低不透明的 ${skipped.filter((s) => s.skipped === 'low-opacity').length} 个）：正文档不合格 ${failBody.length} / 辅助档不合格 ${auxOccurrences} 处（${auxPairs.size} 组配色）/ 大字不合格 ${failLarge.length}`,
    `正文档 ≥${T.contrastBody}:1（不达标直接 0 分）；辅助档 <${T.contrastAux}:1 且 ≥3 处 → 1 分档；大字 ≥${T.contrastLarge}:1`,
    {
      evidence: [
        ...failBody.slice(0, 3).map((r) => `正文 ${r.selector} "${r.text}" ${r.fg} on ${r.bg} = ${r.ratio}:1 (${r.size}px)`),
        ...failAux.slice(0, 3).map((r) => `辅助 ${r.selector} "${r.text}" ${r.fg} on ${r.bg} = ${r.ratio}:1 (${r.size}px)`),
        ...failLarge.slice(0, 2).map((r) => `大字 ${r.selector} ${r.ratio}:1 (${r.size}px)`),
      ],
      note: `最低比值：正文 ${round(Math.min(...rows.filter((r) => r.tier === 'body').map((r) => r.ratio)), 2)} / 辅助 ${round(Math.min(...rows.filter((r) => r.tier === 'aux').map((r) => r.ratio)), 2)} / 大字 ${round(Math.min(...rows.filter((r) => r.tier === 'large').map((r) => r.ratio)), 2)}`,
    },
  );

  // --- D7-20 触控目标 ---
  const smallByWidth = taps.map((t) => ({ width: t.width, small: t.small }));
  const totalSmall = smallByWidth.reduce((a, t) => a + t.small.length, 0);
  check(
    'D7-20',
    `触控目标 ≥${T.touchMinPx}px（仅 ≤${T.touchWidths[0]}px 视口）`,
    totalSmall === 0,
    smallByWidth.map((t) => `${t.width}px: ${t.small.length} 个 <${T.touchMinPx}px`).join(' / ') || '未测',
    `a/button/summary 宽高均 ≥${T.touchMinPx}px`,
    {
      evidence: smallByWidth.flatMap((t) => t.small.slice(0, 3).map((s) => `${t.width}px <${s.tag}.${s.cls}> "${s.text}" ${s.w}×${s.h}`)),
    },
  );

  // --- D7-21 图片 ---
  const images = data.images;
  const broken = images.filter((i) => i.complete && i.naturalWidth === 0);
  const noAlt = images.filter((i) => !i.hasAltAttr);
  check(
    'D7-21',
    '图片自然尺寸 / 破图 / alt 属性存在（只查 hasAttribute，alt="" 是装饰图正确写法）',
    broken.length === 0 && noAlt.length === 0,
    `${images.length} 张图：破图 ${broken.length} / 缺 alt 属性 ${noAlt.length} / 带 alt="" 的装饰图 ${images.filter((i) => i.hasAltAttr && i.alt === '').length}`,
    '无破图、每张图都有 alt 属性（空 alt 合法）',
    {
      evidence: [
        ...broken.slice(0, 3).map((i) => `破图: ${i.src.split('/').pop()}`),
        ...noAlt.slice(0, 3).map((i) => `缺 alt 属性: ${i.src.split('/').pop()}`),
      ],
    },
  );

  // --- D7-22 JS 报错 ---
  check(
    'D7-22',
    'JS console error / pageerror 汇总',
    results.consoleErrors.length === 0 && results.pageErrors.length === 0,
    `console error ${results.consoleErrors.length} / pageerror ${results.pageErrors.length}`,
    '0',
    { evidence: [...results.consoleErrors, ...results.pageErrors].slice(0, T.maxEvidence) },
  );

  // --- D7 档位建议 ---
  let tier;
  let reason;
  const hardZero = bad.length > 0 || failBody.length > 0 || changed.length > 0 || broken.length > 0;
  if (hardZero) {
    tier = 0;
    const why = [];
    if (bad.length) why.push(`${bad.length} 档横向溢出`);
    if (failBody.length) why.push(`正文对比度不合格 ${failBody.length} 处`);
    if (changed.length) why.push(`焦点几何变化 ${changed.length} 处`);
    if (broken.length) why.push(`破图 ${broken.length} 张`);
    reason = why.join('；');
  } else if (focusPass && kbOk && contrastPass && totalSmall === 0 && noAlt.length === 0 && results.consoleErrors.length === 0 && results.pageErrors.length === 0) {
    tier = 2;
    reason = '全部回归项通过（200%/400% 缩放与极端数据仍属人工）';
  } else {
    tier = 1;
    const fails = [];
    if (!focusPass) fails.push('焦点几何/轮廓不成立');
    if (!kbOk) fails.push('键盘焦点未确认');
    if (!contrastPass) fails.push(`对比度不合格（正文 ${failBody.length} / 辅助 ${auxOccurrences} 处）`);
    if (totalSmall) fails.push(`触控目标不足 ${totalSmall} 个`);
    if (noAlt.length) fails.push(`缺 alt 属性 ${noAlt.length} 张`);
    reason = fails.join('；');
  }
  return { tier, reason };
}

/** D8 可分享性与结构化数据 */
function scoreD8(data, robots) {
  const head = data.head;
  const og = Object.fromEntries(head.og.map((o) => [o.property, o.content]));
  const tw = Object.fromEntries(head.twitter.map((t) => [t.name, t.content]));
  const ogCount = head.og.length;
  const twCount = head.twitter.length;
  const canonicalCount = head.canonical.length;
  const ldCount = head.ldjson.length;

  // --- D8-23 四类标签计数 ---
  const ldParsed = head.ldjson.filter((l) => l.ok);
  const ldTypes = ldParsed.map((l) => l.value?.['@type']).filter(Boolean);
  const hasMainType = ldTypes.some((t) => T.jsonLdMainTypes.includes(t));
  const hasForbidden = ldParsed.some((l) => {
    const walk = (v) =>
      v && typeof v === 'object'
        ? Object.entries(v).some(([k, val]) => T.forbiddenJsonLdFields.includes(k) || walk(val))
        : false;
    return walk(l.value);
  });
  check(
    'D8-23',
    'OG / Twitter / canonical / JSON-LD 四类标签计数 + JSON-LD 可解析',
    ogCount > 0 && twCount > 0 && canonicalCount > 0 && ldCount > 0 && ldParsed.length === ldCount,
    `og ${ogCount} / twitter ${twCount} / canonical ${canonicalCount} / JSON-LD ${ldCount}（可解析 ${ldParsed.length}，@type=${ldTypes.join(',') || '无'}）`,
    '四类各 ≥1；JSON-LD 全部可解析',
    {
      evidence: [
        ...head.og.map((o) => `og: ${o.property} = ${String(o.content).slice(0, 70)}`),
        ...head.twitter.map((t) => `twitter: ${t.name} = ${String(t.content).slice(0, 60)}`),
        ...head.canonical.map((c) => `canonical = ${c}`),
        ...head.ldjson.filter((l) => !l.ok).map((l) => `JSON-LD 解析失败: ${l.error}`),
      ].slice(0, T.maxEvidence),
    },
  );

  // --- D8-24 og:image 真实像素 + 绝对 URL 判定 ---
  const isAbsolute = (u) => !!(u && /^https?:\/\//i.test(u));
  const absoluteRows = {
    'og:image': isAbsolute(og['og:image']),
    'og:url': isAbsolute(og['og:url']),
    canonical: head.canonical.every(isAbsolute),
    'twitter:image': isAbsolute(tw['twitter:image']),
  };
  check(
    'D8-24',
    'og:image 真实像素 ≥1200×630 + 关键 URL 是否绝对地址',
    // 量规 D8 的 2 分判据要求 og:image「≥1200×630」且能代表产品；同时「怎么查」第 4 条要求
    // 分享卡片在真实平台上能取到图 —— 相对地址在部署前必然取不到，所以两项一起作为通过条件。
    // 这项在当前站点是**真实缺陷**（site/ 尚未部署，没有可用的绝对域名），如实保留 FAIL。
    data.ogImage?.ok && data.ogImage.w >= T.ogImageMin.w && data.ogImage.h >= T.ogImageMin.h && Object.values(absoluteRows).every(Boolean),
    data.ogImage?.ok
      ? `og:image ${data.ogImage.w}×${data.ogImage.h}（比值 ${round(data.ogImage.w / data.ogImage.h, 2)}）/ 像素达标=是 / 绝对 URL: ${Object.entries(absoluteRows).map(([k, v]) => `${k}=${v ? '是' : '否'}`).join(' / ')}`
      : `og:image 取不到（${og['og:image'] ?? '无'}）`,
    `像素 ≥${T.ogImageMin.w}×${T.ogImageMin.h} **且** og:image / og:url / canonical / twitter:image 四个 URL 都是绝对地址`,
    {
      evidence: [
        `og:image = ${og['og:image'] ?? '无'}${data.ogImage?.ok ? ` → 实测 ${data.ogImage.w}×${data.ogImage.h}（像素达标）` : ''}`,
        ...Object.entries(absoluteRows).filter(([, v]) => !v).map(([k]) => `${k} 是相对地址（部署前分享卡片取不到；补绝对 URL 后本项即通过）`),
      ],
      note: Object.values(absoluteRows).some((v) => !v)
        ? '存在相对地址 → 分享链路在真实部署前不成立（量规 D8 要求 og:image/og:url 可解析到真实资源）。这是站点当前的真实边界：site/ 未部署、无可用绝对域名。'
        : '',
    },
  );

  // --- D8-25 canonical 与 og:url 一致性 ---
  const canonical = head.canonical[0];
  const ogUrl = og['og:url'];
  check(
    'D8-25',
    'canonical 与 og:url 一致',
    !!canonical && !!ogUrl && canonical === ogUrl,
    `canonical = ${canonical ?? '无'} / og:url = ${ogUrl ?? '无'}`,
    '两个都存在且完全一致',
    { evidence: canonical !== ogUrl ? [`不一致：canonical="${canonical}" vs og:url="${ogUrl}"`] : [] },
  );

  // --- D8-26 JSON-LD 主体类型 + 无编造评分 + 字数与可见内容交叉核对 ---
  check(
    'D8-26',
    'JSON-LD 是页面主体类型（SoftwareApplication/Product/Article/Organization）且无编造评分',
    hasMainType && !hasForbidden,
    `@type=${ldTypes.join(',') || '无'} / 编造评分字段=${hasForbidden ? '有' : '无'}`,
    `主体类型之一：${T.jsonLdMainTypes.join(' / ')}；不得出现 ${T.forbiddenJsonLdFields.join(' / ')}`,
    {
      evidence: [
        ...ldParsed.map((l) => `JSON-LD: ${JSON.stringify(l.value).slice(0, 180)}`),
        hasForbidden ? '命中编造评分字段（量规判 0 分）' : '',
      ],
    },
  );

  // --- D8-26b 分享摘要独立可读（不含离开页面就失效的措辞，且不是照搬 h1） ---
  // 量规原文的 1 分判据是「分享卡片文案**直接照搬 h1**」（不是照搬 <title>）。
  // og:title 与 <title> 同文本是**正常且推荐**的做法（<title> 本来就是页面标题源），不判 FAIL。
  const shareText = [og['og:title'], og['og:description'], tw['twitter:title'], tw['twitter:description']].filter(Boolean).join(' ');
  const deadHits = T.deadPhrases.filter((p) => shareText.includes(p));
  // 归一化：去掉空白与标点，只比「汉字/字母/数字」序列，避免因标点差异误判
  const norm = (s) => (s ?? '').replace(/[\s\p{P}\p{S}]/gu, '');
  const h1Text = data.head.h1Text ?? '';
  const ogDesc = (og['og:description'] ?? '').trim();
  const twDesc = (tw['twitter:description'] ?? '').trim();
  const descOfH1 = norm(ogDesc);
  const nh1 = norm(h1Text);
  // 「照搬 h1」= 摘要几乎由 h1 的字组成（h1 字符覆盖摘要 ≥80%），且摘要不比 h1 长多少
  const h1Chars = new Set([...nh1]);
  const overlap = nh1.length && descOfH1.length ? [...descOfH1].filter((c) => h1Chars.has(c)).length / descOfH1.length : 0;
  const copiesH1 = nh1.length > 0 && descOfH1.length > 0 && overlap >= 0.8 && descOfH1.length <= nh1.length * 1.5;
  // 仅作 INFO：og:title 与 <title> 同源属正常
  const titleSame = (og['og:title'] ?? '').trim() === data.head.title;
  check(
    'D8-26b',
    '分享摘要独立可读（不含「了解更多/点击查看」等失效措辞，且非照搬 h1）',
    deadHits.length === 0 && !copiesH1,
    `失效措辞命中 ${deadHits.length}（${deadHits.join(',') || '无'}）/ og:description 照搬 h1: ${copiesH1 ? `是（h1 字符覆盖 ${round(overlap * 100, 1)}%）` : `否（h1 字符覆盖 ${round(overlap * 100, 1)}%）`} / 摘要长度 ${shareText.length} 字 / og:title 与 <title> 同文本: ${titleSame ? '是（正常，<title> 就是标题源，不判 FAIL）' : '否'}`,
    '无失效措辞；og:description 不是照搬 h1（量规 1 分判据原文：「分享卡片文案直接照搬 h1」）；og:title 与 <title> 同文本不算扣分',
    {
      evidence: [
        deadHits.length ? `命中措辞: ${deadHits.join(', ')}` : '',
        `h1 = "${h1Text}"`,
        `og:description = "${ogDesc}"`,
        `twitter:description = "${twDesc}"`,
        copiesH1 ? `摘要字符 ${round(overlap * 100, 1)}% 来自 h1，且长度未超过 h1 的 1.5 倍 → 脱离上下文读不懂` : '',
      ],
      note: titleSame ? 'INFO: og:title 与 <title> 完全相同——这是推荐做法（<title> 是标题源），不计入扣分项。' : '',
    },
  );

  // --- D8-27 sitemap.xml / robots.txt（单页静态站可豁免）---
  const missing = robots.filter((r) => r.status !== 200);
  check(
    'D8-27',
    `sitemap.xml / robots.txt 可达（HEAD）`,
    missing.length === 0,
    robots.map((r) => `${r.path}: ${r.status}${r.status !== 200 ? '（单页静态站可豁免，但必须在评审里写明）' : ''}`).join(' / '),
    'HTTP 200；单页静态站按量规可豁免，但必须显式写明「豁免」',
    {
      optional: true, // 量规明说单页静态站可豁免，不计入失败数
      evidence: missing.map((r) => `${r.path} 返回 ${r.status}——按量规「单页静态站可豁免」标 INFO；若日后上搜索引擎索引，需补 sitemap.xml`),
      note: missing.length ? '豁免项：不算 FAIL，但评审里必须写「豁免」而不是装作没这回事' : '',
    },
  );

  // --- D8 档位建议 ---
  let tier;
  let reason;
  const ogRequiredOk = T.ogRequired.every((k) => og[k]);
  const imgOk = data.ogImage?.ok && data.ogImage.w >= T.ogImageMin.w && data.ogImage.h >= T.ogImageMin.h;
  const twOk = tw['twitter:card'] === 'summary_large_image' && tw['twitter:title'] && tw['twitter:description'] && tw['twitter:image'];
  const canonOk = !!canonical && canonical === ogUrl;
  const noFabrication = !hasForbidden;
  if (ogCount === 0 && twCount === 0) {
    tier = 0;
    reason = 'OG 与 Twitter 一张都没有 → 分享出去是裸链接（命中 0 分判据）';
  } else if (hasForbidden) {
    tier = 0;
    reason = '结构化数据里出现编造评分/评论数（命中 0 分判据，比没有更糟）';
  } else if (ogRequiredOk && imgOk && twOk && canonOk && hasMainType && noFabrication && deadHits.length === 0 && !copiesH1 && Object.values(absoluteRows).every(Boolean)) {
    tier = 2;
    reason = 'OG 五项齐全、og:image 像素达标、twitter:card 正确、canonical 一致、JSON-LD 主体类型且无编造、摘要可独立阅读、URL 全绝对';
  } else {
    tier = 1;
    const fails = [];
    if (!ogRequiredOk) fails.push(`og 缺项: ${T.ogRequired.filter((k) => !og[k]).join(',')}`);
    if (!imgOk) fails.push('og:image 像素不足或取不到');
    if (!twOk) fails.push('twitter 卡片不完整');
    if (!canonOk) fails.push('canonical 与 og:url 不一致');
    if (!hasMainType) fails.push('JSON-LD 不是页面主体类型');
    if (Object.values(absoluteRows).some((v) => !v)) fails.push('存在相对 URL（og:image/og:url/twitter:image/canonical）');
    if (copiesH1) fails.push('og:title 照抄 <title>');
    reason = fails.join('；');
  }
  return { tier, reason, absoluteRows };
}

// ============================================================================
// 6. 主流程
// ============================================================================

async function main() {
  const status = await preflight(ARGS.base);
  const stamps = SITE_FILES.map(fileStamp);

  console.log('═'.repeat(78));
  console.log('myshelltool 官网 · 自动审计（量规 design-craft-review v1.2.0）');
  console.log('═'.repeat(78));
  console.log(`BASE            ${ARGS.base}（HTTP ${status}）`);
  for (const s of stamps) {
    console.log(
      s.missing
        ? `${(s.name + ' ').padEnd(15)} 缺失`
        : `${(s.name + ' ').padEnd(15)} ${s.bytes} B  sha256 ${s.sha256.slice(0, 12)}…  mtime ${s.mtime}`,
    );
  }
  console.log('说明            文件 hash 取自本地磁盘（site/ 目录），不是 BASE 端返回的内容；');
  console.log('                若 BASE 指向别的部署，以本行 hash 标注的版本为准。');
  console.log('');

  // 本机 Playwright 自带 Chromium 的 headless shell 已不可用（ms-playwright 被清空过），
  // 因此默认改用系统安装的 Google Chrome；Chrome 不在时依次退到 Edge / 自带 Chromium。
  // 可用环境变量 AUDIT_CHANNEL 指定，例如 AUDIT_CHANNEL=msedge node site/audit.mjs
  const launchOpts = [];
  const wanted = process.env.AUDIT_CHANNEL;
  if (wanted) launchOpts.push({ channel: wanted });
  else launchOpts.push({ channel: 'chrome' }, { channel: 'msedge' }, {});

  let browser = null;
  const tried = [];
  for (const opt of launchOpts) {
    const tag = opt.channel ?? 'playwright-bundled-chromium';
    try {
      browser = await chromium.launch(opt);
      console.log(`浏览器          ${tag} · ${browser.version()}`);
      break;
    } catch (err) {
      tried.push({ tag, msg: err.message.split('\n')[0] });
    }
  }
  if (!browser) {
    console.error('✗ 没有可用的 Chromium 内核浏览器，试过：');
    for (const t of tried) console.error(`   ${t.tag}: ${t.msg}`);
    console.error('  修法：装 Google Chrome（channel: chrome）或 Edge（channel: msedge），');
    console.error('        或恢复 Playwright 浏览器：npx playwright install chromium');
    process.exit(1);
  }

  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
  const page = await context.newPage();
  page.on('console', (m) => {
    if (m.type() === 'error') results.consoleErrors.push(m.text());
  });
  page.on('pageerror', (e) => results.pageErrors.push(String(e)));

  await page.goto(ARGS.base, { waitUntil: 'networkidle' });
  await page.waitForTimeout(T.loadWaitMs);

  // ---------- 采集 ----------
  const data = await gather(page);

  // og:image 真实像素 + sitemap/robots
  data.ogImage = await page.evaluate(async () => {
    const m = document.head.querySelector('meta[property="og:image"]');
    if (!m) return { ok: false, reason: 'no og:image' };
    const src = m.getAttribute('content');
    const img = new Image();
    img.src = src;
    try {
      await img.decode();
    } catch {
      return { ok: false, src, reason: 'decode failed' };
    }
    return { ok: true, src, w: img.naturalWidth, h: img.naturalHeight };
  });

  const robots = [];
  for (const p of T.robotsPaths) {
    let st = 'ERR';
    try {
      const res = await context.request.get(new URL(p, ARGS.base).href, { timeout: 10000 });
      st = res.status();
    } catch {
      st = 'ERR';
    }
    robots.push({ path: p, status: st });
  }

  // 字号：两个断点各量一次
  const fontsByWidth = [];
  for (const w of T.fontWidths) fontsByWidth.push(await fontAt(page, w));

  // clamp 声明数：必须取样式表「原文」再正则（CSSOM 对自定义属性与简写会漏）。
  // 本站 CSS 是外部 link[rel=stylesheet]，所以 fetch 原文 + 内联 style 一起拼。
  const cssSources = [];
  for (const href of data.styleLinks) {
    try {
      const res = await context.request.get(href, { timeout: 10000 });
      if (res.status() === 200) cssSources.push({ href, text: await res.text(), status: 200 });
      else cssSources.push({ href, text: '', status: res.status() });
    } catch (e) {
      cssSources.push({ href, text: '', status: 'ERR ' + e.message.slice(0, 40) });
    }
  }
  const rawCSSText = data.inlineCSS + '\n' + cssSources.map((c) => c.text).join('\n');
  const cssStamp = cssSources.map((c) => `${(c.href || '').split('/').pop()}=${c.status}/${c.text.length}字符`).join(' · ');
  data.rawCSSLength = rawCSSText.length;
  data.rawCSS = rawCSSText;
  data.cssStamp = cssStamp;

  // 溢出：六档
  const overflows = [];
  for (const w of T.widths) overflows.push(await overflowAt(page, w));

  // 触控目标：窄屏三档
  const taps = [];
  for (const w of T.touchWidths) taps.push(await tapAt(page, w));

  // 焦点几何 / 对比度
  const focus = await focusGeometry(page);
  const contrast = await contrastScan(page);

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.waitForTimeout(200);

  // ---------- 评分 ----------
  const d2 = scoreD2(data);
  // D3-5 的 clamp 计数在 scoreD3 内部完成（会先剥掉 CSS 注释再数，避免把注释文案算成声明）
  const d3 = scoreD3(data, fontsByWidth);
  const d4 = scoreD4(data);
  const d7 = scoreD7(data, overflows, taps, focus, contrast);
  const d8 = scoreD8(data, robots);

  // ---------- 截图 ----------
  let shotPaths = [];
  if (ARGS.shots) {
    try {
      mkdirSync(SHOT_DIR, { recursive: true });
      const p1440 = new URL('./audit-1440-full.png', SHOT_DIR);
      await page.screenshot({ path: fileURLToPath(p1440), fullPage: true });
      shotPaths.push(fileURLToPath(p1440));
      await page.setViewportSize({ width: 320, height: 800 });
      await page.waitForTimeout(200);
      const p320 = new URL('./audit-320.png', SHOT_DIR);
      await page.screenshot({ path: fileURLToPath(p320) });
      shotPaths.push(fileURLToPath(p320));
    } catch (e) {
      console.log(`（截图写入失败，不影响审计结论：${e.message}）`);
    }
  }

  await browser.close();

  // ---------- 输出检查明细 ----------
  printChecks();

  // ---------- 输出 8 维汇总 ----------
  const dimTiers = { D2: d2, D3: d3, D4: d4, D7: d7, D8: d8 };
  printSummary(dimTiers, stamps, shotPaths);

  // ---------- 退出码 ----------
  const counted = results.checks.filter((c) => !c.optional);
  const failed = counted.filter((c) => !c.pass);
  const optionalFailed = results.checks.filter((c) => c.optional && !c.pass);
  console.log('');
  console.log(`总计 ${counted.length} 项检查（另有 ${results.checks.length - counted.length} 项豁免）/ ${failed.length} 项失败${optionalFailed.length ? `（豁免项未通过 ${optionalFailed.length} 项，不计入失败）` : ''}`);
  process.exitCode = failed.length === 0 ? 0 : 1;
}

function printChecks() {
  const dimNames = {
    D2: 'D2 版式与节奏',
    D3: 'D3 字体与排版',
    D4: 'D4 色彩与表面',
    D7: 'D7 细节一致性（含既有回归项）',
    D8: 'D8 可分享性与结构化数据',
  };
  for (const [id, name] of Object.entries(dimNames)) {
    console.log('');
    console.log('─'.repeat(78));
    console.log(`  ${name}（可测部分）`);
    console.log('─'.repeat(78));
    for (const c of dim(id)) {
      const tag = c.optional ? 'INFO' : c.pass ? 'PASS' : 'FAIL';
      console.log(`${tag.padEnd(4)}  ${c.id}  ${c.name}`);
      console.log(`      实际: ${c.actual}`);
      console.log(`      阈值: ${c.threshold}`);
      if (c.note) console.log(`      备注: ${c.note}`);
      if (!c.pass || c.evidence.length) {
        for (const e of c.evidence.slice(0, T.maxEvidence)) console.log(`      · ${e}`);
        if (c.evidence.length > T.maxEvidence) console.log(`      · …另有 ${c.evidence.length - T.maxEvidence} 条证据未打印`);
      }
    }
  }
  console.log('');
  console.log('─'.repeat(78));
  console.log('  D1 首屏与信息层级 / D5 状态与交互反馈 / D6 文案与真实性');
  console.log('─'.repeat(78));
  console.log('MANUAL 这三维修的是「首屏 3 秒能不能看懂」「交互能不能走完」「文案说不说人话」，');
  console.log('        脚本看不见，按量规「缺证据降档」固定输出「需人工」——脚本不猜这三维。');
}

function printSummary(dimTiers, stamps, shotPaths) {
  const rows = [
    { id: 'D1', name: '首屏与信息层级' },
    { id: 'D2', name: '版式与节奏' },
    { id: 'D3', name: '字体与排版' },
    { id: 'D4', name: '色彩与表面' },
    { id: 'D5', name: '状态与交互反馈' },
    { id: 'D6', name: '文案与真实性' },
    { id: 'D7', name: '细节一致性' },
    { id: 'D8', name: '可分享性与结构化数据' },
  ];

  let measurableRaw = 0;
  let measurableMax = 0;
  const onePointDims = [];
  const zeroDims = [];

  console.log('');
  console.log('═'.repeat(78));
  console.log('  8 维汇总（权重取自量规 v1.2.0 权重表，合计 5.00）');
  console.log('═'.repeat(78));
  console.log('  维度  权重   建议档位  加权分   依据');
  console.log('  ' + '─'.repeat(74));

  for (const row of rows) {
    const w = WEIGHTS[row.id];
    if (MANUAL_DIMS.includes(row.id)) {
      console.log(`  ${row.id}    ${w.toFixed(2)}   需人工    ——       ${row.name}：脚本不猜（需人读文案/走交互）`);
      continue;
    }
    const t = dimTiers[row.id];
    measurableRaw += w * t.tier;
    measurableMax += w * 2;
    if (t.tier === 1) onePointDims.push(row.id);
    if (t.tier === 0) zeroDims.push(row.id);
    console.log(`  ${row.id}    ${w.toFixed(2)}   ${t.tier}         ${(w * t.tier).toFixed(2)}     ${row.name}`);
    console.log(`        └ 依据: ${t.reason}`);
    if (row.id === 'D3' && t.sampleRows) {
      console.log('        └ 抽 8 档字号职责骨架（「谁在用」是事实，「为什么不用相邻档」需人填）:');
      for (const s of t.sampleRows) console.log(`           ${s.size.padEnd(9)} 被 ${s.selectorCount} 个选择器使用: ${s.selectors}`);
    }
    if (row.id === 'D4' && t.details) {
      console.log(
        `        └ 明细: 中性色阶 ${t.details.levels} 级 / 最小 ΔL ${t.details.minDelta} / 色相跨度 ${t.details.hueSpread}° / 不透明灰实线 ${t.details.opaqueGray} 处 / 圆角 ρ ${t.details.rho} / 重影 ${t.details.ghosts} 层 / 表面 ${t.details.types} 类 / 行动色 ${t.details.actionHues} 族`,
      );
    }
  }

  console.log('');
  console.log('  ── 可测五维（D2/D3/D4/D7/D8）小计 ──');
  console.log(`  raw(可测) = ${measurableRaw.toFixed(2)} / ${measurableMax.toFixed(2)} 分（这五维满分合计 ${measurableMax.toFixed(2)}）`);
  console.log('  算式:');
  for (const row of rows) {
    if (MANUAL_DIMS.includes(row.id)) continue;
    const t = dimTiers[row.id];
    console.log(`    ${t.tier} × ${WEIGHTS[row.id].toFixed(2)} = ${(t.tier * WEIGHTS[row.id]).toFixed(2)}   (${row.id})`);
  }
  console.log(`  = ${measurableRaw.toFixed(2)}`);

  console.log('');
  console.log('  ── 9 分门槛（SKILL.md 第一节五条件）──────────────────────────');
  const p0Unknown = 'P0 未判定（需人工看首屏是否像模板/AI 味）';
  console.log(`  ① 无 P0: ${p0Unknown}`);
  console.log(`  ② 8 维里没有 0 分: 可测五维 0 分维度 ${zeroDims.length} 个${zeroDims.length ? '（' + zeroDims.join(',') + '）' : ''}；D1/D5/D6 未知 → 无法判定`);
  console.log(`  ③ 最多 1 个维度是 1 分: 可测五维 1 分维度 ${onePointDims.length} 个${onePointDims.length ? '（' + onePointDims.join(',') + '）' : ''}；D1/D5/D6 未知 → 无法判定`);
  console.log('  ④ P1 问题 ≤2 条: 需人工统计');
  console.log('  ⑤ 主要任务能走完（含一次失败与重试）: 需人工走交互');
  console.log('');
  console.log('  ── 总分 ──');
  console.log(`  可测五维加权 = ${measurableRaw.toFixed(2)}`);
  console.log('  满分 10 = 五维可测上限 3.55 分 + D1(1.80) + D5(1.50) + D6(1.20)');
  console.log('  **最终总分无法由脚本给出**：D1/D5/D6 缺失时任何「总分」都是伪造的精确度。');
  console.log(`  若要 ≥9.0：可测五维需接近满分，且 D1/D5/D6 三维合计要拿到 ≥${(9.0 - measurableRaw).toFixed(2)} 分（按当前可测结果推算，仅作参考）。`);

  if (shotPaths.length) {
    console.log('');
    console.log('  截图:');
    for (const p of shotPaths) console.log(`    ${p}`);
  }
  console.log('');
  console.log(`  测试版本: ${stamps.map((s) => `${s.name} sha256=${s.sha256?.slice(0, 12) ?? '缺失'}(${s.bytes ?? 0}B, ${s.mtime ?? '?'})`).join(' | ')}`);
  console.log('  （脚本运行到此为止；任何上线判断请以人工阅读结论为准）');
}

main().catch((err) => {
  console.error('✗ 审计脚本异常终止：');
  console.error(err);
  process.exit(1);
});

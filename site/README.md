# myshelltool 官网 · 交付说明

> 状态：**首屏已实现并通过六档宽度验收**（1440 / 1024 / 768 / 390 / 360 / 320）；本文档记录范围、依据与未验证项。
> 目录：`site/`（独立静态站，不改动应用源码与构建链）。

## 1. 这一版做了什么

| 项 | 内容 |
|---|---|
| 形态 | 单页中文站，主 CTA 直达 GitHub Releases 下载 |
| 方向 | 方向 A「产品实拍」（你已选定） |
| 首屏形式 | 产品实拍：真实工作台截图占右侧 55%，左文右图 |
| 区块 | 7 个：首屏 / 证据条 / 能力规格表 / MCP 对照 / 安装步骤 / 安全模型 / FAQ |
| 版式形式 | 5 种（实拍 / 数字条 / 规格表 / 暗色分屏 / 步骤条 / 折叠列表） |
| 定价 | **无价格页**——MIT 免费开源，没有可报的档位；硬套三档就是编造 |

## 2. 六问落定

| # | 问题 | 本轮答案 |
|---|---|---|
| Q1 | 给谁用 | 想装一个 Windows SSH 客户端的运维 / 后端开发者（你确认） |
| Q2 | 要完成什么 | 下载安装包并连上第一台机器 |
| Q3 | 第一眼看懂什么 | 「多台服务器收进一个窗口」，且它内嵌 MCP Server |
| Q4 | 现有真实内容 | README / docs / 35 个 git tag、32 个 Release、26 个 MCP 工具、真实工作台截图 1 张 |
| Q5 | 必须保留 | 品牌色 `#2c5fe5`、应用图标、MIT、不编造数字 |
| Q6 | 屏幕 | 主场景 1440；1024 可用；390 可用 |

## 3. 数据来源（逐条可查）

| 站点上的数字 | 出处 | 核验方式 |
|---|---|---|
| v0.21.4 | `package.json` / latest tag | 本地读取 |
| 8.6 MB | Release asset `size: 8583721` | GitHub API 实测（`/releases/latest`） |
| 26 个 MCP 工具（16/6/4） | `src-tauri/src/mcp/registry.rs` 的 26 条 `name:` | 本地 grep 计数 |
| 32 个 Release | GitHub API 分页实测（`per_page=1&page=32` 有值、`page=33` 为空） | API 实测 |
| 4 跳上限 / 2 MiB / 41235 端口 | README 与 `docs/mcp-setup.md` | 本地读取 |
| MIT | `LICENSE` 存在 | 本地读取 |

## 4. 实测验收

可复跑审计脚本在 `.zcode/site-src/audit-full.mjs`（21 项检查，含六档宽度、触控目标、
元信息、控制台报错）。最近一次结果：

```
跨六档宽度 1440 / 1024 / 768 / 390 / 360 / 320：横向溢出全部 0px
首屏 h1：六档全部 2 行（1440 → 76px；1024 → 62.8px；390/360/320 → 40px）
渲染字号种类：5 种（阈值 ≤6）
文本对比度：扫描 145 个文本节点，不达标 0 处
触控目标 @390px：0 个不足 44px
图片：全部有 alt / naturalWidth>0 / 无破图
元信息：title / lang / 唯一 h1 / description / og:* / twitter:card 齐全
控制台报错：0 条
灯箱：打开时焦点在弹窗内、Esc 关闭后焦点回到触发按钮
reduced-motion：光轨与下划线 animation-name = none，布局不塌陷，半透明元素 0
```

退出码 0。这个审计是多轮独立校验的合并结果（我自己的 `.zcode/site-src/audit.mjs` 侧重
对比度与溢出，外部那份侧重触控与元信息），两者都过。


交互（`.zcode/site-src/interact.mjs`）：灯箱开 / Esc 关（走 160ms 退出态）、FAQ 首条默认展开 / 点一次收起 / 再点展开、复制 MCP 配置 1.5s 内显示「已复制」再回退、移动端固定栏初始 hidden / 滚过首屏滑入，全部通过。

## 4b. 动效与装饰（第 2 轮加入）

| 项 | 内容 | 依据 |
|---|---|---|
| 首屏点阵 | 24px 间距 / 1px 点 / 透明度 0.13 / 径向遮罩 | 间距 16–32、透明度 ≤0.18、必须带 mask |
| 标题下划线 | `scaleX` 从左画出，480ms + 90ms 延迟 | 只动 transform，一次性，不进 LCP |
| MCP 光轨 | 1 条、2px 高、4.5s 循环、`aria-hidden`、`pointer-events:none` | 条数 ≤3、周期 3–6s、非交互区 |
| 滚动揭示 | 10 个区块上移 12px，320ms，**只动 transform** | 见下条修正 |
| 按钮按下 | `scale(0.985)`，110ms | 高频交互 ≤140ms |
| 规格表行 | 背景淡入 + 左侧 inset 强调条，180ms | 不触发重排 |
| FAQ 展开 | 内容淡入 + 4px 位移，240ms | 展开 200–300ms |
| 灯箱 | 进入 240ms / 退出 160ms，退出更快 | 退出比进入快 30–50% |
| 复制按钮 | 140ms 反馈，1.5s 回退，失败时明确显示「复制失败」 | 不假装成功 |
| 移动端固定栏 | 下方滑入 180ms | 解释它从哪来 |

### 一次真实修正（记录在案）

滚动揭示最初写的是「位移 12px + opacity 0.78 → 1」。`reveal-contrast.mjs` 实测发现：
opacity 0.86 时眉标（`#60606a` on `#fafafa`）的有效对比度会掉到 **4.31:1**，低于 4.5 门槛。
改为**只动 transform、不动 opacity** 后复测 0 处不达标。这个检查是专门为揭示动画写的
（常规对比度脚本只看计算色，不看 opacity 合成，会给出假通过）。

## 4c. 动效实测

```
滚动整页 380 帧：均值 16.6ms / p95 16.7ms / 最差 16.8ms → 约 60fps
滚动期长任务（> 50ms）：0 个
@keyframes 里出现布局属性（width/height/top/left/margin/padding/box-shadow）：0 个
reveal 收敛：1440 / 1024 / 390 三宽度，10/10 全部拿到 is-in，无卡在偏移态
reduced-motion：揭示不挂载、光轨降级为静态发光条（opacity 0.4）、点阵保留、下划线直接最终态
```

**未验证**：只在 Chromium 内测量（Playwright 自带 Chromium，headless），未在低端机 / 移动端真机
用 CPU 降速复测；未测 LCP/INP/CLS 三项真实用户指标。


外链 HEAD 实测：安装包 200（8570980 B）、便携 zip 200、仓库 200、Releases 200、LICENSE 200、mcp-setup.md 200。

## 5. 未验证 / 已知缺口

1. **只有 1 张真实截图**。首屏用的是你提供的连接截图（已裁掉窗口外 2px 圆角渗色）。MCP 面板、资源监控特写、编辑器三张**没有**，所以站点里没有它们的图——不伪造界面图。补图后我按同样规格插入对应区块。
2. **截图 1 倍图**。显示宽度约 700px，1x 源图够用但不锐利；要在高 DPI 屏上更清晰，需要重拍 2 倍图（窗口最大化截 1920 宽即可）。
3. **无真实客户 / 下载量 / Star 数**，所以没有社证区，证据条只用可核对的硬指标。
4. 只在 Chromium（Playwright 自带的 Chrome）验证，未在 Firefox / Safari / Edge 真机验证。
5. 站点未部署，`site/` 只是一个可直接托管的静态目录。

## 6. 怎么预览

```bash
node site/serve.mjs        # http://127.0.0.1:41730/
```

或直接把 `site/` 目录丢到任意静态托管（GitHub Pages / Cloudflare Pages / Vercel），无需构建。

## 7. 文件清单

```
site/                     ← 直接可部署，无构建步骤
├── index.html            单页结构（含灯箱 / 揭示 / 复制按钮三段内联脚本）
├── styles.css            tokens + 各区块样式 + 六档断点 + 动效与降级
├── README.md             本文件
├── serve.mjs             零依赖本地预览服务器
├── audit.mjs             量规审计脚本（124 KB；对照 design-craft-review v1.2.0 打分，
│                         与 .zcode/site-src/ 下那组小工具不是同一份，互不回写）
├── audit-shots/          审计产物截图（2 张：1440 整页 813 KB / 320 档 126 KB，共约 920 KB）
└── assets/
    ├── icon-128.png      应用图标（从 app-icon.png 缩放）
    ├── workspace.png     首屏截图（1361×796）
    └── workspace.webp    同图 webp（94 KB）

.zcode/site-src/          ← 本地验收工具，已 gitignore，不进仓库
├── audit.mjs             对比度 / 溢出 / 字号 / 焦点（与 site/audit.mjs 不同，5 KB vs 124 KB）
├── audit-full.mjs        21 项整合审计（六档宽度 + 触控 + 元信息）
├── motion-audit.mjs      动效与 reduced-motion 降级
├── reveal-contrast.mjs   揭示态下的实际对比度（防 opacity 假通过）
├── reveal-settle.mjs     揭示动画收敛检查
├── perf.mjs              帧率与长任务实测
├── interact.mjs          灯箱 / FAQ / 固定栏交互
├── shots.mjs             各区块 2x 截图脚本
├── diag-390.mjs          390 档单点诊断
├── _probe1–8.mjs         一次性探查脚本（开发期临时产物，无复用价值）
├── shots/                各区块 2x 截图
├── audit-shots/          审计产物截图
├── shot-workspace.png    首屏截图原始导出
└── max-empty.png         留白测量用截图
```

> `site/audit-shots/` 与 `site/audit.mjs` 合计约 1.0 MB，占 `site/` 体积一半以上。两者都不参与页面
> 渲染，只作验收留证；若要让托管体积最小，删掉这两项即可，页面功能不受影响。
> `.zcode/site-src/` 是这些工具的**正本**，`site/audit.mjs` 是独立演进的一份，改任一边都不会同步另一边。

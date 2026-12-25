# myshelltool

> Windows 桌面 SSH 运维客户端 + **MCP Server**（AI 可调用）
>
> Windows 原生版使用 Rust 和 GPUI Kit。原有 Tauri 2 版可继续使用。两版均可通过 MCP 接入 Claude Code、Cursor、Cline 等工具。

---

## 目录

- [Windows 下载](#windows-下载)
- [它是什么](#它是什么)
- [功能特性](#功能特性)
- [快速开始](#快速开始)
- [GUI 使用](#gui-使用)
- [Gist 资产同步（跨机器）](#gist-资产同步跨机器)
- [MCP Server（让 AI 调用）](#mcp-server让-ai-调用)
- [技术栈](#技术栈)
- [项目结构](#项目结构)
- [开发指南](#开发指南)
- [安全设计](#安全设计)
- [架构决策](#架构决策)
- [版本演进](#版本演进)
- [已知限制与 Follow-ups](#已知限制与-follow-ups)
- [License](#license)

---

## Windows 下载

| 版本 | 安装与下载 |
| --- | --- |
| Windows x64 原生版 1.0.7 | [下载独立安装包或便携包](https://github.com/RT-2020/myshelltool/releases/tag/native-v1.0.7) |
| Tauri 版 v0.21.5 | [下载 Tauri 安装包或便携包](https://github.com/RT-2020/myshelltool/releases/tag/v0.21.5) |

原生版 1.0.2 起默认直接复用原数据目录（`%APPDATA%\com.redtei.myshelltool`）中的连接资产与 `DPAPI1` 凭据文件；安装完成后会自动卸载已关闭的旧版 Tauri 程序并保留数据。参见[原生版使用与升级说明](./crates/myshelltool-desktop/使用说明.md)和[迁移进度](./crates/myshelltool-desktop/迁移进度.md)。

原生版 1.0.7 支持通过 MCP 调用 `ssh_exec`。在「MCP → 编辑附加授权范围」为已信任的资产启用后台访问后，Agent 可以按需连接，无需预先打开终端。详见[原生版 MCP 授权与 sudo 设置](./crates/myshelltool-desktop/使用说明.md#mcp)。

下面的操作与开发说明沿用 Tauri 版。

## 它是什么

myshelltool 有**两种身份**：

1. **SSH 运维客户端**（给人用）— 图形界面管理多台 SSH 主机：连接、终端、文件传输、隧道、资源监控
2. **MCP Server**（给 AI 用）— 暴露 SSH 能力给 AI 工具，让 AI 通过自然语言操作你的服务器

第二种身份是**核心差异化能力**——市面上支持 MCP 的 SSH 运维工具极少。

```
┌─────────────────┐   Streamable HTTP       ┌──────────────────────────┐
│ 任意 MCP 客户端  │   (JSON-RPC over HTTP)  │  myshelltool.exe (GUI)   │
│ (AI 工具)       │ ──────────────────────→ │  内嵌 MCP server         │
└─────────────────┘                         │  本机 HTTP + token 鉴权  │
                                            └────────────┬─────────────┘
                                                         │ russh SSH（同进程）
                                                         ▼
                                            ┌──────────────────────────┐
                                            │  你的服务器们             │
                                            └──────────────────────────┘
```

> MCP server **内嵌 GUI 进程**（Streamable HTTP transport），没有独立 exe。详见 [架构决策](#架构决策)。

---

## 功能特性

### GUI 客户端

- **连接资产管理** — 多级嵌套分组（`/` 分隔）、标签、筛选、收藏；`user@host:port` 连接串快速解析（含 IPv6 括号形式）
- **SSH 终端** — 多标签会话、xterm.js、UTF-8 中文、自动 fit、深/浅主题、自动重连（带稳定窗口判定，不无限重试）
- **多窗口工作台** — 资产可拖出为独立 OS 窗口；上次打开的窗口随应用恢复；主题与资产变更跨窗口实时同步；已连接的终端 tab 可跨窗口迁移（scrollback 带颜色回放，vim/less alt 屏保持），也可一键移回主窗口
- **Host Key 验证** — 首次连接指纹确认、变更高危警告、known_hosts 持久化
- **多认证方式** — 密码、私钥（文件选择器选取）、passphrase、keyboard-interactive
- **凭据安全存储** — 密码/passphrase 走本地 SecretStore（Windows DPAPI），不进资产 JSON / 日志
- **SFTP 文件管理** — 浏览、上传/下载、新建/重命名/删除（带确认）、权限列、UNC 路径面包屑
- **内置文本/配置编辑器**（CodeMirror 6）— 语法高亮、查找替换、跳行、JSON 校验/格式化、Markdown 分屏预览、GBK 等编码切换、冲突检测与原子保存、草稿/备份
- **文件传输队列** — 分块传输、实时进度、失败重试、上传后字节对账
- **终端与文件面板联动** — 连接后自动加载远程目录；终端 `cd` 经 OSC 7 跟随切换文件面板目录
- **SSH 隧道** — Local forwarding、Dynamic SOCKS5 代理
- **跳板网关**（v0.22）— 客户内网穿透：跳板机装一个 myshelltool 以 `--gateway` 常驻，VPS 可为**任意一台公网服务器**（docker run 一条命令即成挂载点），本机即可直接访问内网（终端/文件/隧道全走网关链）。两种交付：**bundle**（口令加密的配置文件）与**口令模式**（v0.21.1，零文件交付——两端各填一次同一口令，身份密钥确定性派生；本机向导内可生成强口令、复制 relay 部署命令、一键写入本机配置，known_hosts 旧 pin 冲突显式确认替换）。控制口/挂载口/内网白名单均可参。部署见 [docs/网关模式部署指南.md](./docs/网关模式部署指南.md)
- **资源监控** — 远程 CPU/内存/网络/磁盘实时图表；远端无 `/proc`（非 Linux）时明确报错，不发假数据
- **应用内自动更新** — 内置 updater，新版本自动检测

### Gist 资产同步（跨机器）

- **跨机器同步连接资产** — 资产加密推送 GitHub Gist，换机器/重装系统一键拉回
- **GitHub OAuth Device Flow 登录** — 浏览器输一次性代码即可，无需手动创建 token（手动粘贴保留为兜底）
- **可选凭据同步** — 默认只同步资产拓扑；可开启端到端加密的密码/托管私钥同步，换机后一键直连
- **端到端加密** — Argon2id 派生密钥 + AES-256-GCM，GitHub 服务端只见密文
- **乐观并发 + 冲突检测** — 推送前比对远端版本防静默互踩；双向改动时弹框选覆盖方向

### MCP Server

- **内嵌 GUI 进程** — axum HTTP service（Streamable HTTP transport），随 GUI 启停；只监听 localhost（release 默认 41235，debug 默认 41500，被占用 +1）
- **入口 token 鉴权** — URL 内嵌 256-bit 随机 token（形如 `http://127.0.0.1:<端口>/mcp/<token>`），无 token 一律 401；面板可一键重置，旧配置立即失效
- **26 个 Tools** — 16 只读（资产/会话/磁盘/系统/服务/资源快照/日志/端口/进程/文件搜索/隧道清单/长任务与截断输出读取/远程文件读）+ 6 写与控制（服务控制/隧道创建/长任务取消/远程文件写·上传·下载）+ 4 执行与删除（`ssh_exec`/`exec_many`/长任务/文件删除），文件传输全能力无桩化
- **4 Resources / 3 Prompts** — 资产/会话/known-hosts/当前授权范围；诊断/安全审计/磁盘清理结构化引导（支持多资产对比）
- **拦截等级可配置** — Minimal（默认）/ Strict，GUI 面板一键切换，改档即时生效
- **审批三级降级** — elicitation（客户端内确认框）→ GUI 弹窗（60s 超时）→ fail-secure 拒绝
- **执行审计日志** — 触发远程执行的调用逐条记录（命令已脱敏），GUI 内查看/搜索/清空
- **Host key 安全门** — 仅服务已在 GUI 信任过的资产

---

## 快速开始

### 环境要求

- **Windows 10/11**（x64）
- [Node.js](https://nodejs.org/) 20.19+ 或 22.12+（推荐 22/24，使用 npm）
- [Rust](https://rustup.rs/) stable（含 cargo）
- [WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/)（Windows 11 自带）

### 安装与运行

```bash
git clone https://github.com/RT-2020/myshelltool.git
cd myshelltool
npm install
npm run tauri:dev        # 开发模式启动（完整 SSH 功能；首启编译 Rust 数分钟）
```

### 从源码构建安装包

```bash
npm run tauri:build
# 产物：src-tauri/target/release/bundle/nsis/myshelltool_<版本>_x64-setup.exe
```

---

## GUI 使用

### 配置第一台服务器

1. 左侧栏点「+ 新增连接」按钮
2. 填写：名称、主机、端口（默认 22）、用户名、认证方式
3. 密码认证输入密码（加密存入本地 SecretStore）；私钥认证用文件选择器选私钥，有 passphrase 一并填写
4. 保存后双击资产连接

> 首次连接会弹出 host key 指纹确认框，核对 SHA256 后信任即记录到 known_hosts；**指纹变更会阻止连接并警告**（可能是中间人攻击）。

### 日常操作

| 操作 | 方式 |
|------|------|
| 打开终端 | 双击资产 / 右键「连接」 |
| 独立窗口打开 | 右键资产 → 「在独立窗口打开」，或把资产拖出主窗口边界 |
| 迁移终端到其他窗口 | 拖住已连接的终端 tab 拖出主窗口（回迁用独立窗口标题栏「移回主窗口」） |
| 传输文件 | 连接后切到「文件」区域，拖拽上传 / 双击下载 |
| 内置编辑器 | 双击文本类文件 / 右键「编辑」/ 拖入编辑器 / 工具栏输入本地或远端路径打开 |
| 开隧道 | 侧栏「隧道」→ 新增 → 选类型（local/SOCKS5） |
| 资源监控 | 连接后右侧「资源监控」面板自动刷新 |

---

## Gist 资产同步（跨机器）

把连接资产（主机/端口/用户名/分组等元数据）加密同步到 GitHub Gist，换机器或重装系统时一键拉回。默认**不同步密码/私钥**；可选择开启凭据同步（同样端到端加密）。

### 第一步：登录 GitHub

**推荐：OAuth Device Flow**（免手动创建 token）：

1. 打开「设置 → 同步」的 GitHub 授权区块，点「GitHub 账号登录」
2. 界面显示一次性验证码，点「打开授权页」跳转 `github.com/login/device`
3. 浏览器输入验证码并授权——完成，token 自动存入本地 SecretStore（DPAPI 保护）

> 登录**只需一次**：token 持久保存在本机安全存储里，重启应用都会显示「已登录」（想换账号才点「重新登录」）。

> **授权页显示的应用是谁的？** Device Flow 登录走的 OAuth 应用注册在**作者个人 GitHub 账号**下（个人开源工具的常规做法；应用未做 GitHub 认证，授权页可能带有相应提示）。它的 client_id 属公开标识、随源码分发（见 [`src-tauri/src/sync_oauth.rs`](./src-tauri/src/sync_oauth.rs)），只申请 **Gist 读写**一项权限，不涉及你的仓库、代码或其他账号数据；即使该应用日后失效，也只影响新的登录授权，已保存在本机的 token 在有效期内继续可用。介意的话可改用下方「手动粘贴 PAT」登录，功能完全等价。

**兜底：手动粘贴 PAT**：到 GitHub → Settings → Developer settings → Personal access tokens 新建一个**只需 Gist 读写权限**的 token，粘贴到 PAT 配置卡片保存。

### 第二步：配置同步

1. 输入主密码（≥6 位，用于加密同步载荷）→ 点「初始化」
   - 会在你的 GitHub 自动创建一个 secret Gist，gist_id 记录到本地 `sync-state.json`
   - **主密码只输这一次**：初始化后本机用 DPAPI 记住派生密钥，之后 push/pull 与自动同步都不再需要输入
2. **换机器拉取已有同步**：登录同一 GitHub 账号 + 输入**原主密码** + 填入已有 `gist_id` → 点「初始化」，本地资产被远端覆盖（同样只输这一次）

### 日常使用

| 操作 | 说明 |
|------|------|
| **推送（Push）** | 当前本地资产加密推送到 Gist（已免密时无需输密码）。推送前与远端版本比对，远端有新改动则中止并提示先拉取 |
| **拉取（Pull）** | 从 Gist 拉取解密，**覆盖本地**资产。凭据恢复失败的项会逐条计数提示 |
| **自动同步** | 初始化时自动开启；资产增删改自动推送（本机免密，离机即失效） |
| **凭据与私钥同步** | 可选开关。开启后登录密码与托管私钥经主密码加密一并同步，换机一键直连 |
| **冲突解决** | 本地和远端都有改动时弹框显示双方摘要，选「本地覆盖远端」或「远端覆盖本地」 |
| **重置主密码** | 验证旧密码后，新密码立即重新加密**整份保管库（含凭据）**并推送 |
| **清空同步** | 删除本地 sync-state（**不会**删 GitHub 上的 Gist，需手动删除） |

> ⚠️ **主密码丢失无法找回**：它是解密云端备份的唯一凭据。不想自己设密码？点「生成强密码」——应用生成高熵随机密码并**保存在本机**，可随时在「换机恢复」里查看或复制带走（你自己手输的密码不会被保存）。

### 安全模型

- **数据只在你与 GitHub 之间流动**：同步与登录请求直连 GitHub API，没有也不经过任何作者控制的服务器（源码可审计）；备份密文推送到**你自己账号**下的 secret Gist，作者不持有你的任何数据。登录用的 OAuth 应用虽注册在作者个人账号（见上文说明），但不改变这一数据流向。
- **加密**：Argon2id（主密码 + 随机 salt 派生 256-bit 密钥）+ AES-256-GCM（认证加密，防篡改）。每次推送用新的随机 salt 和 nonce，相同内容每次密文都不同。
- **默认不上传的内容**：密码、passphrase、私钥、GitHub token——只在本地 SecretStore。开启凭据同步后也全部经主密码加密才上传。
- **同步的内容**：`connection-assets.json`（名称、host、port、用户名、分组、标签、认证方式**类型**、私钥路径）+ 可选加密凭据载荷。私钥文件本身不同步，只同步路径。
- **GitHub 侧**：Gist 为 secret（不公开列出，但**有 gist_id 的人仍可访问**），且内容是密文，泄露也无法直接解密。
- **失败安全**：本地资产文件损坏时中止同步并报错，绝不把残缺数据当备份推上去；凭据读取失败时中止推送。

---

## MCP Server（让 AI 调用）

myshelltool 内嵌 MCP server（Streamable HTTP，随 GUI 启停，无独立 exe），把 SSH 能力暴露给任何支持 MCP 的 AI 客户端。**各客户端的逐步配置指南（Claude Code / Cursor / Cline / Claude Desktop 桥接）见 [`docs/mcp-setup.md`](./docs/mcp-setup.md)。**

### 三步接入

1. **启动 GUI 并配好资产**——MCP 读取与 GUI 相同的数据目录，且仅服务已完成首次连接（信任 host key）的资产
2. **在 GUI「MCP」面板复制完整 endpoint**——只监听 localhost；release 默认起始端口 41235（被占用会 +1，debug 构建默认 41500）。面板显示的是**内嵌入口 token 的完整 URL**（形如 `http://127.0.0.1:<端口>/mcp/<token>`）
3. **把完整 URL 填进客户端配置**——任何支持 `streamable-http` 的客户端通用：

```json
{
  "mcpServers": {
    "myshelltool": {
      "url": "<从 GUI MCP 面板复制的完整 URL>"
    }
  }
}
```

> ⚠️ Claude Desktop 目前不支持 `streamable-http`，需经 [`mcp-remote`](https://www.npmjs.com/package/mcp-remote) 桥接；其余主流客户端原生可用。URL 里的 token 等同凭据，泄露时在 MCP 面板重置 token（旧配置会立即 401）。各客户端配置位置与已知问题见 [`docs/mcp-setup.md`](./docs/mcp-setup.md)。

### 能力一览

**26 个 Tools = 16 只读 + 6 写/控制 + 4 执行/删除**：只读覆盖资产/会话/磁盘/系统/服务/资源快照/日志/端口/进程/文件搜索/隧道清单/长任务与截断输出/远程文件读；写与控制覆盖服务控制/隧道创建/长任务取消/远程文件写·上传·下载；执行类提供单机与多机 Shell、后台长任务与文件删除。另有 4 个 Resources（资产/会话/known-hosts/授权范围）与 3 个诊断 Prompts（健康诊断/安全审计/磁盘清理，均支持多资产对比）。逐工具说明与审批语义见 [`docs/mcp-setup.md`](./docs/mcp-setup.md)。

### 安全机制

**拦截等级**（GUI MCP 面板可切换，对已连接的 AI 会话下次调用即生效）：

| 等级 | 行为 |
|------|------|
| **Minimal**（默认） | 仅硬拦毁灭性命令（`rm -rf /`、mkfs、dd 写块设备、fork 炸弹等），其余直接执行（记执行日志供审计） |
| **Strict** | 非白名单一律人工确认；毁灭性命令同样恒拒 |

- **白名单逐段判定**：只读命令按 shell 词法分段后**逐段**过白名单——`df -h; cat /etc/shadow` 这类拼接不会因前缀相似漏过；含重定向/命令替换一律不进白名单
- **审批三级降级**：elicitation（客户端界面内确认框）→ GUI 弹窗（60s 超时）→ fail-secure 拒绝（宁可误拦不可漏放）。高危确认采用**三段式对照**——AI 声明意图 / 真实命令 / 后果预测，可识破 AI 伪装（intent 说「查看日志」、command 却是 `rm -rf /var/log`）
- **执行审计日志**：真实触发远程执行的调用逐条记录（时间/资产/命令[口令已脱敏]/决策/输出摘要），GUI 内可查看/搜索/清空
- **恒拦项**：毁灭性命令两档恒拒；私钥等敏感凭据文件读取恒需审批；根级/核心目录删除、核心系统目录写恒拒
- **Host key 门**：仅服务已在 GUI 信任过的资产，未知主机直接拒绝

---

## 技术栈

| 层 | 技术 | 版本 |
|---|---|---|
| 桌面框架 | **Tauri 2** | `@tauri-apps/cli ^2.9.5` |
| 后端 | **Rust** | `russh 0.49`、`russh-sftp 2.x`（vendored fork）、`tokio`、`reqwest 0.12` |
| MCP | rmcp（官方 Rust SDK）+ axum + tokio-util（Streamable HTTP + elicitation） | `rmcp ~3.5` / `axum 0.8` |
| 前端框架 | **Vue 3**（`<script setup>` + Composition API） | `vue ^3.5.38` |
| 语言 | **TypeScript strict 全量**（vue-tsc 类型门禁） | `typescript ^5.9.3` |
| 状态管理 | **Pinia 3**（setup store） | `pinia ^3.0.4` |
| 终端 | xterm.js 6 + addon-fit/search/serialize/web-links/webgl | `@xterm/xterm ^6` |
| 图标 / 内置编辑器 | lucide-vue-next / CodeMirror 6（npm 打包） | `^0.460.0` / `^6` |
| 样式 | SCSS + 设计 token 系统（无 Tailwind） | `sass ^1.101` |
| 构建 | Vite 7（root=`src/`） | `vite ^7.2.7` |
| 测试 | Playwright（UI，mock IPC 驱动真实 store 流）+ cargo test（core） | `playwright ^1.60` |

---

## 项目结构

```
myshelltool/
├── src/                        # 前端（Vue 3 + TS strict，Vite root）
│   ├── components/             # shell / workbench / terminal / files / resource-monitor / ui（App* 基础组件）
│   ├── stores/                 # Pinia setup store（领域 store + workbench 编排壳）
│   ├── composables/            # useTheme / useAutoReconnect / useGithubDeviceLogin / ...
│   ├── lib/                    # 纯函数模块（危险命令判定、终端生命周期、会话迁移…）
│   ├── services/backend.ts     # Tauri IPC 桥（invokeBackend / listenBackendEvent）
│   └── styles/                 # SCSS 设计 token
├── src-tauri/                  # Rust 后端：ssh/（会话·SFTP·隧道·headless）、mcp/（内嵌 MCP server）、sync/、http.rs
├── crates/myshelltool-core/    # 共享核心库（无 Tauri 依赖，独立 cargo test：资产/凭据/危险命令/脱敏/proc 解析）
├── crates/myshelltool-desktop/ # 原生 Windows 客户端（Rust、GPUI Kit，独立构建和打包）
├── tests/                      # Playwright UI 测试
├── scripts/                    # fact-guards 事实门禁 / bump-version / gen-changelog
└── docs/                       # 目录结构详解 / IPC契约与数据模型 / 已知边界与修复史 / 工程指南 / 规格 / 计划 / 访谈
```

> AI 协作约定的单一信息源是 [`AGENTS.md`](./AGENTS.md)：常驻指令（协作方式/约定/命令/质量红线）全量维护在本文件；目录职责、IPC 契约、数据模型、修复史分层在 `docs/` 按需加载，由 `AGENTS.md` 顶部指针表索引。

---

## 开发指南

### 常用命令

```bash
npm install              # 安装前端依赖
npm run tauri:dev        # GUI 开发模式（完整功能）。MCP server 随 GUI 启停

npm run lint:facts       # 「靠猜测代替事实」事实门禁（build 首步强制）
npm run type-check       # vue-tsc strict 全量类型检查
npm run build            # 事实门禁 → 类型检查 → Vite 构建
npm run tauri:build      # 完整桌面安装包（NSIS，自动含上述门禁）

npm run test:core        # Rust core 单元测试（243 项：安全判据/脱敏/原子写/proc 解析…）
npm run test:ui          # Playwright 五套：smoke / host-key / file-loading / ipc-flows / editor（需先 npm run dev 起服务）
cd src-tauri && cargo check   # Rust 类型检查
```

> 安全判据（白名单绕过/命令分段/脱敏等）必须在 `npm run test:core` 里真跑——src-tauri 的测试二进制受 Tauri runtime DLL 限制跑不起来，用 `cargo check --tests` 验证可编译。

### 编码约定

遵循 [`AGENTS.md`](./AGENTS.md)（单一信息源），要点：

- **前端**：Vue 3 `<script setup lang="ts">` + Composition API，TypeScript strict，Pinia setup store，SCSS 设计 token（颜色/间距/z-index 一律 `var(--xxx)`）
- **后端**：Tauri 命令用 `State<'_, AppState>` 统一解析，参数 camelCase，新命令注册到 `generate_handler!`；持久化逻辑放 `crates/myshelltool-core`
- **质量红线**：不重复造轮子、无空 catch、凭据只走 SecretStore、对外部环境不猜测（协议求证 + `LC_ALL=C` + 三态探测）、失败一律 fail-closed

详见 [`docs/llm-engineering-guidelines.md`](./docs/llm-engineering-guidelines.md)。

---

## 安全设计

- **凭据隔离**：密码/私钥/passphrase 只走本地 SecretStore（Windows DPAPI），不进资产 JSON / 日志 / 错误信息
- **Host key 强制验证**：首次连接必须人工确认指纹，变更阻止连接并警告
- **危险操作确认**：删除/覆盖/批量操作必须弹窗确认
- **命令脱敏**：命令文本落执行日志前遮蔽口令（`mysql -pP@ss`、`curl -u user:pass` 等）；GUI 审批弹窗仍显示原命令（透明性优先）
- **原子写**：资产 JSON、凭据、同步状态、MCP 配置/日志全部走临时文件 + rename 原子替换，失败保留原文件
- **远端内容不猜编码**：二进制/非 UTF-8 内容明确拒绝并引导下载，不返回「看起来正常实则乱码」的内容
- **MCP 审批与拦截等级**：见 [MCP Server 节](#mcp-server让-ai-调用)

### 残余风险（已知，已留档）

- **提示词注入**（行业级未解难题）：AI 可能被远程内容诱导执行恶意命令。靠三段式审批人工识破 + 拦截等级兜底。
- **DPAPI 绑定 Windows 账户**：凭据目录拷到别的机器/账户无法解密，需重新输入密码。
- **Gist 主密码无法找回**：主密码只存在用户记忆中，丢失则无法解密已推送的 Gist。

---

## 架构决策

- **Tauri 2（ADR v3）**：加权评分 48.5 胜 Electron 41 / Qt 36，详见 [`docs/计划/framework-choice-tauri-vs-qt-vs-electron.md`](./docs/计划/framework-choice-tauri-vs-qt-vs-electron.md)
- **MCP 内嵌 GUI + Streamable HTTP**：server 是 GUI 进程内 axum service，与 SSH 会话/资产/凭据同进程访问，无桥接复杂度；取代早期「双二进制 + stdio + named pipe」方案（根治僵尸进程/打包缺口）
- **前端全量 TypeScript（v0.11.0）**：`vue-tsc` strict 检查进 `npm run build` 门禁
- **多窗口（v0.10.0）**：每窗口独立 webview/Pinia、共享 Rust 后端；会话迁移走 scrollback 序列化 + Rust 内存中转，不重连

---

## 版本演进

| 版本 | 重点 |
|------|------|
| v0.5.0 – v0.7.x | GUI 打磨期：全量 UI/UX 审计修复、私钥连接体验增强 |
| v0.8.0 | MCP 拦截等级可配置 + 执行命令日志 |
| v0.9.0 | 全新应用图标；MCP 文件传输全能力无桩化；凭据与托管私钥同步；文件面板与终端联动 |
| v0.10.0 | 资产独立工作台窗口 + 终端 tab 跨窗口迁移；GitHub Device Flow 登录 |
| v0.11.0 | 前端全量迁移 TypeScript（strict 门禁）；「靠猜测代替事实」全仓审计修复 18 项 |
| v0.12.0 | 安全判据迁入 core 真跑；MCP 配置与执行日志 fail-closed；全量写入原子化；推送乐观并发 |
| v0.13.0 | 文件列视图权限列与窄栏回退；右键菜单遮挡修复 |
| v0.14.0 | Gist 同步 v2.7 安全加固（备份主密码可恢复、重置不丢凭据、免密默认化、生成恢复密码）；资源监控与传输抽屉 FinalShell 式重设计；资产树分组快捷新增 |
| v0.15.0 | 远端非 UTF-8 文件名根治（vendored russh-sftp fork 可逆编解码）；监控解析层与安全判据迁入 core 独立测试（191 项）；前后端超标大文件按域拆分；终端快捷键与搜索框/输入框系列修复 |
| v0.15.1 | 设置中心 MCP 页重设计：控制面合成单面板（状态/接入/拦截），执行日志与能力清单限高内部滚动 |
| v0.15.2 | 应用内常驻更新日志（设置 → 关于与更新，构建时打包全历史离线可读）；文件面板新增属主/属组列；MCP 面板下拉菜单截断修复 |
| v0.15.3 | 根治全新安装凭空出现 8 台 demo 主机；换机恢复可一键复制完整 Gist ID；设置与同步面板重设计（左竖导航 + 按风险分层配置清单）；监控待机空态与多处对比度/文案打磨 |
| v0.16.0 | 右键与鼠标行为治理：生产屏蔽 WebView2 默认右键菜单；中键自动滚动默认抑制、设置面板可开关；文件栏空白处右键菜单；右键/下拉/标签浮层收起路径补全（菜单外右键、失焦、Esc） |
| v0.16.1 | 设置面板更新日志收敛为只显示当前版本一条（离线随包提供，历史版本改走 GitHub Releases）；发版技能同步该行为 |
| v0.17.0 | 全站交互动效补全：浮层（弹窗退场/右键菜单/命令面板/速查/危险确认/标签菜单/搜索建议）进场退场动画、侧栏与右栏折叠列宽平滑过渡 + 交叉淡入；根治 --motion-* 合体 token 叠缓动致 transition/animation 声明被静默丢弃的潜伏 bug（全站过渡真正生效）；同步备份查找与同步流程增强 |
| v0.18.0 | 内置 CodeMirror 6 编辑器替换 Monaco CDN（编码白名单严格转码、冲突守护 + 原子写、草稿/备份、查找替换、JSON 校验/MD 分屏预览）；上传服务端流式化 + 远程转发补全 + 门禁块级引擎；低分辨率源头自适应布局（断点折叠替换缩放）；窄窗 flyout 与空态溢出修复 |
| v0.19.0 | 上传区域正下方新增上传进度提示条（批次聚合、展开看逐文件速度/剩余、关闭提示不中断上传、失败可重试）；修复深层目录上传/刷新后面板跳回登录家目录的问题 |
| v0.19.1 | MCP 大版本扩展（26 工具 + 3 多资产 prompts）：token 鉴权、授权范围、会话池、批量执行/长任务/日志·端口·进程·文件查询、服务控制与隧道管理；SSH 侧：OpenSSH config 一键导入、ProxyJump 跳板、SSH agent 认证、双因子顺序认证链、连接超时/keepalive 可配、chmod/查看链接目标、下载可取消；门禁机械化（大小红线 ratchet / IPC 契约对账 / UI 测试与三平台 CI）+ CSP + 诊断信息一键复制 |
| v0.19.2 | 修复 v0.19.1 真机验收发现的一批问题（断开后刷新不再静默重连、SFTP 刷新 30s 超时与 busy 守卫、SSH agent 双通道聚合、双因子认证链、长任务取消状态、busybox 进程列表、host key 弹窗时序）；对外文档与门禁收口（README / MCP 配置指南同步 26 工具与带 token 接入 URL、文档事实门禁、删除无调用方的裸 SFTP IPC 命令）；B 线第一批：多窗口打开恢复 + 主题/资产跨窗同步、终端迁移 alt 屏回放 |
| v0.20.0 | **网关模式**：跳板机装一个 myshelltool 以 `--gateway` 常驻（内嵌 SSH server + 出站挂载、断线自动重连），经任意一台公网服务器（docker run 一条命令即成 relay）直接访问客户内网——终端/SFTP/隧道/MCP 全走 ProxyJump 链，两段式向导免手敲配置；**传输（B2）**：上传/下载同名冲突三选（覆盖/跳过/重命名）、目录整传、并发传输（1~5 可配）；**SSH（B3）**：ProxyJump 链式跳板（上限 4 跳，GUI/headless/MCP/隧道全路径）；**MCP**：会话跨重启稳定（rmcp ~3.5 + FileSessionStore 持久化 + token 跨重启复用） |
| v0.20.1 | 网关跳板机侧「只需装 mst 本体」：导入页签收敛为「服务器地址 + 口令」两栏（密钥从口令派生，零文件零 U 盘）；新增网关实时状态卡（连接中/已挂载/重连中/已停止，5s 刷新）；口令可见性切换 |
| v0.20.2 | 修复 MCP 对 2026-07-28 新协议客户端（如 Zcode）完全不可用的问题——四类列表响应缺 SEP-2322 必填的 resultType 字段被严格校验拒绝；旧协议客户端不受影响 |
| v0.21.0 | **资产分组可直输**：分组/移动资产的下拉可直接键入新分组路径（含多级，AppCombobox），侧栏右键「新建子分组」自动预填父路径；空分组持久化（资产移走后分组不再消失）；**粘贴防护加固**：危险命令识别改后端权威判定（`rm -fr` 逆序/分离写法不再漏拦）；**弹窗防误触**：点遮罩空白不再关闭弹窗（防丢表单）；标题栏全局搜索修复（v0.20 起因漏 import 静默失效）+ 新增 SFC 组件解析门禁；SFTP 模块拆分（性能与可维护性） |
| v0.21.1 | **修复「选择位置…」弹窗从不弹出（双缺陷）**：capabilities 漏配 `dialog:allow-save`（v0.18 起编辑器「另存为」同根因静默失败，注释误记已补）；向导 save 调用参数平铺未按插件要求 `{ options }` 包裹——反序列化即拒且前端无 catch 静默 |
| v0.21.2 | **网关口令模式补全（零文件交付）**：两端各填一次同一口令即通——本机侧向导新增第三 tab「口令模式」单页直配（生成 20 位强口令 / ① 复制 relay 部署命令 / ② 写入本机配置：派生客户端钥 + 预写 known_hosts + 建/幂等更新网关资产），跳板机侧「导入配置」页填同一口令一键启动；控制口/挂载口/内网白名单参数化（挂载口不再写死 2222，安全组受限的中转架构可用）；bundle→口令迁移的 known_hosts 旧 pin 冲突改为显式确认替换（不静默轮换）；修复导入面板「选择 bundle 文件」弹窗不弹出（第三处同源 dialog 传参缺陷） |
| v0.21.3 | **修复网关「更新配置后启动仍是旧配置」（启动假成功）**：新网关进程被旧进程占端口顶掉后静默退出、成功提示照发——现在启动前自动停掉心跳新鲜的旧进程（仅新鲜 pid 才杀，防 pid 复用误伤）、启动后校验新进程真实接管才报成功；**MCP intent 契约强制**：执行类工具缺 intent 一律拒绝并落审计日志（fail-closed，此前 Minimal 档静默放行）；**UX**：Win10 直角窗口降级、无头机首开越界兜底（探测不到屏幕尺寸直接最大化，2026-10 智能煤矿现场）、侧栏资产名改 text-xs 防挤出 |
| v0.21.4 | **修复终端重复粘贴**：按一次 `Ctrl+V` 只粘贴一次；剪贴板读取失败时提示使用终端右键菜单粘贴。 |
| v0.21.5 | 统一弹窗、卡片和控件的圆角，改善菜单与文件视图切换按钮的内外轮廓。右键菜单的键盘焦点跟随选中项。另优化资源监控图表的准星与浮标显示。 |
| native-v1.0.1 | 全量迁移至 Rust 和 GPUI Kit 原生工作台，提供独立安装包和便携包，可与 Tauri 版并行使用。 |
| native-v1.0.2 | 修复左侧资产树对齐与交互样式；默认直接复用原 `%APPDATA%\com.redtei.myshelltool` 数据目录（资产与 `DPAPI1` 凭据），并在新版安装成功后自动卸载已关闭的旧版 Tauri 程序（保留数据）。 |
| native-v1.0.3 | 加固安装器旧版卸载检测（5 个 PE 文件占用探测、目录归一化、执行错误捕获、卸载注册表复核）与按归属标记的快捷方式接管/清理；修正同步绑定缺少账号记录时的提示文案；新增原生安装包云端签名工作流。 |
| native-v1.0.4 | 对齐并紧凑化文件区域 UI（固定工具区降至约 `80px`、中性分段切换与徽标文字基准线对齐、列顺序与时间/权限格式对齐、空白处右键菜单）；标题栏高度由 `52px` 降至 `38px` 并优化窗口按钮 hover 比例；将易排队超时的 CI `macos-latest` 检查改为手动触发。 |
| native-v1.0.5 | 双击资产直接连接或切换会话，原生安装版启用独立签名的在线更新。 |
| native-v1.0.6 | 新增 MCP 状态栏入口，主窗口自动启停 MCP 服务，审计记录支持筛选和搜索。 |
| native-v1.0.7 | 新增 MCP 单机 `ssh_exec`、按资产授权的后台连接与 sudo 策略，优化弹窗表单、网关部署向导和 SSH 隧道管理。 |

---

## 已知限制与 Follow-ups

### MCP

- **Claude Desktop 不直连**：不支持 `streamable-http`，需经 [`mcp-remote`](https://www.npmjs.com/package/mcp-remote) 桥接（这也是下一步优先要消除的接入摩擦）
- **headless MFA 不支持**：MCP 独立建连只支持密码/私钥/keyboard-interactive 密码类 prompt；非密码 prompt（MFA 等）需先在 GUI 建立该资产会话，MCP 会优先复用 GUI 会话（`sessionSource=gui`）
- **MCP 隧道工具是 MVP**：`tunnel_create` 仅支持 remote，local/dynamic 需在 GUI 隧道面板建立；工具暂无隧道停止/删除（GUI 面板可管理）
- **本机 FS 默认不开放**：一旦配置了授权范围（分组/标签/排除项），`sftp_upload` / `sftp_download` 需在 MCP 面板显式勾选「允许本机文件」
- **提示词注入风险**：AI 可能被远端内容诱导执行恶意命令；靠三段式人工确认、最小权限 scope 与执行审计缓解（行业级未解难题）

### GUI

- 远程转发（remote）每条走独立 SSH 连接（russh `tcpip_forward` 需要 `&mut Handle`）；host key 需先在 GUI 信任、凭据需已存库；私钥托管凭据（`private_key_credential_id`）形态暂不支持该路径
- **ProxyJump 链式（上限 4 跳）**：链由资产嵌套表达（目标 `jump_host`=跳板 A，A 再配 `jump_host`=跳板 B……），每跳必须是资产库成员（复用其凭据与 host key 信任）；环检测（含指回目标）与超深整链拒绝；`user@host` / IPv6 字面量 / 逗号链（`j1,j2`）形态不支持——config 导入遇逗号链/user@ 会跳过该字段并警示；每会话独立建链（N 跳 = N 条 SSH 连接，服务器 MaxStartups 配额视角）
- 内置编辑器单文件上限 2 MiB；编码仅限白名单（UTF-8/UTF-16/GBK 系等，严格转码不 lossy）
- 多窗口：已支持上次打开窗口恢复、资产增删改跨窗同步、主题跨窗实时同步；窗口几何（位置/大小）暂不恢复，Esc 取消的窗外拖拽仍可能误开窗
- 终端 tab 迁移回放：serialize 可用时保留 alt 屏（vim/less 拖出后仍在 alt 屏，退出后正常切回 normal）与软换行；serialize 不可用或 scrollback 超预算截断时退回纯文本路径，仍有 alt/软换行限制
- 上传与下载均已支持取消（上传 ≤1 MiB、下载 64 KiB 块边界检查），取消后的半截文件会尽力清理
- **网关口令模式**：口令即全权（无 bundle 的双因子）；同一 `VPS:挂载口` 从 bundle 迁到口令模式时旧 known_hosts pin 会冲突，需在向导内显式确认替换；**挂载口不能 <1024**——sshd 处理转发时已降权到挂载用户，非 root 绑不了特权端口（安全组只放行 80/443 时，用 ≥1024 挂载口 + VPS 侧 `iptables REDIRECT` 对外暴露，见部署指南故障排查表）

---

## License

MIT

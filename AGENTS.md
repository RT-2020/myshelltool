# AGENTS.md

## 项目范围

myshelltool 只维护 Windows x64 原生桌面客户端。界面使用 Rust、GPUI Kit 和 Alacritty Terminal。旧版 Tauri 客户端的源码与交付记录可在 Git tag `v0.21.5` 查看。原生安装器支持旧版升级，并直接复用原数据目录中兼容的资产与 DPAPI 凭据。涉及升级兼容时，以现有安装器行为和[原生使用说明](./crates/myshelltool-desktop/使用说明.md#升级与卸载旧版-tauri)为准。

- [目录结构](./docs/目录结构详解.md)说明模块归属。
- [原生使用说明](./crates/myshelltool-desktop/使用说明.md)记录构建、功能和隔离验证入口。
- [迁移进度](./crates/myshelltool-desktop/迁移进度.md)记录新旧行为差异、历史验证和剩余限制。
- [原生更新渠道验证](./crates/myshelltool-desktop/原生更新渠道验证.md)记录安装身份、更新清单和验签契约。
- [russh-sftp 升级补丁重放手册](./docs/russh-sftp升级补丁重放手册.md)适用于 vendored fork 升级。
- [原生发版技能](./.agents/skills/release-myshelltool/SKILL.md)适用于版本 bump、打 tag 和发版。

## 工程约定

- 开发前先搜现有实现和测试。按职责复用已有模块，保持已发布的资产、凭据、同步备份、网关配置和更新契约兼容。
- 原生界面与交互放在 `crates/myshelltool-desktop`。通用资产、凭据存储和协议判据放在 `crates/myshelltool-core` 并运行独立测试。网关运行引擎与配置放在 `crates/myshelltool-gateway`。
- 新增远程文件能力优先用 SFTP 协议。确需解析命令输出时使用 `env LC_ALL=C <cmd>` 和 POSIX 选项，说明平台假设与降级策略。就绪、目标存在与能力探测区分明确成立、明确否定和未知。按 shell 词法、路径组件及设备拓扑判定结构化数据。
- 密码、私钥与 passphrase 通过 SecretStore 管理，Windows 用 DPAPI。资产、错误信息和日志不得落入凭据。涉及审批、凭据或数据覆盖时，读取失败应停止受影响操作，给出脱敏错误并保留原始数据。
- 未知主机指纹需确认。指纹变化默认阻止连接。删除与覆盖操作须经明确确认。变更远程命令执行、监听范围、MCP 授权或网关白名单时复核拒绝路径。
- Gist 同步更新已有备份时，通过内置 Git 按远端修订提交。恢复须经过预检，保留回滚能力。用户自选主密码不落盘。会话派生密钥经 DPAPI 保护并随载荷保留恢复所需的 salt。应用生成的恢复密码只有在受 DPAPI 保护且与当前备份匹配时才可保留。
- SFTP fork 负责非 UTF-8 文件名的可逆编码。更新 fork 时重放相关补丁并运行往返测试。
- 文档目录和新增文档使用中文名，工具要求固定的名称除外。工具派生文件引用本文件，不复制项目规则，不新增 `CLAUDE.md`。

## 构建与验证

Windows 原生构建使用 Rust 1.100 或更新版本、PowerShell 7 和 Windows SDK 的 `fxc.exe`。构建脚本会准备 GPUI shader。GNU 工具链的 MinGW 和 OpenSSL 配置详见原生使用说明。

```powershell
pwsh -NoProfile -File crates/myshelltool-desktop/scripts/Build-NativeDesktop.ps1
pwsh -NoProfile -File crates/myshelltool-desktop/scripts/Build-NativeDesktop.ps1 -Action test
pwsh -NoProfile -File crates/myshelltool-desktop/tests/headless/Test-Workbench.ps1
cargo test --locked --manifest-path crates/myshelltool-core/Cargo.toml
cargo test --locked --manifest-path crates/myshelltool-gateway/Cargo.toml
```

- 改原生代码时执行原生构建与相关测试。改工作台交互时运行 GPUI 无窗口测试，按交互风险用 Windows 原生窗口复核。无窗口测试需要先完成开发构建并复用生成的 shader。
- 用 `--test-profile <独立名称>` 启动测试实例。验证 SSH 优先使用 Debug 隔离配置中的内置回环服务。连接获授权的真实主机需要明确选择 `--allow-remote`。真实 Gist 写入需要另行授权并核对归属。
- 修改 core 或 gateway 时运行各自锁定依赖的测试。修改安装器或更新链路时，按原生使用说明核对安装包、PE 身份与清单。
- 在交付中列出实际运行的验证及未验证项。

## Git 与发布

- 默认分支为 `master`。用户没有要求时不提交、不推送。
- 提交消息不得使用 AI 署名 trailer 或 AI 邮箱。
- 桌面发布使用 `native-vX.Y.Z`，原生安装版读取签名的 `native-latest.json`。旧客户端请从发布页手动下载安装原生版。公开发布、推 tag 或切换 latest 前核对授权及影响。

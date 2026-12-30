# myshelltool

myshelltool 是 Windows x64 原生 SSH 运维客户端，使用 Rust、GPUI Kit 和 Alacritty Terminal。它提供终端、连接资产、SFTP 文件管理、编辑器、隧道、资源监控、Gist 同步和内嵌 MCP 服务。

## 下载与升级

- [Windows 原生版 1.0.10](https://github.com/RT-2020/myshelltool/releases/tag/native-v1.0.10)提供安装包、便携包和 SHA-256 清单。
- 从旧版升级时，原生版直接读取原数据目录中的连接资产和兼容的 DPAPI 凭据。安装器在条件满足时卸载已关闭的旧程序，保留连接数据。主机指纹和 MCP 授权需在原生版中核对。详见[使用与升级说明](./crates/myshelltool-desktop/使用说明.md#升级与卸载旧版-tauri)。
- Tauri 版已停止维护。从 Tauri 版迁移请手动下载原生安装包。历史版本见 [v0.21.5 发布页](https://github.com/RT-2020/myshelltool/releases/tag/v0.21.5)。

## 使用文档

- [工作区、SSH、SFTP 与编辑器](./crates/myshelltool-desktop/使用说明.md#ssh连接资产与工作区)
- [Gist 资产同步](./crates/myshelltool-desktop/使用说明.md#github-gist-同步)
- [MCP 客户端接入与授权](./docs/mcp-setup.md)
- [网关部署与 relay](./docs/网关模式部署指南.md)
- [原生版功能边界与验证记录](./crates/myshelltool-desktop/迁移进度.md)

## 从源码构建

准备 Rust 1.100 或更新版本、PowerShell 7 和 Windows SDK 的 `fxc.exe`。Windows GNU 构建还需要对应的 MinGW-w64 和 OpenSSL。

```powershell
pwsh -NoProfile -File crates/myshelltool-desktop/scripts/Build-NativeDesktop.ps1
.\crates\myshelltool-desktop\target\debug\myshelltool-desktop.exe --test-profile native-smoke
```

打包和测试命令见[原生使用说明](./crates/myshelltool-desktop/使用说明.md#从源码构建)，源码分工见[目录结构](./docs/目录结构详解.md)。

## 许可

[MIT](./LICENSE)

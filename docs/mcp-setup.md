# myshelltool MCP 接入

原生版在 GUI 进程内提供只监听本机回环的 Streamable HTTP 服务。普通主窗口启动时会尝试开启 MCP。隔离测试窗口需要在面板手动启动。

1. 打开原生客户端的「MCP」面板，点「检查连接」核对服务状态。
2. 点「复制含令牌的连接地址」，将完整地址填入本机 MCP 客户端的 Streamable HTTP 配置。端口以面板为准。
3. 在原生面板核对资产授权和审批模式。新配置默认使用 Minimal。已有配置可通过「查看新版权限」复核影响后切换。[原生 MCP 使用说明](../crates/myshelltool-desktop/使用说明.md#mcp)

## 配置示例

Claude Code 可使用以下命令，将占位符换成面板复制的完整地址。请选择适当的客户端配置范围，避免把含令牌的地址保存到共享项目。

```powershell
claude mcp add --transport http --scope local myshelltool '<完整连接地址>'
```

Cursor 等采用 `mcpServers` 格式的客户端可以使用以下结构。

```json
{
  "mcpServers": {
    "myshelltool": {
      "url": "<完整连接地址>"
    }
  }
}
```

## 排查连接和授权

- 连接失败时，先在原生面板确认服务已运行并通过「检查连接」。如果保存的端口已被占用，面板会报告失败。
- 令牌轮换后，请在客户端替换完整地址并重新连接。令牌泄露时在原生面板重置。
- 权限不足时，在面板核对资产授权、主机指纹和审批模式。Minimal 可按路径传输文件，覆盖和回收需要单独确认。
- 当前工具和行为边界见[原生 MCP 契约](../crates/myshelltool-desktop/迁移进度.md#mcp-契约对照)。
